//! The phone's own apps, for a desktop whose apps switch is on: under [`APPS`] in the browse root, one folder per app
//! with the files Android installed it from, and [`INDEX`], what each app is called and which chips its code runs on,
//! so the desktop can tell what it can run before it copies anything. An app's data is never here.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;

use crate::sys;

/// The root the [`Apps`] fill, one folder per app, named by its package.
pub const APPS: &str = "Apps";
/// The file under [`APPS`] that describes them all (JSON, [`FORMAT`]); listings leave it out, as every hidden name.
pub const INDEX: &str = ".index.json";
/// Raised when a field of [`INDEX`] goes away or means something else; new ones may come without it.
const FORMAT: u32 = 1;

/// The apps the phone's launcher shows, as Android's package manager has them. Called off the runtime; may block.
pub trait Apps: Send + Sync {
    fn list(&self) -> Vec<App>;
    /// A PNG of the app's icon, at most `px` on its longer side; None for no such app.
    fn icon(&self, package: &str, px: u16) -> Option<Vec<u8>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub package: String,
    /// Its name as the launcher shows it.
    pub name: String,
    pub version: String,
    pub version_code: i64,
    /// Its base APK and split APKs.
    pub files: Vec<PathBuf>,
}

/// The phone's apps with what was read out of their files, kept while an app stays the same version.
pub struct Shelf {
    apps: Arc<dyn Apps>,
    code: Mutex<HashMap<PathBuf, Code>>,
    /// The index as its last read from the start had it, so that one read in pieces is one piece.
    index: Mutex<Vec<u8>>,
}

/// Native libraries by the chip they are for: Android's ABI name to file names.
type Code = std::collections::BTreeMap<String, Vec<String>>;

#[derive(Serialize)]
struct Index {
    format: u32,
    apps: Vec<Entry>,
}

#[derive(Serialize)]
struct Entry {
    package: String,
    name: String,
    version: String,
    version_code: i64,
    /// Of all its files together.
    bytes: u64,
    /// Empty for an app without code for a chip of its own, which runs on any.
    code: Code,
}

impl Shelf {
    pub fn new(apps: Arc<dyn Apps>) -> Self {
        Self { apps, code: Mutex::default(), index: Mutex::default() }
    }

    pub fn packages(&self) -> Vec<String> {
        self.apps.list().into_iter().map(|app| app.package).collect()
    }

    /// The files of `package` by name; None for no such app.
    pub fn files(&self, package: &str) -> Option<Vec<(String, PathBuf)>> {
        let app = self.apps.list().into_iter().find(|app| app.package == package)?;
        Some(app.files.into_iter().filter_map(|path| Some((path.file_name()?.to_str()?.to_owned(), path))).collect())
    }

    pub fn icon(&self, package: &str, px: u16) -> Option<Vec<u8>> {
        self.apps.icon(package, px)
    }

    /// [`INDEX`], as the phone's apps are now.
    pub fn index(&self) -> Vec<u8> {
        let apps = self.apps.list().into_iter().map(|app| {
            let mut code = Code::new();
            for file in &app.files {
                for (chip, libraries) in self.code(file) {
                    code.entry(chip).or_default().extend(libraries);
                }
            }
            Entry {
                bytes: app.files.iter().filter_map(|file| Some(file.metadata().ok()?.len())).sum(),
                package: app.package,
                name: app.name,
                version: app.version,
                version_code: app.version_code,
                code,
            }
        });
        let index = serde_json::to_vec(&Index { format: FORMAT, apps: apps.collect() }).unwrap_or_default();
        self.index.lock().unwrap_or_else(PoisonError::into_inner).clone_from(&index);
        index
    }

    /// The bytes of [`INDEX`] from `offset` on: a read from its start makes it anew, later ones go on in the same.
    pub fn read_index(&self, offset: u64, len: usize) -> Vec<u8> {
        let index =
            if offset == 0 { self.index() } else { self.index.lock().unwrap_or_else(PoisonError::into_inner).clone() };
        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(index.len());
        index[start..start.saturating_add(len).min(index.len())].to_vec()
    }

    /// An installed file never changes in place: Android puts an update beside it, under a new path.
    fn code(&self, file: &Path) -> Code {
        if let Some(code) = self.code.lock().unwrap_or_else(PoisonError::into_inner).get(file) {
            return code.clone();
        }
        let code = native_code(file).unwrap_or_else(|error| {
            log::info!("reading an app's file for its code: {error}");
            Code::new()
        });
        self.code.lock().unwrap_or_else(PoisonError::into_inner).insert(file.to_owned(), code.clone());
        code
    }
}

/// The most of a ZIP's end that can hold its end record: the record and the longest comment.
const END_SPAN: u64 = 22 + 0xffff;
/// A central directory longer than this is no app's.
const MAX_DIRECTORY: u32 = 64 << 20;

/// The `lib/<chip>/<name>.so` files in the APK at `path`, read from its central directory alone.
fn native_code(path: &Path) -> io::Result<Code> {
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    let span = usize::try_from(size.min(END_SPAN)).unwrap_or_default();
    let tail = read(&file, size - span as u64, span)?;
    let end = (0..tail.len().saturating_sub(21))
        .rev()
        .find(|&at| tail[at..].starts_with(b"PK\x05\x06"))
        .ok_or_else(|| io::Error::other("no ZIP end record"))?;
    let (length, start) = (u32_at(&tail, end + 12), u32_at(&tail, end + 16));
    if length > MAX_DIRECTORY {
        return Err(io::Error::other("a central directory too long for an app"));
    }
    let directory = read(&file, u64::from(start), length as usize)?;
    let mut code = Code::new();
    let mut at = 0;
    while directory.get(at..at + 46).is_some_and(|header| header.starts_with(b"PK\x01\x02")) {
        let field = |offset| usize::from(u16::from_le_bytes([directory[at + offset], directory[at + offset + 1]]));
        let name = directory.get(at + 46..at + 46 + field(28)).unwrap_or_default();
        if let Some((chip, library)) =
            std::str::from_utf8(name).ok().and_then(|name| name.strip_prefix("lib/")?.split_once('/')).filter(
                |(_, library)| Path::new(library).extension().is_some_and(|ext| ext == "so") && !library.contains('/'),
            )
        {
            code.entry(chip.to_owned()).or_default().push(library.to_owned());
        }
        at += 46 + field(28) + field(30) + field(32);
    }
    Ok(code)
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    bytes.get(at..at + 4).and_then(|four| four.try_into().ok()).map_or(0, u32::from_le_bytes)
}

fn read(file: &File, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; len];
    let mut filled = 0;
    while filled < len {
        match sys::read_at(file, &mut bytes[filled..], offset + filled as u64) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(bytes)
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a failed step fails the test")]
pub mod tests {
    use std::io::Write;

    use super::*;

    /// A ZIP of empty stored files with these names.
    pub fn zip(names: &[&str]) -> Vec<u8> {
        let (mut body, mut directory) = (Vec::new(), Vec::new());
        for name in names {
            let start = u32::try_from(body.len()).expect("small");
            let len = u16::try_from(name.len()).expect("short");
            body.extend(b"PK\x03\x04");
            body.extend([0; 22]);
            body.extend(len.to_le_bytes());
            body.extend([0; 2]);
            body.extend(name.as_bytes());
            directory.extend(b"PK\x01\x02");
            directory.extend([0; 24]);
            directory.extend(len.to_le_bytes());
            directory.extend([0; 12]);
            directory.extend(start.to_le_bytes());
            directory.extend(name.as_bytes());
        }
        let count = u16::try_from(names.len()).expect("few").to_le_bytes();
        let (length, start) = (directory.len(), body.len());
        body.extend(directory);
        body.extend(b"PK\x05\x06\0\0\0\0");
        body.extend(count);
        body.extend(count);
        body.extend(u32::try_from(length).expect("small").to_le_bytes());
        body.extend(u32::try_from(start).expect("small").to_le_bytes());
        body.extend([0; 2]);
        body
    }

    pub struct One(pub Vec<PathBuf>);

    impl Apps for One {
        fn list(&self) -> Vec<App> {
            vec![App {
                package: "org.example.notes".to_owned(),
                name: "Notes \u{915}".to_owned(),
                version: "1.2".to_owned(),
                version_code: 12,
                files: self.0.clone(),
            }]
        }

        fn icon(&self, package: &str, _: u16) -> Option<Vec<u8>> {
            (package == "org.example.notes").then(|| b"\x89PNG".to_vec())
        }
    }

    pub fn apk(dir: &Path, name: &str, names: &[&str]) -> PathBuf {
        let path = dir.join(name);
        File::create(&path).and_then(|mut file| file.write_all(&zip(names))).expect("write an apk");
        path
    }

    #[test]
    fn the_index_tells_the_chips_of_every_file_of_an_app() {
        let dir = std::env::temp_dir().join(format!("link-apps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let base = apk(&dir, "base.apk", &["AndroidManifest.xml", "lib/x86_64/liba.so", "lib/x86_64/notes.txt"]);
        let split = apk(&dir, "split_config.arm64_v8a.apk", &["lib/arm64-v8a/liba.so", "lib/arm64-v8a/deep/libb.so"]);
        let shelf = Shelf::new(Arc::new(One(vec![base, split])));
        let index: serde_json::Value = serde_json::from_slice(&shelf.index()).expect("json");
        let app = &index["apps"][0];
        assert_eq!((&index["format"], &app["name"]), (&1.into(), &"Notes \u{915}".into()));
        assert_eq!(app["code"], serde_json::json!({ "arm64-v8a": ["liba.so"], "x86_64": ["liba.so"] }));
        let whole = shelf.read_index(0, usize::MAX);
        assert_eq!([shelf.read_index(0, 10), shelf.read_index(10, usize::MAX)].concat(), whole);
        assert_eq!(shelf.read_index(whole.len() as u64 + 5, 10), Vec::<u8>::new());
        std::fs::remove_dir_all(dir).expect("clean up");
    }

    #[test]
    fn a_file_that_is_no_zip_has_no_code() {
        let path = std::env::temp_dir().join(format!("link-apps-junk-{}", std::process::id()));
        std::fs::write(&path, [7; 100]).expect("write");
        assert!(native_code(&path).is_err());
        std::fs::write(&path, []).expect("write");
        assert!(native_code(&path).is_err());
        std::fs::remove_file(path).expect("clean up");
    }
}
