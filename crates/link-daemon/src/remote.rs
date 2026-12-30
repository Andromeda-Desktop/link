//! Remote control, the desktop's screen on a phone: the pump from `link-session`'s socket of access units, in the
//! mirror stream's framing, into a `mirror-data` stream to the phone. A switch to another source replaces the pump; the
//! socket's end ends only the stream, and `StopRemoteControl` or the session leaving ends remote control.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use link_core::identity::DeviceId;
use link_core::mirror::{MirrorSender, Unit};
use link_core::proto::message::{MAX_MIRROR_UNIT, MIRROR_CONFIG, MIRROR_KEYFRAME};
use tokio::io::AsyncReadExt as _;
use tokio::task::{AbortHandle, JoinSet};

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
            if let Err(error) = pump(socket, &sender).await {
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
            if let Err(error) = pump(socket, &sender).await {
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

async fn pump(mut socket: crate::local::Stream, sender: &MirrorSender) -> anyhow::Result<()> {
    let mut header = [0; 13];
    let mut configured = false;
    loop {
        match socket.read_exact(&mut header).await {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error.into()),
        }
        let [a, b, c, d, pts @ .., mut flags] = header;
        let len = u32::from_be_bytes([a, b, c, d]) as usize;
        anyhow::ensure!(len <= MAX_MIRROR_UNIT, "an access unit over 4 MiB");
        let mut data = vec![0; len];
        socket.read_exact(&mut data).await?;
        // A keyframe opens a video stream, which its parameter sets must open instead: the decoder needs them first.
        if flags & MIRROR_CONFIG != 0 {
            flags |= MIRROR_KEYFRAME;
            configured = true;
        } else if flags & MIRROR_KEYFRAME != 0 && std::mem::take(&mut configured) {
            flags &= !MIRROR_KEYFRAME;
        }
        sender.send(&Unit { pts_us: u64::from_be_bytes(pts), flags, data }).await?;
    }
    Ok(())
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
}
