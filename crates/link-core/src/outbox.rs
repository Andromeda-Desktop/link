//! Shares queued per peer until the peer acknowledges them. The queues are saved to disk; a live session sends the
//! oldest item, an ack removes it, and a failure keeps it for a retry or the next live session. Each item carries a
//! random id that the receiver remembers in [`Seen`], so a resend after a lost ack is applied once.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use link_proto::message::Share;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;

use crate::Error;
use crate::control::STEP_TIMEOUT;
use crate::identity::DeviceId;
use crate::session::SessionHandle;
use crate::sys;

/// How a share call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sent {
    /// The peer acknowledged it.
    Delivered,
    /// It waits in the outbox for the peer's next live session.
    Queued,
}

/// After a failed send on a session that is still live, the next try waits this long, twice as long after each failure
/// that follows, up to [`RETRY_MAX`].
const RETRY: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(5 * 60);

/// How many item ids a receiver remembers per peer.
const SEEN: usize = 256;

/// The queues as saved: per peer, oldest first, each share with its item id.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Queues(BTreeMap<DeviceId, VecDeque<Share>>);

impl Queues {
    /// A missing file is empty; a file that does not parse is logged and dropped.
    fn load(path: &Path) -> Self {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                log::warn!("{}: dropping an outbox that does not parse: {error}", path.display());
                Self::default()
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => {
                log::warn!("{}: reading the outbox: {error}", path.display());
                Self::default()
            }
        }
    }

    /// Writes atomically: a mode-0600 temporary file renamed over `path`.
    fn save(&self, path: &Path) -> Result<(), Error> {
        let tmp = path.with_extension("tmp");
        let mut file = sys::private(OpenOptions::new().write(true).create(true).truncate(true)).open(&tmp)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    fn push(&mut self, peer: &DeviceId, mut share: Share, item: u64) {
        share.item = Some(item);
        self.0.entry(peer.clone()).or_default().push_back(share);
    }

    fn front(&self, peer: &DeviceId) -> Option<&Share> {
        self.0.get(peer).and_then(VecDeque::front)
    }

    /// Drops `item` from `peer`'s queue; false when it was not queued.
    fn remove(&mut self, peer: &DeviceId, item: u64) -> bool {
        let Some(queue) = self.0.get_mut(peer) else { return false };
        let before = queue.len();
        queue.retain(|share| share.item != Some(item));
        let removed = queue.len() < before;
        if queue.is_empty() {
            self.0.remove(peer);
        }
        removed
    }
}

/// What a receiver remembers to apply each item once. Memory only: after a restart, one share resent after a lost
/// ack can be applied twice.
#[derive(Debug, Default)]
pub struct Seen(HashMap<DeviceId, VecDeque<u64>>);

impl Seen {
    /// Whether `share` from `peer` is new; a share without an item id always is.
    pub fn first(&mut self, peer: &DeviceId, share: &Share) -> bool {
        let Some(item) = share.item else { return true };
        let seen = self.0.entry(peer.clone()).or_default();
        if seen.contains(&item) {
            return false;
        }
        if seen.len() == SEEN {
            seen.pop_front();
        }
        seen.push_back(item);
        true
    }
}

/// A peer's session as the outbox sees it. `items`: the peer announced [`link_proto::message::SHARE_OUTBOX`].
enum Link {
    Down,
    Idle {
        session: SessionHandle,
        items: bool,
    },
    /// `session` is the peer's newest; `sent_on` is the stable id of the one the send runs on.
    Sending {
        session: SessionHandle,
        items: bool,
        item: u64,
        sent_on: usize,
    },
}

enum Command {
    Share { peer: DeviceId, share: Share, reply: oneshot::Sender<Result<Sent, Error>> },
    Live { peer: DeviceId, session: SessionHandle, items: bool },
    Sent { peer: DeviceId, item: u64, result: Result<(), Error> },
    Retry { peer: DeviceId },
    Forget { peer: DeviceId },
    Depths { reply: oneshot::Sender<BTreeMap<DeviceId, usize>> },
}

/// A peer's latest retry: how long it waits, and its timer, which ends with it.
struct Retry {
    wait: Duration,
    timer: AbortHandle,
}

impl Drop for Retry {
    fn drop(&mut self) {
        self.timer.abort();
    }
}

#[derive(Clone)]
pub struct Outbox(mpsc::UnboundedSender<Command>);

pub struct OutboxActor {
    path: PathBuf,
    queues: Queues,
    links: HashMap<DeviceId, Link>,
    retries: HashMap<DeviceId, Retry>,
    waiting: HashMap<u64, oneshot::Sender<Result<Sent, Error>>>,
    commands: mpsc::UnboundedReceiver<Command>,
    me: mpsc::WeakUnboundedSender<Command>,
}

/// The outbox saved at `path`; run the actor on the runtime.
pub fn outbox(path: PathBuf) -> (Outbox, OutboxActor) {
    let (tx, commands) = mpsc::unbounded_channel();
    let queues = Queues::load(&path);
    let (links, retries, waiting) = (HashMap::new(), HashMap::new(), HashMap::new());
    let actor = OutboxActor { path, queues, links, retries, waiting, commands, me: tx.downgrade() };
    (Outbox(tx), actor)
}

impl Outbox {
    /// Queues `share` for `peer`, then waits up to [`STEP_TIMEOUT`] for its ack.
    pub async fn share(&self, peer: DeviceId, share: Share) -> Result<Sent, Error> {
        share.check()?;
        let (reply, sent) = oneshot::channel();
        self.0.send(Command::Share { peer, share, reply }).map_err(|_| Error::Unexpected("the outbox stopped"))?;
        match tokio::time::timeout(STEP_TIMEOUT, sent).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) | Err(_) => Ok(Sent::Queued),
        }
    }

    /// Drops `peer`'s queue: it is no longer paired.
    pub fn forget(&self, peer: DeviceId) {
        drop(self.0.send(Command::Forget { peer }));
    }

    /// How many shares wait per peer; peers with none are left out.
    pub async fn depths(&self) -> BTreeMap<DeviceId, usize> {
        let (reply, depths) = oneshot::channel();
        drop(self.0.send(Command::Depths { reply }));
        depths.await.unwrap_or_default()
    }

    /// `session` to `peer` is live: queued shares go out on it.
    pub fn live(&self, peer: DeviceId, session: SessionHandle, items: bool) {
        drop(self.0.send(Command::Live { peer, session, items }));
    }
}

impl OutboxActor {
    pub async fn run(mut self) {
        while let Some(command) = self.commands.recv().await {
            self.on(command);
        }
    }

    fn on(&mut self, command: Command) {
        match command {
            Command::Share { peer, share, reply } => {
                let item = match random_item() {
                    Ok(item) => item,
                    Err(error) => return drop(reply.send(Err(error))),
                };
                self.queues.push(&peer, share, item);
                if let Err(error) = self.queues.save(&self.path) {
                    self.queues.remove(&peer, item);
                    return drop(reply.send(Err(error)));
                }
                log::info!("{peer}: share {item:016x} queued");
                if matches!(self.links.get(&peer), None | Some(Link::Down)) {
                    drop(reply.send(Ok(Sent::Queued)));
                } else {
                    self.waiting.insert(item, reply);
                }
                self.pump(&peer);
            }
            Command::Live { peer, session, items } => {
                self.retries.remove(&peer);
                // One send at a time: a session that comes during one gets the next once its result is in.
                if let Some(Link::Sending { session: newest, items: takes_items, .. }) = self.links.get_mut(&peer) {
                    (*newest, *takes_items) = (session, items);
                } else {
                    self.links.insert(peer.clone(), Link::Idle { session, items });
                    self.pump(&peer);
                }
            }
            Command::Sent { peer, item, result } => self.on_sent(&peer, item, result),
            Command::Retry { peer } => self.pump(&peer),
            Command::Depths { reply } => {
                drop(reply.send(self.queues.0.iter().map(|(peer, queue)| (peer.clone(), queue.len())).collect()));
            }
            Command::Forget { peer } => {
                self.links.remove(&peer);
                self.retries.remove(&peer);
                if self.queues.0.remove(&peer).is_some()
                    && let Err(error) = self.queues.save(&self.path)
                {
                    log::warn!("{peer}: saving the outbox: {error}");
                }
            }
        }
    }

    fn on_sent(&mut self, peer: &DeviceId, item: u64, result: Result<(), Error>) {
        let current = match self.links.remove(peer) {
            Some(Link::Sending { session, items, item: sending, sent_on }) if sending == item => {
                Some((session, items, sent_on))
            }
            Some(other) => {
                self.links.insert(peer.clone(), other);
                None
            }
            None => None,
        };
        match result {
            Ok(()) => {
                self.retries.remove(peer);
                if self.queues.remove(peer, item)
                    && let Err(error) = self.queues.save(&self.path)
                {
                    log::warn!("{peer}: saving the outbox: {error}");
                }
                log::info!("{peer}: share {item:016x} acknowledged");
                if let Some(reply) = self.waiting.remove(&item) {
                    drop(reply.send(Ok(Sent::Delivered)));
                }
                if let Some((session, items, _)) = current {
                    self.links.insert(peer.clone(), Link::Idle { session, items });
                }
            }
            Err(error) => {
                log::info!("{peer}: share {item:016x} not acknowledged: {error}; kept in the outbox");
                if let Some(reply) = self.waiting.remove(&item) {
                    drop(reply.send(Ok(Sent::Queued)));
                }
                if let Some((session, items, sent_on)) = current {
                    if !session.is_live() {
                        self.links.insert(peer.clone(), Link::Down);
                    } else if session.stable_id() == sent_on {
                        self.links.insert(peer.clone(), Link::Idle { session, items });
                        self.retry_later(peer.clone());
                    } else {
                        self.links.insert(peer.clone(), Link::Idle { session, items });
                        self.pump(peer);
                    }
                }
                return;
            }
        }
        self.pump(peer);
    }

    /// Sends `peer`'s oldest share when its session is idle and live.
    fn pump(&mut self, peer: &DeviceId) {
        let Some(Link::Idle { session, items }) = self.links.get(peer) else { return };
        let (session, items) = (session.clone(), *items);
        if !session.is_live() {
            self.links.insert(peer.clone(), Link::Down);
            return;
        }
        let Some(mut share) = self.queues.front(peer).cloned() else { return };
        let Some(item) = share.item else { return };
        if !items {
            share.item = None;
        }
        let sent_on = session.stable_id();
        self.links.insert(peer.clone(), Link::Sending { session: session.clone(), items, item, sent_on });
        let (me, peer) = (self.me.clone(), peer.clone());
        tokio::spawn(async move {
            let result = session.share(share).await;
            if let Some(me) = me.upgrade() {
                drop(me.send(Command::Sent { peer, item, result }));
            }
        });
    }

    fn retry_later(&mut self, peer: DeviceId) {
        let wait = self.retries.get(&peer).map_or(RETRY, |retry| (retry.wait * 2).min(RETRY_MAX));
        let (me, to) = (self.me.clone(), peer.clone());
        let timer = tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            if let Some(me) = me.upgrade() {
                drop(me.send(Command::Retry { peer: to }));
            }
        });
        self.retries.insert(peer, Retry { wait, timer: timer.abort_handle() });
    }
}

fn random_item() -> Result<u64, Error> {
    let mut bytes = [0; 8];
    SystemRandom::new().fill(&mut bytes).map_err(|_| Error::Unexpected("no randomness for an outbox item"))?;
    Ok(u64::from_be_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use link_proto::message::ShareKind;

    use super::*;

    /// A live session whose sends fail at once, since nothing runs its actor, and the far end that keeps it live.
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn live_session() -> (SessionHandle, quinn::Connection) {
        use crate::session::{HeartbeatMode, Route, session};

        let key = || crate::identity::Identity::generate().expect("key");
        let (near, far) = crate::transport::connected(&key(), &key()).await.expect("connected");
        let near = crate::wire::Connection::from(near);
        let control = crate::control::Control::open(&near, None).await.expect("control");
        let peer = key().device_id();
        let dir = std::env::temp_dir().join(format!("link-outbox-inbox-{peer}"));
        std::fs::create_dir_all(&dir).expect("dir");
        let transfers = crate::transfer::transfers(crate::inbox::Inbox::new(dir.clone(), &dir).expect("inbox")).0;
        std::fs::remove_dir_all(&dir).expect("dir removed");
        let route =
            Route { peer, events: mpsc::channel(1).0, transfers, heartbeat: HeartbeatMode::TransportOnly, path: None };
        (session(near, control, link_proto::session::Role::Phone, route).0, far)
    }

    /// The items of the sends that started since the last call; their results arrive as soon as they run.
    async fn started(actor: &mut OutboxActor) -> Vec<u64> {
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        std::iter::from_fn(|| actor.commands.try_recv().ok())
            .filter_map(|command| match command {
                Command::Sent { item, .. } => Some(item),
                _ => None,
            })
            .collect()
    }

    /// Random shares, new sessions, retries and send results in any order: one send runs at a time, and once every
    /// send succeeds each share was delivered once, in order.
    #[tokio::test]
    async fn a_new_session_never_starts_a_second_send() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move |bound: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % bound
        };
        let peer = DeviceId::from_fingerprint(&[9; 32]);
        let sessions = [live_session().await, live_session().await, live_session().await];
        let path = std::env::temp_dir().join(format!("link-outbox-race-{}.json", std::process::id()));
        for _ in 0..200 {
            drop(fs::remove_file(&path));
            let (_outbox, mut actor) = outbox(path.clone());
            let (mut in_flight, mut queued, mut delivered) = (Vec::new(), Vec::new(), Vec::new());
            for _ in 0..40 {
                match next(4) {
                    0 => {
                        let share = Share { kind: ShareKind::Text, text: "text".to_owned(), item: None };
                        actor.on(Command::Share { peer: peer.clone(), share, reply: oneshot::channel().0 });
                        queued.push(actor.queues.0[&peer].back().and_then(|share| share.item));
                    }
                    1 => {
                        let session = &sessions[usize::try_from(next(3)).unwrap_or(0)].0;
                        actor.on(Command::Live { peer: peer.clone(), session: session.clone(), items: true });
                    }
                    2 => {
                        let Some(item) = in_flight.pop() else { continue };
                        let ok = next(2) == 0;
                        if ok {
                            delivered.push(Some(item));
                        }
                        let result = if ok { Ok(()) } else { Err(Error::Timeout) };
                        actor.on(Command::Sent { peer: peer.clone(), item, result });
                    }
                    _ => actor.on(Command::Retry { peer: peer.clone() }),
                }
                in_flight.extend(started(&mut actor).await);
                assert!(in_flight.len() <= 1, "two sends in flight: {in_flight:?}");
            }
            actor.on(Command::Live { peer: peer.clone(), session: sessions[0].0.clone(), items: true });
            in_flight.extend(started(&mut actor).await);
            while let Some(item) = in_flight.pop() {
                delivered.push(Some(item));
                actor.on(Command::Sent { peer: peer.clone(), item, result: Ok(()) });
                in_flight.extend(started(&mut actor).await);
                assert!(in_flight.len() <= 1, "two sends in flight: {in_flight:?}");
            }
            assert_eq!(delivered, queued);
        }
        drop(fs::remove_file(&path));
    }

    #[tokio::test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn a_failing_send_waits_longer_each_time_until_the_link_comes_up() {
        let peer = DeviceId::from_fingerprint(&[11; 32]);
        let (session, _far) = live_session().await;
        let path = std::env::temp_dir().join(format!("link-outbox-retry-{}.json", std::process::id()));
        drop(fs::remove_file(&path));
        let (_outbox, mut actor) = outbox(path.clone());
        tokio::time::pause();
        let share = Share { kind: ShareKind::Text, text: "text".to_owned(), item: None };
        actor.on(Command::Share { peer: peer.clone(), share, reply: oneshot::channel().0 });
        let live = || Command::Live { peer: peer.clone(), session: session.clone(), items: true };
        actor.on(live());
        for seconds in [5, 10, 20, 40] {
            let failed = actor.commands.recv().await.expect("the send's result");
            actor.on(failed);
            let from = tokio::time::Instant::now();
            let retry = actor.commands.recv().await.expect("the retry");
            assert!(matches!(retry, Command::Retry { .. }));
            assert_eq!(from.elapsed().as_secs(), seconds);
            actor.on(retry);
        }
        // Up to the cap, without waiting the timers out.
        for _ in 0..8 {
            let failed = actor.commands.recv().await.expect("the send's result");
            actor.on(failed);
            actor.on(Command::Retry { peer: peer.clone() });
        }
        assert_eq!(actor.retries[&peer].wait, RETRY_MAX);
        actor.on(live());
        let failed = actor.commands.recv().await.expect("the send's result");
        actor.on(failed);
        assert_eq!(actor.retries[&peer].wait, RETRY, "the link came up again");
        drop(fs::remove_file(&path));
    }

    /// Random queue, send, ack-loss and restart sequences, as the actor drives them: once every send succeeds, the
    /// receiver has applied each queued share exactly once, in queue order, and the queue is empty.
    #[test]
    fn random_sends_apply_each_share_once() {
        let mut seed = 0x6a09_e667_f3bc_c908_u64;
        let mut next = move |bound: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % bound
        };
        let peer = DeviceId::from_fingerprint(&[7; 32]);
        let path = std::env::temp_dir().join(format!("link-outbox-test-{}.json", std::process::id()));
        for _ in 0..500 {
            let mut queues = Queues::default();
            let (mut receiver, mut applied, mut made) = (Seen::default(), Vec::new(), Vec::new());
            let mut item = 0;
            for _ in 0..40 {
                match next(6) {
                    0 | 1 => {
                        item += 1;
                        queues.push(&peer, Share { kind: ShareKind::Text, text: format!("{item}"), item: None }, item);
                        made.push(item);
                    }
                    2 => {
                        queues.save(&path).unwrap_or_else(|error| panic!("{error}"));
                        queues = Queues::load(&path);
                    }
                    outcome => {
                        let Some(share) = queues.front(&peer).cloned() else { continue };
                        // 3: lost on the way; 4: applied but the ack is lost; 5: applied and acked.
                        if outcome >= 4 && receiver.first(&peer, &share) {
                            applied.push(share.item);
                        }
                        if outcome == 5 {
                            queues.remove(&peer, share.item.unwrap_or_default());
                        }
                    }
                }
            }
            while let Some(share) = queues.front(&peer).cloned() {
                if receiver.first(&peer, &share) {
                    applied.push(share.item);
                }
                queues.remove(&peer, share.item.unwrap_or_default());
            }
            assert_eq!(applied, made.into_iter().map(Some).collect::<Vec<_>>());
            assert_eq!(queues, Queues::default());
        }
        drop(fs::remove_file(&path));
    }
}
