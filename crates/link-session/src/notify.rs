//! Phone notifications shown through the session's `org.freedesktop.Notifications` server, with their actions and
//! inline reply.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;

use zbus::Variant;
use zbus::names::UniqueName;

use crate::link::Link;
use crate::shown::{self, Seen, Shown};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const ACTION_PREFIX: &str = "phone:";
const INLINE_REPLY: &str = "inline-reply";
/// The Andromeda shell sends the reply text as an `ActionInvoked` key; KDE sends `NotificationReplied`.
const INLINE_REPLY_PREFIX: &str = "inline-reply::";
/// The `NotificationClosed` reason for a user's dismissal.
const EXPIRED: u32 = 1;
const DISMISSED: u32 = 2;
const MAX_ICON_SIDE: u32 = 256;
/// Phone notifications on show per phone; older ones fold into one "N more from <phone>".
const MAX_SHOWN: usize = 5;
const SCREENSAVER: &str = "org.freedesktop.ScreenSaver";
const SCREENSAVER_PATH: &str = "/org/freedesktop/ScreenSaver";
/// `<device id>/<app>`: the shell's notification center groups by it.
const GROUP_HINT: &str = "x-andromeda-group";
const CAPABILITIES_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

pub struct Posted {
    pub device: String,
    pub id: String,
    pub app: String,
    pub title: String,
    pub text: String,
    /// PNG, or empty.
    pub icon: Vec<u8>,
    /// `(action id, label, takes a reply)`.
    pub actions: Vec<(String, String, bool)>,
    /// False: replace the shown one without a sound.
    pub alert: bool,
    /// Android's, or empty.
    pub category: String,
}

impl From<&link_api::NotificationPostedArgs<'_>> for Posted {
    fn from(args: &link_api::NotificationPostedArgs<'_>) -> Self {
        Self {
            device: args.device_id.to_owned(),
            id: args.id.to_owned(),
            app: args.app.to_owned(),
            title: args.title.to_owned(),
            text: args.text.to_owned(),
            icon: args.icon.clone(),
            actions: args.actions.iter().map(|&(id, label, reply)| (id.to_owned(), label.to_owned(), reply)).collect(),
            alert: args.alert,
            category: args.category.to_owned(),
        }
    }
}

impl From<LiveNotification> for Posted {
    fn from((device, id, app, title, text, icon, actions, _, category): LiveNotification) -> Self {
        Self { device, id, app, title, text, icon, actions, alert: false, category }
    }
}

impl Posted {
    /// Of what the user reads.
    fn digest(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        (&self.app, &self.title, &self.text).hash(&mut hasher);
        hasher.finish()
    }

    fn is(&self, device: &str, id: &str) -> bool {
        self.device == device && self.id == id
    }
}

/// `LiveNotifications`' (device id, id, app, title, text, icon, actions, replies, category).
type LiveNotification =
    (String, String, String, String, String, Vec<u8>, Vec<(String, String, bool)>, Vec<String>, String);

/// The lock's `ActiveChanged` signals, and changes of `NotificationsWhileLocked` and `NotificationsOff`.
pub type Watches = (
    zbus::proxy::SignalStream<'static>,
    zbus::proxy::PropertyStream<'static, bool>,
    zbus::proxy::PropertyStream<'static, Vec<String>>,
);

struct Mirrored {
    device: String,
    id: String,
    reply_action: Option<String>,
    acted: bool,
    /// Its banner timed out: it no longer counts against [`MAX_SHOWN`].
    expired: bool,
    icon: Option<PathBuf>,
    /// Order of showing, so the cap folds the oldest.
    seq: u64,
}

pub struct Notifications {
    pub proxy: zbus::Proxy<'static>,
    link: Link,
    /// The notification server, as [`Shown::server`] names it.
    server: Option<String>,
    inline_reply: bool,
    /// Turns a phone's text into a body: escaped for a server that reads markup.
    body: fn(&str) -> String,
    icons: PathBuf,
    shown: HashMap<u32, Mirrored>,
    next_seq: u64,
    /// The live posts the user was shown, by (device id, id), to [`Posted::digest`].
    seen: HashMap<(String, String), u64>,
    /// Where the next run finds them; None without a home.
    saves: Option<PathBuf>,
    /// What is there now; None until [`Notifications::catch_up`] of the first run, which finds no file and so cannot
    /// tell which live posts the user was shown.
    saved: Option<Shown>,
    /// Per phone: the ids the cap folded away, and the shown id of the "N more" summary that counts them.
    folded: HashMap<String, (Vec<String>, u32)>,
    /// The desktop is locked, and whether phone notifications show then anyway.
    locked: bool,
    show_locked: bool,
    /// Posts held while locked, and the shown id of the notification that counts them.
    held: Vec<Posted>,
    count: u32,
    /// Phones whose notification access is off, to the shown id of the notice saying so.
    access_off: HashMap<String, u32>,
}

impl Notifications {
    pub async fn connect(bus: &zbus::Connection, link: Link) -> zbus::Result<Self> {
        let proxy = zbus::Proxy::new_owned(bus.clone(), SERVICE, PATH, SERVICE).await?;
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(std::env::temp_dir, PathBuf::from);
        let mut notifications = Self {
            proxy,
            link,
            server: None,
            inline_reply: false,
            body: str::to_owned,
            icons: runtime.join("andromeda-link-session"),
            shown: HashMap::new(),
            next_seq: 0,
            seen: HashMap::new(),
            saves: shown::dir(),
            saved: None,
            folded: HashMap::new(),
            locked: false,
            show_locked: false,
            held: Vec::new(),
            count: 0,
            access_off: HashMap::new(),
        };
        notifications.ask_server().await;
        notifications.load().await;
        Ok(notifications)
    }

    /// Reads who the notification server is and what it can do. Without one yet, the clipboard and input still work;
    /// a later server is used. The bound keeps a server whose activation hangs (Plasma's outside Plasma) from holding
    /// up the start.
    async fn ask_server(&mut self) {
        self.server = None;
        let query = tokio::time::timeout(CAPABILITIES_TIMEOUT, self.proxy.call_method("GetCapabilities", &()));
        let reply = match query.await {
            Ok(Ok(reply)) => reply,
            Ok(Err(error)) => return log::warn!("no notification server: {error}"),
            Err(_) => return log::warn!("no notification server: it did not answer in time"),
        };
        self.server = reply.header().sender().map(|sender| self.server_name(sender));
        let capabilities: Vec<String> = reply.body().deserialize().unwrap_or_default();
        self.inline_reply = capabilities.iter().any(|capability| capability == INLINE_REPLY);
        self.body = if capabilities.iter().any(|capability| capability == "body-markup") {
            escape_markup
        } else {
            str::to_owned
        };
    }

    /// Unique names start over with each bus, so the bus counts too.
    fn server_name(&self, owner: &UniqueName<'_>) -> String {
        format!("{} {owner}", self.proxy.connection().server_guid())
    }

    /// Takes over what an earlier run left on show.
    async fn load(&mut self) {
        let Some(dir) = &self.saves else { return };
        let Some(earlier) = shown::load(dir).await else { return };
        let earlier = earlier.on(self.server.as_deref());
        for seen in &earlier.seen {
            self.seen.insert((seen.device.clone(), seen.id.clone()), seen.digest);
            if seen.shown != 0 {
                self.next_seq += 1;
                let mirrored = Mirrored {
                    device: seen.device.clone(),
                    id: seen.id.clone(),
                    reply_action: None,
                    acted: false,
                    expired: false,
                    icon: None,
                    seq: self.next_seq,
                };
                self.shown.insert(seen.shown, mirrored);
            }
        }
        self.folded.clone_from(&earlier.folded);
        self.access_off.clone_from(&earlier.access_off);
        self.count = earlier.count;
        self.saved = Some(earlier);
    }

    /// Writes what is on show for the next run, when it changed.
    async fn save(&mut self) {
        let (Some(dir), Some(saved)) = (&self.saves, &self.saved) else { return };
        let on_show: HashMap<(&str, &str), (u64, u32)> = self
            .shown
            .iter()
            .map(|(shown, mirrored)| ((mirrored.device.as_str(), mirrored.id.as_str()), (mirrored.seq, *shown)))
            .collect();
        let mut seen: Vec<(u64, Seen)> = self
            .seen
            .iter()
            .map(|((device, id), digest)| {
                let (seq, shown) = on_show.get(&(device.as_str(), id.as_str())).copied().unwrap_or_default();
                (seq, Seen { device: device.clone(), id: id.clone(), digest: *digest, shown })
            })
            .collect();
        seen.sort_unstable_by(|(a, seen_a), (b, seen_b)| {
            (a, &seen_a.device, &seen_a.id).cmp(&(b, &seen_b.device, &seen_b.id))
        });
        let now = Shown {
            server: self.server.clone(),
            seen: seen.into_iter().map(|(_, seen)| seen).collect(),
            folded: self.folded.clone(),
            access_off: self.access_off.clone(),
            count: self.count,
        };
        if now == *saved {
            return;
        }
        match shown::save(dir, &now).await {
            Ok(()) => self.saved = Some(now),
            Err(error) => log::warn!("keeping what is on show: {error}"),
        }
    }

    /// Catches up with the daemon after this program or the notification server was away: what the phone removed
    /// closes, and what the user was not shown, or not as it is now, shows without a sound.
    pub async fn catch_up(&mut self) {
        let live: Vec<Posted> = match self.link.proxy.live_notifications().await {
            Ok(live) => live.into_iter().map(Posted::from).collect(),
            // A daemon older than the method; what it posts from now on shows.
            Err(error) => {
                log::warn!("LiveNotifications: {error}");
                return self.update_count().await;
            }
        };
        let gone: Vec<(String, String)> =
            self.seen.keys().filter(|(device, id)| !live.iter().any(|post| post.is(device, id))).cloned().collect();
        for (device, id) in gone {
            self.remove(&device, &id).await;
        }
        let all_seen = self.saved.is_none();
        if all_seen {
            self.saved = Some(Shown::default());
        }
        let mut missed: HashMap<String, Vec<Posted>> = HashMap::new();
        for post in live {
            let key = (post.device.clone(), post.id.clone());
            if all_seen {
                self.seen.insert(key, post.digest());
            } else if self.seen.get(&key) == Some(&post.digest()) {
                self.adopt(&post);
            } else {
                missed.entry(post.device.clone()).or_default().push(post);
            }
        }
        for (device, mut posts) in missed {
            if self.locked && !self.show_locked {
                self.held.retain(|held| !posts.iter().any(|post| post.is(&held.device, &held.id)));
                self.held.append(&mut posts);
                continue;
            }
            // Past the cap, new ones count in the summary at once, rather than show and close.
            let mut over = posts.len().saturating_sub(MAX_SHOWN);
            let mut folded = false;
            for post in posts {
                if over == 0 || self.find(&post.device, &post.id).is_some() {
                    self.show(post).await;
                    continue;
                }
                over -= 1;
                folded = true;
                self.seen.insert((post.device.clone(), post.id.clone()), post.digest());
                let (ids, _) = self.folded.entry(post.device).or_default();
                if !ids.contains(&post.id) {
                    ids.push(post.id);
                }
            }
            if folded {
                self.update_summary(&device).await;
            }
        }
        self.update_count().await;
        self.save().await;
    }

    /// Lets the buttons of a notification that an earlier run showed reach the phone.
    fn adopt(&mut self, post: &Posted) {
        let icon = self.icon_path(post);
        let reply_action = self.reply_action(post);
        if let Some(mirrored) = self.shown.values_mut().find(|shown| post.is(&shown.device, &shown.id)) {
            mirrored.reply_action = reply_action;
            mirrored.icon = (!post.icon.is_empty()).then_some(icon);
        }
    }

    /// The notification server went (None) or a new one came, which knows nothing of what was on show.
    pub async fn server_changed(&mut self, owner: Option<&UniqueName<'_>>) {
        let Some(owner) = owner else { return };
        if self.server.as_ref() == Some(&self.server_name(owner)) {
            return;
        }
        for shown in self.shown.keys().copied().collect::<Vec<_>>() {
            self.forget(shown).await;
        }
        self.folded.values_mut().for_each(|(_, summary)| *summary = 0);
        self.access_off.values_mut().for_each(|notice| *notice = 0);
        self.count = 0;
        self.ask_server().await;
        self.catch_up().await;
    }

    /// While the desktop is locked and the setting is off, only a count shows.
    pub async fn posted(&mut self, posted: Posted) {
        if self.locked && !self.show_locked {
            self.held.retain(|held| !posted.is(&held.device, &held.id));
            self.held.push(posted);
            self.update_count().await;
        } else {
            self.show(posted).await;
        }
        self.save().await;
    }

    /// Reads the lock state, which the shell announces on org.freedesktop.ScreenSaver, the setting, and the phones
    /// with notification access off; returns the streams of their changes.
    pub async fn watch(&mut self, bus: &zbus::Connection) -> zbus::Result<Watches> {
        let screensaver = zbus::Proxy::new_owned(bus.clone(), SCREENSAVER, SCREENSAVER_PATH, SCREENSAVER).await?;
        let lock = screensaver.receive_signal("ActiveChanged").await?;
        let show_locked_changed = self.link.proxy.receive_notifications_while_locked_changed().await;
        let access_off = self.link.proxy.receive_notifications_off_changed().await;
        let locked = screensaver.call::<_, _, bool>("GetActive", &()).await.ok();
        let show_locked = self.link.proxy.notifications_while_locked().await.ok();
        self.set_locked(locked, show_locked).await;
        self.set_access_off(self.link.proxy.notifications_off().await.unwrap_or_default()).await;
        Ok((lock, show_locked_changed, access_off))
    }

    /// At unlock the count closes and the held posts show without a sound; None keeps a value.
    pub async fn set_locked(&mut self, locked: Option<bool>, show_locked: Option<bool>) {
        self.locked = locked.unwrap_or(self.locked);
        self.show_locked = show_locked.unwrap_or(self.show_locked);
        if self.locked && !self.show_locked {
            return;
        }
        for posted in std::mem::take(&mut self.held) {
            self.show(Posted { alert: false, ..posted }).await;
        }
        self.update_count().await;
        self.save().await;
    }

    /// A notice per phone whose notification access is off, closed once it is on again.
    pub async fn set_access_off(&mut self, off: Vec<String>) {
        let back: Vec<String> = self.access_off.keys().filter(|device| !off.contains(device)).cloned().collect();
        for device in back {
            if let Some(shown) = self.access_off.remove(&device) {
                self.close(shown).await;
            }
        }
        for device in off {
            if self.access_off.contains_key(&device) {
                continue;
            }
            let summary = format!("Notification access is off on {}", self.device_name(&device).await);
            let body = "Turn it on in Link on the phone to see its notifications here.";
            if let Some(shown) = self.notify_own(0, &summary, body, true).await {
                self.access_off.insert(device, shown);
            }
        }
        self.save().await;
    }

    async fn show(&mut self, posted: Posted) {
        if let Some((ids, _)) = self.folded.get_mut(&posted.device)
            && let Some(at) = ids.iter().position(|id| *id == posted.id)
        {
            ids.remove(at);
            self.update_summary(&posted.device.clone()).await;
        }
        let replaces = self.find(&posted.device, &posted.id).unwrap_or(0);
        let mut actions = Vec::new();
        let reply_action = self.reply_action(&posted);
        for (id, label, reply) in &posted.actions {
            if !reply {
                actions.push(format!("{ACTION_PREFIX}{id}"));
                actions.push(label.clone());
            } else if reply_action.as_ref() == Some(id) {
                actions.push(INLINE_REPLY.to_owned());
                actions.push(label.clone());
            }
        }
        let icon = self.write_icon(&posted).await;
        let mut hints: HashMap<&str, Variant<'_>> = HashMap::new();
        hints.insert("desktop-entry", Variant::from("org.andromeda.Link"));
        let group = format!("{}/{}", self.device_name(&posted.device).await, posted.app);
        hints.insert(GROUP_HINT, Variant::from(group.as_str()));
        if !posted.alert {
            hints.insert("suppress-sound", Variant::from(true));
        }
        if !posted.category.is_empty() {
            hints.insert("category", Variant::from(posted.category.as_str()));
        }
        if let Some(path) = &icon {
            hints.insert("image-path", Variant::from(path.to_string_lossy().into_owned()));
        }
        let summary = if posted.title.is_empty() { &posted.app } else { &posted.title };
        let app_icon = if icon.is_some() { "" } else { "phone" };
        let body = (self.body)(&posted.text);
        let result: zbus::Result<u32> =
            self.proxy.call("Notify", &(&posted.app, replaces, app_icon, summary, &body, actions, hints, -1i32)).await;
        let Ok(shown) = result.inspect_err(|error| log::warn!("Notify: {error}")) else { return };
        if let Some(old) = self.shown.remove(&replaces).and_then(|old| old.icon)
            && Some(&old) != icon.as_ref()
        {
            let _ = tokio::fs::remove_file(old).await;
        }
        self.next_seq += 1;
        self.seen.insert((posted.device.clone(), posted.id.clone()), posted.digest());
        let device = posted.device.clone();
        let mirrored = Mirrored {
            device: posted.device,
            id: posted.id,
            reply_action,
            acted: false,
            expired: false,
            icon,
            seq: self.next_seq,
        };
        self.shown.insert(shown, mirrored);
        self.fold(&device).await;
    }

    /// Past [`MAX_SHOWN`] of a phone, the oldest close and count in its "N more" summary.
    async fn fold(&mut self, device: &str) {
        let mut on_show: Vec<(u64, u32)> = self
            .shown
            .iter()
            .filter(|(_, mirrored)| mirrored.device == device && !mirrored.expired)
            .map(|(shown, mirrored)| (mirrored.seq, *shown))
            .collect();
        if on_show.len() <= MAX_SHOWN {
            return;
        }
        on_show.sort_unstable();
        for (_, shown) in on_show.drain(..on_show.len() - MAX_SHOWN) {
            let Some(mirrored) = self.forget(shown).await else { continue };
            self.close(shown).await;
            self.folded.entry(device.to_owned()).or_default().0.push(mirrored.id);
        }
        self.update_summary(device).await;
    }

    async fn update_summary(&mut self, device: &str) {
        let Some((ids, summary)) = self.folded.get(device).map(|(ids, summary)| (ids.len(), *summary)) else { return };
        if ids == 0 {
            self.folded.remove(device);
            return self.close(summary).await;
        }
        let text = format!("{ids} more from {}", self.device_name(device).await);
        if let Some(shown) = self.notify_own(summary, &text, "", false).await
            && let Some(entry) = self.folded.get_mut(device)
        {
            entry.1 = shown;
        }
    }

    async fn update_count(&mut self) {
        if self.held.is_empty() {
            let count = std::mem::take(&mut self.count);
            return self.close(count).await;
        }
        let summary = match self.held.len() {
            1 => "1 phone notification".to_owned(),
            n => format!("{n} phone notifications"),
        };
        if let Some(shown) = self.notify_own(self.count, &summary, "Unlock to see them.", false).await {
            self.count = shown;
        }
    }

    /// Link's own notice, not a phone's; `replaces` 0 for a new one.
    async fn notify_own(&self, replaces: u32, summary: &str, body: &str, alert: bool) -> Option<u32> {
        let mut hints: HashMap<&str, Variant<'_>> = HashMap::new();
        hints.insert("desktop-entry", Variant::from("org.andromeda.Link"));
        if !alert {
            hints.insert("suppress-sound", Variant::from(true));
        }
        let actions: Vec<String> = Vec::new();
        let result: zbus::Result<u32> =
            self.proxy.call("Notify", &("Link", replaces, "phone", summary, body, actions, hints, -1i32)).await;
        result.inspect_err(|error| log::warn!("Notify: {error}")).ok()
    }

    async fn close(&self, shown: u32) {
        if shown == 0 {
            return;
        }
        let result: zbus::Result<()> = self.proxy.call("CloseNotification", &(shown,)).await;
        if let Err(error) = result {
            log::debug!("CloseNotification: {error}");
        }
    }

    async fn device_name(&self, device: &str) -> String {
        let devices = self.link.proxy.devices().await.unwrap_or_default();
        devices.into_iter().find(|(id, ..)| id == device).map_or_else(|| "your phone".to_owned(), |(_, name, _)| name)
    }

    pub async fn removed(&mut self, device: &str, id: &str) {
        self.remove(device, id).await;
        self.save().await;
    }

    async fn remove(&mut self, device: &str, id: &str) {
        self.seen.remove(&(device.to_owned(), id.to_owned()));
        if self.held.iter().any(|held| held.device == device && held.id == id) {
            self.held.retain(|held| held.device != device || held.id != id);
            self.update_count().await;
        }
        if let Some((ids, _)) = self.folded.get_mut(device)
            && let Some(at) = ids.iter().position(|folded| folded == id)
        {
            ids.remove(at);
            self.update_summary(device).await;
        }
        let Some(shown) = self.find(device, id) else { return };
        // Forgotten first, so the server's NotificationClosed does not dismiss it on the phone again.
        self.forget(shown).await;
        let result: zbus::Result<()> = self.proxy.call("CloseNotification", &(shown,)).await;
        if let Err(error) = result {
            log::debug!("CloseNotification: {error}");
        }
    }

    pub async fn action_invoked(&mut self, shown: u32, key: &str) {
        let Some(mirrored) = self.shown.get_mut(&shown) else { return };
        if let Some(text) = key.strip_prefix(INLINE_REPLY_PREFIX) {
            self.reply(shown, text.to_owned()).await;
        } else if let Some(action) = key.strip_prefix(ACTION_PREFIX) {
            mirrored.acted = true;
            self.link.notification_action(&mirrored.device, &mirrored.id, action, "").await;
        }
    }

    pub async fn replied(&mut self, shown: u32, text: String) {
        self.reply(shown, text).await;
    }

    pub async fn closed(&mut self, shown: u32, reason: u32) {
        // Link's own notices: a dismissed one is shown again only when its count or state changes.
        self.folded.values_mut().filter(|(_, summary)| *summary == shown).for_each(|(_, summary)| *summary = 0);
        self.access_off.values_mut().filter(|notice| **notice == shown).for_each(|notice| *notice = 0);
        if self.count == shown {
            self.count = 0;
        }
        // Timed out, it still stands in the server's history: the phone's next post of it takes its place.
        if reason == EXPIRED
            && let Some(mirrored) = self.shown.get_mut(&shown)
        {
            mirrored.expired = true;
            return;
        }
        let mirrored = self.forget(shown).await;
        self.save().await;
        let Some(mirrored) = mirrored else { return };
        if reason == DISMISSED && !mirrored.acted {
            self.link.notification_dismiss(&mirrored.device, &mirrored.id).await;
        }
    }

    async fn reply(&mut self, shown: u32, text: String) {
        let Some(mirrored) = self.shown.get_mut(&shown) else { return };
        let Some(action) = mirrored.reply_action.clone() else { return };
        mirrored.acted = true;
        self.link.notification_action(&mirrored.device, &mirrored.id, &action, &text).await;
    }

    /// The action behind the reply field: servers show one per notification, so a second reply action is left out.
    fn reply_action(&self, posted: &Posted) -> Option<String> {
        posted.actions.iter().find(|(_, _, reply)| *reply && self.inline_reply).map(|(id, ..)| id.clone())
    }

    fn find(&self, device: &str, id: &str) -> Option<u32> {
        self.shown.iter().find(|(_, mirrored)| mirrored.device == device && mirrored.id == id).map(|(shown, _)| *shown)
    }

    async fn forget(&mut self, shown: u32) -> Option<Mirrored> {
        let mirrored = self.shown.remove(&shown)?;
        if let Some(icon) = &mirrored.icon {
            let _ = tokio::fs::remove_file(icon).await;
        }
        Some(mirrored)
    }

    fn icon_path(&self, posted: &Posted) -> PathBuf {
        let mut hasher = DefaultHasher::new();
        (&posted.device, &posted.id, &posted.icon).hash(&mut hasher);
        self.icons.join(format!("{:016x}.png", hasher.finish()))
    }

    /// The icon as a file for the `image-path` hint, which every server reads, unlike raw `image-data`.
    async fn write_icon(&self, posted: &Posted) -> Option<PathBuf> {
        let (width, height) = png_size(&posted.icon)?;
        if !(1..=MAX_ICON_SIDE).contains(&width) || !(1..=MAX_ICON_SIDE).contains(&height) {
            log::info!("phone notification icon of {width}x{height} ignored");
            return None;
        }
        let path = self.icon_path(posted);
        let written = async {
            tokio::fs::create_dir_all(&self.icons).await?;
            tokio::fs::write(&path, &posted.icon).await
        };
        match written.await {
            Ok(()) => Some(path),
            Err(error) => {
                log::warn!("writing a notification icon: {error}");
                None
            }
        }
    }
}

/// The width and height in a PNG's header, read before any server decodes it.
fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    const HEADER: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR";
    let rest = png.strip_prefix(HEADER)?;
    let side = |at: usize| Some(u32::from_be_bytes(rest.get(at..at + 4)?.try_into().ok()?));
    Some((side(0)?, side(4)?))
}

/// A body as plain text to a server that reads markup: a phone's `<a href>` would otherwise show as a link.
fn escape_markup(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}
