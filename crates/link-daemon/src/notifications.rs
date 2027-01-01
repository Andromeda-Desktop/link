//! The phone notifications on show, per device, kept on disk so that neither a reconnect nor a restart shows one again.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use link_core::identity::DeviceId;
use link_core::proto::message::{MAX_SNAPSHOT, NotificationDigest, NotificationPosted};

pub struct Mirror {
    /// One `<device id>.json` per device: its notifications, oldest first.
    dir: PathBuf,
    live: HashMap<DeviceId, Vec<NotificationPosted>>,
}

impl Mirror {
    /// Loads what earlier runs left in `dir`; a file it cannot read counts as empty.
    pub fn load(dir: PathBuf) -> Self {
        let mut live = HashMap::new();
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|stem| DeviceId::parse(&stem.to_string_lossy()).ok()) else {
                continue;
            };
            match fs::read(&path).map_err(anyhow::Error::from).and_then(|bytes| Ok(serde_json::from_slice(&bytes)?)) {
                Ok(shown) => drop(live.insert(id, shown)),
                Err(error) => log::warn!("reading {}: {error}", path.display()),
            }
        }
        Self { dir, live }
    }

    /// None for an identical re-post; else whether the desktop alerts: without `alert_once`, for a new one or a changed
    /// title or text. Keeps the newest [`MAX_SNAPSHOT`]; [`Mirror::trim`] drops the rest.
    pub fn post(&mut self, device: &DeviceId, posted: &NotificationPosted) -> Option<bool> {
        let live = self.live.entry(device.clone()).or_default();
        let alert = match live.iter().position(|shown| shown.id == posted.id) {
            Some(index) if live[index].digest() == posted.digest() => return None,
            Some(index) => {
                let old = live.remove(index);
                !posted.alert_once && (old.title != posted.title || old.text != posted.text)
            }
            None => !posted.alert_once,
        };
        live.push(posted.clone());
        self.save(device);
        Some(alert)
    }

    /// Every notification on show, a device's oldest first.
    pub fn live(&self) -> Vec<(DeviceId, NotificationPosted)> {
        self.live.iter().flat_map(|(id, live)| live.iter().map(move |shown| (id.clone(), shown.clone()))).collect()
    }

    /// Device id to its number on show, sorted.
    pub fn counts(&self) -> Vec<(String, u32)> {
        let mut counts: Vec<_> = self
            .live
            .iter()
            .filter(|(_, live)| !live.is_empty())
            .map(|(id, live)| (id.to_string(), u32::try_from(live.len()).unwrap_or(u32::MAX)))
            .collect();
        counts.sort();
        counts
    }

    /// Drops the oldest of `device` past [`MAX_SNAPSHOT`], as a snapshot lists no more, and returns their ids.
    pub fn trim(&mut self, device: &DeviceId) -> Vec<String> {
        let Some(live) = self.live.get_mut(device) else { return Vec::new() };
        let over = live.len().saturating_sub(MAX_SNAPSHOT);
        let dropped: Vec<String> = live.drain(..over).map(|shown| shown.id).collect();
        if !dropped.is_empty() {
            self.save(device);
        }
        dropped
    }

    /// Whether `id` was on show.
    pub fn remove(&mut self, device: &DeviceId, id: &str) -> bool {
        let Some(live) = self.live.get_mut(device) else { return false };
        let before = live.len();
        live.retain(|shown| shown.id != id);
        let removed = live.len() != before;
        if removed {
            self.save(device);
        }
        removed
    }

    /// Removes what the phone no longer shows and returns those ids, then the ids to pull: new or changed ones.
    pub fn snapshot(&mut self, device: &DeviceId, digests: &[NotificationDigest]) -> (Vec<String>, Vec<String>) {
        let live = self.live.entry(device.clone()).or_default();
        let (kept, gone): (Vec<_>, Vec<_>) =
            live.drain(..).partition(|shown| digests.iter().any(|digest| digest.id == shown.id));
        *live = kept;
        let pull = digests
            .iter()
            .filter(|digest| !live.iter().any(|shown| shown.id == digest.id && shown.digest() == digest.hash))
            .map(|digest| digest.id.clone())
            .collect();
        let gone: Vec<String> = gone.into_iter().map(|shown| shown.id).collect();
        if !gone.is_empty() {
            self.save(device);
        }
        (gone, pull)
    }

    /// Drops every notification of `device` and returns their ids.
    pub fn forget(&mut self, device: &DeviceId) -> Vec<String> {
        if let Err(error) = fs::remove_file(self.path(device))
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("removing {}: {error}", self.path(device).display());
        }
        self.live.remove(device).unwrap_or_default().into_iter().map(|shown| shown.id).collect()
    }

    fn path(&self, device: &DeviceId) -> PathBuf {
        self.dir.join(format!("{device}.json"))
    }

    fn save(&self, device: &DeviceId) {
        let path = self.path(device);
        let tmp = path.with_extension("tmp");
        let shown = self.live.get(device).map(Vec::as_slice).unwrap_or_default();
        let written = fs::create_dir_all(&self.dir)
            .and_then(|()| {
                let mut file =
                    link_core::sys::private(OpenOptions::new().write(true).create(true).truncate(true)).open(&tmp)?;
                file.write_all(&serde_json::to_vec(shown)?)?;
                file.sync_all()
            })
            .and_then(|()| fs::rename(&tmp, &path));
        if let Err(error) = written {
            log::error!("saving {}: {error}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn posted(id: &str, alert_once: bool) -> NotificationPosted {
        NotificationPosted {
            id: id.to_owned(),
            app: "Messages".to_owned(),
            title: "Ann".to_owned(),
            text: id.to_owned(),
            icon: None,
            actions: Vec::new(),
            alert_once,
            replies: Vec::new(),
            category: String::new(),
        }
    }

    #[test]
    fn keeps_the_newest_and_a_new_alert_once_post_is_quiet() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!("link-mirror-{}", std::process::id()));
        let device = DeviceId::parse("c07199387069c952a0a7f44df4100ef2")?;
        let mut mirror = Mirror::load(dir.clone());
        for n in 0..=MAX_SNAPSHOT {
            assert_eq!(mirror.post(&device, &posted(&n.to_string(), false)), Some(true));
        }
        assert_eq!(mirror.trim(&device), vec!["0".to_owned()]);
        assert_eq!(mirror.post(&device, &posted("resynced", true)), Some(false));
        assert_eq!(mirror.trim(&device), vec!["1".to_owned()]);
        let live: Vec<String> = mirror.live().into_iter().map(|(_, shown)| shown.id).collect();
        assert_eq!((live.first().map(String::as_str), live.len()), (Some("2"), MAX_SNAPSHOT));
        assert_eq!(live.last().map(String::as_str), Some("resynced"));
        assert_eq!(Mirror::load(dir.clone()).live[&device].len(), MAX_SNAPSHOT);
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
