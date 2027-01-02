//! Mirroring a phone's screen for `andromeda-link-mirror`: the request, the wait for the user's consent on the phone,
//! and the pump from the phone's video stream into the viewer's socket, in the stream's own framing.

use std::collections::HashMap;
use std::time::Duration;

use link_core::identity::DeviceId;
use link_core::mirror::{MirrorReceiver, MirrorStream};
use link_core::proto::message::{
    CameraRequest, Codec, Facing, MAX_MIRROR_LAG_MS, MIRROR_AUDIO, MIRROR_CONFIG, MIRROR_END, Message, MirrorLag,
    MirrorPause,
};
use link_core::session::SessionHandle;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::{oneshot, watch};
use tokio::task::{Id, JoinSet};
use tokio::time::Instant;

/// Android asks the user every time; they may take a while to find the phone.
pub const CONSENT_TIMEOUT: Duration = Duration::from_secs(60);

/// What a webcam request asks for; the phone picks its camera's nearest size.
const CAMERA_WIDTH: u32 = 1280;
const CAMERA_HEIGHT: u32 = 720;

/// How often a phone that takes `mirror-lag` hears how late its video arrives.
const LAG_REPORT: Duration = Duration::from_millis(500);
/// How long a viewer is out of sight before the phone pauses.
const HIDE_AFTER: Duration = Duration::from_secs(1);

#[cfg_attr(windows, expect(dead_code, reason = "only the Unix Link1 members that pass a descriptor use it"))]
pub struct Opened {
    /// The viewer's end of a socket carrying the phone's access units.
    pub stream: crate::local::Handle,
    pub width: u32,
    pub height: u32,
    /// H.264 when None.
    pub codec: Option<Codec>,
}

#[derive(Debug)]
#[cfg_attr(windows, expect(dead_code, reason = "only the Unix Link1 members that pass a descriptor use it"))]
pub enum Failure {
    NotConnected,
    /// The session is on Bluetooth, which carries tens of KB/s, and the phone's hotspot did not come up.
    NeedsWifi,
    Busy,
    Refused(String),
    TimedOut,
    Failed(String),
}

pub type Reply = oneshot::Sender<Result<Opened, Failure>>;

/// A viewer's request: `codecs` is what it decodes besides H.264, best first.
pub struct Ask {
    pub codecs: Vec<Codec>,
    pub reply: Reply,
}

/// What one [`Mirrors`] instance carries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    /// Screen mirrors: video, and sound inside them.
    #[default]
    Screen,
    Capture(Capture),
}

/// A phone-to-desktop stream besides the screen mirror, asked for with its own request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capture {
    /// The phone's microphone (`mic-request`).
    Mic,
    /// The phone's media sound without its screen (`sound-request`).
    Sound,
    /// One of the phone's cameras as a webcam (`camera-request`): video in mirroring's framing.
    Camera(Facing),
}

impl Capture {
    pub fn name(self) -> &'static str {
        match self {
            Self::Mic => "microphone",
            Self::Sound => "sound",
            Self::Camera(_) => "camera",
        }
    }

    /// The hello feature of a phone that answers the request.
    pub fn feature(self) -> &'static str {
        match self {
            Self::Mic => link_core::proto::message::MIC,
            Self::Sound => link_core::proto::message::SOUND,
            Self::Camera(_) => link_core::proto::message::WEBCAM,
        }
    }

    /// The phone's switch that allows it.
    pub fn grant(self) -> link_core::store::Feature {
        match self {
            Self::Mic => link_core::store::Feature::Mic,
            Self::Sound => link_core::store::Feature::Screen,
            Self::Camera(_) => link_core::store::Feature::Webcam,
        }
    }

    /// The request; a camera's asks for `codecs` besides H.264, best first.
    pub fn request(self, codecs: Vec<Codec>) -> Message {
        match self {
            Self::Mic => Message::MicRequest,
            Self::Sound => Message::SoundRequest,
            Self::Camera(facing) => Message::CameraRequest(CameraRequest {
                facing,
                width: CAMERA_WIDTH,
                height: CAMERA_HEIGHT,
                fps: link_api::CAMERA_FPS,
                codecs,
            }),
        }
    }

    pub fn stop(self) -> Message {
        match self {
            Self::Mic => Message::MicStop,
            Self::Sound => Message::SoundStop,
            Self::Camera(_) => Message::CameraStop(link_core::proto::message::MirrorStop { reason: None }),
        }
    }
}

/// What the phone of a screen mirror takes besides the stream's end.
pub struct Phone {
    pub session: SessionHandle,
    pub takes_lag: bool,
    pub takes_pause: bool,
}

#[derive(Default)]
pub struct Mirrors {
    waiting: HashMap<DeviceId, (Ask, Instant)>,
    /// Each running pump's task and its stop, which ends it with [`MIRROR_END`].
    running: HashMap<DeviceId, (Id, oneshot::Sender<()>)>,
    /// A stopped pump may end after the phone's next one started, so an ended one is found by its task.
    pumps: JoinSet<()>,
    wifi: WifiPower,
    /// Wi-Fi power save stays with the screen mirrors' instance, which runs its helper.
    kind: Kind,
    /// Whether desktop-to-phone remote control also needs Wi-Fi power save off.
    remote_awake: bool,
    /// A phone started or stopped waiting or running since [`Mirrors::take_changed`].
    changed: bool,
}

impl Mirrors {
    pub fn capture(audio: Capture) -> Self {
        Self { kind: Kind::Capture(audio), ..Self::default() }
    }

    /// Keeps Wi-Fi out of power save while remote control runs too, sharing the one helper task with mirrors.
    pub fn set_remote_awake(&mut self, awake: bool) {
        if self.remote_awake != awake {
            self.remote_awake = awake;
            self.wifi_awake(self.active() || self.remote_awake);
        }
    }

    fn wifi_awake(&mut self, awake: bool) {
        if self.kind == Kind::Screen {
            self.wifi.awake(awake || self.remote_awake);
        }
    }

    /// A phone's screen shows on this desktop.
    pub fn active(&self) -> bool {
        !self.running.is_empty()
    }

    pub fn busy(&self, id: &DeviceId) -> bool {
        self.waiting.contains_key(id) || self.running.contains_key(id)
    }

    pub fn wait(&mut self, id: DeviceId, ask: Ask) {
        self.waiting.insert(id, (ask, Instant::now() + CONSENT_TIMEOUT));
        self.changed = true;
    }

    /// `asking` while the phone has not answered, `on` while its stream runs.
    pub fn state(&self, id: &DeviceId) -> Option<&'static str> {
        if self.running.contains_key(id) {
            Some("on")
        } else if self.waiting.contains_key(id) {
            Some("asking")
        } else {
            None
        }
    }

    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.waiting.values().map(|(_, deadline)| *deadline).min()
    }

    /// Answers the requests whose consent timed out, and returns their phones, which are told to stop.
    pub fn expire(&mut self) -> Vec<DeviceId> {
        let now = Instant::now();
        let expired: Vec<DeviceId> =
            self.waiting.iter().filter(|(_, (_, deadline))| *deadline <= now).map(|(id, _)| id.clone()).collect();
        for id in &expired {
            self.fail(id, Failure::TimedOut);
        }
        expired
    }

    pub fn fail(&mut self, id: &DeviceId, failure: Failure) {
        if let Some((ask, _)) = self.waiting.remove(id) {
            drop(ask.reply.send(Err(failure)));
            self.changed = true;
        }
    }

    /// The phone stopped: a waiting request is refused with its reason, a running mirror ends.
    pub fn stopped(&mut self, id: &DeviceId, reason: Option<String>) {
        self.fail(id, Failure::Refused(reason.unwrap_or_else(|| "the phone stopped mirroring".to_owned())));
        if let Some((_, stop)) = self.running.remove(id) {
            let _ = stop.send(());
            self.changed = true;
        }
        self.wifi_awake(self.active());
    }

    /// The phone's video stream: handed to the request waiting for it, or refused. `phone` gets a screen
    /// mirror's reports.
    pub fn stream(&mut self, from: DeviceId, stream: &MirrorStream, phone: Option<Phone>) {
        let Some(mut receiver) = stream.take() else { return };
        let Some((Ask { codecs, reply }, _)) = self.waiting.remove(&from) else {
            log::info!("{from}: refusing a mirror stream nobody asked for");
            return receiver.stop();
        };
        self.changed = true;
        let codec = receiver.codec;
        if codec.is_some_and(|codec| !codecs.contains(&codec)) {
            receiver.stop();
            return drop(
                reply.send(Err(Failure::Failed(format!("the phone sent {codec:?} video, which was not asked for")))),
            );
        }
        let (ours, theirs) = match crate::local::pair() {
            Ok(pair) => pair,
            Err(error) => return drop(reply.send(Err(Failure::Failed(error.to_string())))),
        };
        let (width, height) = (receiver.width, receiver.height);
        if reply.send(Ok(Opened { stream: theirs, width, height, codec })).is_err() {
            return receiver.stop();
        }
        match self.kind {
            Kind::Capture(audio) => log::info!("{from}: the phone's {} is on", audio.name()),
            Kind::Screen => {
                log::info!("{from}: mirroring at {width}x{height} in {}", codec.map_or("H.264", codec_name));
            }
        }
        let id = from.clone();
        let (stop, stopped) = oneshot::channel();
        self.start(from, stop, async move {
            if let Err(error) = pump(&mut receiver, ours, stopped, phone).await {
                log::info!("{id}: mirroring ended: {error}");
            }
            receiver.stop();
        });
        self.wifi_awake(true);
    }

    fn start(&mut self, id: DeviceId, stop: oneshot::Sender<()>, pump: impl Future<Output = ()> + Send + 'static) {
        let task = self.pumps.spawn(pump).id();
        self.running.insert(id, (task, stop));
    }

    /// The phone of the next pump to end by itself; it is told to stop in case the viewer closed first. A pump that
    /// was stopped says nothing about the phone's present stream.
    pub async fn ended(&mut self) -> Option<DeviceId> {
        loop {
            let task = match self.pumps.join_next_with_id().await? {
                Ok((task, ())) => task,
                Err(join) => {
                    if !join.is_cancelled() {
                        log::warn!("mirror pump: {join}");
                    }
                    join.id()
                }
            };
            let ended = self.running.iter().find(|(_, (running, _))| *running == task).map(|(id, _)| id.clone());
            if let Some(id) = ended {
                self.running.remove(&id);
                self.changed = true;
                self.wifi_awake(self.active());
                return Some(id);
            }
        }
    }
}

/// Root helper that turns Wi-Fi power save off, or back to what it was; power save holds received packets for up to a
/// beacon interval (about 100 ms).
const WIFI_HELPER: &str = "/usr/lib/andromeda-link/wifi-power-save";

/// Keeps this computer's Wi-Fi out of power save while a phone mirrors. One task runs the helper, so calls apply in order.
#[derive(Default)]
struct WifiPower(Option<watch::Sender<bool>>);

impl WifiPower {
    fn awake(&mut self, awake: bool) {
        let sender = self.0.get_or_insert_with(|| {
            let (sender, mut receiver) = watch::channel(false);
            tokio::spawn(async move {
                let mut applied = false;
                let mut usable = true;
                while receiver.changed().await.is_ok() {
                    let awake = *receiver.borrow_and_update();
                    if awake != applied && usable {
                        if power_save(!awake).await {
                            applied = awake;
                        } else {
                            usable = false;
                        }
                    }
                }
                if applied && usable {
                    let _ = power_save(true).await;
                }
            });
            sender
        });
        sender.send_replace(awake);
    }
}

async fn power_save(on: bool) -> bool {
    if !std::path::Path::new(WIFI_HELPER).exists() {
        return false;
    }
    let mode = if on { "restore" } else { "off" };
    match tokio::process::Command::new("pkexec").args([WIFI_HELPER, mode]).status().await {
        Ok(status) if status.success() => {
            log::info!("Wi-Fi power save: {mode}");
            true
        }
        Ok(status) => {
            log::info!("Wi-Fi power save {mode}: the helper {status}");
            status.code() != Some(127)
        }
        Err(error) => {
            log::info!("Wi-Fi power save {mode}: pkexec: {error}");
            false
        }
    }
}

/// Copies the phone's units to the viewer. When the phone ends the stream or stops mirroring, a last empty unit
/// flagged [`MIRROR_END`] follows; a viewer whose socket closes without it lost the stream and may open it again.
/// The viewer writes 0 on the socket when nobody sees it and 1 when it shows again; its close ends the pump.
async fn pump(
    receiver: &mut MirrorReceiver,
    viewer: crate::local::Stream,
    mut stopped: oneshot::Receiver<()>,
    phone: Option<Phone>,
) -> anyhow::Result<()> {
    let mut report = tokio::time::interval(LAG_REPORT);
    report.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut lag = Lag::new(Instant::now());
    let (mut says, mut viewer) = tokio::io::split(viewer);
    let mut said = [0; 16];
    let mut sight = Sight::default();
    let told = phone.as_ref().filter(|phone| phone.takes_pause);
    loop {
        let unit = tokio::select! {
            unit = receiver.next() => unit?,
            _ = &mut stopped => None,
            count = says.read(&mut said) => {
                let Some(last) = count?.checked_sub(1).and_then(|last| said.get(last)) else { return Ok(()) };
                if told.is_some() {
                    sight.said(*last != 0, Instant::now());
                }
                continue;
            }
            () = tokio::time::sleep_until(sight.due().unwrap_or_else(Instant::now)), if sight.due().is_some() => {
                let paused = sight.settle();
                lag.last_arrival = None;
                lag.window_best_us = None;
                if let Some(phone) = told {
                    phone.session.send(Message::MirrorPause(MirrorPause { paused })).await?;
                }
                continue;
            }
            _ = report.tick(), if !sight.paused && phone.as_ref().is_some_and(|phone| phone.takes_lag) => {
                if let (Some(phone), Some(lag_ms)) = (&phone, lag.report(Instant::now()))
                    && let Err(error) = phone.session.send(Message::MirrorLag(MirrorLag { lag_ms })).await
                {
                    log::debug!("mirror lag report: {error}");
                }
                continue;
            }
        };
        let Some(mut unit) = unit else { break };
        if unit.flags & MIRROR_AUDIO == 0 {
            lag.arrived(unit.pts_us, Instant::now());
        }
        if unit.flags & MIRROR_CONFIG != 0 {
            crate::low_delay::rewrite(&mut unit.data);
        }
        viewer.write_all(&header(unit.data.len(), unit.pts_us, unit.flags)?).await?;
        viewer.write_all(&unit.data).await?;
    }
    viewer.write_all(&header(0, 0, MIRROR_END)?).await?;
    Ok(())
}

/// Whether someone sees the viewer, and what the phone was told last. Out of sight counts after [`HIDE_AFTER`], so a
/// glance at another workspace stops nothing; back in sight counts at once.
#[derive(Default)]
struct Sight {
    paused: bool,
    hidden_since: Option<Instant>,
    shown_at: Option<Instant>,
}

impl Sight {
    fn said(&mut self, shown: bool, now: Instant) {
        if shown {
            self.hidden_since = None;
            self.shown_at = self.paused.then_some(now);
        } else {
            self.shown_at = None;
            self.hidden_since = (!self.paused).then(|| self.hidden_since.unwrap_or(now));
        }
    }

    /// When the phone must be told of a change; None while it knows.
    fn due(&self) -> Option<Instant> {
        self.shown_at.or(self.hidden_since.map(|since| since + HIDE_AFTER))
    }

    /// Takes the change that is due, and returns whether the phone pauses.
    fn settle(&mut self) -> bool {
        self.paused = self.hidden_since.is_some();
        self.hidden_since = None;
        self.shown_at = None;
        self.paused
    }
}

/// How late video units arrive: arrival minus capture time (the phone's clock), minus the least such value seen, which
/// cancels the clocks' offset. A window's least late unit is its lag, so one large keyframe does not count as loss.
struct Lag {
    start: Instant,
    floor_us: i64,
    window_best_us: Option<i64>,
    last_arrival: Option<Instant>,
}

impl Lag {
    fn new(start: Instant) -> Self {
        Self { start, floor_us: i64::MAX, window_best_us: None, last_arrival: None }
    }

    fn arrived(&mut self, pts_us: u64, now: Instant) {
        let now_us = i64::try_from(now.duration_since(self.start).as_micros()).unwrap_or(i64::MAX);
        let transit = now_us.saturating_sub(i64::try_from(pts_us).unwrap_or(i64::MAX));
        self.floor_us = self.floor_us.min(transit);
        let lag = transit - self.floor_us;
        self.window_best_us = Some(self.window_best_us.map_or(lag, |best| best.min(lag)));
        self.last_arrival = Some(now);
    }

    /// The lag in ms since the last report, or how long ago the last unit came when none came since; None before the
    /// first unit.
    fn report(&mut self, now: Instant) -> Option<u32> {
        let lag_us = match self.window_best_us.take() {
            Some(best) => u64::try_from(best).unwrap_or(0),
            None => u64::try_from(now.duration_since(self.last_arrival?).as_micros()).unwrap_or(u64::MAX),
        };
        Some(u32::try_from(lag_us / 1000).unwrap_or(u32::MAX).min(MAX_MIRROR_LAG_MS))
    }
}

fn header(len: usize, pts_us: u64, flags: u8) -> anyhow::Result<[u8; 13]> {
    let mut header = [0; 13];
    header[..4].copy_from_slice(&u32::try_from(len)?.to_be_bytes());
    header[4..12].copy_from_slice(&pts_us.to_be_bytes());
    header[12] = flags;
    Ok(header)
}

/// The name `OpenMirrorWith` takes and returns.
pub fn codec_name(codec: Codec) -> &'static str {
    match codec {
        Codec::Hevc => "hevc",
        Codec::Av1 => "av1",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[tokio::test]
    async fn a_stopped_pump_that_ends_late_leaves_the_next_one_running() -> anyhow::Result<()> {
        let id = link_core::identity::Identity::generate()?.device_id();
        let mut mics = Mirrors::capture(Capture::Mic);
        // The first pump waits on its viewer when the phone stops, and ends only after the second has started.
        let (first_ends, first) = oneshot::channel::<()>();
        let (second_ends, second) = oneshot::channel::<()>();
        mics.start(id.clone(), oneshot::channel().0, async { first.await.unwrap_or_default() });
        mics.stopped(&id, None);
        mics.start(id.clone(), oneshot::channel().0, async { second.await.unwrap_or_default() });

        drop(first_ends);
        assert!(tokio::time::timeout(ms(100), mics.ended()).await.is_err(), "the first pump ended the second");
        assert_eq!(mics.state(&id), Some("on"));
        drop(second_ends);
        assert_eq!(mics.ended().await, Some(id.clone()));
        assert_eq!(mics.state(&id), None);
        Ok(())
    }

    #[tokio::test]
    async fn a_pump_that_panics_ends_its_mirror() -> anyhow::Result<()> {
        let id = link_core::identity::Identity::generate()?.device_id();
        let mut mics = Mirrors::capture(Capture::Mic);
        mics.start(id.clone(), oneshot::channel().0, async { std::panic::resume_unwind(Box::new("pump")) });
        assert_eq!(mics.ended().await, Some(id.clone()));
        assert!(!mics.busy(&id) && !mics.active(), "the phone still counts as mirroring");
        Ok(())
    }

    /// For any sequence of hides, shows and waits: at most one change is due, what the phone was told last is what the
    /// viewer said last once nothing is due, and no message repeats the one before.
    #[test]
    fn the_phone_ends_up_told_what_the_viewer_said_last() {
        for run in 0..4_u32.pow(7) {
            let (mut sight, mut now, mut shown, mut told) = (Sight::default(), Instant::now(), true, false);
            let mut tell = |sight: &mut Sight, now: Instant| {
                while sight.due().is_some_and(|due| due <= now) {
                    let paused = sight.settle();
                    assert_ne!(paused, told, "run {run}: the phone was told twice");
                    told = paused;
                }
                told
            };
            for step in 0..7 {
                match run / 4_u32.pow(step) % 4 {
                    0 => shown = false,
                    1 => shown = true,
                    2 => now += ms(400),
                    _ => now += HIDE_AFTER,
                }
                if run / 4_u32.pow(step) % 4 < 2 {
                    sight.said(shown, now);
                }
                if tell(&mut sight, now) {
                    assert!(!shown, "run {run}: paused in sight");
                }
            }
            assert_eq!(tell(&mut sight, now + HIDE_AFTER), !shown, "run {run}");
            assert_eq!(sight.due(), None, "run {run}");
        }
    }

    #[test]
    fn lag_is_the_least_late_unit_of_each_window_and_silence_counts() {
        let start = Instant::now();
        let mut lag = Lag::new(start);
        assert_eq!(lag.report(start), None);
        // 60 fps, 20 ms in transit; one 200 ms keyframe in the window does not raise its lag.
        for frame in 0..30_u64 {
            let late = if frame == 10 { 200 } else { 20 };
            lag.arrived(frame * 16_000, start + ms(frame * 16 + late));
        }
        assert_eq!(lag.report(start + ms(500)), Some(0));
        // A queue builds: every unit of the next window is 300 ms or more later than the first window's.
        for frame in 30..60_u64 {
            lag.arrived(frame * 16_000, start + ms(frame * 16 + 320 + (frame - 30) * 10));
        }
        assert_eq!(lag.report(start + ms(1500)), Some(300));
        // Nothing arrives: the report is how long ago the last unit came.
        let last = start + ms(59 * 16 + 320 + 29 * 10);
        assert_eq!(lag.report(last + ms(800)), Some(800));
    }
}
