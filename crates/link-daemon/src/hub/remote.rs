use crate::mirror::Failure;

use link_core::proto::message::{MIRROR_CODECS, MirrorRequest, SPEAKER};

use super::{DeviceId, Event, Feature, Hub, Message, Parked, RemoteStream, net};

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

    /// Passes a phone's request for the desktop's screen to `link-session`, only over the same network: a Bluetooth
    /// session is too slow, and an overlay network may be far away, where nobody sees the desktop being controlled.
    pub(super) async fn remote_request(&mut self, id: DeviceId, source: Option<u32>) {
        use link_core::proto::message::CAN_SCREEN;
        let quic = self
            .sessions
            .get(&id)
            .filter(|session| !session.on_bluetooth())
            .map(|session| session.connection().quic().clone());
        let refusal = match quic {
            None => Some("remote control needs the same Wi-Fi as the desktop"),
            Some(quic) if net::is_overlay(quic.remote_address().ip()) => {
                Some("remote control works only on the same Wi-Fi as the desktop")
            }
            Some(_) if !self.capabilities().iter().any(|can| can == CAN_SCREEN) => {
                Some("this desktop cannot share its screen")
            }
            Some(_) => None,
        };
        if let Some(reason) = refusal {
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
        session.send(Message::RemoteStarted(stream.started)).await.map_err(|error| error.to_string())?;
        let sender = match link_core::mirror::MirrorSender::open(
            &session,
            link_core::mirror::VideoKind::Mirror,
            stream.width,
            stream.height,
            None,
            false,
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
        self.remotes.serve(id, socket, sender);
        self.publish();
        Ok(())
    }

    /// Ends remote control from the desktop's side; `RemoteStopped` makes `link-session` stop its screen capture.
    pub(super) async fn stop_remote(&mut self, id: &DeviceId, reason: &str) {
        if self.remotes.running(id) {
            self.remotes.stop(id);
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

#[cfg(all(test, unix))]
mod tests {
    use std::net::SocketAddr;

    use link_core::control::Control;
    use link_core::identity::Identity;
    use link_core::inbox::Inbox;
    use link_core::proto::VERSION;
    use link_core::proto::message::{Hello, RemoteSource, RemoteSourceKind, RemoteStarted};
    use link_core::proto::session::Role;
    use link_core::session::{HeartbeatMode, Route, session};
    use link_core::store::{Peer, Store};
    use link_core::tls::ServerPin;
    use link_core::transport::{Dialer, PathServer, server_endpoint};
    use link_core::wire::Connection;
    use tokio::sync::mpsc;

    use super::super::{Hub, RemoteStream, Transfers};
    use super::*;

    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    fn remote_control(hub: &Hub, id: &DeviceId) -> bool {
        let snapshot = hub.snapshots.borrow();
        let info = snapshot.info.iter().find(|info| info.id == id.to_string());
        info.expect("a paired device has info").remote_control
    }

    fn stopped(events: &mut mpsc::Receiver<Event>) -> Vec<DeviceId> {
        let mut ids = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let Event::RemoteStopped { id } = event {
                ids.push(id);
            }
        }
        ids
    }

    /// A desktop's `StopRemoteControl` ends the pump and emits `RemoteStopped`, which is what makes `link-session`
    /// stop its screen capture; `DeviceInfo` shows the phone in remote control only meanwhile. Taking the input grant
    /// away does the same, and without the grant no stream starts.
    #[tokio::test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn a_desktop_stop_ends_remote_control_with_one_remote_stopped() {
        let dir = std::env::temp_dir().join(format!("link-hub-remote-stop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let (desktop, phone) = (Identity::generate().expect("key"), Identity::generate().expect("key"));
        let id = phone.device_id();
        let mut store = Store::default();
        store.upsert(Peer::new(phone.spki(), "phone".to_owned()));

        let paths = crate::paths::Paths {
            state: dir.clone(),
            identity: dir.join("identity.pk8"),
            sealed_identity: dir.join("identity.cred"),
            devices: dir.join("devices.json"),
            downloads: dir.join("downloads"),
            art: dir.join("art"),
            notifications: dir.join("notifications"),
        };
        let (transfer, transfer_actor, transfer_events) =
            link_core::transfer::transfers(Inbox::new(dir.join("downloads"), &dir).expect("inbox"));
        let (signals, localsend_signals) = mpsc::unbounded_channel();
        let (_localsend_actor, localsend, _nearby) =
            crate::localsend::LocalSend::new(&dir, dir.join("downloads"), "desktop".to_owned(), signals)
                .expect("localsend");
        let transfers = Transfers { handle: transfer, events: transfer_events, localsend, localsend_signals };
        let (media, _requests) = crate::desktop_media::channel();
        let puncher = PathServer::bind(&desktop, SocketAddr::from(([127, 0, 0, 1], 0))).expect("endpoint").puncher;
        let (mut hub, _handle, _snapshots, mut events) =
            Hub::new(desktop.spki().clone(), store, paths, media, transfers, puncher, None);

        let server = server_endpoint(&desktop, SocketAddr::from(([127, 0, 0, 1], 0))).expect("server");
        let phone_dialer = Dialer::new(&phone).expect("dialer");
        let pin = ServerPin::Key(desktop.spki().fingerprint());
        let accept = async { server.accept().await.expect("incoming").await.expect("accepted") };
        let (dialed, accepted) = tokio::join!(phone_dialer.dial(server.local_addr().expect("address"), pin), accept);
        let (phone_connection, desktop_connection) = (Connection::from(dialed.expect("dialed").connection), accepted);
        let hello = |name: &str| Hello { version: VERSION, name: name.to_owned(), addresses: Vec::new() };
        let (phone_control, desktop_control) = tokio::join!(
            async {
                let mut control = Control::open(&phone_connection, None).await.expect("phone control");
                control.hello_as_client(hello("phone")).await.expect("phone hello");
                control
            },
            async {
                let desktop_connection = Connection::from(desktop_connection.clone());
                let mut control = Control::accept(&desktop_connection, None).await.expect("desktop control");
                control.hello_as_server(hello("desktop")).await.expect("desktop hello");
                control
            }
        );
        let (session_events, _received) = mpsc::channel(16);
        let route = Route {
            peer: id.clone(),
            events: session_events,
            transfers: hub.transfers.clone(),
            heartbeat: HeartbeatMode::TransportOnly,
            path: None,
        };
        let (handle, actor) = session(Connection::from(desktop_connection), desktop_control, Role::Desktop, route);
        tokio::spawn(actor.run());
        tokio::spawn(transfer_actor.run());
        hub.sessions.insert(id.clone(), handle);

        let started = RemoteStarted {
            sources: vec![RemoteSource { kind: RemoteSourceKind::Monitor, name: "DP-1".to_owned() }],
            current: 0,
        };
        let stream = || {
            let (ours, theirs) = crate::local::pair().expect("socket pair");
            (ours, RemoteStream { socket: theirs, width: 1280, height: 720, started: started.clone() })
        };
        assert!(!remote_control(&hub, &id));
        let (_refused, ungranted) = stream();
        assert!(hub.serve_remote(id.clone(), ungranted).await.is_err(), "no stream without the input grant");
        assert!(hub.set_grant(&id, "input", true).await);
        let (ours, first) = stream();
        hub.serve_remote(id.clone(), first).await.expect("serving remote control");
        assert!(hub.remotes.running(&id));
        assert!(remote_control(&hub, &id), "DeviceInfo shows the phone in remote control");
        assert_eq!(stopped(&mut events), Vec::new());

        hub.stop_remote(&id, "stopped on the desktop").await;
        assert!(!hub.remotes.running(&id));
        assert!(!remote_control(&hub, &id), "DeviceInfo no longer shows remote control");
        assert_eq!(stopped(&mut events), vec![id.clone()], "RemoteStopped reaches link-session once");

        hub.stop_remote(&id, "stopped again").await;
        assert!(stopped(&mut events).is_empty(), "a stop with nothing running emits nothing");

        let (second, again) = stream();
        hub.serve_remote(id.clone(), again).await.expect("serving remote control again");
        assert!(hub.set_grant(&id, "input", false).await);
        assert!(!hub.remotes.running(&id), "the grant going away ends the stream");
        assert!(!remote_control(&hub, &id));
        assert_eq!(stopped(&mut events), vec![id.clone()], "link-session stops its capture");
        let (_late, late) = stream();
        assert!(hub.serve_remote(id.clone(), late).await.is_err(), "a capture that was still starting is refused");

        drop((ours, second, phone_control, phone_connection));
        drop(std::fs::remove_dir_all(&dir));
    }
}
