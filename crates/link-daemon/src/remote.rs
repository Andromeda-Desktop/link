//! Remote control, the desktop's screen on a phone: the pump from `link-session`'s socket of access units, in the
//! mirror stream's framing, into a `mirror-data` stream to the phone. A switch to another source replaces the pump; the
//! socket's end ends only the stream, and `StopRemoteControl` or the session leaving ends remote control.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use link_core::identity::DeviceId;
use link_core::mirror::{MirrorSender, Unit};
use link_core::proto::message::{MAX_MIRROR_UNIT, MIRROR_AUDIO, MIRROR_CONFIG, MIRROR_KEYFRAME};
use tokio::io::AsyncReadExt as _;
use tokio::sync::Notify;
use tokio::task::{AbortHandle, JoinSet};

/// Non-keyframe units queued between the local socket reader and the QUIC sender; a newer keyframe evicts them only
/// when the link is actually behind, keeping healthy links completely drop-free.
const VIDEO_QUEUE: usize = 8;
/// Queued frames at or above this when a new keyframe arrives mean the previous GOP is backed up.
const PREEMPT_QUEUE: usize = 3;
/// An in-flight video write blocked at least this long when a new keyframe arrives is stalled and gets reset.
const PREEMPT_STALL: Duration = Duration::from_millis(150);

#[derive(Default)]
pub struct Remotes {
    /// Each phone's pump and its generation.
    running: HashMap<DeviceId, (u64, AbortHandle)>,
    /// A pump may have ended just before the phone's next one replaced it, so each returns its generation too.
    pumps: JoinSet<(DeviceId, u64)>,
    generation: u64,
    /// Each phone's sender, and the pump of the sound that has a socket of its own.
    sounds: HashMap<DeviceId, (Weak<MirrorSender>, Option<AbortHandle>)>,
}

impl Remotes {
    pub fn active(&self) -> bool {
        !self.running.is_empty()
    }

    pub fn running(&self, id: &DeviceId) -> bool {
        self.running.contains_key(id)
    }

    /// Stops every phone's pump and returns the phones.
    pub fn stop_all(&mut self) -> Vec<DeviceId> {
        let ids: Vec<DeviceId> = self.running.keys().cloned().collect();
        for id in &ids {
            self.stop(id);
        }
        ids
    }

    /// Pumps `socket` into `sender`, after ending the phone's previous stream.
    pub fn serve(&mut self, id: DeviceId, socket: crate::local::Stream, sender: MirrorSender) {
        let phone = id.clone();
        let sender = Arc::new(sender);
        let sound = Arc::downgrade(&sender);
        self.start(id.clone(), async move {
            if let Err(error) = pump_video(socket, &sender).await {
                log::info!("{phone}: the stream to the phone ended: {error}");
            }
            sender.finish().await;
        });
        self.sounds.insert(id, (sound, None));
    }

    /// Pumps `socket`'s sound beside the phone's running stream, so a picture that waits for a slow link does not hold
    /// it; false when none runs.
    pub fn serve_sound(&mut self, id: &DeviceId, socket: crate::local::Stream) -> bool {
        let Some((sender, pump_task)) = self.sounds.get_mut(id) else { return false };
        let Some(sender) = sender.upgrade() else { return false };
        let phone = id.clone();
        let task = tokio::spawn(async move {
            if let Err(error) = pump_direct(socket, &sender).await {
                log::debug!("{phone}: the sound to the phone ended: {error}");
            }
        });
        if let Some(old) = pump_task.replace(task.abort_handle()) {
            old.abort();
        }
        true
    }

    fn start(&mut self, id: DeviceId, pump: impl Future<Output = ()> + Send + 'static) {
        self.stop(&id);
        self.generation += 1;
        let generation = self.generation;
        let pumped = id.clone();
        let task = self.pumps.spawn(async move {
            pump.await;
            (pumped, generation)
        });
        self.running.insert(id, (generation, task));
    }

    pub fn stop(&mut self, id: &DeviceId) {
        if let Some((_, pump)) = self.running.remove(id) {
            pump.abort();
        }
        if let Some((_, Some(sound))) = self.sounds.remove(id) {
            sound.abort();
        }
    }

    /// Reaps the next pump to end by itself, with its phone, which still counts as running until stopped. One that a
    /// newer pump replaced is reaped without a word.
    pub async fn ended(&mut self) -> Option<DeviceId> {
        loop {
            match self.pumps.join_next().await? {
                Ok((id, generation)) => {
                    if self.running.get(&id).is_some_and(|(running, _)| *running == generation) {
                        return Some(id);
                    }
                }
                Err(join) if join.is_cancelled() => {}
                Err(join) => log::warn!("remote control pump: {join}"),
            }
        }
    }
}

#[derive(Default)]
struct QueueState {
    units: VecDeque<Unit>,
    sending_since: Option<Instant>,
    closed: bool,
}

/// Reads units from `socket` concurrently with QUIC writes so a fresh keyframe (or its parameter sets) immediately
/// drops any queued stale frames of a backed-up GOP and resets a stalled QUIC stream via [`MirrorSender::preempt_gop`],
/// while letting healthy links deliver every frame without drops.
async fn pump_video(socket: crate::local::Stream, sender: &MirrorSender) -> anyhow::Result<()> {
    let queue = Arc::new(Mutex::new(QueueState::default()));
    let ready = Arc::new(Notify::new());
    let space = Arc::new(Notify::new());

    let read_loop = async {
        let mut socket = socket;
        let mut configured = false;
        while let Some(mut unit) = read_unit(&mut socket).await? {
            if unit.flags & MIRROR_CONFIG != 0 {
                crate::low_delay::rewrite(&mut unit.data);
                unit.flags |= MIRROR_KEYFRAME;
                configured = true;
            } else if unit.flags & MIRROR_KEYFRAME != 0 && std::mem::take(&mut configured) {
                unit.flags &= !MIRROR_KEYFRAME;
            }
            let keyframe = unit.flags & MIRROR_KEYFRAME != 0 && unit.flags & MIRROR_AUDIO == 0;
            let mut pending = Some(unit);
            while let Some(next_unit) = pending.take() {
                let outcome = {
                    let mut state = queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    let stalled = state.units.len() >= PREEMPT_QUEUE
                        || state.sending_since.is_some_and(|at| at.elapsed() >= PREEMPT_STALL);
                    if keyframe && stalled {
                        state.units.retain(|queued| queued.flags & MIRROR_AUDIO != 0);
                        state.units.push_back(next_unit);
                        Some(true)
                    } else if state.units.len() < VIDEO_QUEUE {
                        state.units.push_back(next_unit);
                        Some(false)
                    } else {
                        pending = Some(next_unit);
                        None
                    }
                };
                match outcome {
                    Some(preempt) => {
                        if preempt {
                            sender.preempt_gop();
                        }
                        ready.notify_one();
                    }
                    None => space.notified().await,
                }
            }
        }
        queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner).closed = true;
        ready.notify_one();
        anyhow::Ok(())
    };

    let write_loop = async {
        loop {
            let next = {
                let mut state = queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                match state.units.pop_front() {
                    Some(unit) => {
                        state.sending_since = Some(Instant::now());
                        space.notify_one();
                        Some(unit)
                    }
                    None if state.closed => return Ok(()),
                    None => {
                        state.sending_since = None;
                        None
                    }
                }
            };
            let Some(unit) = next else {
                ready.notified().await;
                continue;
            };
            sender.send(&unit).await?;
            queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner).sending_since = None;
        }
    };

    // An error of either side ends both; the socket's end lets the queued units go out first.
    tokio::try_join!(read_loop, write_loop)?;
    Ok(())
}

async fn pump_direct(mut socket: crate::local::Stream, sender: &MirrorSender) -> anyhow::Result<()> {
    while let Some(unit) = read_unit(&mut socket).await? {
        sender.send(&unit).await?;
    }
    Ok(())
}

async fn read_unit(socket: &mut crate::local::Stream) -> anyhow::Result<Option<Unit>> {
    let mut header = [0; 13];
    match socket.read_exact(&mut header).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let [a, b, c, d, pts @ .., flags] = header;
    let len = u32::from_be_bytes([a, b, c, d]) as usize;
    anyhow::ensure!(len <= MAX_MIRROR_UNIT, "an access unit over 4 MiB");
    let mut data = vec![0; len];
    socket.read_exact(&mut data).await?;
    Ok(Some(Unit { pts_us: u64::from_be_bytes(pts), flags, data }))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn a_pump_that_ended_before_its_replacement_does_not_count_as_the_new_one() -> anyhow::Result<()> {
        let id = link_core::identity::Identity::generate()?.device_id();
        let mut speakers = Remotes::default();
        speakers.start(id.clone(), async {});
        // The pump is done, but nobody reaped it yet.
        tokio::time::sleep(Duration::from_millis(20)).await;
        speakers.start(id.clone(), std::future::pending());
        assert!(tokio::time::timeout(Duration::from_millis(100), speakers.ended()).await.is_err());
        assert!(speakers.running(&id));

        speakers.start(id.clone(), async {});
        assert_eq!(speakers.ended().await, Some(id));
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_broken_unit_from_the_session_ends_the_pump() -> anyhow::Result<()> {
        use tokio::io::AsyncWriteExt as _;

        let rig = crate::hub::testing::Rig::new("remote-broken-unit");
        let (session, _hello, _phone) = rig.session().await;
        let sender = MirrorSender::open(&session, link_core::mirror::VideoKind::Mirror, 16, 16, None, true).await?;
        let (ours, mut theirs) = tokio::net::UnixStream::pair()?;
        let mut remotes = Remotes::default();
        remotes.serve(rig.id.clone(), ours, sender);
        // A length over the limit; the socket stays open.
        theirs.write_all(&[0xff; 13]).await?;
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), remotes.ended()).await?, Some(rig.id.clone()));
        Ok(())
    }

    #[test]
    fn active_tracks_running_pumps() -> anyhow::Result<()> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        rt.block_on(async {
            let id = link_core::identity::Identity::generate()?.device_id();
            let mut remotes = Remotes::default();
            assert!(!remotes.active());
            remotes.start(id.clone(), std::future::pending());
            assert!(remotes.active());
            remotes.stop(&id);
            assert!(!remotes.active());
            Ok(())
        })
    }
}
