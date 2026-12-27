//! The phone answering the desktop's browse requests: listings, single entries, reads, and thumbnails under the folders
//! the app gives, its photo library and its apps' files, and writes and deletes inside those folders. See "Browsing" in
//! `ARCHITECTURE.md`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use link_proto::message::{
    FsData, FsDelete, FsEntries, FsEntry, FsError, FsList, FsRead, FsRefusal, FsStat, FsThumb, FsWrite, MAX_FS_CHUNK,
    MAX_FS_ENTRIES, MAX_FS_NAME, MAX_FS_READ, Message, PhotoMedia, PhotosList, PhotosPage, PhotosRecent, RecentPhoto,
    fs_path_valid,
};

use crate::apps::{APPS, Apps, INDEX, Shelf};
use crate::session::SessionHandle;
use crate::store::Feature;
use crate::sys;

/// Browse requests one desktop may have in flight; more are answered `busy`.
pub const MAX_IN_FLIGHT: usize = 8;
/// The root the [`Library`] fills, one folder per album.
pub const PHOTOS: &str = "Photos";

/// The phone's photos and videos by album, as Android's media store has them. Called off the runtime; may block.
pub trait Library: Send + Sync {
    fn albums(&self) -> Vec<String>;
    fn album(&self, name: &str) -> Vec<LibraryItem>;
    /// A PNG of the image or video at `path`, at most `px` on its longer side; None when it has no picture.
    fn thumbnail(&self, path: &Path, px: u16) -> Option<Vec<u8>>;
    /// The `count` items of `media` from `offset` on, of every album, newest first by date added, and how many items of
    /// `media` there are; None while Android withholds photo access.
    fn recent(&self, offset: usize, count: usize, media: PhotoMedia) -> Option<RecentBatch>;
    /// Moves the photo or video at `path` to the phone's trash, or deletes it where there is no trash; false when the
    /// user or the system refused. May wait for the user to confirm on the phone.
    fn trash(&self, path: &Path) -> bool;
}

pub struct RecentItem {
    pub album: String,
    pub item: LibraryItem,
    /// A video's length in seconds; None for a photo.
    pub video: Option<u32>,
}

pub struct RecentBatch {
    pub total: usize,
    pub items: Vec<RecentItem>,
}

pub struct LibraryItem {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    /// Unix seconds.
    pub mtime: u64,
}

/// What the desktop sees at `/`: folders by name, [`PHOTOS`] when there is a library, and [`APPS`] when there are apps
/// and its apps switch is on.
#[derive(Clone, Default)]
pub struct Roots {
    folders: Vec<(String, PathBuf)>,
    library: Option<Arc<dyn Library>>,
    apps: Option<Arc<Shelf>>,
}

/// The switch that governs what is at `path`.
pub fn path_feature(path: &str) -> Feature {
    if top(path) == APPS { Feature::Apps } else { Feature::Browse }
}

/// The name right under `/` that `path` starts with.
fn top(path: &str) -> &str {
    path.strip_prefix('/').unwrap_or(path).split('/').next().unwrap_or_default()
}

/// What a browse path names.
enum Target<'a> {
    Top,
    Albums(&'a dyn Library),
    Album(&'a dyn Library, String),
    Apps(&'a Shelf),
    App(&'a Shelf, String),
    Index(&'a Shelf),
    /// A file or folder on disk.
    Path(PathBuf),
}

impl Roots {
    pub fn new(folders: Vec<(String, PathBuf)>, library: Option<Arc<dyn Library>>) -> Self {
        Self { folders, library, apps: None }
    }

    #[must_use]
    pub fn with_apps(mut self, apps: Option<Arc<dyn Apps>>) -> Self {
        self.apps = apps.map(|apps| Arc::new(Shelf::new(apps)));
        self
    }

    /// Nothing for a desktop to see at `path`.
    pub fn is_empty(&self, path: &str) -> bool {
        match path_feature(path) {
            Feature::Apps => self.apps.is_none(),
            _ => self.folders.is_empty() && self.library.is_none(),
        }
    }

    /// The same for a desktop whose apps switch is off.
    #[must_use]
    pub fn without_apps(self) -> Self {
        Self { apps: None, ..self }
    }

    /// What `path` names. A folder root's files must stay inside it once symlinks are resolved.
    fn resolve(&self, path: &str) -> Result<Target<'_>, FsRefusal> {
        let mut parts = path.strip_prefix('/').unwrap_or(path).splitn(2, '/');
        let root = parts.next().unwrap_or_default();
        if root.is_empty() {
            return Ok(Target::Top);
        }
        if let Some(library) = self.library.as_deref().filter(|_| root == PHOTOS) {
            let Some(rest) = parts.next() else { return Ok(Target::Albums(library)) };
            return match rest.split_once('/') {
                None => Ok(Target::Album(library, rest.to_owned())),
                Some((album, name)) => library
                    .album(album)
                    .into_iter()
                    .find(|item| item.name == name)
                    .map(|item| Target::Path(item.path))
                    .ok_or(FsRefusal::NotFound),
            };
        }
        if root == APPS {
            let apps = self.apps.as_deref().ok_or(FsRefusal::NotFound)?;
            let Some(rest) = parts.next() else { return Ok(Target::Apps(apps)) };
            return match rest.split_once('/') {
                None if rest == INDEX => Ok(Target::Index(apps)),
                None => Ok(Target::App(apps, rest.to_owned())),
                Some((package, name)) => apps
                    .files(package)
                    .and_then(|files| files.into_iter().find(|(file, _)| file == name))
                    .map(|(_, path)| Target::Path(path))
                    .ok_or(FsRefusal::NotFound),
            };
        }
        let (_, base) = self.folders.iter().find(|(name, _)| name == root).ok_or(FsRefusal::NotFound)?;
        let base = base.canonicalize().map_err(|error| refusal(&error))?;
        let target = match parts.next() {
            Some(rest) => base.join(rest).canonicalize().map_err(|error| refusal(&error))?,
            None => base.clone(),
        };
        if target.starts_with(&base) { Ok(Target::Path(target)) } else { Err(FsRefusal::Denied) }
    }

    /// The entries of what `path` names, unsorted.
    fn list(&self, path: &str) -> Result<Vec<FsEntry>, FsRefusal> {
        let folder = |name: &str| FsEntry { name: name.to_owned(), dir: true, size: 0, mtime: 0 };
        match self.resolve(path)? {
            Target::Top => {
                let photos = self.library.as_ref().map(|_| folder(PHOTOS));
                let apps = self.apps.as_ref().map(|_| folder(APPS));
                Ok(self.folders.iter().map(|(name, _)| folder(name)).chain(photos).chain(apps).collect())
            }
            Target::Albums(library) => {
                Ok(library.albums().iter().filter(|name| named(name)).map(|name| folder(name)).collect())
            }
            Target::Album(library, name) => {
                Ok(library.album(&name).into_iter().filter(|item| named(&item.name)).map(entry).collect())
            }
            Target::Apps(apps) => {
                Ok(apps.packages().iter().filter(|name| named(name)).map(|name| folder(name)).collect())
            }
            Target::App(apps, package) => {
                let files = apps.files(&package).ok_or(FsRefusal::NotFound)?;
                let entry = |(name, path): (String, PathBuf)| {
                    let metadata = fs::metadata(path).ok()?;
                    named(&name).then(|| FsEntry { name, dir: false, size: metadata.len(), mtime: mtime(&metadata) })
                };
                Ok(files.into_iter().filter_map(entry).collect())
            }
            Target::Index(_) => Err(FsRefusal::NotAFolder),
            Target::Path(dir) => entries(&dir),
        }
    }

    /// The newest photos with their browse paths, as `fs-thumb` and `fs-read` take them, and the total for a paged ask.
    fn recent(&self, count: u16, page: Option<PhotosPage>) -> Result<(Vec<RecentPhoto>, Option<u32>), FsRefusal> {
        let library = self.library.as_deref().ok_or(FsRefusal::NotFound)?;
        let count = usize::from(count);
        // Unpaged asks get more than they asked for, since names the protocol cannot carry are dropped below; a paged
        // answer covers exactly its range, so the next page starts at offset + count.
        let (offset, ask, media) = match page {
            Some(page) => (page.offset as usize, count, page.media),
            None => (0, count * 2 + 16, PhotoMedia::Photos),
        };
        let batch = library.recent(offset, ask, media).ok_or(FsRefusal::Denied)?;
        let photos = batch.items.into_iter().filter_map(|RecentItem { album, item, video }| {
            let path = format!("/{PHOTOS}/{album}/{}", item.name);
            (named(&album) && named(&item.name) && fs_path_valid(&path)).then_some(RecentPhoto {
                path,
                name: item.name,
                added: item.mtime,
                video,
            })
        });
        let total = page.map(|_| u32::try_from(batch.total).unwrap_or(u32::MAX));
        Ok((photos.take(count).collect(), total))
    }

    fn stat(&self, path: &str) -> Result<FsEntry, FsRefusal> {
        let name = path.rsplit('/').next().filter(|name| !name.is_empty()).ok_or(FsRefusal::NotAFile)?;
        match self.resolve(path)? {
            Target::Top => Err(FsRefusal::NotAFile),
            Target::Albums(_) | Target::Apps(_) => Ok(FsEntry { name: name.to_owned(), dir: true, size: 0, mtime: 0 }),
            Target::Album(library, album) if library.albums().contains(&album) => {
                Ok(FsEntry { name: album, dir: true, size: 0, mtime: 0 })
            }
            Target::App(apps, package) if apps.files(&package).is_some() => {
                Ok(FsEntry { name: package, dir: true, size: 0, mtime: 0 })
            }
            Target::Album(..) | Target::App(..) => Err(FsRefusal::NotFound),
            Target::Index(apps) => {
                Ok(FsEntry { name: name.to_owned(), dir: false, size: apps.index().len() as u64, mtime: 0 })
            }
            Target::Path(path) => {
                let metadata = fs::metadata(path).map_err(|error| refusal(&error))?;
                Ok(FsEntry {
                    name: name.to_owned(),
                    dir: metadata.is_dir(),
                    size: if metadata.is_dir() { 0 } else { metadata.len() },
                    mtime: mtime(&metadata),
                })
            }
        }
    }

    /// Where a write or delete of `path` goes: a name in a folder of a folder root, its folder resolved; the name
    /// itself is not followed, so a link there is the link.
    fn writable(&self, path: &str) -> Result<PathBuf, FsRefusal> {
        let (parent, name) = path.rsplit_once('/').ok_or(FsRefusal::NotFound)?;
        let root = parent.strip_prefix('/').unwrap_or(parent).split('/').next().unwrap_or_default();
        if !named(name) || root.is_empty() || root == APPS || (root == PHOTOS && self.library.is_some()) {
            return Err(FsRefusal::Denied);
        }
        match self.resolve(parent)? {
            Target::Path(dir) if dir.is_dir() => Ok(dir.join(name)),
            _ => Err(FsRefusal::NotAFolder),
        }
    }

    fn write(&self, write: &FsWrite) -> Result<FsEntry, FsRefusal> {
        let path = self.writable(&write.path)?;
        let mut options = fs::OpenOptions::new();
        options.write(true);
        if write.offset == 0 {
            options.create_new(true);
        }
        let file = sys::open_nofollow(&mut options, &path).map_err(|error| match error.kind() {
            io::ErrorKind::AlreadyExists => FsRefusal::Denied,
            _ => refusal(&error),
        })?;
        sys::write_all_at(&file, &write.data, write.offset).map_err(|error| refusal(&error))?;
        let metadata = file.metadata().map_err(|error| refusal(&error))?;
        let name = write.path.rsplit('/').next().unwrap_or_default().to_owned();
        Ok(FsEntry { name, dir: false, size: metadata.len(), mtime: mtime(&metadata) })
    }

    fn delete(&self, path: &str) -> Result<(), FsRefusal> {
        let root = path.strip_prefix('/').unwrap_or(path).split('/').next().unwrap_or_default();
        if let Some(library) = self.library.as_deref().filter(|_| root == PHOTOS) {
            let Target::Path(file) = self.resolve(path)? else { return Err(FsRefusal::NotAFile) };
            return if library.trash(&file) { Ok(()) } else { Err(FsRefusal::Denied) };
        }
        let path = self.writable(path)?;
        if fs::symlink_metadata(&path).map_err(|error| refusal(&error))?.is_dir() {
            return Err(FsRefusal::NotAFile);
        }
        fs::remove_file(path).map_err(|error| refusal(&error))
    }

    fn file(&self, path: &str) -> Result<PathBuf, FsRefusal> {
        match self.resolve(path)? {
            Target::Path(path) if path.is_file() => Ok(path),
            _ => Err(FsRefusal::NotAFile),
        }
    }
}

/// Answers one browse request on `session`; the file work runs off the runtime.
pub async fn answer(roots: Roots, session: SessionHandle, request: Message) {
    let Some(req) = request_id(&request) else { return };
    let replies = tokio::task::spawn_blocking(move || match request {
        Message::FsList(list) => vec![listing(&roots, &list)],
        Message::FsStat(stat) => vec![stat_reply(&roots, &stat)],
        Message::FsRead(read) => reading(&roots, &read),
        Message::FsThumb(thumb) => thumbnail(&roots, &thumb),
        Message::PhotosRecent(PhotosRecent { req, count, page }) => vec![match roots.recent(count, page) {
            Ok((photos, total)) => Message::PhotosList(PhotosList { req, photos, total }),
            Err(reason) => error(req, reason),
        }],
        Message::FsWrite(write) => vec![match roots.write(&write) {
            Ok(entry) => Message::FsEntries(FsEntries { req: write.req, entries: vec![entry], next: None }),
            Err(reason) => error(write.req, reason),
        }],
        Message::FsDelete(delete) => vec![match roots.delete(&delete.path) {
            Ok(()) => Message::FsEntries(FsEntries { req: delete.req, entries: Vec::new(), next: None }),
            Err(reason) => error(delete.req, reason),
        }],
        _ => Vec::new(),
    })
    .await
    .unwrap_or_else(|_| vec![error(req, FsRefusal::Io)]);
    for reply in replies {
        if let Err(error) = session.send(reply).await {
            return log::info!("answering a browse request: {error}");
        }
    }
}

/// The path a browse request is about; None for one about the photo library as a whole.
pub fn request_path(message: &Message) -> Option<&str> {
    match message {
        Message::FsList(FsList { path, .. })
        | Message::FsStat(FsStat { path, .. })
        | Message::FsRead(FsRead { path, .. })
        | Message::FsThumb(FsThumb { path, .. })
        | Message::FsWrite(FsWrite { path, .. })
        | Message::FsDelete(FsDelete { path, .. }) => Some(path),
        _ => None,
    }
}

/// The `req` of a browse request; None for any other message.
pub fn request_id(message: &Message) -> Option<u64> {
    match message {
        Message::FsList(FsList { req, .. })
        | Message::FsStat(FsStat { req, .. })
        | Message::FsRead(FsRead { req, .. })
        | Message::FsThumb(FsThumb { req, .. })
        | Message::PhotosRecent(PhotosRecent { req, .. })
        | Message::FsWrite(FsWrite { req, .. })
        | Message::FsDelete(FsDelete { req, .. }) => Some(*req),
        _ => None,
    }
}

pub fn error(req: u64, reason: FsRefusal) -> Message {
    Message::FsError(FsError { req, reason })
}

fn listing(roots: &Roots, list: &FsList) -> Message {
    let mut entries = match roots.list(&list.path) {
        Ok(entries) => entries,
        Err(reason) => return error(list.req, reason),
    };
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let start = list.cursor.map_or(0, |cursor| cursor as usize).min(entries.len());
    let end = (start + MAX_FS_ENTRIES).min(entries.len());
    let next = (end < entries.len()).then(|| u32::try_from(end).unwrap_or(u32::MAX));
    Message::FsEntries(FsEntries { req: list.req, entries: entries.drain(start..end).collect(), next })
}

fn stat_reply(roots: &Roots, stat: &FsStat) -> Message {
    match roots.stat(&stat.path) {
        Ok(entry) => Message::FsEntries(FsEntries { req: stat.req, entries: vec![entry], next: None }),
        Err(reason) => error(stat.req, reason),
    }
}

/// A folder's entries; hidden ones and names the protocol cannot carry are left out.
fn entries(dir: &Path) -> Result<Vec<FsEntry>, FsRefusal> {
    if !dir.is_dir() {
        return Err(FsRefusal::NotAFolder);
    }
    let entries = fs::read_dir(dir).map_err(|error| refusal(&error))?.filter_map(Result::ok).filter_map(|entry| {
        let name = entry.file_name().into_string().ok().filter(|name| named(name))?;
        let metadata = entry.metadata().ok()?;
        Some(FsEntry {
            name,
            dir: metadata.is_dir(),
            size: if metadata.is_dir() { 0 } else { metadata.len() },
            mtime: mtime(&metadata),
        })
    });
    Ok(entries.collect())
}

fn entry(item: LibraryItem) -> FsEntry {
    FsEntry { name: item.name, dir: false, size: item.size, mtime: item.mtime }
}

fn named(name: &str) -> bool {
    !name.starts_with('.') && !name.contains('/') && (1..=MAX_FS_NAME).contains(&name.len())
}

fn mtime(metadata: &fs::Metadata) -> u64 {
    metadata.modified().ok().and_then(|time| time.duration_since(UNIX_EPOCH).ok()).map_or(0, |since| since.as_secs())
}

/// The `fs-data` frames answering `read`, the last one marked; a read at or past the end is one empty last frame.
fn reading(roots: &Roots, read: &FsRead) -> Vec<Message> {
    if let Ok(Target::Index(apps)) = roots.resolve(&read.path) {
        return frames(read.req, read.offset, &apps.read_index(read.offset, read.len as usize));
    }
    let file = roots.file(&read.path).and_then(|path| fs::File::open(path).map_err(|error| refusal(&error)));
    let file = match file {
        Ok(file) => file,
        Err(reason) => return vec![error(read.req, reason)],
    };
    let mut buf = vec![0; read.len as usize];
    let mut filled = 0;
    while filled < buf.len() {
        match sys::read_at(&file, &mut buf[filled..], read.offset + filled as u64) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return vec![self::error(read.req, refusal(&error))],
        }
    }
    buf.truncate(filled);
    frames(read.req, read.offset, &buf)
}

fn thumbnail(roots: &Roots, thumb: &FsThumb) -> Vec<Message> {
    let picture = match roots.resolve(&thumb.path) {
        Ok(Target::App(apps, package)) => apps.icon(&package, thumb.px).ok_or(FsRefusal::NotFound),
        _ => roots.file(&thumb.path).and_then(|path| {
            roots.library.as_ref().and_then(|library| library.thumbnail(&path, thumb.px)).ok_or(FsRefusal::NotFound)
        }),
    };
    match picture {
        Ok(png) if png.len() <= MAX_FS_READ as usize => frames(thumb.req, 0, &png),
        Ok(_) => vec![error(thumb.req, FsRefusal::Io)],
        Err(reason) => vec![error(thumb.req, reason)],
    }
}

pub(crate) fn frames(req: u64, mut offset: u64, bytes: &[u8]) -> Vec<Message> {
    let chunks: Vec<&[u8]> = if bytes.is_empty() { vec![&[]] } else { bytes.chunks(MAX_FS_CHUNK).collect() };
    let count = chunks.len();
    chunks
        .into_iter()
        .enumerate()
        .map(|(index, chunk)| {
            let data = FsData { req, offset, data: chunk.to_vec(), last: index + 1 == count };
            offset += chunk.len() as u64;
            Message::FsData(data)
        })
        .collect()
}

fn refusal(error: &io::Error) -> FsRefusal {
    match error.kind() {
        io::ErrorKind::NotFound => FsRefusal::NotFound,
        io::ErrorKind::PermissionDenied => FsRefusal::Denied,
        _ => FsRefusal::Io,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Photos(Option<Vec<(&'static str, &'static str, u64)>>);

    impl Library for Photos {
        fn albums(&self) -> Vec<String> {
            Vec::new()
        }

        fn album(&self, _: &str) -> Vec<LibraryItem> {
            Vec::new()
        }

        fn thumbnail(&self, _: &Path, _: u16) -> Option<Vec<u8>> {
            None
        }

        fn recent(&self, offset: usize, count: usize, _: PhotoMedia) -> Option<RecentBatch> {
            let photos = self.0.as_ref()?;
            let item = |(album, name, mtime): &(&str, &str, u64)| RecentItem {
                album: (*album).to_owned(),
                item: LibraryItem { name: (*name).to_owned(), path: PathBuf::new(), size: 1, mtime: *mtime },
                video: (*name == "c.mp4").then_some(42),
            };
            Some(RecentBatch { total: photos.len(), items: photos.iter().skip(offset).take(count).map(item).collect() })
        }

        fn trash(&self, _: &Path) -> bool {
            false
        }
    }

    fn roots(photos: Option<Vec<(&'static str, &'static str, u64)>>) -> Roots {
        Roots::new(Vec::new(), Some(Arc::new(Photos(photos))))
    }

    #[test]
    #[expect(clippy::expect_used, clippy::panic, reason = "a failed step fails the test")]
    fn apps_are_folders_of_their_files_with_an_icon_and_an_index() {
        use crate::apps::tests::{One, apk};
        let dir = std::env::temp_dir().join(format!("link-browse-apps-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        let roots = Roots::default().with_apps(Some(Arc::new(One(vec![apk(&dir, "base.apk", &["a"])]))));
        let names = |path| roots.list(path).map(|entries| entries.into_iter().map(|e| e.name).collect::<Vec<_>>());
        assert_eq!(names("/"), Ok(vec![APPS.to_owned()]));
        assert_eq!(names("/Apps"), Ok(vec!["org.example.notes".to_owned()]));
        assert_eq!(names("/Apps/org.example.notes"), Ok(vec!["base.apk".to_owned()]));
        assert_eq!(names("/Apps/org.example.other"), Err(FsRefusal::NotFound));
        assert_eq!(roots.file("/Apps/org.example.notes/base.apk"), Ok(dir.join("base.apk")));
        assert_eq!(roots.file("/Apps/org.example.notes/../../../etc/passwd").err(), Some(FsRefusal::NotFound));
        let index = roots.stat("/Apps/.index.json").expect("the index");
        let read = FsRead { req: 1, path: "/Apps/.index.json".to_owned(), offset: 0, len: MAX_FS_READ };
        let [Message::FsData(data)] = &reading(&roots, &read)[..] else { panic!("one answer") };
        assert_eq!((data.data.len() as u64, data.last), (index.size, true));
        let icon = |path: &str| thumbnail(&roots, &FsThumb { req: 1, path: path.to_owned(), px: 64 });
        assert!(matches!(&icon("/Apps/org.example.notes")[..], [Message::FsData(data)] if data.data == b"\x89PNG"));
        assert_eq!(roots.writable("/Apps/org.example.notes/base.apk"), Err(FsRefusal::Denied));
        assert_eq!(roots.delete("/Apps/org.example.notes/base.apk"), Err(FsRefusal::Denied));
        let off = roots.clone().without_apps();
        assert_eq!((off.list("/"), off.list("/Apps").err()), (Ok(Vec::new()), Some(FsRefusal::NotFound)));
        assert_eq!((path_feature("/Apps/x"), path_feature("/Appsy")), (Feature::Apps, Feature::Browse));
        fs::remove_dir_all(dir).expect("clean up");
    }

    #[test]
    fn denied_photo_access_is_an_error_not_an_empty_list() {
        assert_eq!(roots(None).recent(5, None), Err(FsRefusal::Denied));
        assert_eq!(roots(Some(Vec::new())).recent(5, None), Ok((Vec::new(), None)));
    }

    #[test]
    fn photos_with_names_the_protocol_cannot_carry_do_not_cost_the_count() {
        let photos = roots(Some(vec![("Camera", ".hidden.jpg", 9), ("Camera", "b.jpg", 8), ("Camera", "c.jpg", 7)]));
        assert_eq!(photos.recent(2, None).map(|(photos, _)| photos.len()), Ok(2));
    }

    #[test]
    fn recent_photos_carry_browse_paths_and_stop_at_the_count() {
        let photos = roots(Some(vec![("Camera", "b.jpg", 9), ("Screenshots", "a.png", 5), ("Camera", "c.jpg", 1)]));
        let got: Vec<_> = photos.recent(2, None).unwrap_or_default().0.into_iter().map(|p| (p.path, p.added)).collect();
        assert_eq!(got, [("/Photos/Camera/b.jpg".to_owned(), 9), ("/Photos/Screenshots/a.png".to_owned(), 5)]);
    }

    #[test]
    fn a_paged_ask_covers_exactly_its_range_and_gives_the_total() {
        let photos = roots(Some(vec![
            ("Camera", "a.jpg", 9),
            ("Camera", ".hidden.jpg", 8),
            ("Camera", "c.mp4", 7),
            ("Camera", "d.jpg", 6),
        ]));
        let page = Some(PhotosPage { offset: 1, media: PhotoMedia::All });
        let (got, total) = photos.recent(2, page).unwrap_or_default();
        let got: Vec<_> = got.into_iter().map(|p| (p.name, p.video)).collect();
        assert_eq!((got, total), (vec![("c.mp4".to_owned(), Some(42))], Some(4)));
    }
}
