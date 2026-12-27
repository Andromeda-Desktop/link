//! What this program has on show in the notification server, kept on disk so that its next run takes it over.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const FILE: &str = "notifications.json";

/// A phone notification the user was shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub device: String,
    pub id: String,
    /// Of what it said, so that a change made while this program or the notification server was away still shows.
    pub digest: u64,
    /// Its id in the notification server, 0 when it is no longer on show there.
    pub shown: u32,
}

/// Each `u32` is an id in the notification server, 0 for none.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shown {
    /// The notification server the ids are of: the bus's GUID and the server's unique name on it.
    pub server: Option<String>,
    /// In the order they were shown.
    pub seen: Vec<Seen>,
    /// Per phone, the ids behind its "N more" summary, and that summary.
    pub folded: HashMap<String, (Vec<String>, u32)>,
    /// Phones whose notification access is off, and the notice saying so.
    pub access_off: HashMap<String, u32>,
    /// The count of the posts held while locked.
    pub count: u32,
}

impl Shown {
    /// What `server` still shows of this: another server's ids mean nothing to it.
    pub fn on(mut self, server: Option<&str>) -> Self {
        if server.is_none() || self.server.as_deref() != server {
            self.seen.iter_mut().for_each(|seen| seen.shown = 0);
            self.folded.values_mut().for_each(|(_, summary)| *summary = 0);
            self.access_off.clear();
            self.count = 0;
        }
        self
    }
}

/// The file of an earlier run, or None without one.
pub async fn load(dir: &Path) -> Option<Shown> {
    let bytes = tokio::fs::read(dir.join(FILE)).await.ok()?;
    serde_json::from_slice(&bytes).inspect_err(|error| log::warn!("reading {FILE}: {error}")).ok()
}

pub async fn save(dir: &Path, shown: &Shown) -> std::io::Result<()> {
    tokio::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).await?;
    let tmp = dir.join(FILE).with_extension("tmp");
    tokio::fs::write(&tmp, serde_json::to_vec(shown)?).await?;
    tokio::fs::rename(tmp, dir.join(FILE)).await
}

/// `$XDG_STATE_HOME/andromeda-link-session`, else under `~/.local/state`.
pub fn dir() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from);
    let home = || std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state"));
    Some(state.or_else(home)?.join("andromeda-link-session"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown() -> Shown {
        Shown {
            server: Some("guid :1.5".to_owned()),
            seen: vec![Seen { device: "phone".to_owned(), id: "chat".to_owned(), digest: u64::MAX, shown: 7 }],
            folded: HashMap::from([("phone".to_owned(), (vec!["old".to_owned()], 8))]),
            access_off: HashMap::from([("other".to_owned(), 9)]),
            count: 10,
        }
    }

    #[tokio::test]
    async fn the_next_run_reads_what_was_shown() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!("link-shown-{}", std::process::id()));
        assert_eq!(load(&dir).await, None);
        save(&dir, &shown()).await?;
        assert_eq!(load(&dir).await, Some(shown()));
        tokio::fs::remove_dir_all(dir).await?;
        Ok(())
    }

    #[test]
    fn a_restarted_server_loses_the_ids_but_not_what_was_seen() {
        assert_eq!(shown().on(Some("guid :1.5")), shown());
        for server in [Some("guid :1.9"), None] {
            let kept = shown().on(server);
            assert_eq!((kept.seen[0].id.as_str(), kept.seen[0].digest, kept.seen[0].shown), ("chat", u64::MAX, 0));
            assert_eq!(kept.folded["phone"], (vec!["old".to_owned()], 0));
            assert_eq!((kept.access_off.len(), kept.count), (0, 0));
        }
    }
}
