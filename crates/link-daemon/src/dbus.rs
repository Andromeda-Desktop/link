//! `org.andromeda.Link1` on the session bus; contract in `api/org.andromeda.Link1.xml`.
#![expect(clippy::too_many_arguments, reason = "the NotificationPosted signal's arguments are the D-Bus contract")]

use std::collections::HashMap;
use std::fs::File;
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::os::unix::fs::FileExt as _;

use futures_util::StreamExt;
use link_core::Error;
use link_core::identity::DeviceId;
use link_core::outbox::Sent;
use link_core::proto::message::{
    CallAction, CallActionKind, DesktopStatus, InputAction, MAX_CAPABILITIES, MAX_CAPABILITY_LEN, MAX_NAME_LEN,
    MAX_NUMBER_LEN, MAX_TEXT_BODY, MediaCommand, MediaCommandKind, Message, MirrorAction, MirrorInput,
    NotificationAction, NotificationButton, NotificationDismiss, NotificationPosted, Ping, RemoteInput, Ring, Ringing,
    Share, ShareKind, SystemCommand, SystemCommandKind, TransferId, dialable,
};
use link_core::proto::message::{MAX_CLIP_SIZE, MAX_SHARE_LEN, is_text_mime};
use link_core::store::{StoredCommand, phone_requires};
#[cfg(unix)]
use link_core::transfer::Source;
use link_core::transfer::{ClipBytes, LocalClip};
use tokio::sync::{mpsc, watch};
use zbus::fdo;
use zbus::object_server::SignalEmitter;

use crate::browse;
use crate::hub::{AskFailure, Event, Gate, HubHandle, Signal, Snapshot};
use crate::messages::SendFailure;
use crate::mirror::Capture;
use link_core::proto::message::Facing;

pub const PATH: &str = "/org/andromeda/Link1";
/// `SavePhoto` stops here, so a hostile phone cannot fill the disk.
const MAX_SAVED_PHOTO: u64 = 256 * 1024 * 1024;
/// One `SavePhoto` at a time, and none longer than this.
static SAVES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
const SAVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
pub const NAME: &str = "org.andromeda.Link1";
/// The shell passes descriptors, not types; the receiver's platform types files by name.
#[cfg(unix)]
const OCTET_STREAM: &str = "application/octet-stream";

pub struct Link {
    hub: HubHandle,
    snapshots: watch::Receiver<Snapshot>,
    nearby: watch::Receiver<Vec<(String, String)>>,
    /// Callers of `SetSessionCapabilities` whose leaving the bus is watched.
    watched: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    /// Per device, the paths of its last `RecentPhotos` answer, or of its `PhotosPage` answers since the last one from
    /// offset 0: the only ones `SavePhoto` takes.
    recent: std::sync::Arc<std::sync::Mutex<HashMap<String, std::collections::HashSet<String>>>>,
    /// The socket client this copy serves, which owns its capabilities until its connection closes; None on the bus.
    peer: Option<String>,
    /// The URLs `StreamUrl` gave this copy's callers, and the listener behind them.
    streams: crate::stream::Streams<crate::stream::Phones>,
}

impl Link {
    pub fn new(
        hub: HubHandle,
        snapshots: watch::Receiver<Snapshot>,
        nearby: watch::Receiver<Vec<(String, String)>>,
        peer: Option<String>,
    ) -> Self {
        let streams = crate::stream::Streams::new(crate::stream::Phones::new(hub.clone()));
        Self {
            hub,
            snapshots,
            nearby,
            watched: std::sync::Arc::default(),
            recent: std::sync::Arc::default(),
            peer,
            streams,
        }
    }

    /// Copies a photo of the last `RecentPhotos` answer for this device into `dir`, one save at a time.
    async fn save_recent(&self, device_id: &str, path: &str, dir: std::path::PathBuf) -> Result<String, LinkError> {
        let known = self
            .recent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(device_id)
            .is_some_and(|paths| paths.contains(path));
        if !known {
            return Err(LinkError::Rejected("not a path RecentPhotos gave for this device".to_owned()));
        }
        let _turn = SAVES.acquire().await.map_err(|_| LinkError::Failed("saving is closed".to_owned()))?;
        tokio::time::timeout(SAVE_TIMEOUT, self.copy_photo(device_id, path, dir))
            .await
            .unwrap_or_else(|_| Err(LinkError::Failed("saving the photo took longer than 2 minutes".to_owned())))
    }

    /// Reads `path` from the phone into a staged file in `dir` and publishes it; the file work runs off the runtime.
    async fn copy_photo(&self, device_id: &str, path: &str, dir: std::path::PathBuf) -> Result<String, LinkError> {
        let name = crate::save::safe_name(path.rsplit('/').next().unwrap_or_default());
        let failed = |error: std::io::Error| LinkError::Failed(error.to_string());
        let blocking = |error: tokio::task::JoinError| LinkError::Failed(error.to_string());
        let mut staged = tokio::task::spawn_blocking(move || crate::save::Staged::create(&dir))
            .await
            .map_err(blocking)?
            .map_err(failed)?;
        let mut offset = 0_u64;
        loop {
            let read =
                browse::Request::Read { path: path.to_owned(), offset, len: link_core::proto::message::MAX_FS_READ };
            let browse::Answer::Data(chunk) = self.browse(device_id, read).await? else {
                return Err(LinkError::Failed("the phone answered a read with a listing".to_owned()));
            };
            if chunk.is_empty() {
                break;
            }
            offset += chunk.len() as u64;
            if offset > MAX_SAVED_PHOTO {
                return Err(LinkError::Failed("the photo is larger than 256 MiB".to_owned()));
            }
            staged = tokio::task::spawn_blocking(move || {
                std::io::Write::write_all(&mut staged.file, &chunk).map(|()| staged)
            })
            .await
            .map_err(blocking)?
            .map_err(failed)?;
        }
        let phone = self.snapshots.borrow().devices.iter().find(|device| device.0 == device_id).map(|d| d.1.clone());
        let id = device_id.to_owned();
        let saved = tokio::task::spawn_blocking(move || {
            let saved = staged.publish(&name)?;
            crate::save::mark_origin(&saved, &format!("link://{id}"), phone.as_deref().unwrap_or_default());
            Ok(saved)
        })
        .await
        .map_err(blocking)?
        .map_err(failed)?;
        Ok(saved.to_string_lossy().into_owned())
    }

    /// Forgets the photo lists of devices that are no longer connected, so `SavePhoto` takes none of their paths,
    /// and ends their `StreamUrl` URLs.
    pub fn forget_recent(&self, connected: &std::collections::HashSet<&str>) {
        self.recent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|id, _| connected.contains(id.as_str()));
        self.streams.forget_disconnected(connected);
    }

    async fn pause(&self, device_id: &str, paused: bool) -> fdo::Result<()> {
        let id = DeviceId::parse(device_id).map_err(|_| fdo::Error::InvalidArgs("not a device id".to_owned()))?;
        if self.hub.set_paused(id, paused).await {
            Ok(())
        } else {
            Err(fdo::Error::InvalidArgs("unknown device".to_owned()))
        }
    }
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.andromeda.Link1.Error")]
enum LinkError {
    #[zbus(error)]
    ZBus(zbus::Error),
    NotConnected(String),
    Rejected(String),
    Failed(String),
    /// The phone refused a browse request; the message is its reason (`not-found`, `not-allowed`, ...).
    Refused(String),
}

/// How long the pairing agent's question waits for the phone's report of the same code.
const BT_REPORT_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

#[zbus::interface(name = "org.andromeda.Link1")]
impl Link {
    async fn start_pairing(&self) -> fdo::Result<(String, String)> {
        self.hub.start_pairing().await.map_err(|error| fdo::Error::Failed(error.to_string()))
    }

    async fn cancel_pairing(&self) {
        self.hub.cancel_pairing().await;
    }

    async fn unpair(&self, device_id: String) -> fdo::Result<()> {
        let id = DeviceId::parse(&device_id).map_err(|_| fdo::Error::InvalidArgs("not a device id".to_owned()))?;
        if self.hub.unpair(id).await { Ok(()) } else { Err(fdo::Error::InvalidArgs("unknown device".to_owned())) }
    }

    /// True when a phone with a Link session reported `passkey` for the Bluetooth pairing under way, so the desktop's
    /// pairing agent confirms without asking. Answers true once per report. `BlueZ` asks the agent at about the moment
    /// Android hands the phone the code, so the report may still be on its way: this waits up to 10 s for it.
    async fn confirm_bluetooth_pairing(&self, passkey: u32) -> bool {
        let deadline = tokio::time::Instant::now() + BT_REPORT_WAIT;
        loop {
            if self.hub.confirm_bt_pairing(passkey).await {
                log::info!("Bluetooth: confirmed pairing code reported over Link");
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                log::info!("Bluetooth: no Link phone reported this pairing code");
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    }

    /// Returns once the device acknowledged the share, or once it waits in the outbox for the device's next session.
    async fn share(&self, device_id: String, kind: String, text: String) -> Result<(), LinkError> {
        let id = DeviceId::parse(&device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        let kind = ShareKind::parse(&kind).ok_or_else(|| LinkError::Rejected("kind is text or link".to_owned()))?;
        let share = Share { kind, text, item: None };
        share.check().map_err(|rejected| LinkError::Rejected(rejected.to_string()))?;
        if !self.snapshots.borrow().devices.iter().any(|device| device.0 == device_id) {
            return Err(LinkError::Rejected(format!("{id} is not paired")));
        }
        match self.hub.share(id.clone(), share).await {
            Ok(Sent::Delivered) => Ok(()),
            Ok(Sent::Queued) => {
                log::info!("{id}: share queued until it connects");
                Ok(())
            }
            Err(error) => Err(LinkError::Failed(error.to_string())),
        }
    }

    #[cfg(unix)]
    /// Offers the files behind the descriptors to a connected device and returns the transfer id at once; the
    /// transfer signals report the rest.
    async fn send_files(&self, device_id: String, files: Vec<(zbus::OwnedFd, String)>) -> Result<String, LinkError> {
        if device_id.strip_prefix(crate::localsend::PREFIX).is_none() && DeviceId::parse(&device_id).is_err() {
            return Err(LinkError::Rejected("not a device id".to_owned()));
        }
        if files.is_empty() {
            return Err(LinkError::Rejected("no files".to_owned()));
        }
        let sources = files
            .into_iter()
            .map(|(fd, name)| Source::new(File::from(OwnedFd::from(fd)), name, OCTET_STREAM.to_owned()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| LinkError::Rejected(error.to_string()))?;
        match self.hub.send_files(device_id.clone(), sources).await {
            Ok(transfer) => Ok(transfer.to_hex()),
            Err(Error::NotConnected) => Err(LinkError::NotConnected(format!("{device_id} is not connected"))),
            Err(error) => Err(LinkError::Failed(error.to_string())),
        }
    }

    async fn accept_transfer(&self, transfer_id: String) -> Result<(), LinkError> {
        self.decide(&transfer_id, true).await
    }

    async fn decline_transfer(&self, transfer_id: String) -> Result<(), LinkError> {
        self.decide(&transfer_id, false).await
    }

    async fn cancel_transfer(&self, transfer_id: String) -> Result<(), LinkError> {
        let id = parse_transfer(&transfer_id)?;
        if self.hub.cancel_transfer(id).await {
            Ok(())
        } else {
            Err(LinkError::Rejected(format!("no open transfer {id}")))
        }
    }

    /// Ends the session with the phone and keeps it out, across restarts, until `Connect`. It stays paired.
    async fn disconnect(&self, device_id: String) -> fdo::Result<()> {
        self.pause(&device_id, true).await
    }

    /// Lifts `Disconnect`; the phone reconnects at its next retry, within 30 s.
    async fn connect(&self, device_id: String) -> fdo::Result<()> {
        self.pause(&device_id, false).await
    }

    async fn set_auto_accept(&self, device_id: String, enabled: bool) -> fdo::Result<()> {
        let id = DeviceId::parse(&device_id).map_err(|_| fdo::Error::InvalidArgs("not a device id".to_owned()))?;
        if self.hub.set_auto_accept(id, enabled).await {
            Ok(())
        } else {
            Err(fdo::Error::InvalidArgs("unknown device".to_owned()))
        }
    }

    async fn set_grant(&self, device_id: String, feature: String, granted: bool) -> fdo::Result<()> {
        let id = DeviceId::parse(&device_id).map_err(|_| fdo::Error::InvalidArgs("not a device id".to_owned()))?;
        if self.hub.set_grant(id, feature, granted).await {
            Ok(())
        } else {
            Err(fdo::Error::InvalidArgs("unknown device or feature".to_owned()))
        }
    }

    #[cfg(unix)]
    /// Offers the desktop's new clipboard to connected devices holding the clipboard grant, or keeps it for the next
    /// one. Each type comes with its own bytes; short text is sent inline, anything else only when a device pulls it.
    async fn offer_clipboard(&self, types: Vec<(String, zbus::OwnedFd)>) -> Result<(), LinkError> {
        let rejected = |error: std::io::Error| LinkError::Rejected(error.to_string());
        let mut clip = LocalClip { types: Vec::with_capacity(types.len()), copied: None };
        for (mime, data) in types {
            let file = File::from(OwnedFd::from(data));
            let size = file.metadata().map_err(rejected)?.len();
            let bytes = if is_text_mime(&mime) && size <= MAX_SHARE_LEN as u64 {
                // At an offset, since aliases may share one memfd.
                let mut text = vec![0; usize::try_from(size).unwrap_or(MAX_SHARE_LEN)];
                file.read_exact_at(&mut text, 0).map_err(rejected)?;
                ClipBytes::Text(String::from_utf8(text).map_err(|error| LinkError::Rejected(error.to_string()))?)
            } else {
                ClipBytes::File(file)
            };
            clip.types.push((mime, bytes));
        }
        let peers = self.hub.clipboard_peers().await;
        self.hub.transfers().offer_clip(peers, clip).await.map_err(|error| LinkError::Rejected(error.to_string()))
    }

    #[cfg(unix)]
    /// Writes a device's offered clip into `sink` (the write end a paste target reads) and returns the byte count.
    async fn pull_clipboard(
        &self,
        device_id: String,
        id: u64,
        mime: String,
        sink: zbus::OwnedFd,
    ) -> Result<u64, LinkError> {
        let peer = DeviceId::parse(&device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        let sink = File::from(OwnedFd::from(sink));
        pulled(self.hub.transfers().pull_clip(peer, id, mime, sink).await, &device_id)
    }

    /// `offer_clipboard` with the bytes inline, for a connection that cannot pass descriptors: each type's names,
    /// in order of preference, with its bytes.
    async fn offer_clipboard_data(&self, types: Vec<(Vec<String>, Vec<u8>)>) -> Result<(), LinkError> {
        let total = types.iter().map(|(_, data)| data.len() as u64).sum::<u64>();
        if total > MAX_CLIP_SIZE {
            return Err(LinkError::Rejected(format!("{total} bytes, over {MAX_CLIP_SIZE}")));
        }
        let clip = tokio::task::spawn_blocking(move || {
            let mut clip = LocalClip { types: Vec::with_capacity(types.len()), copied: None };
            for (names, data) in types {
                let short_text = data.len() <= MAX_SHARE_LEN && std::str::from_utf8(&data).is_ok();
                let mut file = None;
                for name in names {
                    let bytes = if short_text && is_text_mime(&name) {
                        ClipBytes::Text(String::from_utf8_lossy(&data).into_owned())
                    } else {
                        let file = match &mut file {
                            Some(file) => file,
                            None => file.insert(written(&data)?),
                        };
                        ClipBytes::File(file.try_clone()?)
                    };
                    clip.types.push((name, bytes));
                }
            }
            std::io::Result::Ok(clip)
        });
        let clip = clip.await.map_err(|error| LinkError::Failed(error.to_string()))?;
        let clip = clip.map_err(|error| LinkError::Failed(error.to_string()))?;
        let peers = self.hub.clipboard_peers().await;
        self.hub.transfers().offer_clip(peers, clip).await.map_err(|error| LinkError::Rejected(error.to_string()))
    }

    /// `pull_clipboard` for a connection that cannot pass descriptors: returns the bytes.
    async fn pull_clipboard_data(&self, device_id: String, id: u64, mime: String) -> Result<Vec<u8>, LinkError> {
        use std::io::{Read as _, Seek as _};
        let peer = DeviceId::parse(&device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        let failed = |error: std::io::Error| LinkError::Failed(error.to_string());
        let mut file = link_api::anonymous_file().map_err(failed)?;
        let sink = file.try_clone().map_err(failed)?;
        let size = pulled(self.hub.transfers().pull_clip(peer, id, mime, sink).await, &device_id)?;
        let read = tokio::task::spawn_blocking(move || {
            file.seek(std::io::SeekFrom::Start(0))?;
            let mut data = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
            file.take(size).read_to_end(&mut data)?;
            std::io::Result::Ok(data)
        });
        read.await.map_err(|error| LinkError::Failed(error.to_string()))?.map_err(failed)
    }

    /// Connected device id to `(battery percent, charging, network, signal)`; network is wifi, cellular, ethernet,
    /// none, or other; signal is cellular bars, 0 to 4, or -1 without service.
    #[zbus(property)]
    fn device_status(&self) -> HashMap<String, (u32, bool, String, i32)> {
        self.snapshots.borrow().status.iter().cloned().collect()
    }

    /// Connected devices whose notification access is off: nothing mirrors until the user turns it on.
    #[zbus(property)]
    fn notifications_off(&self) -> Vec<String> {
        self.snapshots.borrow().notifications_off.clone()
    }

    #[zbus(property)]
    fn notification_counts(&self) -> HashMap<String, u32> {
        self.snapshots.borrow().notification_counts.iter().cloned().collect()
    }

    /// Whether phone notifications show while the desktop is locked; off, only their count shows. Kept.
    async fn set_notifications_while_locked(&self, on: bool) {
        self.hub.set_notify_locked(on).await;
    }

    #[zbus(property)]
    fn notifications_while_locked(&self) -> bool {
        self.snapshots.borrow().notify_locked
    }

    /// Turns the LocalSend backend on or off; kept across restarts.
    async fn set_local_send_visible(&self, visible: bool) {
        self.hub.set_localsend(visible).await;
    }

    #[zbus(property)]
    fn local_send_visible(&self) -> bool {
        self.snapshots.borrow().localsend
    }

    #[zbus(property)]
    fn keep_awake(&self) -> bool {
        self.snapshots.borrow().keep_awake
    }

    #[zbus(property)]
    fn lan_state(&self) -> String {
        self.snapshots.borrow().lan.as_str().to_owned()
    }

    /// LocalSend devices on the LAN, `(localsend:<fingerprint>, alias)`, while the backend is on.
    #[zbus(property)]
    fn nearby(&self) -> Vec<(String, String)> {
        self.nearby.borrow().clone()
    }

    /// Device id to its contacts as `(name, numbers)`, from phones whose messages switch is on.
    #[zbus(property)]
    fn contacts(&self) -> HashMap<String, Vec<(String, Vec<String>)>> {
        self.snapshots.borrow().contacts.iter().cloned().collect()
    }

    #[zbus(property)]
    fn grants(&self) -> HashMap<String, Vec<String>> {
        self.snapshots.borrow().grants.iter().cloned().collect()
    }

    #[zbus(signal)]
    async fn clipboard_offered(
        emitter: &SignalEmitter<'_>,
        device_id: &str,
        id: u64,
        mimes: Vec<String>,
        size: u64,
    ) -> zbus::Result<()>;

    #[zbus(property)]
    fn auto_accept(&self) -> Vec<String> {
        self.snapshots.borrow().auto_accept.clone()
    }

    #[zbus(property)]
    fn paused(&self) -> Vec<String> {
        self.snapshots.borrow().paused.clone()
    }

    #[zbus(signal)]
    async fn transfer_offered(
        emitter: &SignalEmitter<'_>,
        transfer_id: &str,
        device_id: &str,
        files: Vec<(String, u64)>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn transfer_progress(
        emitter: &SignalEmitter<'_>,
        transfer_id: &str,
        bytes: u64,
        total: u64,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn transfer_finished(
        emitter: &SignalEmitter<'_>,
        transfer_id: &str,
        status: &str,
        paths: Vec<String>,
    ) -> zbus::Result<()>;

    /// Runs a phone notification's action; `reply_text` is empty for an action that takes none.
    async fn notification_action(
        &self,
        device_id: String,
        id: String,
        action: String,
        reply_text: String,
    ) -> Result<(), LinkError> {
        let reply_text = Some(reply_text).filter(|text| !text.is_empty());
        self.send(&device_id, Message::NotificationAction(NotificationAction { id, action, reply_text })).await
    }

    /// Every phone notification on show, a phone's oldest first, each as `NotificationPosted` has it without `alert`.
    async fn live_notifications(&self) -> Vec<LiveNotification> {
        self.hub.live_notifications().await.into_iter().map(live_notification).collect()
    }

    async fn notification_dismiss(&self, device_id: String, id: String) -> Result<(), LinkError> {
        self.send(&device_id, Message::NotificationDismiss(NotificationDismiss { id })).await
    }

    /// Lists a folder on a connected phone whose browse switch for this desktop is on: `/` for its roots, else
    /// `/<root>/...`. Each entry is (name, whether a folder, size, mtime in Unix seconds).
    async fn list_files(&self, device_id: String, path: String) -> Result<Vec<(String, bool, u64, u64)>, LinkError> {
        if !link_core::proto::message::fs_path_valid(&path) {
            return Err(LinkError::Rejected("not a browse path".to_owned()));
        }
        match self.browse(&device_id, browse::Request::List { path }).await? {
            browse::Answer::Entries(entries) => {
                Ok(entries.into_iter().map(|entry| (entry.name, entry.dir, entry.size, entry.mtime)).collect())
            }
            _ => Err(LinkError::Failed("the phone answered a listing with data".to_owned())),
        }
    }

    /// One entry on a connected phone, as `ListFiles` gives it: (name, whether a folder, size, mtime).
    async fn stat_file(&self, device_id: String, path: String) -> Result<(String, bool, u64, u64), LinkError> {
        if !link_core::proto::message::fs_path_valid(&path) || path == "/" {
            return Err(LinkError::Rejected("not a browse path below the roots".to_owned()));
        }
        match self.browse(&device_id, browse::Request::Stat { path }).await? {
            browse::Answer::Entries(entries) if entries.len() == 1 => {
                let entry = entries.into_iter().next().ok_or_else(|| LinkError::Failed("no entry".to_owned()))?;
                Ok((entry.name, entry.dir, entry.size, entry.mtime))
            }
            _ => Err(LinkError::Failed("the phone did not answer with one entry".to_owned())),
        }
    }

    /// A PNG of an image or video on a connected phone, at most `size` pixels (1 to 1024) on its longer side.
    async fn thumbnail(&self, device_id: String, path: String, size: u16) -> Result<Vec<u8>, LinkError> {
        if !link_core::proto::message::fs_path_valid(&path)
            || !(1..=link_core::proto::message::MAX_FS_THUMB_PX).contains(&size)
        {
            return Err(LinkError::Rejected("not a browse path, or a size outside 1 to 1024".to_owned()));
        }
        match self.browse(&device_id, browse::Request::Thumb { path, px: size }).await? {
            browse::Answer::Data(png) => Ok(png),
            _ => Err(LinkError::Failed("the phone answered a thumbnail with a listing".to_owned())),
        }
    }

    /// A PNG of an MMS image part on a connected phone, at most `size` pixels (1 to 1024) on its longer side.
    async fn text_image(&self, device_id: String, part: u64, size: u16) -> Result<Vec<u8>, LinkError> {
        if !(1..=link_core::proto::message::MAX_FS_THUMB_PX).contains(&size) {
            return Err(LinkError::Rejected("a size outside 1 to 1024".to_owned()));
        }
        match self.browse(&device_id, browse::Request::TextPart { part, px: size }).await? {
            browse::Answer::Data(png) => Ok(png),
            _ => Err(LinkError::Failed("the phone answered an image with a listing".to_owned())),
        }
    }

    /// The `count` (1 to 64) newest photos on a connected phone, newest first, as (path, name, time in Unix seconds).
    /// The path goes to `Thumbnail`, `ReadFile`, and `SavePhoto`. `.Refused("denied")` while Android withholds photo
    /// access on the phone; `.Refused("not-found")` from a phone that lacks the feature.
    async fn recent_photos(&self, device_id: String, count: u16) -> Result<Vec<(String, String, u64)>, LinkError> {
        if !(1..=link_core::proto::message::MAX_RECENT_PHOTOS).contains(&count) {
            return Err(LinkError::Rejected("a count outside 1 to 64".to_owned()));
        }
        match self.browse(&device_id, browse::Request::Recent { count, page: None }).await? {
            browse::Answer::Photos { photos, .. } => {
                let paths = photos.iter().map(|photo| photo.path.clone()).collect();
                self.recent.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(device_id, paths);
                Ok(photos.into_iter().map(|photo| (photo.path, photo.name, photo.added)).collect())
            }
            _ => Err(LinkError::Failed("the phone did not answer with photos".to_owned())),
        }
    }

    /// The `count` (1 to 64) photos and videos of `media` ("all", "photos" or "videos") from `offset` on, newest first,
    /// and how many items of `media` the phone has: (total, [(path, name, time in Unix seconds, whether a video, a
    /// video's length in seconds)]). The next page starts at offset + count; fewer than count items come back where
    /// names the protocol cannot carry are dropped. A phone without `feature:photos-page` gives its newest photos as
    /// the first page of "all" and "photos", and nothing else. Errors as `RecentPhotos`.
    async fn photos_page(
        &self,
        device_id: String,
        offset: u32,
        count: u16,
        media: String,
    ) -> Result<(u32, Vec<(String, String, u64, bool, u32)>), LinkError> {
        use link_core::proto::message::{MAX_RECENT_PHOTOS, PhotoMedia, PhotosPage};
        if !(1..=MAX_RECENT_PHOTOS).contains(&count) {
            return Err(LinkError::Rejected("a count outside 1 to 64".to_owned()));
        }
        let media = match media.as_str() {
            "all" => PhotoMedia::All,
            "photos" => PhotoMedia::Photos,
            "videos" => PhotoMedia::Videos,
            _ => return Err(LinkError::Rejected("media is not all, photos or videos".to_owned())),
        };
        let page = Some(PhotosPage { offset, media });
        let browse::Answer::Photos { photos, total } =
            self.browse(&device_id, browse::Request::Recent { count, page }).await?
        else {
            return Err(LinkError::Failed("the phone did not answer with photos".to_owned()));
        };
        {
            let mut recent = self.recent.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let paths = recent.entry(device_id).or_default();
            if offset == 0 {
                paths.clear();
            }
            paths.extend(photos.iter().map(|photo| photo.path.clone()));
        }
        // An older phone's answer has no total: its newest photos are all there is.
        let total = total.unwrap_or_else(|| offset.saturating_add(u32::try_from(photos.len()).unwrap_or(u32::MAX)));
        let rows = photos
            .into_iter()
            .map(|photo| (photo.path, photo.name, photo.added, photo.video.is_some(), photo.video.unwrap_or(0)))
            .collect();
        Ok((total, rows))
    }

    /// Asks the user on the phone to turn on `feature` for this desktop: `"browse"` or `"apps"`.
    async fn ask_sharing(&self, device_id: String, feature: String) -> Result<(), LinkError> {
        let id = DeviceId::parse(&device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        match self.hub.ask_sharing(id, feature).await {
            Ok(()) => Ok(()),
            Err(AskFailure::Rejected) => Err(LinkError::Rejected("only browse and apps may be asked".to_owned())),
            Err(AskFailure::NotConnected) => Err(LinkError::NotConnected(format!("{device_id} is not connected"))),
            Err(AskFailure::Update) => Err(LinkError::Refused("update".to_owned())),
            Err(AskFailure::Failed(reason)) => Err(LinkError::Failed(reason)),
        }
    }

    #[zbus(signal)]
    async fn sharing_answered(
        emitter: &SignalEmitter<'_>,
        device_id: &str,
        feature: &str,
        allowed: bool,
    ) -> zbus::Result<()>;

    /// Copies a photo of the last `RecentPhotos` answer for this device into the downloads folder, under a free name
    /// made from the photo's own, and returns the saved path. `.Rejected` for any other path.
    async fn save_photo(&self, device_id: String, path: String) -> Result<String, LinkError> {
        let dir = crate::paths::downloads_dir().ok_or_else(|| LinkError::Failed("no downloads folder".to_owned()))?;
        self.save_recent(&device_id, &path, dir).await
    }

    /// As `SavePhoto`, into `folder`: an existing directory the user owns. `.Rejected` for any other folder.
    async fn save_photo_to(&self, device_id: String, path: String, folder: String) -> Result<String, LinkError> {
        let dir = crate::save::own_folder(&folder).map_err(|reason| LinkError::Rejected(reason.to_owned()))?;
        self.save_recent(&device_id, &path, dir).await
    }

    /// Up to `length` bytes (at most 1 MiB) of a file on a connected phone, from `offset`; fewer at its end.
    async fn read_file(&self, device_id: String, path: String, offset: u64, length: u32) -> Result<Vec<u8>, LinkError> {
        if !link_core::proto::message::fs_path_valid(&path)
            || !(1..=link_core::proto::message::MAX_FS_READ).contains(&length)
        {
            return Err(LinkError::Rejected("not a browse path, or a length outside 1 byte to 1 MiB".to_owned()));
        }
        match self.browse(&device_id, browse::Request::Read { path, offset, len: length }).await? {
            browse::Answer::Data(data) => Ok(data),
            _ => Err(LinkError::Failed("the phone answered a read with a listing".to_owned())),
        }
    }

    /// An `http://127.0.0.1:<port>/<token>/<name>` URL that serves a file of a connected phone, with ranges, to a
    /// player on this computer. The URL ends an hour after its last request and when the phone disconnects; a second
    /// call for the same file gives the live one. Errors as `ListFiles`, and `.Refused("not-a-file")` for a folder.
    async fn stream_url(&self, device_id: String, path: String) -> Result<String, LinkError> {
        use crate::stream::UrlError;
        if !link_core::proto::message::fs_path_valid(&path) || path == "/" {
            return Err(LinkError::Rejected("not a browse path below the roots".to_owned()));
        }
        DeviceId::parse(&device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        self.streams.url(&device_id, &path).await.map_err(|error| match error {
            UrlError::Read(failure) => browse_error(&device_id, failure),
            UrlError::TooMany => LinkError::Failed("too many streams are open".to_owned()),
            UrlError::Listen(error) => LinkError::Failed(format!("no local port for the stream: {error}")),
            UrlError::Random => LinkError::Failed("no random numbers for the stream's token".to_owned()),
        })
    }

    /// Puts `data` (at most 48 KiB) at `offset` in a file inside a folder root of a connected phone, creating it at
    /// offset 0; returns the file's size after the write. Needs the Files grant here and the browse switch there.
    async fn write_file(&self, device_id: String, path: String, offset: u64, data: Vec<u8>) -> Result<u64, LinkError> {
        if !link_core::proto::message::fs_path_valid(&path) || data.len() > link_core::proto::message::MAX_FS_CHUNK {
            return Err(LinkError::Rejected("not a browse path, or more than 48 KiB".to_owned()));
        }
        match self.browse(&device_id, browse::Request::Write { path, offset, data }).await? {
            browse::Answer::Entries(entries) if entries.len() == 1 => Ok(entries[0].size),
            _ => Err(LinkError::Failed("the phone did not answer the write with the file".to_owned())),
        }
    }

    /// Deletes a file inside a folder root of a connected phone. Needs what `WriteFile` needs.
    async fn delete_file(&self, device_id: String, path: String) -> Result<(), LinkError> {
        if !link_core::proto::message::fs_path_valid(&path) {
            return Err(LinkError::Rejected("not a browse path".to_owned()));
        }
        self.browse(&device_id, browse::Request::Delete { path }).await.map(drop)
    }

    #[cfg(unix)]
    /// Asks the phone to mirror its screen and returns the viewer's end of the video, with its size, once the user
    /// allowed it there (up to 60 s). The socket carries the phone's H.264 access units in the stream's framing.
    async fn open_mirror(&self, device_id: String) -> Result<(zbus::OwnedFd, u32, u32), LinkError> {
        let (stream, width, height, _) = self.open_mirror_with(device_id, Vec::new()).await?;
        Ok((stream, width, height))
    }

    #[cfg(unix)]
    /// [`Self::open_mirror`] for a viewer that also decodes `codecs` ("hevc", "av1"), best first; returns the codec
    /// the phone chose: one of them, or "h264".
    async fn open_mirror_with(
        &self,
        device_id: String,
        codecs: Vec<String>,
    ) -> Result<(zbus::OwnedFd, u32, u32, String), LinkError> {
        use crate::mirror::Failure;
        let id = DeviceId::parse(&device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        match self.hub.open_mirror(id, parse_codecs(&codecs)?).await {
            Ok(opened) => {
                let codec = opened.codec.map_or("h264", crate::mirror::codec_name).to_owned();
                Ok((opened.stream.into(), opened.width, opened.height, codec))
            }
            Err(Failure::NotConnected) => Err(LinkError::NotConnected(format!("{device_id} is not connected"))),
            Err(Failure::NeedsWifi) => {
                Err(LinkError::Failed("mirroring needs Wi-Fi, and the phone's hotspot did not come up".to_owned()))
            }
            Err(Failure::Busy) => Err(LinkError::Failed("that phone is already mirroring".to_owned())),
            Err(Failure::Refused(reason)) => Err(LinkError::Refused(reason)),
            Err(Failure::TimedOut) => Err(LinkError::Failed("nobody allowed it on the phone in time".to_owned())),
            Err(Failure::Failed(reason)) => Err(LinkError::Failed(reason)),
        }
    }

    /// Input on the mirrored screen: `action` and `args` as `MirrorInput` in api/org.andromeda.Link1.xml lists them.
    async fn mirror_input(
        &self,
        device_id: String,
        action: String,
        args: HashMap<String, zbus::OwnedVariant>,
    ) -> Result<(), LinkError> {
        let action: MirrorAction = serde_json::from_value(serde_json::Value::String(action))
            .map_err(|_| LinkError::Rejected("not a mirror action".to_owned()))?;
        let int = |key: &str| args.get(key).and_then(|value| i32::try_from(value.clone()).ok());
        let unsigned = |key: &str| {
            let value = args.get(key)?;
            u32::try_from(value.clone())
                .ok()
                .or_else(|| i32::try_from(value.clone()).ok().and_then(|v| u32::try_from(v).ok()))
        };
        let input = MirrorInput {
            action,
            x: int("x"),
            y: int("y"),
            x2: int("x2"),
            y2: int("y2"),
            ms: args.get("ms").and_then(|value| u32::try_from(value.clone()).ok()),
            text: args.get("text").and_then(|value| String::try_from(value.clone()).ok()),
            code: unsigned("code"),
            meta: unsigned("meta"),
        };
        self.send(&device_id, Message::MirrorInput(input)).await
    }

    /// Asks the phone for a keyframe, after the viewer lost one.
    async fn mirror_keyframe(&self, device_id: String) -> Result<(), LinkError> {
        self.send(&device_id, Message::MirrorKeyframe).await
    }

    /// Asks `link-session` to take the phone's microphone: it calls `OpenMic` on `MicRequested`. Refuses at once
    /// ("unavailable") a phone whose `DeviceInfo` mic is empty: not connected, no microphone, or its switch off.
    async fn start_mic(
        &self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        device_id: String,
    ) -> Result<(), LinkError> {
        self.capture_ready(&device_id, Capture::Mic)?;
        Self::mic_requested(&emitter, &device_id).await.map_err(LinkError::ZBus)
    }

    #[cfg(unix)]
    /// Asks the phone for its microphone and returns the socket of its Opus units (48 kHz mono) in `OpenMirror`'s
    /// framing, once the user allowed it on the phone (up to 60 s). Closing it, or `StopMic`, ends the microphone.
    async fn open_mic(&self, device_id: String) -> Result<zbus::OwnedFd, LinkError> {
        Ok(self.open_capture(device_id, Capture::Mic, Vec::new()).await?.stream.into())
    }

    async fn stop_mic(&self, device_id: String) -> Result<(), LinkError> {
        let id = DeviceId::parse(&device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        self.hub.stop_audio(id, Capture::Mic).await;
        Ok(())
    }

    /// `StartMic` asked for the phone's microphone; `link-session` answers with `OpenMic`.
    #[zbus(signal)]
    async fn mic_requested(emitter: &SignalEmitter<'_>, device_id: &str) -> zbus::Result<()>;

    /// Asks `link-session` to offer a phone camera as a webcam: it calls `OpenCamera` on `CameraRequested`. Refuses
    /// at once ("unavailable") a phone whose `DeviceInfo` camera is empty.
    async fn start_camera(
        &self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        device_id: String,
        front: bool,
    ) -> Result<(), LinkError> {
        self.capture_ready(&device_id, Capture::Camera(Facing::Back))?;
        Self::camera_requested(&emitter, &device_id, front).await.map_err(LinkError::ZBus)
    }

    #[cfg(unix)]
    /// Asks the phone for its front or back camera and returns the socket of its video in `OpenMirror`'s framing,
    /// with its size and codec as `OpenMirrorWith` returns them, once the user allowed it on the phone (up to 60 s).
    /// Closing it, or `StopCamera`, ends the camera.
    async fn open_camera(
        &self,
        device_id: String,
        front: bool,
        codecs: Vec<String>,
    ) -> Result<(zbus::OwnedFd, u32, u32, String), LinkError> {
        let facing = if front { Facing::Front } else { Facing::Back };
        let opened = self.open_capture(device_id, Capture::Camera(facing), parse_codecs(&codecs)?).await?;
        let codec = opened.codec.map_or("h264", crate::mirror::codec_name).to_owned();
        Ok((opened.stream.into(), opened.width, opened.height, codec))
    }

    async fn stop_camera(&self, device_id: String) -> Result<(), LinkError> {
        let id = DeviceId::parse(&device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        self.hub.stop_audio(id, Capture::Camera(Facing::Back)).await;
        Ok(())
    }

    /// Asks the phone for a camera keyframe, after the consumer lost one.
    async fn camera_keyframe(&self, device_id: String) -> Result<(), LinkError> {
        self.send(&device_id, Message::CameraKeyframe).await
    }

    /// Moves the running webcam to the phone's other camera; the node and stream stay.
    async fn switch_camera(&self, device_id: String) -> Result<(), LinkError> {
        self.send(&device_id, Message::CameraSwitch).await
    }

    /// `StartCamera` asked for a phone camera; `link-session` answers with `OpenCamera`.
    #[zbus(signal)]
    async fn camera_requested(emitter: &SignalEmitter<'_>, device_id: &str, front: bool) -> zbus::Result<()>;

    /// Asks `link-session` to play the phone's media sound without its screen: it calls `OpenPhoneSound` on
    /// `PhoneSoundRequested`. Refuses at once ("unavailable") a phone whose `DeviceInfo` sound is empty.
    async fn start_phone_sound(
        &self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        device_id: String,
    ) -> Result<(), LinkError> {
        self.capture_ready(&device_id, Capture::Sound)?;
        Self::phone_sound_requested(&emitter, &device_id).await.map_err(LinkError::ZBus)
    }

    #[cfg(unix)]
    /// Asks the phone for its media sound and returns the socket of its Opus units (48 kHz stereo) in `OpenMirror`'s
    /// framing, once the capture is allowed on the phone (up to 60 s). Closing it, or `StopPhoneSound`, ends it.
    async fn open_phone_sound(&self, device_id: String) -> Result<zbus::OwnedFd, LinkError> {
        Ok(self.open_capture(device_id, Capture::Sound, Vec::new()).await?.stream.into())
    }

    async fn stop_phone_sound(&self, device_id: String) -> Result<(), LinkError> {
        let id = DeviceId::parse(&device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        self.hub.stop_audio(id, Capture::Sound).await;
        Ok(())
    }

    /// `StartPhoneSound` asked for the phone's sound; `link-session` answers with `OpenPhoneSound`.
    #[zbus(signal)]
    async fn phone_sound_requested(emitter: &SignalEmitter<'_>, device_id: &str) -> zbus::Result<()>;

    #[cfg(unix)]
    /// Plays desktop sound on the phone's speaker: returns the socket that takes Opus units (48 kHz stereo) in
    /// `OpenMirror`'s framing; closing it ends the sound. A new call replaces the phone's last stream.
    async fn open_speaker(&self, device_id: String) -> Result<zbus::OwnedFd, LinkError> {
        use crate::mirror::Failure;
        let id = DeviceId::parse(&device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        match self.hub.open_speaker(id).await {
            Ok(socket) => Ok(socket.into()),
            Err(Failure::NotConnected) => Err(LinkError::NotConnected(format!("{device_id} is not connected"))),
            Err(Failure::Refused(reason)) => Err(LinkError::Refused(reason)),
            Err(error) => Err(LinkError::Failed(format!("{error:?}"))),
        }
    }

    /// Starts or stops ringing the phone.
    async fn ring(&self, device_id: String, on: bool) -> Result<(), LinkError> {
        self.send(&device_id, Message::Ring(Ring { on })).await
    }

    /// Reports this desktop's ringing, started or stopped by the shell, to the phone that asked for it.
    async fn desktop_ringing(&self, device_id: String, on: bool) -> Result<(), LinkError> {
        self.send(&device_id, Message::Ringing(Ringing { on })).await
    }

    /// The user's answer to `HotspotRequested`: whether this desktop may leave its Wi-Fi for the phone's hotspot.
    async fn answer_hotspot(&self, device_id: String, allow: bool) -> fdo::Result<()> {
        let id = DeviceId::parse(&device_id).map_err(|_| fdo::Error::InvalidArgs("not a device id".to_owned()))?;
        self.hub.answer_hotspot(id, allow).await;
        Ok(())
    }

    /// `mute` silences the phone's ringer; `decline` ends its ringing or active call.
    async fn call_action(&self, device_id: String, action: String) -> Result<(), LinkError> {
        let action = CallActionKind::parse(&action)
            .ok_or_else(|| LinkError::Rejected("action is mute or decline".to_owned()))?;
        self.send(&device_id, Message::CallAction(CallAction { action })).await
    }

    #[zbus(property)]
    fn devices(&self) -> Vec<(String, String, bool)> {
        self.snapshots.borrow().devices.clone()
    }

    /// Device id to `last_seen` (x, unix seconds), `transport` (s: wifi, bluetooth, or empty when not connected),
    /// `link` (s: live, reconnecting, or empty without a session), `connected` (b: link is live), `storage_free` and `storage_total` (t, bytes; absent when unknown), `battery` (i, percent;
    /// absent when not connected), `remote_control` (b: a phone is controlling this desktop, its screen streaming to it).
    #[zbus(property)]
    fn device_info(&self) -> HashMap<String, HashMap<String, zbus::Variant<'static>>> {
        self.snapshots.borrow().info.iter().map(|info| (info.id.clone(), info_fields(info))).collect()
    }

    #[zbus(property)]
    fn pairing(&self) -> bool {
        self.snapshots.borrow().pairing
    }

    #[zbus(signal)]
    async fn pairing_finished(emitter: &SignalEmitter<'_>, device_id: &str, name: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn pairing_failed(emitter: &SignalEmitter<'_>, reason: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn received(emitter: &SignalEmitter<'_>, device_id: &str, kind: &str, text: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn notification_posted(
        emitter: &SignalEmitter<'_>,
        device_id: &str,
        id: &str,
        app: &str,
        title: &str,
        text: &str,
        icon: &[u8],
        actions: Vec<(String, String, bool)>,
        alert: bool,
        replies: Vec<String>,
        category: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn call(
        emitter: &SignalEmitter<'_>,
        device_id: &str,
        state: &str,
        number: &str,
        name: &str,
        app: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn ring_requested(emitter: &SignalEmitter<'_>, device_id: &str, on: bool) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn phone_ringing(emitter: &SignalEmitter<'_>, device_id: &str, on: bool) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn screen_shape(
        emitter: &SignalEmitter<'_>,
        device_id: &str,
        corners: Vec<u16>,
        cutouts: Vec<(u16, u16, u16, u16)>,
    ) -> zbus::Result<()>;

    /// A text the phone received, newer than every text kept for it.
    #[zbus(signal)]
    async fn text_received(
        emitter: &SignalEmitter<'_>,
        device_id: &str,
        id: u64,
        address: &str,
        body: &str,
    ) -> zbus::Result<()>;

    /// Device id to its newest texts `(id, thread, address, body, date in Unix ms, sent)`, newest first, from phones
    /// whose messages switch is on.
    #[zbus(property)]
    fn texts(&self) -> HashMap<String, crate::messages::Texts> {
        self.snapshots.borrow().texts.iter().cloned().collect()
    }

    /// Sends a text through a connected phone whose messages switch is on; returns once the phone reports it sent.
    async fn send_text(&self, device_id: String, to: String, body: String) -> Result<(), LinkError> {
        if !(1..=MAX_NUMBER_LEN).contains(&to.len()) || !(1..=MAX_TEXT_BODY).contains(&body.len()) {
            return Err(LinkError::Rejected("an empty or too long number or text".to_owned()));
        }
        let id = DeviceId::parse(&device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        self.hub.send_text(id, to, body).await.map_err(|failure| match failure {
            SendFailure::Refused(reason) => LinkError::Refused(reason.as_str().to_owned()),
            SendFailure::NotConnected => LinkError::NotConnected(format!("{device_id} is not connected")),
            SendFailure::TimedOut => LinkError::Failed("the phone did not report the text sent in time".to_owned()),
        })
    }

    /// Device id to its newest calls `(number, name or "", date in Unix ms, duration in s, kind)`, newest first, kind
    /// "incoming", "outgoing", or "missed"; from phones whose calls switch is on.
    #[zbus(property)]
    fn calls(&self) -> HashMap<String, crate::messages::Calls> {
        self.snapshots.borrow().calls.iter().cloned().collect()
    }

    /// Device id to why its phone refused the call log: "not-allowed" (its calls switch is off), "denied" (Android
    /// does not let Link read it), or "failed".
    #[zbus(property)]
    fn calls_refused(&self) -> HashMap<String, String> {
        self.snapshots.borrow().calls_refused.iter().cloned().collect()
    }

    /// Places a call on a connected phone whose calls switch is on; its audio stays on the phone. Returns once
    /// Android took the call.
    async fn dial(&self, device_id: String, number: String) -> Result<(), LinkError> {
        if !dialable(&number) {
            return Err(LinkError::Rejected("not a number a phone can dial".to_owned()));
        }
        let id = DeviceId::parse(&device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        self.hub.dial(id, number).await.map_err(|failure| match failure {
            SendFailure::Refused(reason) => LinkError::Refused(reason.as_str().to_owned()),
            SendFailure::NotConnected => LinkError::NotConnected(format!("{device_id} is not connected")),
            SendFailure::TimedOut => LinkError::Failed("the phone did not place the call in time".to_owned()),
        })
    }

    /// Has a connected phone whose browse switch is on take a photo with its camera; returns the photo's browse path
    /// under the Photos root once its user took it (up to 5 minutes), for `ReadFile`.
    async fn take_photo(&self, device_id: String) -> Result<String, LinkError> {
        use crate::messages::PhotoFailure;
        let id = DeviceId::parse(&device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        self.hub.take_photo(id).await.map_err(|failure| match failure {
            PhotoFailure::Refused(reason) => LinkError::Refused(reason.as_str().to_owned()),
            PhotoFailure::NotConnected => LinkError::NotConnected(format!("{device_id} is not connected")),
            PhotoFailure::TimedOut => LinkError::Failed("no photo came in time".to_owned()),
        })
    }

    /// The desktop is joining the phone's hotspot `ssid` to move work off Bluetooth, and leaves its own Wi-Fi for it;
    /// an empty `ssid` means it left, or the join failed.
    #[zbus(signal)]
    async fn hotspot(emitter: &SignalEmitter<'_>, device_id: &str, ssid: &str) -> zbus::Result<()>;

    /// The phone offers its hotspot `ssid` for work too slow for Bluetooth; answer with `AnswerHotspot`. No answer in
    /// 30 s declines it. An empty `ssid` withdraws the question.
    #[zbus(signal)]
    async fn hotspot_requested(emitter: &SignalEmitter<'_>, device_id: &str, ssid: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn notification_removed(emitter: &SignalEmitter<'_>, device_id: &str, id: &str) -> zbus::Result<()>;

    /// Replaces the `(name, command)` lines phones holding the `commands` grant may run under `sh -c`.
    async fn set_commands(&self, commands: Vec<(String, String)>) -> fdo::Result<()> {
        let commands = commands.into_iter().map(|(name, command)| StoredCommand { name, command }).collect();
        if self.hub.set_commands(commands).await {
            Ok(())
        } else {
            Err(fdo::Error::InvalidArgs("at most 64 commands, each with a name and a command line".to_owned()))
        }
    }

    #[zbus(property)]
    fn commands(&self) -> Vec<(String, String)> {
        self.snapshots.borrow().commands.clone()
    }

    /// Records what the calling `link-session` can do, until it calls again or leaves the bus, and tells phones.
    async fn set_session_capabilities(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
        capabilities: Vec<String>,
    ) -> fdo::Result<()> {
        if capabilities.len() > MAX_CAPABILITIES
            || capabilities.iter().any(|entry| entry.is_empty() || entry.len() > MAX_CAPABILITY_LEN)
        {
            return Err(fdo::Error::InvalidArgs("at most 16 capabilities, each 1 to 32 bytes".to_owned()));
        }
        if let Some(peer) = &self.peer {
            self.hub.set_capabilities(peer.clone(), capabilities).await;
            return Ok(());
        }
        let owner = header.sender().ok_or_else(|| fdo::Error::Failed("no sender".to_owned()))?.to_owned();
        let bus = fdo::DBusProxy::new(connection).await?;
        // Subscribed before the owner check, so a caller that leaves meanwhile is not missed.
        let mut gone = bus.receive_name_owner_changed_with_args(&[(0, owner.as_str())]).await?;
        // One watcher per caller: a caller that reports again keeps the one it has.
        if !self.watched.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(owner.to_string()) {
            self.hub.set_capabilities(owner.to_string(), capabilities).await;
            return Ok(());
        }
        self.hub.set_capabilities(owner.to_string(), capabilities).await;
        let (hub, watched) = (self.hub.clone(), self.watched.clone());
        let present = bus.name_has_owner(owner.as_ref().into()).await.unwrap_or(false);
        tokio::spawn(async move {
            if present {
                while let Some(changed) = gone.next().await {
                    if changed.args().is_ok_and(|args| args.new_owner().is_none()) {
                        break;
                    }
                }
            }
            watched.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(owner.as_str());
            hub.capabilities_gone(owner.to_string()).await;
        });
        Ok(())
    }

    #[zbus(property)]
    fn session_capabilities(&self) -> Vec<String> {
        self.snapshots.borrow().capabilities.clone()
    }

    #[zbus(property)]
    fn phone_players(&self) -> HashMap<String, crate::media::PhonePlayer> {
        self.snapshots.borrow().players.iter().cloned().collect()
    }

    /// Sends the lead player of phone `device_id` a media command; `value` counts only for seek and volume.
    async fn phone_player_command(&self, device_id: String, command: String, value: u64) -> Result<(), LinkError> {
        let id = DeviceId::parse(&device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        let kind: MediaCommandKind = serde_json::from_value(serde_json::Value::String(command.clone()))
            .map_err(|_| LinkError::Rejected(format!("unknown command {command}")))?;
        let player =
            self.snapshots.borrow().players.iter().find(|(device, _)| *device == device_id).map(|(_, p)| p.0.clone());
        let player = player.ok_or_else(|| LinkError::Rejected(format!("{id} has no player")))?;
        let value = matches!(kind, MediaCommandKind::Seek | MediaCommandKind::Volume).then_some(value);
        self.send(&device_id, Message::MediaCommand(MediaCommand { player, command: kind, value })).await
    }

    /// One row per paired device: id, name, state, path, rtt in µs, lost packets, outbox depth.
    async fn doctor(&self) -> Vec<(String, String, String, String, u32, u64, u32)> {
        self.hub
            .doctor()
            .await
            .into_iter()
            .map(|c| {
                let rtt = c.rtt.map_or(0, |rtt| u32::try_from(rtt.as_micros()).unwrap_or(u32::MAX));
                let outbox = u32::try_from(c.outbox).unwrap_or(u32::MAX);
                (c.id.to_string(), c.name, c.state.to_owned(), c.path.to_owned(), rtt, c.lost, outbox)
            })
            .collect()
    }

    /// Shows `message`, or a plain ping when empty, on the phone.
    async fn ping(&self, device_id: String, message: String) -> Result<(), LinkError> {
        let id = DeviceId::parse(&device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        let message = (!message.is_empty()).then_some(message);
        Message::Ping(Ping { message: message.clone() })
            .validate()
            .map_err(|error| LinkError::Rejected(error.to_string()))?;
        match self.hub.ping(id, message).await {
            Ok(()) => Ok(()),
            Err(Error::NotConnected) => Err(LinkError::NotConnected(format!("{device_id} is not connected"))),
            Err(Error::Unexpected(_)) => Err(LinkError::Rejected("the phone's Link is too old for pings".to_owned())),
            Err(error) => Err(LinkError::Failed(error.to_string())),
        }
    }

    #[zbus(signal)]
    async fn pinged(emitter: &SignalEmitter<'_>, device_id: &str, message: &str) -> zbus::Result<()>;

    /// A phone holding the input grant, on the same network, asks for this desktop's screen; `source` indexes the
    /// sources last served to it, -1 for the first. `link-session` answers with `ServeRemoteControl`.
    #[zbus(signal)]
    async fn remote_control_requested(emitter: &SignalEmitter<'_>, device_id: &str, source: i32) -> zbus::Result<()>;

    /// The phone ended remote control, or left, or `StopRemoteControl` ended it; `link-session` then stops its capture.
    #[zbus(signal)]
    async fn remote_control_stopped(emitter: &SignalEmitter<'_>, device_id: &str) -> zbus::Result<()>;

    #[cfg(unix)]
    /// Called by `link-session`: shows the phone `stream`, access units in `OpenMirror`'s framing at width x height,
    /// of `sources[current]`, each a (kind, name) with kind "monitor" or "window". A later call replaces the stream;
    /// closing it ends only the stream.
    async fn serve_remote_control(
        &self,
        device_id: String,
        stream: zbus::OwnedFd,
        width: u32,
        height: u32,
        sources: Vec<(String, String)>,
        current: u32,
    ) -> fdo::Result<()> {
        use link_core::proto::message::{RemoteSource, RemoteSourceKind, RemoteStarted};
        let id = DeviceId::parse(&device_id).map_err(|_| fdo::Error::InvalidArgs("not a device id".to_owned()))?;
        let sources = sources
            .into_iter()
            .map(|(kind, name)| {
                let kind: RemoteSourceKind = serde_json::from_value(serde_json::Value::String(kind))
                    .map_err(|_| fdo::Error::InvalidArgs("a source kind is monitor or window".to_owned()))?;
                Ok(RemoteSource { kind, name })
            })
            .collect::<fdo::Result<Vec<_>>>()?;
        let started = RemoteStarted { sources, current };
        Message::RemoteStarted(started.clone())
            .validate()
            .map_err(|error| fdo::Error::InvalidArgs(error.to_string()))?;
        let stream = crate::hub::RemoteStream { socket: stream.into(), width, height, started };
        self.hub.serve_remote(id, stream).await.map_err(fdo::Error::Failed)
    }

    #[cfg(unix)]
    /// Called by `link-session` after `ServeRemoteControl`: the sound of that stream, Opus units in the same framing,
    /// on a socket of its own so a waiting picture does not hold it. The stream's end ends it too.
    async fn serve_remote_sound(&self, device_id: String, stream: zbus::OwnedFd) -> fdo::Result<()> {
        let id = DeviceId::parse(&device_id).map_err(|_| fdo::Error::InvalidArgs("not a device id".to_owned()))?;
        self.hub.serve_remote_sound(id, stream.into()).await.map_err(fdo::Error::Failed)
    }

    /// Called by `link-session` or the desktop shell: ends a phone's remote control, telling it why. While remote
    /// control runs, it emits `RemoteControlStopped`, which ends `link-session`'s screen capture.
    async fn stop_remote_control(&self, device_id: String, reason: String) -> fdo::Result<()> {
        let id = DeviceId::parse(&device_id).map_err(|_| fdo::Error::InvalidArgs("not a device id".to_owned()))?;
        self.hub.stop_remote(id, reason).await;
        Ok(())
    }

    /// The phone's touchpad and keyboard: `move` and `scroll` by (dx, dy) logical pixels; `press`, `release`, and
    /// `click` of the `left`, `right`, or `middle` button in `detail`; `key` with a key name in `detail`; `text` with
    /// the text in `detail`.
    /// A phone pressed play-pause, next, or previous on the media keys player; link-session on macOS presses the key.
    #[zbus(signal)]
    async fn media_key(emitter: &SignalEmitter<'_>, key: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn remote_touch(
        emitter: &SignalEmitter<'_>,
        device_id: &str,
        contacts: Vec<(u8, u32, u32)>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn remote_input(
        emitter: &SignalEmitter<'_>,
        device_id: &str,
        action: &str,
        dx: i32,
        dy: i32,
        detail: &str,
    ) -> zbus::Result<()>;

    /// No more input comes from the phone's session; `link-session` lets go of what it holds down for that phone.
    #[zbus(signal)]
    async fn remote_input_ended(emitter: &SignalEmitter<'_>, id: &str) -> zbus::Result<()>;

    /// A phone with the system grant, or Do Not Disturb sync, asks for a `system-command` (see messages.cddl);
    /// `value` is 0 for a command without one. `link-session` answers `serial` with `SystemResult`; 0 wants no answer.
    #[zbus(signal)]
    async fn system_command(
        emitter: &SignalEmitter<'_>,
        device_id: &str,
        command: &str,
        value: u32,
        serial: u64,
    ) -> zbus::Result<()>;

    /// Called by `link-session`: the desktop's whole state, sent to phones when it changes. Keys, each absent when the
    /// desktop cannot tell: volume (u, percent), muted (b), battery (u), charging (b), brightness (u), locked (b), idle (b), dnd (b),
    /// screen-off (b), and profile (s: power-saver, balanced, performance).
    async fn set_desktop_status(&self, state: HashMap<String, zbus::OwnedVariant>) -> fdo::Result<()> {
        let invalid = |key: &str| fdo::Error::InvalidArgs(format!("{key} is missing or out of range"));
        let percent = |key: &str| {
            state.get(key).and_then(|value| u32::try_from(value).ok()).and_then(|value| u8::try_from(value).ok())
        };
        let flag = |key: &str| state.get(key).and_then(|value| bool::try_from(value).ok());
        let profile = match state.get("profile").map(<&str>::try_from) {
            None => None,
            Some(Ok(name)) => Some(
                serde_json::from_value(serde_json::Value::String(name.to_owned())).map_err(|_| invalid("profile"))?,
            ),
            Some(Err(_)) => return Err(invalid("profile")),
        };
        let status = DesktopStatus {
            volume: percent("volume"),
            muted: flag("muted"),
            battery: percent("battery"),
            charging: flag("charging"),
            brightness: percent("brightness"),
            locked: flag("locked"),
            idle: flag("idle"),
            dnd: flag("dnd"),
            profile,
            screen_off: flag("screen-off"),
        };
        Message::DesktopStatus(status.clone()).validate().map_err(|_| invalid("a percent"))?;
        self.hub.set_desktop_status(status).await;
        Ok(())
    }

    /// Called by `link-session`: the answer to `SystemCommand` `serial`; an empty error means done.
    async fn system_result(&self, device_id: String, serial: u64, error: String) -> fdo::Result<()> {
        let id = DeviceId::parse(&device_id).map_err(|_| fdo::Error::InvalidArgs("not a device id".to_owned()))?;
        self.hub.system_result(id, serial, (!error.is_empty()).then_some(error)).await;
        Ok(())
    }

    /// Sets a phone's media volume (`set-media-volume`, percent), ringer (`set-ringer`: 0 silent, 1 vibrate,
    /// 2 normal), Do Not Disturb (`set-dnd`), Wi-Fi (`set-wifi`), Bluetooth (`set-bluetooth`) or torch (`set-torch`),
    /// 1 or 0, and waits up to 5 s for the phone's answer. Needs the phone's system grant.
    async fn send_system_command(&self, device_id: String, command: String, value: u32) -> Result<(), LinkError> {
        let id = DeviceId::parse(&device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        let kind: SystemCommandKind = serde_json::from_value(serde_json::Value::String(command.clone()))
            .map_err(|_| LinkError::Rejected(format!("unknown command {command}")))?;
        let value = kind.max_value().map(|_| u8::try_from(value).unwrap_or(u8::MAX));
        let command = SystemCommand { command: kind, value };
        Message::SystemCommand(command.clone())
            .validate()
            .map_err(|_| LinkError::Rejected("the value is out of range".to_owned()))?;
        self.hub.send_system_command(id, command).await.map_err(LinkError::Failed)
    }

    /// Connected device id to `(media volume, ringer, dnd, locked)`: a percent or -1; normal, vibrate, silent, or
    /// empty; 1, 0, or -1 when the phone does not say.
    #[zbus(property)]
    fn device_controls(&self) -> HashMap<String, (i32, String, i32, i32)> {
        self.snapshots.borrow().controls.iter().cloned().collect()
    }

    /// Connected device id to `(wifi, bluetooth, torch)`: 1, 0, or -1 when the phone does not say; only phones with
    /// `feature:phone-toggles` appear.
    #[zbus(property)]
    fn device_toggles(&self) -> HashMap<String, (i32, i32, i32)> {
        self.snapshots.borrow().toggles.iter().cloned().collect()
    }
}

impl Link {
    /// Sends an unacknowledged message to a connected device.
    async fn browse(&self, device_id: &str, request: browse::Request) -> Result<browse::Answer, LinkError> {
        let id = DeviceId::parse(device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        self.hub.browse(id, request).await.map_err(|failure| browse_error(device_id, failure))
    }

    async fn send(&self, device_id: &str, message: Message) -> Result<(), LinkError> {
        let id = DeviceId::parse(device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        message.validate().map_err(|error| LinkError::Rejected(error.to_string()))?;
        let session = match self.hub.session(id.clone(), phone_requires(&message)).await {
            Ok(session) => session,
            Err(Gate::NotConnected) => return Err(LinkError::NotConnected(format!("{id} is not connected"))),
            Err(Gate::NotShared) => return Err(LinkError::Refused("not-allowed".to_owned())),
        };
        session.send(message).await.map_err(|error| LinkError::Failed(error.to_string()))
    }
}

fn browse_error(device_id: &str, failure: browse::Failure) -> LinkError {
    match failure {
        browse::Failure::Refused(reason) => LinkError::Refused(reason.as_str().to_owned()),
        browse::Failure::NotConnected => LinkError::NotConnected(format!("{device_id} is not connected")),
        browse::Failure::TimedOut => LinkError::Failed("the phone did not answer in time".to_owned()),
        browse::Failure::Malformed => LinkError::Failed("the phone's answer broke the protocol".to_owned()),
    }
}

async fn emit_input(emitter: &SignalEmitter<'_>, id: &DeviceId, input: RemoteInput) -> zbus::Result<()> {
    if input.action == InputAction::Touch {
        let contacts = input.contacts.unwrap_or_default().iter().map(|c| (c.id, c.x, c.y)).collect();
        return Link::remote_touch(emitter, id.as_str(), contacts).await;
    }
    let static_detail = match input.action {
        InputAction::Press | InputAction::Release | InputAction::Click => input.button.map(input_button_name),
        InputAction::Key => input.key.map(input_key_name),
        _ => None,
    };
    let text_detail = match input.action {
        InputAction::Text | InputAction::Shortcut => input.text,
        _ => None,
    };
    let detail = static_detail.or(text_detail.as_deref()).unwrap_or("");
    let (dx, dy) = (input.dx.unwrap_or_default(), input.dy.unwrap_or_default());
    Link::remote_input(emitter, id.as_str(), input_action_name(input.action), dx, dy, detail).await
}

const fn input_action_name(action: InputAction) -> &'static str {
    match action {
        InputAction::Move => "move",
        InputAction::Point => "point",
        InputAction::Scroll => "scroll",
        InputAction::Press => "press",
        InputAction::Release => "release",
        InputAction::Click => "click",
        InputAction::Key => "key",
        InputAction::Text => "text",
        InputAction::Shortcut => "shortcut",
        InputAction::Touch => "touch",
    }
}

const fn input_button_name(button: link_core::proto::message::InputButton) -> &'static str {
    match button {
        link_core::proto::message::InputButton::Left => "left",
        link_core::proto::message::InputButton::Right => "right",
        link_core::proto::message::InputButton::Middle => "middle",
    }
}

const fn input_key_name(key: link_core::proto::message::InputKey) -> &'static str {
    use link_core::proto::message::InputKey;
    match key {
        InputKey::Enter => "enter",
        InputKey::Backspace => "backspace",
        InputKey::Delete => "delete",
        InputKey::Escape => "escape",
        InputKey::Tab => "tab",
        InputKey::Space => "space",
        InputKey::Left => "left",
        InputKey::Right => "right",
        InputKey::Up => "up",
        InputKey::Down => "down",
        InputKey::Home => "home",
        InputKey::End => "end",
        InputKey::PageUp => "page-up",
        InputKey::PageDown => "page-down",
        InputKey::F5 => "f5",
    }
}

/// A unit enum's name on the wire, such as `page-down`.
fn wire_name(value: &impl serde::Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        _ => String::new(),
    }
}

/// (device id, id, app, title, text, icon, actions, replies, category), an action as (id, label, takes a reply).
type LiveNotification = (String, String, String, String, String, Vec<u8>, Vec<Action>, Vec<String>, String);
type Action = (String, String, bool);

fn actions(buttons: Vec<NotificationButton>) -> Vec<Action> {
    buttons.into_iter().map(|action| (action.id, action.label, action.reply)).collect()
}

fn live_notification((device, live): (DeviceId, NotificationPosted)) -> LiveNotification {
    let icon = live.icon.unwrap_or_default();
    let actions = actions(live.actions);
    (device.to_string(), live.id, live.app, live.title, live.text, icon, actions, live.replies, live.category)
}

async fn emit_posted(
    emitter: &SignalEmitter<'_>,
    id: &DeviceId,
    posted: NotificationPosted,
    alert: bool,
) -> zbus::Result<()> {
    let actions = actions(posted.actions);
    let icon = posted.icon.unwrap_or_default();
    Link::notification_posted(
        emitter,
        id.as_str(),
        &posted.id,
        &posted.app,
        &posted.title,
        &posted.text,
        &icon,
        actions,
        alert,
        posted.replies,
        &posted.category,
    )
    .await
}

/// A viewer's codecs besides H.264 ("hevc", "av1"), best first.
#[cfg(unix)]
fn parse_codecs(codecs: &[String]) -> Result<Vec<link_core::proto::message::Codec>, LinkError> {
    if codecs.len() > link_core::proto::message::MAX_MIRROR_CODECS {
        return Err(LinkError::Rejected("too many codecs".to_owned()));
    }
    codecs
        .iter()
        .map(|name| match name.as_str() {
            "hevc" => Ok(link_core::proto::message::Codec::Hevc),
            "av1" => Ok(link_core::proto::message::Codec::Av1),
            _ => Err(LinkError::Rejected(format!("unknown codec {name}"))),
        })
        .collect()
}

impl Link {
    /// Refuses at once a phone whose `DeviceInfo` field for `audio` is not ready.
    fn capture_ready(&self, device_id: &str, audio: Capture) -> Result<(), LinkError> {
        DeviceId::parse(device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        let snapshots = self.snapshots.borrow();
        let info = snapshots.info.iter().find(|info| info.id == device_id);
        match info.map(|info| match audio {
            Capture::Mic => info.mic,
            Capture::Sound => info.sound,
            Capture::Camera(_) => info.camera,
        }) {
            None => Err(LinkError::Rejected("not a paired device".to_owned())),
            Some("") => Err(LinkError::Refused("unavailable".to_owned())),
            Some("ready") => Ok(()),
            Some(_) => Err(LinkError::Failed(format!("that phone's {} is already on", audio.name()))),
        }
    }

    #[cfg(unix)]
    async fn open_capture(
        &self,
        device_id: String,
        audio: Capture,
        codecs: Vec<link_core::proto::message::Codec>,
    ) -> Result<crate::mirror::Opened, LinkError> {
        use crate::mirror::Failure;
        let id = DeviceId::parse(&device_id).map_err(|_| LinkError::Rejected("not a device id".to_owned()))?;
        match self.hub.open_capture(id, audio, codecs).await {
            Ok(opened) => Ok(opened),
            Err(Failure::NotConnected) => Err(LinkError::NotConnected(format!("{device_id} is not connected"))),
            Err(Failure::Busy) => Err(LinkError::Failed(format!("that phone's {} is already on", audio.name()))),
            Err(Failure::Refused(reason)) => Err(LinkError::Refused(reason)),
            Err(Failure::TimedOut) => Err(LinkError::Failed("nobody allowed it on the phone in time".to_owned())),
            Err(error) => Err(LinkError::Failed(format!("{error:?}"))),
        }
    }
}

impl Link {
    async fn decide(&self, transfer_id: &str, accept: bool) -> Result<(), LinkError> {
        let id = parse_transfer(transfer_id)?;
        if self.hub.decide(id, accept).await {
            Ok(())
        } else {
            Err(LinkError::Rejected(format!("transfer {id} is not waiting for an answer")))
        }
    }
}

fn parse_transfer(text: &str) -> Result<TransferId, LinkError> {
    TransferId::parse_hex(text).ok_or_else(|| LinkError::Rejected("not a transfer id".to_owned()))
}

fn info_fields(info: &crate::hub::DeviceInfo) -> HashMap<String, zbus::Variant<'static>> {
    let mut fields = HashMap::from([
        ("last_seen".to_owned(), info.last_seen.into()),
        ("transport".to_owned(), info.transport.into()),
        ("link".to_owned(), info.link.into()),
        ("connected".to_owned(), (info.link == "live").into()),
        ("speaker".to_owned(), info.speaker.into()),
        ("mic".to_owned(), info.mic.into()),
        ("sound".to_owned(), info.sound.into()),
        ("camera".to_owned(), info.camera.into()),
        ("remote_control".to_owned(), info.remote_control.into()),
    ]);
    if let Some((free, total)) = info.storage {
        fields.insert("storage_free".to_owned(), free.into());
        fields.insert("storage_total".to_owned(), total.into());
    }
    if let Some(battery) = info.battery {
        fields.insert("battery".to_owned(), i32::from(battery).into());
    }
    fields
}

async fn forward_transfer(emitter: &SignalEmitter<'_>, signal: Signal) -> zbus::Result<()> {
    match signal {
        Signal::Offered { id, device, files } => Link::transfer_offered(emitter, &id.to_hex(), &device, files).await,
        Signal::Progress { id, bytes, total } => Link::transfer_progress(emitter, &id.to_hex(), bytes, total).await,
        Signal::Finished { id, status, paths } => {
            let paths = paths.iter().map(|path| path.to_string_lossy().into_owned()).collect();
            Link::transfer_finished(emitter, &id.to_hex(), status.as_str(), paths).await
        }
    }
}

pub async fn serve(
    bus: &zbus::Connection,
    hub: HubHandle,
    snapshots: watch::Receiver<Snapshot>,
    nearby: watch::Receiver<Vec<(String, String)>>,
) -> anyhow::Result<()> {
    bus.object_server().at(PATH, Link::new(hub, snapshots, nearby, None)).await?;
    Ok(())
}

/// Turns hub snapshots into `PropertiesChanged` and hub events into signals.
pub async fn forward(
    bus: &zbus::Connection,
    mut snapshots: watch::Receiver<Snapshot>,
    mut events: mpsc::Receiver<Event>,
    mut nearby: watch::Receiver<Vec<(String, String)>>,
) -> anyhow::Result<()> {
    let link = bus.object_server().interface::<_, Link>(PATH).await?;
    let emitter = link.signal_emitter();
    let mut last = snapshots.borrow_and_update().clone();
    let mut pending_event: Option<Event> = None;
    loop {
        if let Some(event) = pending_event.take() {
            pending_event = dispatch_event(emitter, event, &mut events).await?;
            continue;
        }
        tokio::select! {
            changed = snapshots.changed() => {
                changed?;
                let next = snapshots.borrow_and_update().clone();
                if next.devices != last.devices {
                    let connected = next.devices.iter().filter(|device| device.2).map(|device| device.0.as_str()).collect();
                    link.get().await.forget_recent(&connected);
                    link.get().await.devices_changed(emitter).await?;
                }
                if next.info != last.info {
                    link.get().await.device_info_changed(emitter).await?;
                }
                if next.pairing != last.pairing {
                    link.get().await.pairing_changed(emitter).await?;
                }
                if next.auto_accept != last.auto_accept {
                    link.get().await.auto_accept_changed(emitter).await?;
                }
                if next.paused != last.paused {
                    link.get().await.paused_changed(emitter).await?;
                }
                if next.grants != last.grants {
                    link.get().await.grants_changed(emitter).await?;
                }
                if next.status != last.status {
                    link.get().await.device_status_changed(emitter).await?;
                }
                if next.controls != last.controls {
                    link.get().await.device_controls_changed(emitter).await?;
                }
                if next.toggles != last.toggles {
                    link.get().await.device_toggles_changed(emitter).await?;
                }
                if next.notifications_off != last.notifications_off {
                    link.get().await.notifications_off_changed(emitter).await?;
                }
                if next.notification_counts != last.notification_counts {
                    link.get().await.notification_counts_changed(emitter).await?;
                }
                if next.notify_locked != last.notify_locked {
                    link.get().await.notifications_while_locked_changed(emitter).await?;
                }
                if next.localsend != last.localsend {
                    link.get().await.local_send_visible_changed(emitter).await?;
                }
                if next.lan != last.lan {
                    link.get().await.lan_state_changed(emitter).await?;
                }
                if next.keep_awake != last.keep_awake {
                    link.get().await.keep_awake_changed(emitter).await?;
                }
                if next.contacts != last.contacts {
                    link.get().await.contacts_changed(emitter).await?;
                }
                if next.texts != last.texts {
                    link.get().await.texts_changed(emitter).await?;
                }
                if next.calls != last.calls {
                    link.get().await.calls_changed(emitter).await?;
                }
                if next.calls_refused != last.calls_refused {
                    link.get().await.calls_refused_changed(emitter).await?;
                }
                if next.commands != last.commands {
                    link.get().await.commands_changed(emitter).await?;
                }
                if next.capabilities != last.capabilities {
                    link.get().await.session_capabilities_changed(emitter).await?;
                }
                if next.players != last.players {
                    link.get().await.phone_players_changed(emitter).await?;
                }
                last = next;
            }
            changed = nearby.changed() => {
                changed?;
                link.get().await.nearby_changed(emitter).await?;
            }
            Some(event) = events.recv() => {
                pending_event = dispatch_event(emitter, event, &mut events).await?;
            }
        }
    }
}

/// Dispatches one hub event as a D-Bus signal; consecutive motion inputs already queued for the same phone are
/// coalesced into one signal while preserving exact causal order with any discrete action or other event.
async fn dispatch_event(
    emitter: &SignalEmitter<'_>,
    event: Event,
    events: &mut mpsc::Receiver<Event>,
) -> zbus::Result<Option<Event>> {
    match event {
        Event::PairingFinished { id, name } => Link::pairing_finished(emitter, id.as_str(), &name).await?,
        Event::PairingFailed { reason } => Link::pairing_failed(emitter, &reason).await?,
        Event::Received { id, share } => {
            Link::received(emitter, id.as_str(), share.kind.as_str(), &share.text).await?;
        }
        Event::Transfer(signal) => forward_transfer(emitter, signal).await?,
        Event::ClipboardOffered { from, id, mimes, size } => {
            Link::clipboard_offered(emitter, from.as_str(), id, mimes, size).await?;
        }
        Event::NotificationPosted { id, posted, alert } => emit_posted(emitter, &id, posted, alert).await?,
        Event::RingRequested { id, on } => Link::ring_requested(emitter, id.as_str(), on).await?,
        Event::PhoneRinging { id, on } => Link::phone_ringing(emitter, id.as_str(), on).await?,
        Event::ScreenShape { id, shape } => {
            let cutouts = shape.cutouts.iter().map(|rect| (rect.x, rect.y, rect.width, rect.height)).collect();
            Link::screen_shape(emitter, id.as_str(), shape.corners.to_vec(), cutouts).await?;
        }
        Event::Hotspot { id, ssid } => Link::hotspot(emitter, id.as_str(), &ssid.unwrap_or_default()).await?,
        Event::HotspotAsk { id, ssid } => Link::hotspot_requested(emitter, id.as_str(), &ssid).await?,
        Event::TextReceived { id, text } => {
            Link::text_received(emitter, id.as_str(), text.id, &text.address, &text.body).await?;
        }
        Event::RemoteRequested { id, source } => {
            let source = source.and_then(|source| i32::try_from(source).ok()).unwrap_or(-1);
            Link::remote_control_requested(emitter, id.as_str(), source).await?;
        }
        Event::RemoteInputEnded { id } => Link::remote_input_ended(emitter, id.as_str()).await?,
        Event::RemoteStopped { id } => Link::remote_control_stopped(emitter, id.as_str()).await?,
        Event::Pinged { id, message } => {
            Link::pinged(emitter, id.as_str(), &message.unwrap_or_default()).await?;
        }
        Event::SharingAnswered { id, feature, allowed } => {
            Link::sharing_answered(emitter, id.as_str(), &feature, allowed).await?;
        }
        Event::RemoteInput { id, input } => {
            let (input, deferred) = coalesce_remote_input(&id, input, events);
            emit_input(emitter, &id, input).await?;
            return Ok(deferred);
        }
        Event::MediaKey { key } => Link::media_key(emitter, key).await?,
        Event::SystemCommand { id, serial, command } => {
            let name = wire_name(&command.command);
            let value = u32::from(command.value.unwrap_or(0));
            Link::system_command(emitter, id.as_str(), &name, value, serial).await?;
        }
        Event::Call { id, call } => {
            let (number, name) = (call.number.unwrap_or_default(), call.name.unwrap_or_default());
            let app = call.app.unwrap_or_default();
            Link::call(emitter, id.as_str(), call.state.as_str(), &number, &name, &app).await?;
        }
        Event::NotificationRemoved { id, notification } => {
            Link::notification_removed(emitter, id.as_str(), &notification).await?;
        }
    }
    Ok(None)
}

fn coalesce_remote_input(
    id: &DeviceId,
    mut current: RemoteInput,
    events: &mut mpsc::Receiver<Event>,
) -> (RemoteInput, Option<Event>) {
    if !is_coalescable(&current) {
        return (current, None);
    }
    while let Ok(next) = events.try_recv() {
        match next {
            Event::RemoteInput { id: next_id, input } if next_id == *id && try_merge_input(&mut current, &input) => {}
            other => return (current, Some(other)),
        }
    }
    (current, None)
}

fn is_coalescable(input: &RemoteInput) -> bool {
    match input.action {
        InputAction::Move | InputAction::Scroll | InputAction::Point => true,
        InputAction::Touch => input.contacts.as_ref().is_some_and(|c| !c.is_empty()),
        _ => false,
    }
}

fn try_merge_input(current: &mut RemoteInput, next: &RemoteInput) -> bool {
    if current.action != next.action || !is_coalescable(next) {
        return false;
    }
    match current.action {
        InputAction::Move | InputAction::Scroll => {
            let dx = current.dx.unwrap_or(0).saturating_add(next.dx.unwrap_or(0));
            let dy = current.dy.unwrap_or(0).saturating_add(next.dy.unwrap_or(0));
            current.dx = Some(dx);
            current.dy = Some(dy);
            true
        }
        InputAction::Point => {
            current.dx = next.dx;
            current.dy = next.dy;
            true
        }
        InputAction::Touch => {
            current.contacts.clone_from(&next.contacts);
            true
        }
        _ => false,
    }
}

/// The name other devices see: hostnamed's pretty name, else the host's own name.
pub async fn device_name() -> String {
    let name = match pretty_name().await {
        Some(name) if !name.trim().is_empty() => name,
        _ => host_name(),
    };
    let name: String = name.trim().chars().take(MAX_NAME_LEN).collect();
    if name.is_empty() { UNNAMED.to_owned() } else { name }
}

/// hostnamed's pretty name, where there is a system bus.
#[cfg(unix)]
async fn pretty_name() -> Option<String> {
    let system = zbus::Connection::system().await.ok()?;
    let proxy = zbus::Proxy::new(
        &system,
        "org.freedesktop.hostname1",
        "/org/freedesktop/hostname1",
        "org.freedesktop.hostname1",
    )
    .await
    .ok()?;
    proxy.get_property::<String>("PrettyHostname").await.ok()
}

#[cfg(windows)]
#[expect(clippy::unused_async, reason = "the Unix twin's signature")]
async fn pretty_name() -> Option<String> {
    None
}

#[cfg(not(any(target_os = "macos", windows)))]
const UNNAMED: &str = "Linux desktop";
#[cfg(target_os = "macos")]
const UNNAMED: &str = "Mac";
#[cfg(windows)]
const UNNAMED: &str = "Windows PC";

#[cfg(not(any(target_os = "macos", windows)))]
fn host_name() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default()
}

/// The Computer Name from Sharing settings.
#[cfg(target_os = "macos")]
fn host_name() -> String {
    std::process::Command::new("scutil")
        .args(["--get", "ComputerName"])
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default()
}

/// The computer's `NetBIOS` name, as Windows sets it for every process; at most 15 characters.
#[cfg(windows)]
fn host_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

/// A pull's byte count, or the error for the caller.
fn pulled(result: Result<u64, Error>, device_id: &str) -> Result<u64, LinkError> {
    match result {
        Ok(bytes) => Ok(bytes),
        Err(Error::NotConnected) => Err(LinkError::NotConnected(format!("{device_id} is not connected"))),
        Err(error) => Err(LinkError::Failed(error.to_string())),
    }
}

/// `data` in a new anonymous file, read from its start.
fn written(data: &[u8]) -> std::io::Result<File> {
    use std::io::{Seek as _, Write as _};
    let mut file = link_api::anonymous_file()?;
    file.write_all(data)?;
    file.seek(std::io::SeekFrom::Start(0))?;
    Ok(file)
}

#[cfg(all(test, unix))]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};
    use std::time::Duration;

    use futures_util::StreamExt;
    use link_core::control::Control;
    use link_core::identity::Identity;
    use link_core::inbox::Inbox;
    use link_core::proto::VERSION;
    use link_core::proto::message::{Hello, SHARING_ASK, SharingAnswer, SharingAsk};
    use link_core::proto::session::Role;
    use link_core::session::{SessionEvent, SessionHandle, session};
    use link_core::store::{Peer, Store};
    use link_core::tls::ServerPin;
    use link_core::transfer;
    use link_core::transport::{Dialer, PathServer};
    use link_core::wire::Connection;
    use tokio::sync::mpsc;

    use super::*;
    use crate::desktop_media;
    use crate::hub::Hub;
    use crate::localsend;
    use crate::paths::Paths;

    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn connect_phone(
        hub: &HubHandle,
        server: &PathServer,
        desk: &Identity,
        phone: &Identity,
        features: Vec<&str>,
    ) -> (SessionHandle, mpsc::Receiver<SessionEvent>) {
        let dialer = Dialer::new(phone).expect("dialer");
        let addr = server.endpoint.local_addr().expect("addr");
        let (connected, accepted) = tokio::join!(dialer.dial(addr, ServerPin::Key(desk.spki().fingerprint())), async {
            server.endpoint.accept().await.expect("incoming").await.expect("accept")
        });
        let (phone_conn, desk_conn) =
            (Connection::from(connected.expect("dial").connection), Connection::from(accepted));
        let phone_hello = Hello {
            version: VERSION,
            name: "phone".to_owned(),
            addresses: features.into_iter().map(str::to_owned).collect(),
        };
        let desk_hello = Hello { version: VERSION, name: "desk".to_owned(), addresses: Vec::new() };
        let (phone_ctrl, desk_ctrl) = tokio::try_join!(
            async {
                let mut ctrl = Control::open(&phone_conn, None).await?;
                ctrl.hello_as_client(phone_hello.clone()).await?;
                Ok::<_, Error>(ctrl)
            },
            async {
                let mut ctrl = Control::accept(&desk_conn, None).await?;
                ctrl.hello_as_server(desk_hello).await?;
                Ok(ctrl)
            }
        )
        .expect("handshake");
        let (phone_events_tx, phone_events) = mpsc::channel(16);
        let phone_route = link_core::session::Route {
            peer: desk.spki().device_id(),
            events: phone_events_tx,
            transfers: hub.transfers().clone(),
            heartbeat: link_core::session::HeartbeatMode::TransportOnly,
            path: None,
        };
        let (phone_s, phone_a) = session(phone_conn, phone_ctrl, Role::Phone, phone_route);
        let id = phone.spki().device_id();
        let (desk_s, desk_a) = session(desk_conn, desk_ctrl, Role::Desktop, hub.route(id.clone()));
        tokio::spawn(phone_a.run());
        tokio::spawn(desk_a.run());
        hub.connected(id, phone_hello, desk_s).await;
        (phone_s, phone_events)
    }

    fn method_error(error: &zbus::Error) -> (&str, &str) {
        match error {
            zbus::Error::MethodError(name, detail, _) => (name.as_str(), detail.as_deref().unwrap_or("")),
            other => panic!("expected D-Bus MethodError, got {other:?}"),
        }
    }

    #[tokio::test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn ask_sharing_checks_feature_and_forwards_ask_and_answer() {
        let dir = std::env::temp_dir().join(format!("link-dbus-ask-{}", std::process::id()));
        let paths = Paths {
            state: dir.clone(),
            identity: dir.join("id.pk8"),
            sealed_identity: dir.join("id.cred"),
            devices: dir.join("devices.json"),
            downloads: dir.join("dl"),
            art: dir.join("art"),
            notifications: dir.join("notif"),
        };
        std::fs::create_dir_all(&paths.downloads).expect("dirs");
        let (desk, old_phone, new_phone) =
            (Identity::generate().expect("k"), Identity::generate().expect("k"), Identity::generate().expect("k"));
        let mut store = Store::default();
        store.peers.push(Peer::new(old_phone.spki(), "old".to_owned()));
        store.peers.push(Peer::new(new_phone.spki(), "new".to_owned()));
        let server = PathServer::bind(&desk, SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).expect("server");
        let inbox = Inbox::new(paths.downloads.clone(), &paths.state).expect("inbox");
        let (transfers, _ta, transfer_events) = transfer::transfers(inbox);
        let (_ls_actor, localsend, _ls_nearby) = localsend::LocalSend::new(
            &paths.state,
            paths.downloads.clone(),
            "desk".to_owned(),
            mpsc::unbounded_channel().0,
        )
        .expect("ls");
        let (desktop_media, _mr) = desktop_media::channel();
        let hub_transfers = crate::hub::Transfers {
            handle: transfers,
            events: transfer_events,
            localsend,
            localsend_signals: mpsc::unbounded_channel().1,
        };
        let (mut hub, handle, snapshots, events) =
            Hub::new(desk.spki().clone(), store, paths, desktop_media, hub_transfers, server.puncher.clone(), None);
        tokio::spawn(async move { hub.run(std::future::pending()).await });
        let (server_sock, client_sock) = tokio::net::UnixStream::pair().expect("pair");
        let (_nearby_tx, nearby) = watch::channel(Vec::new());
        let link = Link::new(handle.clone(), snapshots.clone(), nearby.clone(), None);
        let (server_conn, client_conn) = tokio::try_join!(
            zbus::connection::Builder::unix_stream(server_sock.into_std().expect("std"))
                .server(zbus::Guid::generate())
                .p2p()
                .serve_at(PATH, link)
                .build(),
            zbus::connection::Builder::unix_stream(client_sock.into_std().expect("std")).p2p().build(),
        )
        .expect("p2p dbus");
        tokio::spawn(async move { drop(forward(&server_conn, snapshots, events, nearby).await) });
        let proxy = link_api::Link1Proxy::new(&client_conn).await.expect("proxy");
        let mut answered = proxy.receive_sharing_answered().await.expect("signal stream");

        let old_id = old_phone.spki().device_id().to_string();
        let new_id = new_phone.spki().device_id().to_string();
        assert_eq!(
            method_error(&proxy.ask_sharing(&old_id, "browse").await.expect_err("not connected")).0,
            "org.andromeda.Link1.Error.NotConnected"
        );

        let (_old_s, _old_events) = connect_phone(&handle, &server, &desk, &old_phone, vec![]).await;
        let (new_s, mut new_events) = connect_phone(&handle, &server, &desk, &new_phone, vec![SHARING_ASK]).await;
        assert_eq!(
            method_error(&proxy.ask_sharing(&new_id, "commands").await.expect_err("rejected")).0,
            "org.andromeda.Link1.Error.Rejected"
        );
        assert_eq!(
            method_error(&proxy.ask_sharing(&old_id, "browse").await.expect_err("refused")),
            ("org.andromeda.Link1.Error.Refused", "update")
        );

        proxy.ask_sharing(&new_id, "browse").await.expect("ask browse");
        let wait = Duration::from_secs(5);
        let SessionEvent::Message { message, .. } =
            tokio::time::timeout(wait, new_events.recv()).await.expect("t").expect("msg")
        else {
            panic!("expected Message");
        };
        assert_eq!(message, Message::SharingAsk(SharingAsk { feature: "browse".to_owned() }));

        new_s
            .send(Message::SharingAnswer(SharingAnswer { feature: "browse".to_owned(), allowed: true }))
            .await
            .expect("answer");
        let signal = tokio::time::timeout(wait, answered.next()).await.expect("signal").expect("some");
        let args = signal.args().expect("args");
        assert_eq!((*args.device_id(), *args.feature(), *args.allowed()), (new_id.as_str(), "browse", true));
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    #[expect(clippy::expect_used, reason = "test")]
    fn coalesce_remote_input_merges_motion_and_preserves_discrete_order() {
        let id = DeviceId::parse(&"a".repeat(32)).expect("id");
        let (tx, mut rx) = mpsc::channel(8);
        let mv = |dx, dy| RemoteInput {
            action: InputAction::Move,
            dx: Some(dx),
            dy: Some(dy),
            button: None,
            key: None,
            text: None,
            contacts: None,
        };
        let click = RemoteInput {
            action: InputAction::Click,
            dx: None,
            dy: None,
            button: Some(link_core::proto::message::InputButton::Left),
            key: None,
            text: None,
            contacts: None,
        };
        tx.try_send(Event::RemoteInput { id: id.clone(), input: mv(4, -2) }).expect("send");
        tx.try_send(Event::RemoteInput { id: id.clone(), input: mv(6, 5) }).expect("send");
        tx.try_send(Event::RemoteInput { id: id.clone(), input: click.clone() }).expect("send");
        let (merged, deferred) = coalesce_remote_input(&id, mv(1, 1), &mut rx);
        assert_eq!((merged.dx, merged.dy), (Some(11), Some(4)));
        assert!(matches!(deferred, Some(Event::RemoteInput { input, .. }) if input == click));
    }
}
