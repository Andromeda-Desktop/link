//! The phone's actor over [`Phone`]: its live sessions, presence with reconnection, file transfers, and the events an
//! app shows. Shared by the headless phone and the Android bindings.

mod handle;
mod notify;
mod redial;
mod sessions;
mod upgrade;

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::os::fd::OwnedFd;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use link_proto::CloseCode;
use link_proto::message::{
    CALL_APP, CALLS, CAN_CONTROL, CLIP_CLOCK, CLIP_ITEMS, Call, CameraRequest, Codec, FsRefusal, GROUP_CHANNEL,
    HotspotEnd, LATE_HASH, MAX_PUNCH_ADDRESSES, MAX_SNAPSHOT, MESSAGES, MIRROR_STREAMS, Message, MessagesRefusal,
    MirrorRequest, MirrorStarted, MirrorStop, NOTIFICATION_CATEGORY, NOTIFICATION_REPLIES, NOTIFICATION_SYNC,
    NetworkKind, NotificationDigest, NotificationPosted, NotificationRemoved, NotificationSnapshot, PRESENTING,
    PhotoRefusal, Punch, SCREEN_SHAPE, SHARE_OUTBOX, SHARING, STATUS_SIGNAL, STATUS_STORAGE, STATUS_TOGGLES,
    SYSTEM_CONTROL, ScreenShape, Share, Sharing, SharingAnswer, SharingAsk, Status, SystemCommand, SystemResult,
    TEXTS_MMS, TransferId, WIFI_DIRECT_JOIN,
};
use link_proto::session::Role;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::bluetooth::{BLUETOOTH_FILE_LIMIT, BLUETOOTH_UPGRADE_ABOVE};
use crate::browse;
use crate::camera::{self, Camera};
use crate::hotspot::{self, UPGRADE_TIMEOUT};
use crate::identity::DeviceId;
use crate::inbox::Inbox;
use crate::link_state::LinkState;
use crate::messages::{self, Messages};
use crate::mirror::{MirrorSender, VideoKind};
use crate::net;
use crate::outbox::{self, Outbox, OutboxActor, Seen, Sent};
use crate::path::{Hop, LinkId};
use crate::phone::{self, PairTarget, Phone};
use crate::reach::{self, Reached, Via};
use crate::relay::Relay;
use crate::session::{self, Route, SessionEvent, SessionHandle};
use crate::slot::{self, Effect, Kind, Slot};
use crate::store::{Feature, Grants, Peer, feature_of};
use crate::tls::ServerPin;
use crate::transfer::{self, ClipPeer, LocalClip, Source, TransferActor, TransferEvent, TransferHandle};
use crate::transport::Dialer;
use crate::{Error, close_code_for};

const FIRST_RETRY: Duration = Duration::from_secs(1);
const MAX_RETRY: Duration = Duration::from_secs(30);
const MAX_IDLE_RETRY: Duration = Duration::from_secs(5 * 60);
/// A signed refusal is not a transport failure. Check occasionally so resuming on the desktop still works.
const PAUSED_RETRY: Duration = Duration::from_secs(5 * 60);
/// The least time between two status messages that change no control field (battery, signal, storage).
const STATUS_EVERY: Duration = Duration::from_secs(10);
/// A change to a control field (volume, ringer, DND, lock, a toggle) goes out this soon, with any other change since.
const CONTROL_EVERY: Duration = Duration::from_millis(150);
/// How often a session on Bluetooth looks for an IP path to move to.
const PROBE_EVERY: Duration = Duration::from_secs(30);
/// How long a session that looked live when its desktop advertised has to answer the heartbeat sent then: the
/// session's on-demand probe timeout plus the liveness grace, and a second of slack.
const PROVE_FOR: Duration = Duration::from_secs(5);
/// Hop counts that pass the phone's own NAT but end before the desktop's; the path's length is unknown.
const OPEN_TTLS: [u8; 3] = [2, 3, 4];

#[derive(Debug, Clone)]
pub enum ClientEvent {
    /// A desktop asked to mirror while its Screen switch is off; the app asks the user, then allows or refuses.
    MirrorBlocked {
        from: DeviceId,
    },
    Connected {
        desktop: Peer,
        /// None over Bluetooth.
        addr: Option<SocketAddr>,
        via: Via,
        resumed: bool,
    },
    Disconnected {
        id: DeviceId,
        reason: String,
    },
    /// A connected desktop's heartbeats went late (`live` false) or came back.
    Link {
        id: DeviceId,
        live: bool,
    },
    Received {
        from: DeviceId,
        share: Share,
    },
    /// The desktop unpaired this phone, which has forgotten it.
    Unpaired {
        id: DeviceId,
    },
    /// The desktop disconnected this phone and refuses it until the user connects it there.
    Paused {
        id: DeviceId,
    },
    /// Offers, progress, and results of file transfers in both directions.
    Transfer(TransferEvent),
    /// A feature message from a desktop whose switch for that feature is on.
    Message {
        from: DeviceId,
        message: Message,
    },
    /// A command from a desktop that granted this phone "Control system"; answer `id` with a `system-result`.
    SystemCommand {
        from: DeviceId,
        id: u64,
        command: SystemCommand,
    },
}

/// What the phone shows for a paired desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopLink {
    Live,
    /// A session is open but the desktop's heartbeats are late.
    Reconnecting,
    Offline,
}

#[derive(Debug, Clone)]
pub struct DesktopState {
    pub peer: Peer,
    pub link: DesktopLink,
    /// The live session runs over Bluetooth.
    pub bluetooth: bool,
    /// What the desktop's last `mirror-request` said its viewer decodes besides H.264, best first.
    pub mirror_codecs: Vec<Codec>,
    /// The same, from its last `camera-request`.
    pub camera_codecs: Vec<Codec>,
}

enum Command {
    Keep {
        id: DeviceId,
        keep: bool,
    },
    Mirroring {
        id: DeviceId,
        on: bool,
    },
    SetStatus {
        status: Status,
    },
    Pair {
        target: PairTarget,
        reply: PairReply,
    },
    Session {
        id: DeviceId,
        reply: oneshot::Sender<Result<SessionHandle, Error>>,
    },
    /// The session already open to `id`, if any; unlike [`Command::Session`], it never dials.
    Live {
        id: DeviceId,
        reply: oneshot::Sender<Option<SessionHandle>>,
    },
    SetPresent {
        present: bool,
    },
    SetScreenOn {
        on: bool,
    },
    Appeared {
        address: String,
    },
    Forget {
        id: DeviceId,
        reply: oneshot::Sender<Result<(), Error>>,
    },
    Desktops {
        reply: oneshot::Sender<Vec<DesktopState>>,
    },
    SetSharing {
        id: DeviceId,
        feature: Feature,
        on: bool,
        reply: oneshot::Sender<Result<(), Error>>,
    },
    AnswerSharing {
        id: DeviceId,
        feature: String,
        allowed: bool,
        reply: oneshot::Sender<Result<(), Error>>,
    },
    SetBrowseRoots {
        roots: browse::Roots,
    },
    SetMessages {
        messages: Option<Arc<dyn Messages>>,
    },
    SetCamera {
        camera: Option<Arc<dyn Camera>>,
    },
    /// `contacts-changed` or `texts-changed`, to desktops with the messages switch on.
    MessagesChanged(Message),
    /// Moves `id`'s Bluetooth session to this phone's hotspot; answered once it runs over IP, or with why not.
    Upgrade {
        id: DeviceId,
        reply: oneshot::Sender<Result<(), Error>>,
    },
    /// A `notification-posted` or `notification-removed`: kept for the snapshot on connect, then broadcast.
    Notify {
        message: Message,
        reply: oneshot::Sender<usize>,
    },
    /// Every notification the phone shows, replacing what it held; sent to the connected desktops as on connect.
    SyncNotifications {
        notifications: Vec<NotificationPosted>,
    },
    /// The live sessions of desktops whose switch for `feature` is on, each with `message` as that desktop takes it.
    Sessions {
        feature: Feature,
        message: Message,
        reply: oneshot::Sender<Vec<(SessionHandle, Message)>>,
    },
}

/// How long unpairing waits to tell the desktop before it forgets it anyway.
const UNPAIR_TELL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// The handle apps hold; every method is answered by the [`ClientActor`].
#[derive(Clone)]
pub struct Client {
    commands: mpsc::Sender<Command>,
    transfers: TransferHandle,
    outbox: Outbox,
    /// Fast read-only mirror of [`ClientActor::sessions`] so high-rate remote input bypasses the actor channel.
    live_sessions: Arc<RwLock<HashMap<DeviceId, SessionHandle>>>,
}

pub struct ClientActor {
    phone: Phone,
    commands: mpsc::Receiver<Command>,
    events: mpsc::UnboundedSender<ClientEvent>,
    sessions: HashMap<DeviceId, SessionHandle>,
    live_sessions: Arc<RwLock<HashMap<DeviceId, SessionHandle>>>,
    running: JoinSet<Ended>,
    session_events_tx: mpsc::Sender<SessionEvent>,
    session_events: mpsc::Receiver<SessionEvent>,
    transfers: TransferHandle,
    transfer_actor: Option<TransferActor>,
    outbox: Outbox,
    outbox_actor: Option<OutboxActor>,
    /// Share items already applied, so a resend after a lost ack is applied once.
    seen: Seen,
    transfer_events: mpsc::UnboundedReceiver<TransferEvent>,
    present: bool,
    /// False until the app reports it: an unused network then stops after the shorter idle time.
    screen_on: bool,
    /// Desktops with an open transfer, kept connected like a present phone until it ends.
    busy: HashSet<DeviceId>,
    /// Desktops whose last `capabilities` this session said they granted this phone "Control system".
    controlled_by: HashSet<DeviceId>,
    /// The status each desktop last got, as it took it; an equal one is not sent again.
    status_to: HashMap<DeviceId, Message>,
    /// Desktops a transfer is being started with, kept like busy ones until the transfer actor reports them.
    keeping: HashSet<DeviceId>,
    /// Desktops this phone's screen streams to, kept like busy ones, and their hotspot with them.
    mirroring: HashSet<DeviceId>,
    /// By desktop and stream: [`DesktopState::mirror_codecs`], [`DesktopState::camera_codecs`].
    video_codecs: HashMap<(DeviceId, VideoKind), Vec<Codec>>,
    retries: HashMap<DeviceId, Retry>,
    status: Option<Status>,
    /// The status last sent, when, and whether a newer one waits for [`STATUS_EVERY`] to pass.
    status_sent: Option<Instant>,
    /// The status last sent, to tell a change of control fields only.
    status_last: Option<Status>,
    status_pending: bool,
    /// When to probe the desktops whose live session runs over Bluetooth for an IP path, every [`PROBE_EVERY`].
    next_probe: Option<Instant>,
    /// Each IP session's standby link (LE, or the relay it started on), with the session's stable id and the link's
    /// path; losing Wi-Fi or the desktop's heartbeat moves the session onto it.
    standby: HashMap<DeviceId, (usize, LinkId, Via)>,
    /// Standby links being opened: an L2CAP channel (`Via::Bluetooth`) or a proven USB stream (`Via::Usb`).
    standbys: JoinSet<(DeviceId, usize, redial::Standby, Result<OwnedFd, Error>)>,
    /// Sessions that looked live when their desktop advertised or their USB link ended, by stable id, until the
    /// heartbeat sent then is due: one that degrades before gives way to a new session, since its desktop may have
    /// restarted.
    proving: HashMap<DeviceId, (usize, Instant)>,
    /// Sessions, by desktop and stable id, whose L2CAP standby is being opened: Android reports one appearance
    /// several times, and each extra link would only lose its claim.
    standby_opening: HashSet<(DeviceId, usize)>,
    probes: JoinSet<(DeviceId, Result<Reached, Error>)>,
    /// Ends when a session's USB link ends (the cable came out), with the session's stable id.
    usb_ends: JoinSet<(DeviceId, usize)>,
    /// The probe running for each desktop: a new one stops it, since two dials to one address contend for its packets.
    probing: HashMap<DeviceId, tokio::task::AbortHandle>,
    /// The relay connection under each session that started through the relay; it tells the phone's public address.
    relayed: HashMap<DeviceId, Relay>,
    /// Probe rounds so far; the NAT-opening packets' TTL cycles through [`OPEN_TTLS`] by round.
    probe_round: usize,
    /// Dials off the actor, at most one per desktop: a desktop that does not answer takes seconds to give up on.
    dials: JoinSet<(DeviceId, Result<phone::Opened, Error>)>,
    dialing: HashMap<DeviceId, redial::Dial>,
    /// Pairings off the actor, each with who waits for it.
    pairings: JoinSet<(PairReply, Result<phone::Opened, Error>)>,
    /// The phone's group or hotspot, for one desktop at a time.
    slot: Slot,
    /// Desktops whose live session runs over the phone's hotspot.
    on_hotspot: HashSet<DeviceId>,
    /// Provider starts, each ending once its credentials went to the desktop.
    starting: JoinSet<(DeviceId, Kind, Result<(), String>)>,
    upgrades: HashMap<DeviceId, Vec<oneshot::Sender<Result<(), Error>>>>,
    /// Desktops whose Bluetooth session already failed to move to a Wi-Fi Direct group.
    wifi_direct_failed: HashSet<DeviceId>,
    /// Browse and contacts requests being answered, at most [`browse::MAX_IN_FLIGHT`].
    browsing: JoinSet<()>,
    messages: Option<Arc<dyn Messages>>,
    camera: Option<Arc<dyn Camera>>,
    /// The phone's notifications on show, oldest first; None until the app first posts, removes, or syncs.
    notifications: Option<Vec<NotificationPosted>>,
    /// Unanswered `sharing-ask`s per desktop and feature, so a repeated ask emits nothing until answered.
    sharing_asks: HashSet<(DeviceId, String)>,
}

/// Answers who asked to pair.
type PairReply = oneshot::Sender<Result<Peer, Error>>;

struct Ended {
    id: DeviceId,
    stable_id: usize,
    result: Result<(), Error>,
}

struct Retry {
    at: Instant,
    delay: Duration,
    paused: bool,
}

impl Retry {
    fn new(now: Instant, delay: Duration, paused: bool) -> Self {
        Self { at: now + delay, delay: delay.max(FIRST_RETRY), paused }
    }
}

/// The caller runs the actor in a task it owns and reads the events. Received files go to `inbox`.
pub fn client(phone: Phone, inbox: Inbox) -> (Client, ClientActor, mpsc::UnboundedReceiver<ClientEvent>) {
    let (commands_tx, commands) = mpsc::channel(16);
    // Unbounded: the app may call the actor while it handles an event, so a full queue would block both forever.
    let (events, events_rx) = mpsc::unbounded_channel();
    let (session_events_tx, session_events) = mpsc::channel(16);
    let (transfers, transfer_actor, transfer_events) = transfer::transfers(inbox);
    let (outbox, outbox_actor) = outbox::outbox(phone.store_path().with_file_name("outbox.json"));
    let live_sessions = Arc::new(RwLock::new(HashMap::new()));
    let actor = ClientActor {
        phone,
        commands,
        events,
        sessions: HashMap::new(),
        live_sessions: Arc::clone(&live_sessions),
        running: JoinSet::new(),
        session_events_tx,
        session_events,
        transfers: transfers.clone(),
        transfer_actor: Some(transfer_actor),
        outbox: outbox.clone(),
        outbox_actor: Some(outbox_actor),
        seen: Seen::default(),
        transfer_events,
        present: false,
        screen_on: false,
        busy: HashSet::new(),
        controlled_by: HashSet::new(),
        status_to: HashMap::new(),
        keeping: HashSet::new(),
        mirroring: HashSet::new(),
        video_codecs: HashMap::new(),
        retries: HashMap::new(),
        status: None,
        status_sent: None,
        status_last: None,
        status_pending: false,
        next_probe: None,
        standby: HashMap::new(),
        standbys: JoinSet::new(),
        proving: HashMap::new(),
        standby_opening: HashSet::new(),
        usb_ends: JoinSet::new(),
        probes: JoinSet::new(),
        probing: HashMap::new(),
        relayed: HashMap::new(),
        probe_round: 0,
        dials: JoinSet::new(),
        dialing: HashMap::new(),
        pairings: JoinSet::new(),
        slot: Slot::Idle,
        on_hotspot: HashSet::new(),
        starting: JoinSet::new(),
        upgrades: HashMap::new(),
        wifi_direct_failed: HashSet::new(),
        browsing: JoinSet::new(),
        messages: None,
        camera: None,
        notifications: None,
        sharing_asks: HashSet::new(),
    };
    (Client { commands: commands_tx, transfers, outbox, live_sessions }, actor, events_rx)
}

impl ClientActor {
    /// Runs until every [`Client`] is dropped, then closes the sessions and waits for the closes to be sent.
    pub async fn run(mut self) {
        let (Some(transfer_actor), Some(outbox_actor)) = (self.transfer_actor.take(), self.outbox_actor.take()) else {
            return;
        };
        tokio::select! {
            () = self.serve() => {}
            () = transfer_actor.run() => log::error!("the transfer actor stopped"),
            () = outbox_actor.run() => log::error!("the outbox stopped"),
        }
        for handle in self.sessions.values() {
            handle.close(CloseCode::Done);
        }
        self.phone.finish().await;
    }

    async fn serve(&mut self) {
        loop {
            let next_retry = self.retries.iter().filter(|(id, _)| self.wants(id)).map(|(_, retry)| retry.at).min();
            let every = self.status_every();
            let next_status = self.status_pending.then(|| self.status_sent.map(|sent| sent + every)).flatten();
            tokio::select! {
                command = self.commands.recv() => match command {
                    Some(command) => self.handle(command).await,
                    None => return,
                },
                Some(joined) = self.running.join_next() => match joined {
                    Ok(ended) => self.ended(ended).await,
                    Err(join) => log::warn!("session task: {join}"),
                },
                Some(event) = self.session_events.recv() => self.relay(event).await,
                Some(event) = self.transfer_events.recv() => self.on_transfer(event).await,
                () = sleep_until(next_retry) => self.retry_due(),
                () = sleep_until(next_status) => self.send_status().await,
                () = sleep_until(self.next_probe) => self.probe(),
                Some(joined) = self.standbys.join_next() => match joined {
                    Ok((id, stable_id, standby, opened)) => self.standby_opened(id, stable_id, standby, opened).await,
                    Err(join) => log::warn!("standby link task: {join}"),
                },
                Some(_) = self.browsing.join_next() => {}
                () = sleep_until(self.slot.deadline()) => self.slot_event(slot::Event::Tick).await,
                Some(started) = self.starting.join_next() => match started {
                    Ok((id, kind, Err(reason))) => {
                        log::info!("{id}: no {kind:?}: {reason}");
                        self.slot_event(slot::Event::Failed { peer: id, kind, reason }).await;
                    }
                    // Started after the slot moved on, so the stop it got may have run first.
                    Ok((_, kind, Ok(()))) if self.slot.kind() != Some(kind) => self.stop_provider(kind),
                    Ok(_) => {}
                    Err(join) => log::warn!("network start task: {join}"),
                },
                Some(joined) = self.dials.join_next() => match joined {
                    Ok((id, opened)) => self.dialed(id, opened).await,
                    Err(join) => {
                        log::warn!("dial task: {join}");
                        self.dial_failed(join.id());
                    }
                },
                Some(joined) = self.pairings.join_next() => match joined {
                    Ok((reply, opened)) => self.paired(reply, opened).await,
                    Err(join) => log::warn!("pairing task: {join}"),
                },
                Some(Ok((id, stable_id))) = self.usb_ends.join_next() => self.usb_ended(id, stable_id).await,
                Some(joined) = self.probes.join_next() => match joined {
                    Ok((id, reached)) => self.probed(id, reached).await,
                    Err(join) if join.is_cancelled() => {}
                    Err(join) => log::warn!("probe task: {join}"),
                },
            }
        }
    }

    async fn handle(&mut self, command: Command) {
        match command {
            Command::Pair { target, reply } => self.pair(target, reply),
            Command::Session { id, reply } => self.session_for(&id, reply),
            Command::Live { id, reply } => {
                drop(reply.send(self.sessions.get(&id).filter(|handle| handle.is_live()).cloned()));
            }
            Command::SetPresent { present } => self.set_present(present),
            Command::SetScreenOn { on } => {
                log::info!("screen on: {on}");
                if on && !self.screen_on {
                    let now = Instant::now();
                    for retry in self.retries.values_mut() {
                        if retry.paused {
                            retry.at = retry.at.min(now + MAX_RETRY);
                        } else if retry.delay > MAX_RETRY {
                            *retry = Retry::new(now, Duration::ZERO, false);
                        }
                    }
                }
                self.screen_on = on;
                self.slot_event(slot::Event::IdleChanged).await;
            }
            Command::Appeared { address } => self.appeared(&address),
            Command::Forget { id, reply } => {
                let forgotten = self.forget(&id).await;
                drop(reply.send(forgotten));
            }
            Command::Desktops { reply } => drop(reply.send(self.desktops())),
            Command::SetStatus { status } => {
                let before = self.status.map(|status| status.network);
                if before != Some(status.network) {
                    self.network_changed(before, status.network).await;
                }
                if self.status != Some(status) {
                    self.status = Some(status);
                    self.status_pending = true;
                    if self.status_sent.is_none_or(|sent| sent.elapsed() >= self.status_every()) {
                        self.send_status().await;
                    }
                }
            }
            Command::Keep { id, keep } => {
                if keep {
                    self.keeping.insert(id);
                } else {
                    self.keeping.remove(&id);
                }
            }
            Command::Mirroring { id, on } => self.set_mirroring(&id, on),
            Command::SetSharing { id, feature, on, reply } => {
                drop(reply.send(self.set_sharing(&id, feature, on).await));
            }
            Command::AnswerSharing { id, feature, allowed, reply } => {
                drop(reply.send(self.answer_sharing(&id, &feature, allowed).await));
            }
            Command::SetBrowseRoots { roots } => self.phone.set_browse_roots(roots),
            Command::SetMessages { messages } => {
                self.messages = messages;
                self.messages_changed(None, &[Message::ContactsChanged, Message::TextsChanged, Message::CallsChanged])
                    .await;
            }
            Command::SetCamera { camera } => self.camera = camera,
            Command::MessagesChanged(changed) => self.messages_changed(None, &[changed]).await,
            Command::Upgrade { id, reply } => {
                self.upgrades.entry(id.clone()).or_default().push(reply);
                self.start_hotspot(id).await;
            }
            Command::Sessions { feature, message, reply } => {
                let sessions = self
                    .phone
                    .desktops()
                    .iter()
                    .filter(|peer| peer.grants.allows(feature))
                    .filter_map(|peer| {
                        let handle = self.sessions.get(&peer.id).filter(|handle| handle.is_live())?.clone();
                        let message = match &message {
                            Message::Call(call) if !peer.has(CALL_APP) => {
                                Message::Call(Call { app: None, ..call.clone() })
                            }
                            message => message.clone(),
                        };
                        Some((handle, message))
                    })
                    .collect();
                drop(reply.send(sessions));
            }
            Command::Notify { message, reply } => {
                let _ = reply.send(self.notify(message).await);
            }
            Command::SyncNotifications { notifications } => self.sync_notifications(notifications).await,
        }
    }

    async fn forget(&mut self, id: &DeviceId) -> Result<(), Error> {
        self.outbox.forget(id.clone());
        self.retries.remove(id);
        self.standby.remove(id);
        if let Some(handle) = self.sessions.remove(id) {
            self.sync_remove_session(id);
            handle.close(CloseCode::Done);
            self.session_over(id, "unpaired".to_owned()).await;
        }
        self.phone.forget(id)
    }

    async fn on_transfer(&mut self, event: TransferEvent) {
        if let TransferEvent::Mirror { from, stream } = &event
            && !self.mirroring.contains(from)
        {
            log::info!("{from}: refusing a mirror stream nobody asked for");
            if let Some(mut receiver) = stream.take() {
                receiver.stop();
            }
            return;
        }
        if let TransferEvent::Speaker { from, stream } = &event
            && !self.phone.desktops().iter().any(|peer| peer.id == *from && peer.grants.allows(Feature::Speaker))
        {
            log::info!("{from}: refusing sound for the speaker; its switch is off");
            if let Some(mut receiver) = stream.take() {
                receiver.stop();
            }
            return;
        }
        if let TransferEvent::Mic { from, stream } | TransferEvent::Sound { from, stream } = &event {
            log::info!("{from}: refusing a phone's sound stream; only desktops take one");
            if let Some(mut receiver) = stream.take() {
                receiver.stop();
            }
            return;
        }
        if let TransferEvent::Busy { peer, busy } = &event {
            drop(self.slot.apply(slot::Event::Busy { peer: peer.clone(), busy: *busy }, Instant::now(), self.idle()));
            if *busy {
                self.busy.insert(peer.clone());
            } else {
                self.busy.remove(peer);
                if !self.present
                    && !self.is_busy(peer)
                    && let Some(handle) = self.sessions.get(peer)
                {
                    handle.close(CloseCode::Done);
                }
            }
            return;
        }
        let allows = |id: &DeviceId, feature| {
            self.phone.desktops().iter().any(|peer| peer.id == *id && peer.grants.allows(feature))
        };
        match &event {
            TransferEvent::ClipOffered { from, .. } if !allows(from, Feature::Clipboard) => {
                log::info!("{from}: dropped a clipboard offer its switch does not allow");
                return;
            }
            TransferEvent::Offered { id, from, .. } if !allows(from, Feature::Files) => {
                log::info!("{from}: declining transfer {id}: its files switch is off");
                if let Err(error) = self.transfers.decide(*id, false).await {
                    log::warn!("declining {id}: {error}");
                }
                return;
            }
            _ => {}
        }
        self.emit(ClientEvent::Transfer(event));
    }

    /// A desktop resumes without calling the phone: with the screen on, the next check comes as soon as after a
    /// failure; with it off, rarely.
    fn retry_after(&self, now: Instant, delay: Duration, paused: bool) -> Retry {
        Retry::new(now, if paused { self.paused_every() } else { delay }, paused)
    }

    fn paused_every(&self) -> Duration {
        if self.screen_on { MAX_RETRY } else { PAUSED_RETRY }
    }

    fn idle(&self) -> std::time::Duration {
        if self.screen_on { hotspot::IDLE_SCREEN_ON } else { hotspot::IDLE_SCREEN_OFF }
    }

    fn set_present(&mut self, present: bool) {
        self.present = present;
        if !present {
            // The same demand predicate as dial completion: don't interrupt a mirror, transfer or kept session.
            let (busy, keeping, mirroring) = (&self.busy, &self.keeping, &self.mirroring);
            // Keep explicit remote pauses across a network refresh (Android restarts presence on a new network).
            self.retries.retain(|id, retry| {
                retry.paused || busy.contains(id) || keeping.contains(id) || mirroring.contains(id)
            });
            for (id, handle) in &self.sessions {
                if !self.is_busy(id) {
                    handle.close(CloseCode::Done);
                }
            }
            return;
        }
        for handle in self.sessions.values() {
            handle.wake();
        }
        let now = Instant::now();
        for peer in self.phone.desktops() {
            if !self.sessions.get(&peer.id).is_some_and(SessionHandle::is_live) {
                self.retries.entry(peer.id.clone()).or_insert_with(|| Retry::new(now, Duration::ZERO, false));
            }
        }
    }

    fn status_every(&self) -> Duration {
        status_every(self.status_last, self.status)
    }

    /// Sends the latest status to every live session.
    async fn send_status(&mut self) {
        self.status_pending = false;
        self.status_sent = Some(Instant::now());
        let Some(status) = self.status else { return };
        self.status_last = Some(status);
        for (id, handle) in self.sessions.iter().filter(|(_, handle)| handle.is_live()) {
            // A desktop without some fields would get the same status again, against its rate limit.
            let message = self.status_message(id, status);
            if self.status_to.get(id) == Some(&message) {
                continue;
            }
            self.status_to.insert(id.clone(), message.clone());
            if let Err(error) = handle.send(message).await {
                log::info!("{id}: sending the status: {error}");
            }
        }
    }

    /// The status as `id` takes it: without the fields of a feature the desktop lacks.
    fn status_message(&self, id: &DeviceId, status: Status) -> Message {
        let has = |feature| self.phone.desktops().iter().any(|peer| peer.id == *id && peer.has(feature));
        let status = if has(SYSTEM_CONTROL) { status } else { status.without_control() };
        Message::Status(Status {
            signal: status.signal.filter(|_| has(STATUS_SIGNAL)),
            storage: status.storage.filter(|_| has(STATUS_STORAGE)),
            wifi: status.wifi.filter(|_| has(STATUS_TOGGLES)),
            bluetooth: status.bluetooth.filter(|_| has(STATUS_TOGGLES)),
            torch: status.torch.filter(|_| has(STATUS_TOGGLES)),
            notifications_off: status.notifications_off && has(NOTIFICATION_SYNC),
            ..status
        })
    }

    fn is_busy(&self, id: &DeviceId) -> bool {
        self.busy.contains(id) || self.keeping.contains(id) || self.mirroring.contains(id)
    }

    /// The hotspot stays up while the screen streams over it, and idles out after. Mirroring lives only as long as
    /// its session: an `on` that arrives after [`Self::ended`] removed the session is dropped.
    fn set_mirroring(&mut self, id: &DeviceId, on: bool) {
        if on {
            if !self.sessions.contains_key(id) {
                return;
            }
            self.mirroring.insert(id.clone());
        } else {
            self.mirroring.remove(id);
        }
        let busy = self.is_busy(id);
        drop(self.slot.apply(slot::Event::Busy { peer: id.clone(), busy }, Instant::now(), self.idle()));
    }

    /// Whether a lost session to `id` should be redialled.
    fn wants(&self, id: &DeviceId) -> bool {
        (self.present || self.is_busy(id)) && self.phone.desktops().iter().any(|peer| peer.id == *id)
    }

    #[expect(clippy::too_many_lines, reason = "one arm per message the client answers itself")]
    async fn relay(&mut self, event: SessionEvent) {
        if let SessionEvent::Message { from, message: Message::MirrorStop(_) | Message::RemoteStop(_) } = &event {
            self.set_mirroring(from, false);
        }
        match event {
            SessionEvent::Message { from, message: Message::NotificationPull(pull) } => {
                let Some(handle) = self.sessions.get(&from).cloned() else { return };
                let takes = self.phone.desktops().iter().find(|peer| {
                    peer.id == from && peer.has(NOTIFICATION_SYNC) && peer.grants.allows(Feature::Notifications)
                });
                let Some(takes) = takes.map(Takes::of) else {
                    return log::info!("{from}: a notification pull without the notifications grant");
                };
                let held = self.notifications.as_ref();
                for posted in
                    pull.ids.iter().filter_map(|id| held.and_then(|held| held.iter().find(|posted| posted.id == *id)))
                {
                    if let Err(error) =
                        handle.send(for_desktop(Message::NotificationPosted(posted.clone()), takes)).await
                    {
                        return log::info!("{from}: answering a notification pull: {error}");
                    }
                }
            }
            SessionEvent::Message { from, message: Message::HotspotRequest } => self.start_hotspot(from).await,
            SessionEvent::Message {
                from,
                message:
                    request @ (Message::FsList(_)
                    | Message::FsStat(_)
                    | Message::FsRead(_)
                    | Message::FsThumb(_)
                    | Message::PhotosRecent(_)
                    | Message::FsWrite(_)
                    | Message::FsDelete(_)),
            } => {
                self.browse(&from, request).await;
            }
            SessionEvent::Message {
                from,
                message:
                    request @ (Message::ContactsList(_)
                    | Message::TextsList(_)
                    | Message::TextPartThumb(_)
                    | Message::TextSend(_)
                    | Message::CallsList(_)
                    | Message::Dial(_)),
            } => {
                if let Some(request) = messages::Request::of(request) {
                    self.messages_request(&from, request).await;
                }
            }
            SessionEvent::Message { from, message: Message::PhotoRequest(request) } => {
                self.photo(&from, request.req).await;
            }
            SessionEvent::Message { from, message: Message::HotspotJoined(joined) } => {
                self.hotspot_joined(from, &joined);
            }
            SessionEvent::Message { from, message: Message::UsbReady } => self.usb_ready(from),
            SessionEvent::Message { from, message: Message::MirrorRequest(_) }
                if !self.phone.desktops().iter().any(|peer| peer.id == from && peer.grants.screen) =>
            {
                log::info!("{from}: refusing to mirror: the screen switch is off");
                if let Some(handle) = self.sessions.get(&from) {
                    let reason = Some("the phone's screen switch for this desktop is off".to_owned());
                    if let Err(error) = handle.send(Message::MirrorStop(MirrorStop { reason })).await {
                        log::info!("{from}: refusing to mirror: {error}");
                    }
                }
            }
            SessionEvent::Message { from, message: Message::HotspotEnd(end) } => {
                let what = match self.slot.kind() {
                    Some(Kind::Group) => "Wi-Fi Direct group",
                    Some(Kind::Hotspot) | None => "hotspot",
                };
                log::info!("{from}: the desktop ended the {what}: {:?}", end.reason);
                let reason = end.reason.unwrap_or_else(|| "the desktop left it".to_owned());
                self.slot_event(slot::Event::DesktopEnded { peer: from, reason }).await;
            }
            SessionEvent::Received { from, share } => {
                if self.seen.first(&from, &share) {
                    self.emit(ClientEvent::Received { from, share });
                } else {
                    log::info!("{from}: dropped a share it sent again");
                }
            }
            SessionEvent::Message {
                from,
                message:
                    message @ (Message::Ping(_)
                    | Message::Capabilities(_)
                    | Message::DesktopStatus(_)
                    | Message::SystemResult(_)
                    | Message::RemoteStarted(_)
                    | Message::RemoteStop(_)
                    | Message::TermClosed(_)),
            } => {
                if let Message::Capabilities(capabilities) = &message {
                    if capabilities.can.iter().any(|can| can == CAN_CONTROL) {
                        self.controlled_by.insert(from.clone());
                    } else {
                        self.controlled_by.remove(&from);
                    }
                }
                self.emit(ClientEvent::Message { from, message });
            }
            SessionEvent::Message { from, message: Message::SharingAsk(ask) } => {
                self.sharing_ask(from, ask).await;
            }
            SessionEvent::SystemCommand { from, id, command } => self.on_system_command(from, id, command).await,
            SessionEvent::Message { from, message } => {
                // A stop only ends what runs, so no switch holds it back.
                let allowed = is_stop(&message)
                    || feature_of(&message).is_some_and(|feature| {
                        self.phone.desktops().iter().any(|peer| peer.id == from && peer.grants.allows(feature))
                    });
                if allowed {
                    match &message {
                        Message::MirrorRequest(MirrorRequest { codecs }) => {
                            self.video_codecs.insert((from.clone(), VideoKind::Mirror), codecs.clone());
                        }
                        Message::CameraRequest(CameraRequest { codecs, .. }) => {
                            self.video_codecs.insert((from.clone(), VideoKind::Camera), codecs.clone());
                        }
                        _ => {}
                    }
                    self.emit(ClientEvent::Message { from, message });
                } else if matches!(message, Message::MirrorRequest(_)) {
                    self.emit(ClientEvent::MirrorBlocked { from });
                } else {
                    log::info!("{from}: dropped a {} its switch does not allow", message.kind());
                }
            }
            // Closed is reported as Disconnected.
            SessionEvent::Link { from, state } if state != LinkState::Closed => {
                let live = matches!(state, LinkState::Live { .. });
                // A Bluetooth session moves up only through a probe, which proves the IP path first.
                if !live && let Some(link) = self.standby_for(&from) {
                    self.move_to_standby(from.clone(), link, "the desktop's heartbeat is overdue").await;
                } else if !live && self.proving_now(&from) {
                    log::info!("{from}: the desktop advertises but its session is silent; dialling a new one");
                    self.dial(&from, redial::Start::Any);
                }
                if live && let Some(handle) = self.sessions.get(&from) {
                    let items = self.phone.desktops().iter().any(|peer| peer.id == from && peer.has(SHARE_OUTBOX));
                    self.outbox.live(from.clone(), handle.clone(), items);
                }
                self.emit(ClientEvent::Link { id: from, live });
            }
            SessionEvent::Unpaired { .. }
            | SessionEvent::Status { .. }
            | SessionEvent::Link { .. }
            | SessionEvent::Path { .. } => {}
        }
    }

    /// Hands a desktop's command to the app, or refuses it when that desktop has not granted "Control system".
    async fn on_system_command(&mut self, from: DeviceId, id: u64, command: SystemCommand) {
        let error = if !command.command.to_phone() {
            Some("not a command for a phone")
        } else if !self.controlled_by.contains(&from) {
            Some("Control system is off for this phone on the desktop")
        } else {
            None
        };
        match error {
            None => self.emit(ClientEvent::SystemCommand { from, id, command }),
            Some(error) => {
                log::info!("{from}: refused a {:?}: {error}", command.command);
                if let Some(session) = self.sessions.get(&from) {
                    let result = SystemResult { command: id, error: Some(error.to_owned()) };
                    drop(session.send(Message::SystemResult(result)).await);
                }
            }
        }
    }

    fn desktops(&self) -> Vec<DesktopState> {
        let link = |id: &DeviceId| match self.sessions.get(id).map(SessionHandle::link) {
            Some(LinkState::Live { .. }) => DesktopLink::Live,
            Some(LinkState::Degraded { .. }) => DesktopLink::Reconnecting,
            Some(LinkState::Closed) | None => DesktopLink::Offline,
        };
        self.phone
            .desktops()
            .iter()
            .map(|peer| DesktopState {
                peer: peer.clone(),
                link: link(&peer.id),
                bluetooth: link(&peer.id) == DesktopLink::Live && self.on_bluetooth(&peer.id),
                mirror_codecs: self
                    .video_codecs
                    .get(&(peer.id.clone(), VideoKind::Mirror))
                    .cloned()
                    .unwrap_or_default(),
                camera_codecs: self
                    .video_codecs
                    .get(&(peer.id.clone(), VideoKind::Camera))
                    .cloned()
                    .unwrap_or_default(),
            })
            .collect()
    }

    fn emit(&self, event: ClientEvent) {
        if self.events.send(event).is_err() {
            log::debug!("nobody reads client events");
        }
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

/// The phone's addresses its dials leave from, IPv4 first, for the desktop to punch its firewall toward.
/// The `notification-posted` fields a desktop takes; it closes a session on the others.
#[derive(Debug, Clone, Copy)]
struct Takes {
    /// [`NOTIFICATION_SYNC`]: `alert_once`, snapshots and pulls.
    sync: bool,
    /// [`NOTIFICATION_REPLIES`]: `replies`.
    replies: bool,
    /// [`NOTIFICATION_CATEGORY`]: `category`.
    category: bool,
}

impl Takes {
    fn of(peer: &Peer) -> Self {
        Self {
            sync: peer.has(NOTIFICATION_SYNC),
            replies: peer.has(NOTIFICATION_REPLIES),
            category: peer.has(NOTIFICATION_CATEGORY),
        }
    }
}

/// Drops the fields the desktop does not take.
fn for_desktop(message: Message, takes: Takes) -> Message {
    match message {
        Message::NotificationPosted(posted) => Message::NotificationPosted(NotificationPosted {
            alert_once: posted.alert_once && takes.sync,
            replies: if takes.replies { posted.replies } else { Vec::new() },
            category: if takes.category { posted.category } else { String::new() },
            ..posted
        }),
        message => message,
    }
}

/// The digest of what [`for_desktop`] sends, as the desktop computes it.
fn shown_digest(posted: &NotificationPosted, takes: Takes) -> u64 {
    if (takes.replies || posted.replies.is_empty()) && (takes.category || posted.category.is_empty()) {
        return posted.digest();
    }
    let mut sent = posted.clone();
    if !takes.replies {
        sent.replies.clear();
    }
    if !takes.category {
        sent.category.clear();
    }
    sent.digest()
}

/// Asks the desktop to punch toward this phone's addresses: `observed`, the relay's view of its NAT mapping, first.
fn punch(dialer: &Dialer, observed: Option<SocketAddr>) -> Option<Message> {
    let mut addresses = net::local_addresses(dialer.port()?);
    addresses.sort_by_key(SocketAddr::is_ipv6);
    addresses.splice(0..0, observed);
    addresses.truncate(MAX_PUNCH_ADDRESSES);
    let addresses = addresses.iter().map(ToString::to_string).collect::<Vec<_>>();
    (!addresses.is_empty()).then_some(Message::Punch(Punch { addresses }))
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// How long after the status `last` sent the status `now` may go out.
fn status_every(last: Option<Status>, now: Option<Status>) -> Duration {
    let control = |status: Status| {
        (status.media_volume, status.ringer, status.dnd, status.locked, status.wifi, status.bluetooth, status.torch)
    };
    match (last, now) {
        (Some(last), Some(now)) if control(last) != control(now) || last.without_control() == now.without_control() => {
            CONTROL_EVERY
        }
        _ => STATUS_EVERY,
    }
}

fn is_stop(message: &Message) -> bool {
    matches!(message, Message::MirrorStop(_) | Message::SoundStop | Message::MicStop | Message::CameraStop(_))
}

/// What a desktop's stop of `feature` looks like: the phone acts out these when that switch turns off.
fn stops_of(feature: Feature) -> Vec<Message> {
    match feature {
        Feature::Screen => vec![Message::MirrorStop(MirrorStop { reason: None }), Message::SoundStop],
        Feature::Mic => vec![Message::MicStop],
        Feature::Webcam => vec![Message::CameraStop(MirrorStop { reason: None })],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use link_proto::message::NotificationButton;

    use super::*;

    /// A torch turned on right after a battery change reaches the desktop at once, not with the next 10 s status.
    #[test]
    fn a_control_change_goes_out_soon_even_after_a_battery_change() {
        let sent = Status {
            battery: 80,
            charging: false,
            network: link_proto::message::NetworkKind::Wifi,
            signal: None,
            notifications_off: false,
            media_volume: Some(50),
            ringer: None,
            dnd: None,
            locked: None,
            storage: None,
            wifi: Some(true),
            bluetooth: Some(false),
            torch: Some(false),
        };
        let battery = Status { battery: 79, ..sent };
        assert_eq!(status_every(Some(sent), Some(battery)), STATUS_EVERY);
        assert_eq!(status_every(Some(sent), Some(Status { torch: Some(true), ..battery })), CONTROL_EVERY);
        assert_eq!(status_every(Some(sent), Some(Status { media_volume: Some(60), ..sent })), CONTROL_EVERY);
    }

    /// A `Mirroring { on }` that reaches the actor after its session ended leaves no mirroring behind, so the slot
    /// is not held busy (SM-156).
    #[tokio::test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn mirroring_without_a_session_is_dropped() {
        let dir = std::env::temp_dir().join(format!("link-client-mirroring-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let phone = Phone::new(
            crate::identity::Identity::generate().expect("key"),
            dir.join("store.json"),
            "phone".to_owned(),
            None,
        )
        .expect("phone");
        let (_client, mut actor, _events) = client(phone, Inbox::new(dir.clone(), &dir).expect("inbox"));
        let id = crate::identity::Identity::generate().expect("key").device_id();
        actor.set_mirroring(&id, true);
        assert!(!actor.is_busy(&id));
        drop(std::fs::remove_dir_all(&dir));
    }

    /// With its switch off, a desktop's mic, sound or mirror stop still reaches the app, its requests do not, and
    /// turning a switch off stops what that switch covers.
    #[tokio::test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn a_switch_turned_off_stops_its_capture_and_lets_stops_through() {
        let dir = std::env::temp_dir().join(format!("link-client-stops-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let desktop = crate::identity::Identity::generate().expect("key");
        let mut store = crate::store::Store::default();
        store.upsert(Peer::new(desktop.spki(), "desk".to_owned()));
        store.save(&dir.join("store.json")).expect("store");
        let phone = Phone::new(
            crate::identity::Identity::generate().expect("key"),
            dir.join("store.json"),
            "phone".to_owned(),
            None,
        )
        .expect("phone");
        let (_client, mut actor, mut events) = client(phone, Inbox::new(dir.clone(), &dir).expect("inbox"));
        let id = desktop.device_id();
        let mut emitted = || {
            let mut out = Vec::new();
            while let Ok(ClientEvent::Message { message, .. }) = events.try_recv() {
                out.push(message);
            }
            out
        };
        for (feature, stops) in [
            (Feature::Mic, vec![Message::MicStop]),
            (Feature::Webcam, vec![Message::CameraStop(MirrorStop { reason: None })]),
            (Feature::Screen, vec![Message::MirrorStop(MirrorStop { reason: None }), Message::SoundStop]),
        ] {
            actor.set_sharing(&id, feature, true).await.expect("on");
            assert!(emitted().is_empty(), "{feature:?} on stopped something");
            actor.set_sharing(&id, feature, false).await.expect("off");
            assert_eq!(emitted(), stops, "{feature:?} off");
            for stop in stops {
                actor.relay(SessionEvent::Message { from: id.clone(), message: stop.clone() }).await;
                assert_eq!(emitted(), vec![stop], "{feature:?} off");
            }
        }
        for request in [Message::MicRequest, Message::SoundRequest] {
            actor.relay(SessionEvent::Message { from: id.clone(), message: request.clone() }).await;
            assert!(emitted().is_empty(), "{request:?} passed a switch that is off");
        }
        drop(std::fs::remove_dir_all(&dir));
    }

    /// Complete a real pinned QUIC handshake, but turn off presence before dispatching its result to the client.
    #[tokio::test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn presence_off_does_not_adopt_a_background_dial_but_preserves_an_explicit_request() {
        use crate::{control::Control, wire::Connection};

        let dir = std::env::temp_dir().join(format!("link-client-presence-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let desk = crate::identity::Identity::generate().expect("desktop key");
        let endpoint = crate::transport::server_endpoint(&desk, "127.0.0.1:0".parse().expect("local")).expect("server");
        let mut peer = Peer::new(desk.spki(), "desk".to_owned());
        peer.addresses = vec![endpoint.local_addr().expect("address")];
        let id = peer.id.clone();
        let store_path = dir.join("store.json");
        let mut store = crate::store::Store::default();
        store.upsert(peer);
        store.save(&store_path).expect("store");
        let phone =
            Phone::new(crate::identity::Identity::generate().expect("phone key"), store_path, "phone".to_owned(), None)
                .expect("phone");
        let (_client, mut actor, _events) = client(phone, Inbox::new(dir.clone(), &dir).expect("inbox"));
        let _transfers = tokio::spawn(actor.transfer_actor.take().expect("transfers").run());
        for requested in [false, true] {
            actor.set_present(true);
            actor.retry_due();
            let (tx, rx) = oneshot::channel();
            if requested {
                actor.session_for(&id, tx);
            }
            let accepted = async {
                let connection = Connection::from(endpoint.accept().await.expect("accept").await.expect("handshake"));
                let mut stream = Control::accept(&connection, None).await.expect("stream");
                let hello = link_proto::message::Hello {
                    version: link_proto::VERSION,
                    name: "desk".to_owned(),
                    addresses: vec![],
                };
                stream.hello_as_server(hello).await.expect("hello");
                (connection, stream)
            };
            let ((peer_id, opened), (desktop, _control)) = tokio::time::timeout(Duration::from_secs(8), async {
                tokio::join!(async { actor.dials.join_next().await.expect("dial").expect("task") }, accepted)
            })
            .await
            .expect("both hellos");
            assert!(opened.is_ok(), "phone did not complete the handshake");
            actor.set_present(false);
            actor.dialed(peer_id, opened).await;
            if requested {
                assert!(rx.await.expect("manual request response").is_ok());
            }
            assert_eq!(actor.sessions.contains_key(&id), requested);
            assert!(actor.retries.is_empty());
            if !requested {
                tokio::time::timeout(Duration::from_secs(2), desktop.quic().closed()).await.expect("late dial closed");
            }
        }
        drop(std::fs::remove_dir_all(dir));
    }

    #[tokio::test(start_paused = true)]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn background_redials_back_off_but_waking_does_not_unpause_a_desktop() {
        let dir = std::env::temp_dir().join(format!("link-client-backoff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let desktop = crate::identity::Identity::generate().expect("desktop key");
        let id = desktop.device_id();
        let store_path = dir.join("store.json");
        let mut store = crate::store::Store::default();
        store.upsert(Peer::new(desktop.spki(), "desk".to_owned()));
        store.save(&store_path).expect("store");
        let phone =
            Phone::new(crate::identity::Identity::generate().expect("phone key"), store_path, "phone".to_owned(), None)
                .expect("phone");
        let (_client, mut actor, _events) = client(phone, Inbox::new(dir.clone(), &dir).expect("inbox"));
        actor.set_present(true);
        for seconds in [2, 4, 8, 16, 32, 64, 128, 256, 300, 300] {
            actor.retry_due();
            actor.dialed(id.clone(), Err(Error::Unreachable)).await;
            let retry = actor.retries.get(&id).expect("unreachable peer retry");
            assert_eq!(retry.at - Instant::now(), Duration::from_secs(seconds));
            tokio::time::advance(Duration::from_secs(seconds)).await;
        }
        actor.retry_due();
        actor.dialed(id.clone(), Err(Error::Unreachable)).await;
        actor.handle(Command::SetScreenOn { on: true }).await;
        assert_eq!(actor.retries.get(&id).expect("wake retry").at, Instant::now());
        actor.retry_due();
        actor.dialed(id.clone(), Err(Error::Closed(CloseCode::Paused))).await;
        let retry = actor.retries.get(&id).expect("paused peer retry");
        assert_eq!(retry.at - Instant::now(), MAX_RETRY, "a resume on the desktop shows within 30 s on a lit phone");
        actor.handle(Command::SetScreenOn { on: false }).await;
        tokio::time::advance(MAX_RETRY).await;
        actor.retry_due();
        actor.dialed(id.clone(), Err(Error::Closed(CloseCode::Paused))).await;
        let retry = actor.retries.get(&id).expect("paused peer retry");
        assert_eq!(retry.at - Instant::now(), PAUSED_RETRY);
        actor.handle(Command::SetScreenOn { on: true }).await;
        let deadline = actor.retries.get(&id).expect("paused peer retry").at;
        assert_eq!(deadline - Instant::now(), MAX_RETRY, "waking brings a paused check within 30 s, not at once");
        actor.network_changed(None, NetworkKind::Wifi).await;
        actor.set_present(false);
        actor.set_present(true);
        actor.retry_due();
        assert_eq!(actor.retries.get(&id).expect("paused peer retry").at, deadline);
        assert!(actor.dialing.is_empty(), "wake or network change retried the paused desktop");
        let (tx, _rx) = oneshot::channel();
        actor.session_for(&id, tx);
        assert!(actor.dialing.contains_key(&id), "an explicit connect must not wait for the timer");
        drop(std::fs::remove_dir_all(dir));
    }

    /// A desktop seen advertising is dialled at once, whatever backoff its redials reached, unless it paused this
    /// phone; an address no paired desktop has dials nothing.
    #[tokio::test(start_paused = true)]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn a_desktop_seen_advertising_is_dialled_now() {
        let dir = std::env::temp_dir().join(format!("link-client-appeared-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let desktop = crate::identity::Identity::generate().expect("desktop key");
        let id = desktop.device_id();
        let mut peer = Peer::new(desktop.spki(), "desk".to_owned());
        peer.bluetooth = Some("AA:BB:CC:DD:EE:0A".to_owned());
        let mut store = crate::store::Store::default();
        store.upsert(peer);
        store.save(&dir.join("store.json")).expect("store");
        let phone = Phone::new(
            crate::identity::Identity::generate().expect("phone key"),
            dir.join("store.json"),
            "phone".to_owned(),
            None,
        )
        .expect("phone");
        let (_client, mut actor, _events) = client(phone, Inbox::new(dir.clone(), &dir).expect("inbox"));
        actor.set_present(true);
        actor.handle(Command::SetScreenOn { on: false }).await;
        for _ in 0..8 {
            actor.retry_due();
            actor.dialed(id.clone(), Err(Error::Unreachable)).await;
            let at = actor.retries.get(&id).expect("retry").at;
            tokio::time::advance(at - Instant::now()).await;
        }
        actor.retry_due();
        actor.dialed(id.clone(), Err(Error::Unreachable)).await;
        assert!(actor.retries.get(&id).expect("retry").at > Instant::now() + MAX_RETRY);
        actor.handle(Command::Appeared { address: "aa:bb:cc:dd:ee:0b".to_owned() }).await;
        assert!(actor.dialing.is_empty(), "another address dialled");
        actor.handle(Command::Appeared { address: "aa:bb:cc:dd:ee:0a".to_owned() }).await;
        assert!(actor.dialing.contains_key(&id), "the advertising desktop waited for its backoff");
        assert!(!actor.retries.contains_key(&id));
        actor.dialed(id.clone(), Err(Error::Closed(CloseCode::Paused))).await;
        actor.handle(Command::Appeared { address: "AA:BB:CC:DD:EE:0A".to_owned() }).await;
        assert!(actor.dialing.is_empty(), "a desktop that paused this phone was dialled");
        drop(std::fs::remove_dir_all(dir));
    }

    /// Blocks every Bluetooth open until the test releases it, and counts the opens per address.
    struct StuckBluetooth {
        opens: std::sync::Mutex<HashMap<String, usize>>,
        started: mpsc::UnboundedSender<()>,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl crate::bluetooth::BluetoothOpener for StuckBluetooth {
        fn open(&self, address: &str, _pair: bool) -> std::io::Result<OwnedFd> {
            self.open_l2cap(address)
        }

        fn open_l2cap(&self, address: &str) -> std::io::Result<OwnedFd> {
            if let Ok(mut opens) = self.opens.lock() {
                *opens.entry(address.to_owned()).or_default() += 1;
            }
            self.started.send(()).unwrap_or_default();
            if let Ok(release) = self.release.lock() {
                // A closed channel releases too.
                release.recv().unwrap_or_default();
            }
            Err(std::io::ErrorKind::TimedOut.into())
        }
    }

    /// Records which Bluetooth link each open asked for; an LE connect hangs until the test ends, as on phones whose
    /// LE connect ignores the close meant to end it.
    struct LeHangs {
        opened: std::sync::Mutex<Vec<&'static str>>,
        until_dropped: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl crate::bluetooth::BluetoothOpener for LeHangs {
        fn open(&self, _address: &str, _pair: bool) -> std::io::Result<OwnedFd> {
            self.opened.lock().map_err(|_| std::io::Error::other("poisoned"))?.push("rfcomm");
            Err(std::io::ErrorKind::ConnectionRefused.into())
        }

        fn open_l2cap(&self, _address: &str) -> std::io::Result<OwnedFd> {
            self.opened.lock().map_err(|_| std::io::Error::other("poisoned"))?.push("le");
            if let Ok(hang) = self.until_dropped.lock() {
                hang.recv().unwrap_or_default();
            }
            Err(std::io::ErrorKind::TimedOut.into())
        }
    }

    /// A dial over Bluetooth opens RFCOMM straight away to a desktop that takes no LE channel (macOS), and still
    /// reaches RFCOMM when the LE connect to one that does never returns.
    #[tokio::test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn bluetooth_dials_rfcomm_without_le_and_past_a_hung_le_connect() {
        let dir = std::env::temp_dir().join(format!("link-client-le-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let key = || crate::identity::Identity::generate().expect("key");
        for (le, expected) in [(false, vec!["rfcomm"]), (true, vec!["le", "rfcomm"])] {
            let mut peer = Peer::new(key().spki(), "desktop".to_owned());
            peer.bluetooth = Some("AA:BB:CC:DD:EE:0D".to_owned());
            if le {
                peer.features = vec![link_proto::message::BT_LE.to_owned()];
            }
            let mut store = crate::store::Store::default();
            store.upsert(peer.clone());
            store.save(&dir.join("store.json")).expect("store");
            let mut phone = Phone::new(key(), dir.join("store.json"), "phone".to_owned(), None).expect("phone");
            let (_release, hang) = std::sync::mpsc::channel();
            let bluetooth =
                Arc::new(LeHangs { opened: std::sync::Mutex::default(), until_dropped: std::sync::Mutex::new(hang) });
            phone.set_bluetooth(bluetooth.clone());
            let dial = tokio::time::timeout(Duration::from_secs(30), phone.dialing().connect_bluetooth(&peer))
                .await
                .expect("the dial waited on the LE connect");
            assert!(dial.is_err(), "a dial to an unreachable desktop succeeded");
            assert_eq!(*bluetooth.opened.lock().expect("opened"), expected, "LE listed: {le}");
        }
        drop(std::fs::remove_dir_all(&dir));
    }

    /// While dials to two desktops hang in Bluetooth, commands for a third answer at once; two commands for one
    /// hanging desktop share one dial and both get its result, and the other desktop's dial runs on its own.
    #[tokio::test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn a_hanging_dial_blocks_no_other_command() {
        let dir = std::env::temp_dir().join(format!("link-client-dial-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let key = || crate::identity::Identity::generate().expect("key");
        let (a, b, c) = (key(), key(), key());
        let mut store = crate::store::Store::default();
        store.upsert(Peer::new(a.spki(), "a".to_owned()));
        for (far, address) in [(&b, "AA:BB:CC:DD:EE:0B"), (&c, "AA:BB:CC:DD:EE:0C")] {
            let mut peer = Peer::new(far.spki(), "far".to_owned());
            peer.bluetooth = Some(address.to_owned());
            peer.features = vec![link_proto::message::BT_LE.to_owned()];
            store.upsert(peer);
        }
        store.save(&dir.join("store.json")).expect("store");
        let mut phone = Phone::new(key(), dir.join("store.json"), "phone".to_owned(), None).expect("phone");
        let (started, mut opened) = mpsc::unbounded_channel();
        let (release, stuck) = std::sync::mpsc::channel();
        let bluetooth = Arc::new(StuckBluetooth {
            opens: std::sync::Mutex::default(),
            started,
            release: std::sync::Mutex::new(stuck),
        });
        phone.set_bluetooth(bluetooth.clone());
        let (client, actor, _events) = client(phone, Inbox::new(dir.clone(), &dir).expect("inbox"));
        tokio::spawn(actor.run());
        let dials: Vec<_> = [b.device_id(), b.device_id(), c.device_id()]
            .into_iter()
            .map(|id| {
                let client = client.clone();
                tokio::spawn(async move { client.connect(id).await })
            })
            .collect();
        for _ in 0..2 {
            tokio::time::timeout(Duration::from_secs(30), opened.recv())
                .await
                .expect("the two desktops did not both dial at once")
                .expect("open");
        }
        let quick = Duration::from_secs(1);
        tokio::time::timeout(quick, client.set_sharing(a.device_id(), Feature::Screen, false))
            .await
            .expect("set_sharing waited for another desktop's dial")
            .expect("set_sharing");
        tokio::time::timeout(quick, client.desktops()).await.expect("desktops waited").expect("desktops");
        // One dial per desktop opens LE, then RFCOMM.
        for _ in 0..4 {
            release.send(()).expect("release");
        }
        for dial in dials {
            let result = tokio::time::timeout(Duration::from_secs(30), dial).await.expect("dial ended").expect("join");
            assert!(result.is_err(), "a dial to an unreachable desktop succeeded");
        }
        let opens = bluetooth.opens.lock().expect("opens").clone();
        assert_eq!(opens.get("AA:BB:CC:DD:EE:0B"), Some(&2), "two commands for one desktop: {opens:?}");
        assert_eq!(opens.get("AA:BB:CC:DD:EE:0C"), Some(&2), "the other desktop: {opens:?}");
        drop(std::fs::remove_dir_all(&dir));
    }

    /// A pairing that hangs blocks no other command, and ends when nobody waits for it any more.
    #[tokio::test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn a_hanging_pairing_blocks_no_other_command_and_ends_with_its_caller() {
        let dir = std::env::temp_dir().join(format!("link-client-pairing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let phone = Phone::new(
            crate::identity::Identity::generate().expect("key"),
            dir.join("store.json"),
            "phone".to_owned(),
            None,
        )
        .expect("phone");
        let (client, mut actor, _events) = client(phone, Inbox::new(dir.clone(), &dir).expect("inbox"));
        let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await.expect("a desktop that never answers");
        let candidates = vec![silent.local_addr().expect("address")];
        let target = move || PairTarget::Code { code: "123456".to_owned(), candidates: candidates.clone() };
        let quick = Duration::from_secs(1);

        let (reply, caller) = oneshot::channel();
        actor.pair(target(), reply);
        drop(caller);
        let ended = tokio::time::timeout(quick, actor.pairings.join_next()).await.expect("outlived its caller");
        let (_, opened) = ended.expect("a pairing").expect("join");
        assert!(matches!(opened, Err(Error::Stopped)));

        tokio::spawn(actor.run());
        let pairing = tokio::spawn({
            let client = client.clone();
            async move { client.pair(target()).await }
        });
        let packet = tokio::time::timeout(quick, silent.recv_from(&mut [0; 2048])).await;
        packet.expect("the pairing sent nothing").expect("the pairing's first packet");
        tokio::time::timeout(quick, client.desktops()).await.expect("waited for the pairing").expect("desktops");
        assert!(!pairing.is_finished());
        pairing.abort();
        drop(std::fs::remove_dir_all(&dir));
    }

    /// For every desktop feature mix, a snapshot's hash matches what the desktop computes over the post it gets, and
    /// the post carries no field the desktop does not take.
    #[test]
    fn notification_view_per_desktop() {
        for (alert_once, replies) in
            [(false, vec![]), (true, vec!["On my way".to_owned(), "Call you later".to_owned()])]
        {
            let posted = NotificationPosted {
                id: "a".to_owned(),
                app: "Messages".to_owned(),
                title: "Ann".to_owned(),
                text: "Dinner?".to_owned(),
                icon: None,
                actions: vec![NotificationButton { id: "0".to_owned(), label: "Reply".to_owned(), reply: true }],
                alert_once,
                replies,
                category: if alert_once { "msg".to_owned() } else { String::new() },
            };
            for mix in 0..8_u8 {
                let (sync, replies, category) = (mix & 1 != 0, mix & 2 != 0, mix & 4 != 0);
                let takes = Takes { sync, replies, category };
                let Message::NotificationPosted(sent) = for_desktop(Message::NotificationPosted(posted.clone()), takes)
                else {
                    unreachable!()
                };
                assert_eq!(shown_digest(&posted, takes), sent.digest(), "{takes:?}");
                assert!(sync || !sent.alert_once, "{takes:?}");
                assert!(replies || sent.replies.is_empty(), "{takes:?}");
                assert_eq!(sent.category, if category { posted.category.as_str() } else { "" }, "{takes:?}");
                assert_eq!(sent.replies.len(), if replies { posted.replies.len() } else { 0 }, "{takes:?}");
            }
        }
    }

    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn paired_session(
        phone_conn: quinn::Connection,
        desk_conn: quinn::Connection,
        phone_id: DeviceId,
        desk_id: DeviceId,
        phone_events: mpsc::Sender<SessionEvent>,
        transfers: TransferHandle,
    ) -> (SessionHandle, SessionHandle, mpsc::Receiver<SessionEvent>) {
        use crate::control::Control;
        use crate::wire::Connection;
        let (phone_conn, desk_conn) = (Connection::from(phone_conn), Connection::from(desk_conn));
        let (phone_ctrl, desk_ctrl) = tokio::try_join!(
            async {
                let mut ctrl = Control::open(&phone_conn, None).await?;
                ctrl.hello_as_client(link_proto::message::Hello {
                    version: link_proto::VERSION,
                    name: "phone".to_owned(),
                    addresses: vec![link_proto::message::SHARING_ASK.to_owned()],
                })
                .await?;
                Ok::<_, Error>(ctrl)
            },
            async {
                let mut ctrl = Control::accept(&desk_conn, None).await?;
                ctrl.hello_as_server(link_proto::message::Hello {
                    version: link_proto::VERSION,
                    name: "desk".to_owned(),
                    addresses: vec![SHARING.to_owned()],
                })
                .await?;
                Ok(ctrl)
            }
        )
        .expect("handshake");
        let (desk_events_tx, desk_events) = mpsc::channel(32);
        let route = |peer, events| Route {
            peer,
            events,
            transfers: transfers.clone(),
            heartbeat: session::HeartbeatMode::TransportOnly,
            path: None,
        };
        let (phone_s, phone_a) = session::session(phone_conn, phone_ctrl, Role::Phone, route(desk_id, phone_events));
        let (desk_s, desk_a) = session::session(desk_conn, desk_ctrl, Role::Desktop, route(phone_id, desk_events_tx));
        tokio::spawn(phone_a.run());
        tokio::spawn(desk_a.run());
        (phone_s, desk_s, desk_events)
    }

    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn next_session_msg(events: &mut mpsc::Receiver<SessionEvent>) -> Message {
        let wait = Duration::from_secs(5);
        loop {
            match tokio::time::timeout(wait, events.recv()).await.expect("session event") {
                Some(SessionEvent::Message { message, .. }) => return message,
                Some(_) => {}
                None => panic!("session closed"),
            }
        }
    }

    /// A client with one paired desktop and a live session to it: the actor, not running, the desktop's id, its side
    /// of the session with the events there, and the client's events.
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn with_session(
        dir: &std::path::Path,
    ) -> (ClientActor, DeviceId, SessionHandle, mpsc::Receiver<SessionEvent>, mpsc::UnboundedReceiver<ClientEvent>)
    {
        std::fs::create_dir_all(dir).expect("dir");
        let (phone_key, desk_key) =
            (crate::identity::Identity::generate().expect("key"), crate::identity::Identity::generate().expect("key"));
        let (phone_conn, desk_conn) = crate::transport::connected(&phone_key, &desk_key).await.expect("connected");
        let mut store = crate::store::Store::default();
        let mut peer = Peer::new(desk_key.spki(), "desk".to_owned());
        peer.features = vec![NOTIFICATION_SYNC.to_owned()];
        store.upsert(peer);
        store.save(&dir.join("store.json")).expect("store");
        let (phone_id, id) = (phone_key.device_id(), desk_key.device_id());
        let phone = Phone::new(phone_key, dir.join("store.json"), "phone".to_owned(), None).expect("phone");
        let (_client, mut actor, events) = client(phone, Inbox::new(dir.to_owned(), dir).expect("inbox"));
        let (phone_s, desk_s, desk_events) = paired_session(
            phone_conn,
            desk_conn,
            phone_id,
            id.clone(),
            actor.session_events_tx.clone(),
            actor.transfers.clone(),
        )
        .await;
        actor.sessions.insert(id.clone(), phone_s);
        (actor, id, desk_s, desk_events, events)
    }

    #[tokio::test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn a_notification_pull_is_answered_only_with_the_switch_on() {
        let dir = std::env::temp_dir().join(format!("link-client-pull-{}", std::process::id()));
        let (mut actor, id, _desk, mut desk_events, _events) = with_session(&dir).await;
        let posted = |id: &str| NotificationPosted {
            id: id.to_owned(),
            app: "Messages".to_owned(),
            title: "Ann".to_owned(),
            text: "Dinner?".to_owned(),
            icon: None,
            actions: Vec::new(),
            alert_once: false,
            replies: Vec::new(),
            category: String::new(),
        };
        actor.notifications = Some(vec![posted("off"), posted("on")]);
        for (switch, key) in [(false, "off"), (true, "on")] {
            actor.phone.set_sharing(&id, Feature::Notifications, switch).expect("switch");
            let message =
                Message::NotificationPull(link_proto::message::NotificationPull { ids: vec![key.to_owned()] });
            actor.relay(SessionEvent::Message { from: id.clone(), message }).await;
        }
        let Message::NotificationPosted(answer) = next_session_msg(&mut desk_events).await else { panic!("an answer") };
        assert_eq!(answer.id, "on");
        drop(std::fs::remove_dir_all(&dir));
    }

    /// Unpairing a connected desktop ends what ran over its session as a lost session does: the hotspot serving it
    /// stops, and the app hears of the end.
    #[tokio::test]
    async fn unpairing_ends_the_session_and_the_hotspot_under_it() {
        let dir = std::env::temp_dir().join(format!("link-client-unpair-{}", std::process::id()));
        let (mut actor, id, _desk, _desk_events, mut events) = with_session(&dir).await;
        actor.set_mirroring(&id, true);
        actor.on_hotspot.insert(id.clone());
        actor.slot = Slot::Up { peer: id.clone(), kind: Kind::Hotspot, idle_at: None };
        assert!(actor.forget(&id).await.is_ok());
        assert_eq!(actor.slot, Slot::Idle, "the hotspot stayed up");
        assert!(!actor.is_busy(&id) && actor.on_hotspot.is_empty());
        assert!(matches!(events.try_recv(), Ok(ClientEvent::Disconnected { id: from, .. }) if from == id));
        drop(std::fs::remove_dir_all(&dir));
    }

    /// With the app away, a finished transfer closes the session unless the phone still mirrors over it.
    #[tokio::test]
    async fn a_finished_transfer_leaves_the_session_to_a_running_mirror() {
        let dir = std::env::temp_dir().join(format!("link-client-mirror-busy-{}", std::process::id()));
        let (mut actor, id, _desk, _desk_events, _events) = with_session(&dir).await;
        for (mirroring, live) in [(true, true), (false, false)] {
            actor.set_mirroring(&id, mirroring);
            for busy in [true, false] {
                actor.on_transfer(TransferEvent::Busy { peer: id.clone(), busy }).await;
            }
            assert_eq!(actor.sessions.get(&id).is_some_and(SessionHandle::is_live), live, "mirroring: {mirroring}");
        }
        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn sharing_ask_gates_repeats_and_non_browse_and_answers_with_real_state() {
        let dir = std::env::temp_dir().join(format!("link-client-sharing-ask-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let (phone_key, desk_key) =
            (crate::identity::Identity::generate().expect("key"), crate::identity::Identity::generate().expect("key"));
        let (phone_conn, desk_conn) = crate::transport::connected(&phone_key, &desk_key).await.expect("connected");
        let mut peer = Peer::new(desk_key.spki(), "desk".to_owned());
        peer.grants.browse = false;
        peer.grants.commands = false;
        peer.features = vec![SHARING.to_owned()];
        let mut store = crate::store::Store::default();
        store.upsert(peer);
        store.save(&dir.join("store.json")).expect("store");
        let phone_id = phone_key.spki().device_id();
        let id = desk_key.device_id();
        let phone = Phone::new(phone_key, dir.join("store.json"), "phone".to_owned(), None).expect("phone");
        let (client, mut actor, mut events) = client(phone, Inbox::new(dir.clone(), &dir).expect("inbox"));
        let (phone_s, desk_s, mut desk_events) = paired_session(
            phone_conn,
            desk_conn,
            phone_id,
            id.clone(),
            actor.session_events_tx.clone(),
            actor.transfers.clone(),
        )
        .await;
        actor.sessions.insert(id.clone(), phone_s);
        tokio::spawn(actor.run());

        // (a) Ask "browse" twice while off: one event; (b) ask "commands": answer false, no event, grant unchanged.
        let ask = |feature: &str| Message::SharingAsk(SharingAsk { feature: feature.to_owned() });
        desk_s.send(ask("browse")).await.expect("ask browse 1");
        desk_s.send(ask("browse")).await.expect("ask browse 2");
        desk_s.send(ask("commands")).await.expect("ask commands");
        let first = tokio::time::timeout(Duration::from_secs(5), events.recv()).await.expect("event").expect("some");
        assert!(
            matches!(first, ClientEvent::Message { from: ref f, message: Message::SharingAsk(ref a) } if *f == id && a.feature == "browse")
        );
        assert_eq!(
            next_session_msg(&mut desk_events).await,
            Message::SharingAnswer(SharingAnswer { feature: "commands".to_owned(), allowed: false })
        );
        assert!(events.try_recv().is_err(), "duplicate browse or commands emitted an event");
        let state = client.desktops().await.expect("desktops");
        assert!(!state[0].peer.grants.browse && !state[0].peer.grants.commands);

        // Answer allowed: grant on, `sharing` then `sharing-answer{allowed:true}` sent.
        client.answer_sharing(id.clone(), "browse".to_owned(), true).await.expect("answer true");
        let Message::Sharing(sharing) = next_session_msg(&mut desk_events).await else { panic!("expected sharing") };
        assert!(sharing.allows.contains(&"browse".to_owned()));
        assert_eq!(
            next_session_msg(&mut desk_events).await,
            Message::SharingAnswer(SharingAnswer { feature: "browse".to_owned(), allowed: true })
        );
        assert!(client.desktops().await.expect("desktops")[0].peer.grants.browse);

        // (c) Ask "browse" while already on: answer true at once, no event.
        desk_s.send(ask("browse")).await.expect("ask browse when on");
        assert_eq!(
            next_session_msg(&mut desk_events).await,
            Message::SharingAnswer(SharingAnswer { feature: "browse".to_owned(), allowed: true })
        );
        assert!(events.try_recv().is_err(), "ask when already on emitted an event");

        // (d) The user turns the switch on by hand while an ask waits: the desktop still gets its answer.
        client.set_sharing(id.clone(), Feature::Browse, false).await.expect("off");
        assert!(matches!(next_session_msg(&mut desk_events).await, Message::Sharing(_)));
        desk_s.send(ask("browse")).await.expect("ask browse when off again");
        let asked = tokio::time::timeout(Duration::from_secs(5), events.recv()).await.expect("event").expect("some");
        assert!(matches!(asked, ClientEvent::Message { message: Message::SharingAsk(_), .. }));
        client.set_sharing(id.clone(), Feature::Browse, true).await.expect("on by hand");
        assert!(matches!(next_session_msg(&mut desk_events).await, Message::Sharing(_)));
        assert_eq!(
            next_session_msg(&mut desk_events).await,
            Message::SharingAnswer(SharingAnswer { feature: "browse".to_owned(), allowed: true })
        );
        drop(std::fs::remove_dir_all(&dir));
    }
}
