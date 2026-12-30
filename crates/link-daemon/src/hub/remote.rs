use std::net::IpAddr;

use crate::mirror::Failure;

use link_core::proto::message::{MIRROR_CODECS, MirrorRequest, SPEAKER};

use super::{DeviceId, Event, Feature, Hub, Message, Parked, RemoteStream, net};

/// Set to 1, a paired phone may control this desktop over an overlay network (Tailscale) too.
const REMOTE_FROM_ANYWHERE: &str = "LINK_REMOTE_FROM_ANYWHERE";

/// Why a phone at `phone` (None on Bluetooth, which is too slow) may not have the screen. An overlay network may be
/// far away, where nobody sees the desktop being controlled, so it needs the user's `from_anywhere`.
fn remote_refusal(phone: Option<IpAddr>, from_anywhere: bool, can_screen: bool) -> Option<&'static str> {
    match phone {
        None => Some("remote control needs the same Wi-Fi as the desktop"),
        Some(ip) if net::is_overlay(ip) && !from_anywhere => {
            Some("remote control works only on the same Wi-Fi as the desktop")
        }
        Some(_) if !can_screen => Some("this desktop cannot share its screen"),
        Some(_) => None,
    }
}

impl Hub {
    /// Asks the phone to mirror, only over IP: on Bluetooth, which video does not fit through, the request waits for
    /// the session to move to the phone's hotspot.
    pub(super) async fn open_mirror(&mut self, id: DeviceId, mut ask: crate::mirror::Ask) {
        use crate::mirror::Failure;
        let Some(session) = self.sessions.get(&id).filter(|session| session.is_live()).cloned() else {
            return drop(ask.reply.send(Err(Failure::NotConnected)));
        };
        if !self.shares(&id, Feature::Screen) {
            return drop(ask.reply.send(Err(Failure::Refused("not-allowed".to_owned()))));
        }
        if session.on_bluetooth() {
            log::info!("{id}: mirroring waits for the phone's hotspot");
            return self.wait_for_hotspot(id, Parked::Mirror(ask)).await;
        }
        if self.mirrors.busy(&id) {
            return drop(ask.reply.send(Err(Failure::Busy)));
        }
        if !self.phone_has(&id, MIRROR_CODECS) {
            ask.codecs.clear();
        }
        log::info!("{id}: asking the phone to mirror its screen");
        let request = MirrorRequest { codecs: ask.codecs.clone() };
        match session.send(Message::MirrorRequest(request)).await {
            Ok(()) => self.mirrors.wait(id, ask),
            Err(error) => drop(ask.reply.send(Err(Failure::Failed(error.to_string())))),
        }
    }

    pub(super) async fn tell_mirror_stop(&self, id: &DeviceId, reason: &str) {
        let stop = Message::MirrorStop(link_core::proto::message::MirrorStop { reason: Some(reason.to_owned()) });
        if let Some(session) = self.sessions.get(id)
            && let Err(error) = session.send(stop).await
        {
            log::info!("{id}: telling the phone to stop mirroring: {error}");
        }
    }

    /// Passes a phone's request for the desktop's screen to `link-session`, or tells the phone why not.
    pub(super) async fn remote_request(&mut self, id: DeviceId, source: Option<u32>) {
        use link_core::proto::message::CAN_SCREEN;
        let phone = self
            .sessions
            .get(&id)
            .filter(|session| !session.on_bluetooth())
            .map(|session| session.connection().quic().remote_address().ip());
        let from_anywhere = std::env::var_os(REMOTE_FROM_ANYWHERE).is_some_and(|value| value == "1");
        let can_screen = self.capabilities().iter().any(|can| can == CAN_SCREEN);
        if let Some(reason) = remote_refusal(phone, from_anywhere, can_screen) {
            log::info!("{id}: refusing remote control: {reason}");
            return self.tell_remote_stop(&id, reason).await;
        }
        log::info!("{id}: the phone asks for the screen (source {source:?})");
        self.emit(Event::RemoteRequested { id, source }).await;
    }

    /// Tells the phone what it shows, then opens the video stream and pumps `link-session`'s socket into it.
    /// Asks the phone for its microphone or its sound; `ask` gets the socket of its Opus units once the phone
    /// streams them.
    pub(super) async fn open_capture(&mut self, id: DeviceId, audio: crate::mirror::Capture, ask: crate::mirror::Ask) {
        let Some(session) = self.sessions.get(&id).filter(|session| session.is_live()).cloned() else {
            return drop(ask.reply.send(Err(Failure::NotConnected)));
        };
        if !self.phone_has(&id, audio.feature()) {
            return drop(ask.reply.send(Err(Failure::Refused("unsupported".to_owned()))));
        }
        if !self.shares(&id, audio.grant()) {
            return drop(ask.reply.send(Err(Failure::Refused("not-allowed".to_owned()))));
        }
        if self.capture(audio).busy(&id) {
            return drop(ask.reply.send(Err(Failure::Busy)));
        }
        log::info!("{id}: asking the phone for its {}", audio.name());
        match session.send(audio.request(ask.codecs.clone())).await {
            Ok(()) => self.capture(audio).wait(id, ask),
            Err(error) => drop(ask.reply.send(Err(Failure::Failed(error.to_string())))),
        }
    }

    pub(super) async fn tell_capture_stop(&self, id: &DeviceId, audio: crate::mirror::Capture) {
        if let Some(session) = self.sessions.get(id)
            && let Err(error) = session.send(audio.stop()).await
        {
            log::info!("{id}: telling the phone to stop its {}: {error}", audio.name());
        }
    }

    /// Refused when the phone plays no speaker streams or its switch is off; a new stream replaces the phone's last.
    pub(super) async fn open_speaker(&mut self, id: DeviceId) -> Result<crate::local::Handle, Failure> {
        let session = self.sessions.get(&id).filter(|session| session.is_live()).cloned();
        let session = session.ok_or(Failure::NotConnected)?;
        if !self.phone_has(&id, SPEAKER) {
            return Err(Failure::Refused("unsupported".to_owned()));
        }
        if !self.shares(&id, Feature::Speaker) {
            return Err(Failure::Refused("not-allowed".to_owned()));
        }
        let failed = |error: &dyn std::fmt::Display| Failure::Failed(error.to_string());
        let (ours, theirs) = crate::local::pair().map_err(|error| failed(&error))?;
        let sender = link_core::mirror::MirrorSender::open_sound(&session, Message::SpeakerData)
            .await
            .map_err(|error| failed(&error))?;
        log::info!("{id}: playing desktop sound on the phone");
        self.speakers.serve(id, ours, sender);
        Ok(theirs)
    }

    /// Refused without the input grant, which may have gone while `link-session` started the capture.
    pub(super) async fn serve_remote(&mut self, id: DeviceId, stream: RemoteStream) -> Result<(), String> {
        if !self.store.peer(&id).is_some_and(|peer| peer.grants.allows(Feature::Input)) {
            return Err(format!("{id} may not control this desktop"));
        }
        let socket = crate::local::adopt(stream.socket).map_err(|error| error.to_string())?;
        let session = self.sessions.get(&id).filter(|session| session.is_live()).cloned();
        let session = session.ok_or_else(|| format!("{id} is not connected"))?;
        // Stop any previous stream for this phone before opening its replacement so old GOPs cannot race with it.
        if self.remotes.running(&id) {
            self.remotes.stop(&id);
        }
        session.send(Message::RemoteStarted(stream.started)).await.map_err(|error| error.to_string())?;
        let sender = match link_core::mirror::MirrorSender::open(
            &session,
            link_core::mirror::VideoKind::Mirror,
            stream.width,
            stream.height,
            None,
            true,
        )
        .await
        {
            Ok(sender) => sender,
            Err(error) => {
                // The phone already shows remote control as started.
                self.tell_remote_stop(&id, "the desktop could not open the screen stream").await;
                return Err(error.to_string());
            }
        };
        log::info!("{id}: showing the screen at {}x{}", stream.width, stream.height);
        self.remotes.serve(id, socket, sender.live());
        self.mirrors.set_remote_awake(self.remotes.active());
        self.publish();
        Ok(())
    }

    /// Adds the sound to the phone's running remote control.
    pub(super) fn serve_remote_sound(&mut self, id: &DeviceId, socket: crate::local::Handle) -> Result<(), String> {
        let socket = crate::local::adopt(socket).map_err(|error| error.to_string())?;
        if self.remotes.serve_sound(id, socket) { Ok(()) } else { Err(format!("{id} is not in remote control")) }
    }

    /// Reaped a remote control pump that ended by itself.
    pub(super) fn remote_ended(&mut self, id: &DeviceId) {
        log::debug!("{id}: a remote control stream ended");
        self.mirrors.set_remote_awake(self.remotes.active());
        self.publish();
    }

    /// Ends remote control from the desktop's side; `RemoteStopped` makes `link-session` stop its screen capture.
    pub(super) async fn stop_remote(&mut self, id: &DeviceId, reason: &str) {
        if self.remotes.running(id) {
            self.remotes.stop(id);
            self.mirrors.set_remote_awake(self.remotes.active());
            self.publish();
            self.emit(Event::RemoteStopped { id: id.clone() }).await;
        }
        self.tell_remote_stop(id, reason).await;
    }

    pub(super) async fn tell_remote_stop(&self, id: &DeviceId, reason: &str) {
        let stop = Message::RemoteStop(link_core::proto::message::MirrorStop { reason: Some(reason.to_owned()) });
        if let Some(session) = self.sessions.get(id)
            && let Err(error) = session.send(stop).await
        {
            log::info!("{id}: telling the phone to stop remote control: {error}");
        }
    }
}

#[cfg(test)]
mod refusal_tests {
    use std::net::IpAddr;

    use super::remote_refusal;

    #[test]
    fn a_phone_on_an_overlay_network_gets_the_screen_only_when_the_user_allows_it() {
        let ip = |octets: [u8; 4]| Some(IpAddr::from(octets));
        let (lan, tailnet) = (ip([192, 168, 1, 7]), ip([100, 64, 0, 7]));
        let tailnet_v6 = Some(IpAddr::from([0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 1]));
        for phone in [tailnet, tailnet_v6] {
            assert!(remote_refusal(phone, false, true).is_some());
            assert_eq!(remote_refusal(phone, true, true), None);
            assert!(remote_refusal(phone, true, false).is_some(), "no screen to share");
        }
        assert_eq!(remote_refusal(lan, false, true), None);
        assert!(remote_refusal(None, true, true).is_some(), "Bluetooth stays too slow");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use link_core::proto::message::{RemoteSource, RemoteSourceKind, RemoteStarted};

    use super::super::testing::{Rig, events};
    use super::*;

    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    fn remote_control(hub: &Hub, id: &DeviceId) -> bool {
        let snapshot = hub.snapshots.borrow();
        let info = snapshot.info.iter().find(|info| info.id == id.to_string());
        info.expect("a paired device has info").remote_control
    }

    fn stopped(rig: &mut Rig) -> Vec<DeviceId> {
        let stopped = |event| if let Event::RemoteStopped { id } = event { Some(id) } else { None };
        events(rig).into_iter().filter_map(stopped).collect()
    }

    /// A desktop's `StopRemoteControl` ends the pump and emits `RemoteStopped`, which is what makes `link-session`
    /// stop its screen capture; `DeviceInfo` shows the phone in remote control only meanwhile. Taking the input grant
    /// away does the same, and without the grant no stream starts.
    #[tokio::test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn a_desktop_stop_ends_remote_control_with_one_remote_stopped() {
        let mut rig = Rig::new("remote-stop");
        let id = rig.id.clone();
        let _phone = rig.connect().await;

        let started = RemoteStarted {
            sources: vec![RemoteSource { kind: RemoteSourceKind::Monitor, name: "DP-1".to_owned() }],
            current: 0,
        };
        let stream = || {
            let (ours, theirs) = crate::local::pair().expect("socket pair");
            (ours, RemoteStream { socket: theirs, width: 1280, height: 720, started: started.clone() })
        };
        assert!(!remote_control(&rig.hub, &id));
        let (_refused, ungranted) = stream();
        assert!(rig.hub.serve_remote(id.clone(), ungranted).await.is_err(), "no stream without the input grant");
        assert!(rig.hub.set_grant(&id, "input", true).await);
        let (ours, first) = stream();
        rig.hub.serve_remote(id.clone(), first).await.expect("serving remote control");
        assert!(rig.hub.remotes.running(&id));
        assert!(remote_control(&rig.hub, &id), "DeviceInfo shows the phone in remote control");
        assert_eq!(stopped(&mut rig), Vec::new());

        rig.hub.stop_remote(&id, "stopped on the desktop").await;
        assert!(!rig.hub.remotes.running(&id));
        assert!(!remote_control(&rig.hub, &id), "DeviceInfo no longer shows remote control");
        assert_eq!(stopped(&mut rig), vec![id.clone()], "RemoteStopped reaches link-session once");

        rig.hub.stop_remote(&id, "stopped again").await;
        assert!(stopped(&mut rig).is_empty(), "a stop with nothing running emits nothing");

        let (second, again) = stream();
        rig.hub.serve_remote(id.clone(), again).await.expect("serving remote control again");
        assert!(rig.hub.set_grant(&id, "input", false).await);
        assert!(!rig.hub.remotes.running(&id), "the grant going away ends the stream");
        assert!(!remote_control(&rig.hub, &id));
        assert_eq!(stopped(&mut rig), vec![id.clone()], "link-session stops its capture");
        let (_late, late) = stream();
        assert!(rig.hub.serve_remote(id.clone(), late).await.is_err(), "a capture that was still starting is refused");

        drop((ours, second));
    }
}
