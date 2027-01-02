//! The device store, `devices.json`: paired peers, their last-known addresses, and the desktop's QUIC port.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::SocketAddr;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};

use link_proto::message::{Hotspot, Message};

use crate::Error;
use crate::identity::{DeviceId, Spki};
use crate::sys;

const MAX_ADDRESSES: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub id: DeviceId,
    pub name: String,
    key: String,
    /// Most recent success first.
    #[serde(default)]
    pub addresses: Vec<SocketAddr>,
    /// Unix seconds.
    #[serde(default)]
    pub last_seen: u64,
    /// Accept this device's file offers without asking; a desktop-side setting.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_accept: bool,
    /// What this device may do with the other: on a desktop, what the phone may send it; on a phone, what it shares
    /// with that desktop. Named `sharing` in phone stores from before files and clipboard.
    #[serde(default, alias = "sharing")]
    pub grants: Grants,
    /// The desktop's Bluetooth adapter, from its hello; the phone dials it when no IP path answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bluetooth: Option<String>,
    /// The desktop's relay spec (`host:port#fingerprint`), from its hello; the phone dials through it when no IP or
    /// Bluetooth path answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<String>,
    /// The desktop's public address as its relay sees it; dialled only after a punch through the relay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<SocketAddr>,
    /// The desktop's hello listed `feature:bt-pairing`: it confirms a Bluetooth pairing by the code the phone reports.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bt_pairing: bool,
    /// The `feature:` entries of the desktop's last hello.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
    /// The user disconnected this phone on the desktop: no session is admitted until Connect. A desktop-side setting.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
    /// The Wi-Fi Direct group this phone forms for that desktop, the same each time, so the desktop knows it again. A
    /// phone-side setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<Hotspot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feature {
    Clipboard,
    Files,
    Notifications,
    Media,
    Ring,
    Calls,
    /// The desktop may list and read the phone's shared storage; a phone-side switch, off after pairing.
    Browse,
    /// The desktop may ask to mirror the phone's screen and send it input; a phone-side switch, off after pairing.
    Screen,
    /// The desktop may read the phone's contacts and text messages and send texts; a phone-side switch, off after
    /// pairing.
    Messages,
    /// The phone may move the desktop's pointer and type; a desktop-side switch, off after pairing.
    Input,
    /// The phone may run the commands the desktop lists.
    Commands,
    /// "Control system": the phone may set the desktop's volume, brightness, lock, and the rest, and the desktop the
    /// phone's media volume, ringer, and Do Not Disturb; a desktop-side switch, off after pairing.
    System,
    /// Do Not Disturb follows the other side's both ways; a desktop-side switch, off after pairing.
    DndSync,
    /// The desktop joins the phone's Wi-Fi Direct group or hotspot without asking, even when that leaves its own Wi-Fi;
    /// a desktop-side switch, off after pairing.
    Nearby,
    /// The desktop may play sound on the phone's speaker; a phone-side switch, on after pairing.
    Speaker,
    /// The desktop may ask for the phone's microphone; a phone-side switch, off after pairing.
    Mic,
    /// The desktop may ask for the phone's camera as a webcam; a phone-side switch, off after pairing.
    Webcam,
    /// The desktop may see which apps the phone has and copy them; a phone-side switch, off after pairing.
    Apps,
    /// The phone may view, type in, open and close Andromeda Terminal sessions; a desktop-side switch, off after
    /// pairing.
    Terminal,
}

/// One switch per feature and paired device, all on after pairing but `screen`, `messages`, `input`,
/// `system`, `dnd_sync`, `nearby`, `mic`, `webcam`, `apps`, and `terminal`. A store from before a feature gets its value after pairing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[expect(clippy::struct_excessive_bools, reason = "one independent switch per feature")]
pub struct Grants {
    pub clipboard: bool,
    pub files: bool,
    pub notifications: bool,
    pub media: bool,
    pub ring: bool,
    pub calls: bool,
    pub browse: bool,
    pub screen: bool,
    pub messages: bool,
    pub input: bool,
    pub commands: bool,
    pub system: bool,
    pub dnd_sync: bool,
    pub nearby: bool,
    pub speaker: bool,
    pub mic: bool,
    pub webcam: bool,
    pub apps: bool,
    pub terminal: bool,
}

impl Default for Grants {
    fn default() -> Self {
        Self {
            clipboard: true,
            files: true,
            notifications: true,
            media: true,
            ring: true,
            calls: true,
            browse: true,
            screen: false,
            messages: false,
            input: false,
            commands: true,
            system: false,
            dnd_sync: false,
            nearby: false,
            speaker: true,
            mic: false,
            webcam: false,
            apps: false,
            terminal: false,
        }
    }
}

impl Feature {
    pub const ALL: [Self; 19] = [
        Self::Clipboard,
        Self::Files,
        Self::Notifications,
        Self::Media,
        Self::Ring,
        Self::Calls,
        Self::Browse,
        Self::Screen,
        Self::Messages,
        Self::Input,
        Self::Commands,
        Self::System,
        Self::DndSync,
        Self::Nearby,
        Self::Speaker,
        Self::Mic,
        Self::Webcam,
        Self::Apps,
        Self::Terminal,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clipboard => "clipboard",
            Self::Files => "files",
            Self::Notifications => "notifications",
            Self::Media => "media",
            Self::Ring => "ring",
            Self::Calls => "calls",
            Self::Browse => "browse",
            Self::Screen => "screen",
            Self::Messages => "messages",
            Self::Input => "input",
            Self::Commands => "commands",
            Self::System => "system",
            Self::DndSync => "dnd-sync",
            Self::Nearby => "nearby",
            Self::Speaker => "speaker",
            Self::Mic => "mic",
            Self::Webcam => "webcam",
            Self::Apps => "apps",
            Self::Terminal => "terminal",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|feature| feature.as_str() == name)
    }
}

/// The feature a phone must share before it obeys `message` from a desktop: its browse, messages and calls requests
/// (client.rs dispatches them to notify.rs, which checks these), else [`feature_of`]. Desktops refuse by it before
/// sending.
pub fn phone_requires(message: &Message) -> Option<Feature> {
    match message {
        Message::PhotosRecent(_) | Message::PhotoRequest(_) => Some(Feature::Browse),
        message if let Some(path) = crate::browse::request_path(message) => Some(crate::browse::path_feature(path)),
        Message::ContactsList(_) | Message::TextsList(_) | Message::TextPartThumb(_) | Message::TextSend(_) => {
            Some(Feature::Messages)
        }
        Message::CallsList(_) | Message::Dial(_) => Some(Feature::Calls),
        _ => feature_of(message),
    }
}

/// The grant that governs a message; `None` for the ones every paired device may send.
pub fn feature_of(message: &Message) -> Option<Feature> {
    match message {
        Message::NotificationPosted(_)
        | Message::NotificationRemoved(_)
        | Message::NotificationAction(_)
        | Message::NotificationDismiss(_)
        | Message::NotificationSnapshot(_)
        | Message::NotificationPull(_) => Some(Feature::Notifications),
        Message::MediaPlayer(_) | Message::MediaGone(_) | Message::MediaCommand(_) => Some(Feature::Media),
        Message::Ring(_) | Message::Ringing(_) => Some(Feature::Ring),
        Message::Call(_) | Message::CallAction(_) => Some(Feature::Calls),
        Message::ClipOffer(_) | Message::ClipPull(_) | Message::ClipData(_) => Some(Feature::Clipboard),
        Message::Offer(_)
        | Message::HotspotRequest
        | Message::Hotspot(_)
        | Message::HotspotJoined(_)
        | Message::HotspotEnd(_)
        | Message::WifiDirectReady(_)
        | Message::WifiDirect(_)
        | Message::FsWrite(_)
        | Message::FsDelete(_) => Some(Feature::Files),
        Message::MirrorRequest(_)
        | Message::MirrorStarted(_)
        | Message::ScreenShape(_)
        | Message::MirrorStop(_)
        | Message::MirrorInput(_)
        | Message::MirrorKeyframe
        | Message::MirrorLag(_)
        | Message::MirrorPause(_)
        | Message::SoundRequest
        | Message::SoundStop
        | Message::SoundData => Some(Feature::Screen),
        Message::RemoteInput(_)
        | Message::RemoteRequest(_)
        | Message::RemoteStarted(_)
        | Message::RemoteStop(_)
        | Message::Presenting(_) => Some(Feature::Input),
        Message::Commands(_) | Message::RunCommand(_) => Some(Feature::Commands),
        Message::SystemCommand(_) | Message::SystemResult(_) => Some(Feature::System),
        Message::SpeakerData => Some(Feature::Speaker),
        Message::MicRequest | Message::MicStop | Message::MicData => Some(Feature::Mic),
        Message::CameraRequest(_)
        | Message::CameraStarted(_)
        | Message::CameraStop(_)
        | Message::CameraKeyframe
        | Message::CameraSwitch
        | Message::CameraData(_) => Some(Feature::Webcam),
        Message::TermUp(_) | Message::TermStream(_) | Message::TermClosed(_) => Some(Feature::Terminal),
        _ => None,
    }
}

impl Grants {
    /// The wire `sharing` list: the names of every feature these grants allow.
    pub fn sharing(self) -> Vec<String> {
        Feature::ALL
            .into_iter()
            .filter(|feature| self.allows(*feature))
            .map(|feature| feature.as_str().to_owned())
            .collect()
    }

    pub fn allows(self, feature: Feature) -> bool {
        match feature {
            Feature::Clipboard => self.clipboard,
            Feature::Files => self.files,
            Feature::Notifications => self.notifications,
            Feature::Media => self.media,
            Feature::Ring => self.ring,
            Feature::Calls => self.calls,
            Feature::Browse => self.browse,
            Feature::Screen => self.screen,
            Feature::Messages => self.messages,
            Feature::Input => self.input,
            Feature::Commands => self.commands,
            Feature::System => self.system,
            Feature::DndSync => self.dnd_sync,
            Feature::Nearby => self.nearby,
            Feature::Speaker => self.speaker,
            Feature::Mic => self.mic,
            Feature::Webcam => self.webcam,
            Feature::Apps => self.apps,
            Feature::Terminal => self.terminal,
        }
    }

    pub fn set(&mut self, feature: Feature, on: bool) {
        let flag = match feature {
            Feature::Clipboard => &mut self.clipboard,
            Feature::Files => &mut self.files,
            Feature::Notifications => &mut self.notifications,
            Feature::Media => &mut self.media,
            Feature::Ring => &mut self.ring,
            Feature::Calls => &mut self.calls,
            Feature::Browse => &mut self.browse,
            Feature::Screen => &mut self.screen,
            Feature::Messages => &mut self.messages,
            Feature::Input => &mut self.input,
            Feature::Commands => &mut self.commands,
            Feature::System => &mut self.system,
            Feature::DndSync => &mut self.dnd_sync,
            Feature::Nearby => &mut self.nearby,
            Feature::Speaker => &mut self.speaker,
            Feature::Mic => &mut self.mic,
            Feature::Webcam => &mut self.webcam,
            Feature::Apps => &mut self.apps,
            Feature::Terminal => &mut self.terminal,
        };
        *flag = on;
    }

    /// The granted features' names, as D-Bus lists them.
    pub fn names(self) -> Vec<String> {
        Feature::ALL
            .into_iter()
            .filter(|feature| self.allows(*feature))
            .map(|feature| feature.as_str().to_owned())
            .collect()
    }
}

/// Unknown fields are ignored, so an older build still loads a store a newer one wrote.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Store {
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub peers: Vec<Peer>,
    /// Keys unpaired here, told at their next contact.
    #[serde(default)]
    pub revoked: Vec<DeviceId>,
    /// "Visible to `LocalSend`": the desktop's `LocalSend` backend listens only while this is on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub localsend: bool,
    /// "Show phone notifications while the desktop is locked"; off, a locked desktop shows only their count.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub notify_locked: bool,
    /// What a desktop's phones may run; a desktop-side list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<StoredCommand>,
}

/// A command line a desktop lets its phones run under `sh -c`, by `name`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCommand {
    pub name: String,
    pub command: String,
}

impl Peer {
    pub fn has(&self, feature: &str) -> bool {
        self.features.iter().any(|entry| entry == feature)
    }

    pub fn new(spki: &Spki, name: String) -> Self {
        Self {
            id: spki.device_id(),
            name,
            key: STANDARD.encode(spki.as_der()),
            addresses: Vec::new(),
            last_seen: 0,
            auto_accept: false,
            grants: Grants::default(),
            bluetooth: None,
            relay: None,
            public: None,
            bt_pairing: false,
            features: Vec::new(),
            paused: false,
            group: None,
        }
    }

    pub fn spki(&self) -> Result<Spki, Error> {
        Spki::from_der(STANDARD.decode(&self.key).map_err(|_| Error::BadKey)?)
    }

    /// Records `addr` as the most recent address that worked.
    pub fn remember(&mut self, addr: SocketAddr) {
        self.addresses.retain(|known| *known != addr);
        self.addresses.insert(0, addr);
        self.addresses.truncate(MAX_ADDRESSES);
    }

    /// Puts the addresses the peer announced right after the one that last worked, ahead of older ones, so a full list
    /// still takes a new network's addresses.
    pub fn learn(&mut self, announced: impl IntoIterator<Item = SocketAddr>) {
        let older = std::mem::take(&mut self.addresses);
        let proven = older.first().copied();
        for addr in proven.into_iter().chain(announced).chain(older) {
            if !self.addresses.contains(&addr) && self.addresses.len() < MAX_ADDRESSES {
                self.addresses.push(addr);
            }
        }
    }

    pub fn touch(&mut self) {
        self.last_seen = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs());
    }
}

impl Store {
    /// Loads `path`; a missing file is an empty store.
    pub fn load(path: &Path) -> Result<Self, Error> {
        match fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    /// Writes atomically: a mode-0600 temporary file renamed over `path`.
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        let tmp = path.with_extension("tmp");
        let mut file = sys::private(OpenOptions::new().write(true).create(true).truncate(true)).open(&tmp)?;
        file.write_all(&serde_json::to_vec_pretty(self)?)?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn peer(&self, id: &DeviceId) -> Option<&Peer> {
        self.peers.iter().find(|peer| peer.id == *id)
    }

    pub fn peer_mut(&mut self, id: &DeviceId) -> Option<&mut Peer> {
        self.peers.iter_mut().find(|peer| peer.id == *id)
    }

    /// Inserts `peer`, replacing any entry with the same id, and clears its revocation.
    pub fn upsert(&mut self, peer: Peer) {
        self.revoked.retain(|id| *id != peer.id);
        match self.peer_mut(&peer.id) {
            Some(existing) => *existing = peer,
            None => self.peers.push(peer),
        }
    }

    pub fn remove(&mut self, id: &DeviceId) -> Option<Peer> {
        let index = self.peers.iter().position(|peer| peer.id == *id)?;
        Some(self.peers.remove(index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Identity;

    #[test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    fn a_paused_phone_stays_paused_after_a_restart() {
        let identity = Identity::generate().expect("key");
        let mut store = Store::default();
        let mut peer = Peer::new(identity.spki(), "phone".to_owned());
        peer.paused = true;
        let id = peer.id.clone();
        store.upsert(peer);
        let path = std::env::temp_dir().join(format!("link-store-paused-{}.json", std::process::id()));
        store.save(&path).expect("save");
        let loaded = Store::load(&path).expect("load");
        drop(fs::remove_file(&path));
        assert!(loaded.peer(&id).expect("peer").paused);
    }
}
