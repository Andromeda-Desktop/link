//! Serves files of a connected phone to a player on this computer over HTTP on 127.0.0.1, so a video plays and seeks
//! without being copied first. `StreamUrl` gives a URL whose token is the only key to one file of one phone; the body
//! of each request comes from browse reads of at most `MAX_FS_READ`, two ahead of the bytes already sent.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use anyhow::{Context, bail};
use link_core::identity::DeviceId;
use link_core::proto::message::{FsRefusal, MAX_FS_READ};
use ring::rand::{SecureRandom, SystemRandom};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::OwnedReadHalf;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::OnceCell;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;

use crate::browse::{Answer, Failure, Request};
use crate::http;
use crate::hub::HubHandle;

/// A URL stops working this long after its last request.
const IDLE: Duration = Duration::from_secs(60 * 60);
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
/// Connections served at once; more wait in the kernel's backlog.
const MAX_CONNECTIONS: usize = 32;
/// URLs alive at once.
const MAX_ENTRIES: usize = 256;
/// Reads in flight per connection while the body is sent.
const READS_AHEAD: usize = 2;

/// Where the bytes come from: one phone's files.
pub trait Reader: Send + Sync + 'static {
    /// The size of the file at `path`; a refusal for anything that is not a file.
    fn size(&self, device: &str, path: &str) -> impl Future<Output = Result<u64, Failure>> + Send;
    /// Up to `len` bytes from `offset`; fewer at the file's end.
    fn read(
        &self,
        device: &str,
        path: &str,
        offset: u64,
        len: u32,
    ) -> impl Future<Output = Result<Vec<u8>, Failure>> + Send;
}

/// The files of the phones the hub is connected to.
pub struct Phones {
    hub: HubHandle,
}

impl Phones {
    pub fn new(hub: HubHandle) -> Self {
        Self { hub }
    }
}

impl Reader for Phones {
    async fn size(&self, device: &str, path: &str) -> Result<u64, Failure> {
        let id = DeviceId::parse(device).map_err(|_| Failure::NotConnected)?;
        match self.hub.browse(id, Request::Stat { path: path.to_owned() }).await? {
            Answer::Entries(entries) => match entries.as_slice() {
                [entry] if entry.dir => Err(Failure::Refused(FsRefusal::NotAFile)),
                [entry] => Ok(entry.size),
                _ => Err(Failure::Malformed),
            },
            _ => Err(Failure::Malformed),
        }
    }

    async fn read(&self, device: &str, path: &str, offset: u64, len: u32) -> Result<Vec<u8>, Failure> {
        let id = DeviceId::parse(device).map_err(|_| Failure::NotConnected)?;
        match self.hub.browse(id, Request::Read { path: path.to_owned(), offset, len }).await? {
            Answer::Data(data) => Ok(data),
            _ => Err(Failure::Malformed),
        }
    }
}

#[derive(Debug)]
pub enum UrlError {
    Read(Failure),
    TooMany,
    Listen(std::io::Error),
    Random,
}

struct Entry {
    device: Arc<str>,
    path: Arc<str>,
    size: u64,
    kind: &'static str,
    touched: Instant,
}

#[derive(Default)]
struct Table {
    by_token: HashMap<String, Entry>,
    by_path: HashMap<(String, String), String>,
}

impl Table {
    fn drop_expired(&mut self, now: Instant) {
        let gone: Vec<String> = self
            .by_token
            .iter()
            .filter(|(_, entry)| now.saturating_duration_since(entry.touched) > IDLE)
            .map(|(token, _)| token.clone())
            .collect();
        for token in gone {
            self.remove(&token);
        }
    }

    fn remove(&mut self, token: &str) {
        if let Some(entry) = self.by_token.remove(token) {
            self.by_path.remove(&(entry.device.to_string(), entry.path.to_string()));
        }
    }
}

struct Inner<R> {
    reader: R,
    table: Mutex<Table>,
}

impl<R> Inner<R> {
    fn table(&self) -> std::sync::MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn touch(&self, token: &str) {
        if let Some(entry) = self.table().by_token.get_mut(token) {
            entry.touched = Instant::now();
        }
    }
}

/// Stops its task when dropped.
struct Aborting<T>(JoinHandle<T>);

impl<T> Drop for Aborting<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl<T> Aborting<T> {
    async fn finish(mut self) -> Result<T, tokio::task::JoinError> {
        (&mut self.0).await
    }
}

/// The URLs of one client of the daemon, and the listener that serves them; both end with it.
pub struct Streams<R> {
    inner: Arc<Inner<R>>,
    server: OnceCell<(u16, Aborting<()>)>,
}

impl<R: Reader> Streams<R> {
    pub fn new(reader: R) -> Self {
        Self { inner: Arc::new(Inner { reader, table: Mutex::default() }), server: OnceCell::new() }
    }

    /// The URL for the file at `path` on `device`: the same live one while it exists, else a new one, which makes the
    /// phone state the file's size once.
    pub async fn url(&self, device: &str, path: &str) -> Result<String, UrlError> {
        let port = self.port().await?;
        let key = (device.to_owned(), path.to_owned());
        if let Some(token) = self.live_token(&key) {
            return Ok(address(port, &token, path));
        }
        let size = self.inner.reader.size(device, path).await.map_err(UrlError::Read)?;
        let mut table = self.inner.table();
        let now = Instant::now();
        table.drop_expired(now);
        if let Some(token) = table.by_path.get(&key).cloned() {
            return Ok(address(port, &token, path));
        }
        if table.by_token.len() >= MAX_ENTRIES {
            return Err(UrlError::TooMany);
        }
        let token = new_token()?;
        table.by_path.insert(key, token.clone());
        table.by_token.insert(
            token.clone(),
            Entry { device: device.into(), path: path.into(), size, kind: content_type(path), touched: now },
        );
        Ok(address(port, &token, path))
    }

    /// Ends the URLs of the phones that are not in `connected`.
    pub fn forget_disconnected(&self, connected: &HashSet<&str>) {
        let mut table = self.inner.table();
        let gone: Vec<String> = table
            .by_token
            .iter()
            .filter(|(_, entry)| !connected.contains(&*entry.device))
            .map(|(token, _)| token.clone())
            .collect();
        for token in gone {
            table.remove(&token);
        }
    }

    fn live_token(&self, key: &(String, String)) -> Option<String> {
        let mut table = self.inner.table();
        table.drop_expired(Instant::now());
        let token = table.by_path.get(key)?.clone();
        if let Some(entry) = table.by_token.get_mut(&token) {
            entry.touched = Instant::now();
        }
        Some(token)
    }

    async fn port(&self) -> Result<u16, UrlError> {
        let (port, _) = self
            .server
            .get_or_try_init(|| async {
                let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await?;
                let port = listener.local_addr()?.port();
                let task = tokio::spawn(accept(listener, Arc::downgrade(&self.inner)));
                Ok::<_, std::io::Error>((port, Aborting(task)))
            })
            .await
            .map_err(UrlError::Listen)?;
        Ok(*port)
    }
}

fn address(port: u16, token: &str, path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or_default();
    format!("http://127.0.0.1:{port}/{token}/{}", http::encode(name))
}

fn new_token() -> Result<String, UrlError> {
    let mut bytes = [0_u8; 16];
    SystemRandom::new().fill(&mut bytes).map_err(|_| UrlError::Random)?;
    Ok(hex::encode(bytes))
}

fn content_type(path: &str) -> &'static str {
    let extension = path.rsplit_once('.').map(|(_, extension)| extension.to_ascii_lowercase());
    match extension.as_deref() {
        Some("mp4" | "m4v") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("mkv") => "video/x-matroska",
        Some("webm") => "video/webm",
        Some("3gp") => "video/3gpp",
        Some("avi") => "video/x-msvideo",
        Some("mpg" | "mpeg") => "video/mpeg",
        Some("ts" | "mts" | "m2ts") => "video/mp2t",
        _ => "application/octet-stream",
    }
}

async fn accept<R: Reader>(listener: TcpListener, inner: Weak<Inner<R>>) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept(), if connections.len() < MAX_CONNECTIONS => match accepted {
                Ok((stream, _)) => {
                    let Some(inner) = inner.upgrade() else { return };
                    connections.spawn(async move {
                        if let Err(error) = serve(inner, stream).await {
                            log::debug!("stream: {error:#}");
                        }
                    });
                }
                Err(error) => {
                    log::warn!("stream: accepting: {error}");
                    return;
                }
            },
            Some(_) = connections.join_next() => {}
        }
    }
}

/// What a request asks of a file of `size` bytes.
#[derive(Debug, PartialEq, Eq)]
enum Span {
    Whole,
    /// First and last byte, both included.
    Part(u64, u64),
    Unsatisfiable,
}

/// A `Range` header against a file of `size` bytes. One `bytes` range is served; anything else is answered with the
/// whole file, which RFC 9110 allows.
fn span(header: Option<&str>, size: u64) -> Span {
    let Some(spec) = header
        .and_then(|value| value.trim().split_once('='))
        .filter(|(unit, _)| unit.trim().eq_ignore_ascii_case("bytes"))
        .map(|(_, spec)| spec.trim())
    else {
        return Span::Whole;
    };
    let number = |text: &str| {
        (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())).then(|| text.parse().unwrap_or(u64::MAX))
    };
    let Some((first, last)) = spec.split_once('-') else { return Span::Whole };
    match (number(first.trim()), number(last.trim())) {
        (Some(first), Some(last)) if first <= last => {
            if first >= size {
                Span::Unsatisfiable
            } else {
                Span::Part(first, last.min(size - 1))
            }
        }
        (Some(first), None) if last.trim().is_empty() => {
            if first >= size {
                Span::Unsatisfiable
            } else {
                Span::Part(first, size - 1)
            }
        }
        (None, Some(count)) if first.trim().is_empty() => {
            if count == 0 || size == 0 {
                Span::Unsatisfiable
            } else {
                Span::Part(size.saturating_sub(count), size - 1)
            }
        }
        _ => Span::Whole,
    }
}

struct Reply<'a> {
    status: u16,
    headers: Vec<(&'static str, String)>,
    kind: Option<&'a str>,
}

async fn send_head<W: AsyncWriteExt + Unpin>(write: &mut W, reply: Reply<'_>) -> anyhow::Result<()> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", reply.status, http::reason(reply.status));
    if let Some(kind) = reply.kind {
        write!(head, "Content-Type: {kind}\r\n")?;
    }
    for (name, value) in reply.headers {
        write!(head, "{name}: {value}\r\n")?;
    }
    head.push_str("Connection: close\r\n\r\n");
    write.write_all(head.as_bytes()).await?;
    Ok(())
}

async fn refuse<W: AsyncWriteExt + Unpin>(
    write: &mut W,
    status: u16,
    headers: Vec<(&'static str, String)>,
) -> anyhow::Result<()> {
    let mut all = vec![("Content-Length", "0".to_owned())];
    all.extend(headers);
    send_head(write, Reply { status, headers: all, kind: None }).await?;
    write.flush().await?;
    Ok(())
}

async fn serve<R: Reader>(inner: Arc<Inner<R>>, stream: TcpStream) -> anyhow::Result<()> {
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    let head = match tokio::time::timeout(HEAD_TIMEOUT, http::read_request(&mut read)).await {
        Ok(Ok((head, _))) => head,
        Ok(Err(error)) => {
            refuse(&mut write, 400, Vec::new()).await.ok();
            return Err(error.context("the request head"));
        }
        Err(_) => bail!("no request head in 10 s"),
    };
    let method = head.method.as_str();
    if method != "GET" && method != "HEAD" {
        return refuse(&mut write, 405, vec![("Allow", "GET, HEAD".to_owned())]).await;
    }
    let token = head.path.strip_prefix('/').and_then(|rest| rest.split('/').next()).unwrap_or_default();
    let found = {
        let mut table = inner.table();
        table.drop_expired(Instant::now());
        table.by_token.get_mut(token).map(|entry| {
            entry.touched = Instant::now();
            (entry.device.clone(), entry.path.clone(), entry.size, entry.kind)
        })
    };
    let Some((device, path, size, kind)) = found else {
        return refuse(&mut write, 404, Vec::new()).await;
    };
    let (status, first, last) = match span(head.header("range"), size) {
        Span::Whole => (200, 0, size),
        Span::Part(first, last) => (206, first, last + 1),
        Span::Unsatisfiable => {
            return refuse(&mut write, 416, vec![("Content-Range", format!("bytes */{size}"))]).await;
        }
    };
    let mut headers = vec![("Accept-Ranges", "bytes".to_owned()), ("Content-Length", (last - first).to_string())];
    if status == 206 {
        headers.push(("Content-Range", format!("bytes {first}-{}/{size}", last - 1)));
    }
    send_head(&mut write, Reply { status, headers, kind: Some(kind) }).await?;
    if method == "GET" && last > first {
        let body = Body { inner: inner.clone(), token, device, path, first, last };
        // A player that seeks closes its connection; the pending reads go with this task.
        tokio::select! {
            sent = body.send(&mut write) => sent?,
            () = closed(&mut read) => bail!("the player closed the connection"),
        }
    }
    write.flush().await?;
    Ok(())
}

/// Returns when the peer closes or breaks the connection.
async fn closed(read: &mut BufReader<OwnedReadHalf>) {
    let mut ignored = [0_u8; 64];
    while matches!(read.read(&mut ignored).await, Ok(1..)) {}
}

struct Body<'a, R> {
    inner: Arc<Inner<R>>,
    token: &'a str,
    device: Arc<str>,
    path: Arc<str>,
    first: u64,
    /// One past the last byte.
    last: u64,
}

/// A read in flight and the length it asked for.
type PendingRead = (u32, Aborting<Result<Vec<u8>, Failure>>);

impl<R: Reader> Body<'_, R> {
    /// Sends the bytes `first..last` as the phone's reads arrive, `READS_AHEAD` of them in flight.
    async fn send<W: AsyncWriteExt + Unpin>(&self, write: &mut W) -> anyhow::Result<()> {
        let mut next = self.first;
        let mut reads: VecDeque<PendingRead> = VecDeque::new();
        loop {
            while reads.len() < READS_AHEAD && next < self.last {
                let len = u32::try_from((self.last - next).min(u64::from(MAX_FS_READ))).unwrap_or(MAX_FS_READ);
                reads.push_back((len, Aborting(self.spawn_read(next, len))));
                next += u64::from(len);
            }
            let Some((len, read)) = reads.pop_front() else { return Ok(()) };
            let data = read.finish().await.context("a read task")?.map_err(|failure| anyhow::anyhow!("{failure:?}"))?;
            write.write_all(&data).await?;
            self.inner.touch(self.token);
            if data.len() != len as usize {
                bail!("the phone gave {} bytes of {len} asked: the file changed", data.len());
            }
        }
    }

    fn spawn_read(&self, offset: u64, len: u32) -> JoinHandle<Result<Vec<u8>, Failure>> {
        let (inner, device, path) = (self.inner.clone(), self.device.clone(), self.path.clone());
        tokio::spawn(async move { inner.reader.read(&device, &path, offset, len).await })
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, clippy::unwrap_used, reason = "a failed step fails the test")]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    const KIB: u64 = 1024;
    const CHUNK: u64 = 1024 * KIB;
    const DEVICE: &str = "dev-1";
    const VIDEO: &str = "/Photos/My Clip.mp4";
    const SIZE: u64 = 2 * CHUNK + CHUNK / 2 + 7;

    fn pattern(size: u64) -> Vec<u8> {
        (0..size).map(|index| u8::try_from(index % 251).unwrap_or_default()).collect()
    }

    #[derive(Default)]
    struct Fake {
        reads: Mutex<Vec<(u64, u32)>>,
        flying: AtomicUsize,
        peak: AtomicUsize,
        /// Reads from here on never answer.
        stall_from: Option<u64>,
        dropped: Mutex<Option<tokio::sync::mpsc::UnboundedSender<()>>>,
    }

    struct Dropped(Option<tokio::sync::mpsc::UnboundedSender<()>>);

    impl Drop for Dropped {
        fn drop(&mut self) {
            if let Some(sender) = &self.0 {
                sender.send(()).ok();
            }
        }
    }

    impl Reader for Arc<Fake> {
        fn size(&self, _device: &str, path: &str) -> impl Future<Output = Result<u64, Failure>> + Send {
            std::future::ready(match path {
                VIDEO => Ok(SIZE),
                "/Download" => Err(Failure::Refused(FsRefusal::NotAFile)),
                _ => Err(Failure::Refused(FsRefusal::NotFound)),
            })
        }

        async fn read(&self, _device: &str, _path: &str, offset: u64, len: u32) -> Result<Vec<u8>, Failure> {
            self.reads.lock().unwrap().push((offset, len));
            let flying = self.flying.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(flying, Ordering::SeqCst);
            for _ in 0..16 {
                tokio::task::yield_now().await;
            }
            self.flying.fetch_sub(1, Ordering::SeqCst);
            if self.stall_from.is_some_and(|from| offset >= from) {
                let _guard = Dropped(self.dropped.lock().unwrap().clone());
                std::future::pending::<()>().await;
            }
            let data = pattern(SIZE);
            let start = usize::try_from(offset.min(SIZE)).unwrap();
            let end = usize::try_from((offset + u64::from(len)).min(SIZE)).unwrap();
            Ok(data[start..end].to_vec())
        }
    }

    struct Answered {
        status: u16,
        headers: HashMap<String, String>,
        body: Vec<u8>,
    }

    impl Answered {
        fn header(&self, name: &str) -> &str {
            self.headers.get(name).map_or("", String::as_str)
        }
    }

    fn split(url: &str) -> (u16, String) {
        let rest = url.strip_prefix("http://127.0.0.1:").expect("a loopback URL");
        let (port, path) = rest.split_once('/').expect("a path");
        (port.parse().expect("a port"), format!("/{path}"))
    }

    async fn send(url: &str, method: &str, headers: &[(&str, &str)]) -> TcpStream {
        let (port, path) = split(url);
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await.expect("connect");
        let mut request = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
        for (name, value) in headers {
            write!(request, "{name}: {value}\r\n").unwrap();
        }
        request.push_str("\r\n");
        stream.write_all(request.as_bytes()).await.expect("send");
        stream
    }

    fn parse(raw: &[u8]) -> Answered {
        let end = raw.windows(4).position(|window| window == b"\r\n\r\n").expect("a head");
        let head = std::str::from_utf8(&raw[..end]).expect("text");
        let mut lines = head.split("\r\n");
        let status = lines.next().and_then(|line| line.split(' ').nth(1)).and_then(|code| code.parse().ok());
        let headers = lines
            .filter_map(|line| line.split_once(": "))
            .map(|(name, value)| (name.to_ascii_lowercase(), value.to_owned()))
            .collect();
        Answered { status: status.expect("a status"), headers, body: raw[end + 4..].to_vec() }
    }

    async fn fetch(url: &str, method: &str, headers: &[(&str, &str)]) -> Answered {
        let mut stream = send(url, method, headers).await;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.expect("read");
        parse(&raw)
    }

    async fn setup() -> (Streams<Arc<Fake>>, Arc<Fake>, String) {
        setup_with(Fake::default()).await
    }

    async fn setup_with(fake: Fake) -> (Streams<Arc<Fake>>, Arc<Fake>, String) {
        let fake = Arc::new(fake);
        let streams = Streams::new(fake.clone());
        let url = streams.url(DEVICE, VIDEO).await.expect("a url");
        (streams, fake, url)
    }

    #[tokio::test]
    async fn the_whole_file_comes_in_order() {
        let (_streams, _fake, url) = setup().await;
        assert!(url.ends_with("/My%20Clip.mp4"), "{url}");
        let answer = fetch(&url, "GET", &[]).await;
        assert_eq!(answer.status, 200);
        assert_eq!(answer.header("content-length"), SIZE.to_string());
        assert_eq!(answer.header("content-type"), "video/mp4");
        assert_eq!(answer.header("accept-ranges"), "bytes");
        assert_eq!(answer.header("connection"), "close");
        assert!(answer.body == pattern(SIZE), "the body is not the file");
    }

    #[tokio::test]
    async fn every_range_form_gives_those_bytes() {
        let (_streams, _fake, url) = setup().await;
        let data = pattern(SIZE);
        let last = SIZE - 1;
        let cases: [(&str, u64, u64); 9] = [
            ("bytes=0-9", 0, 9),
            ("bytes=0-0", 0, 0),
            ("bytes=5-", 5, last),
            ("bytes=-5", SIZE - 5, last),
            ("bytes=1048570-1048590", 1_048_570, 1_048_590),
            ("bytes=2097100-9999999999999999999999", 2_097_100, last),
            ("bytes=-99999999", 0, last),
            ("bytes=2621440-", 2_621_440, last),
            ("bytes = 3-4", 3, 4),
        ];
        for (header, first, end) in cases {
            let answer = fetch(&url, "GET", &[("Range", header)]).await;
            assert_eq!(answer.status, 206, "{header}");
            assert_eq!(answer.header("content-range"), format!("bytes {first}-{end}/{SIZE}"), "{header}");
            assert_eq!(answer.header("content-length"), (end - first + 1).to_string(), "{header}");
            let (first, end) = (usize::try_from(first).unwrap(), usize::try_from(end).unwrap());
            assert!(answer.body == data[first..=end], "{header}: the bytes differ");
        }
    }

    #[tokio::test]
    async fn an_unsatisfiable_range_is_416_with_the_size() {
        let (_streams, _fake, url) = setup().await;
        for header in ["bytes=2621447-", "bytes=2621447-2621500", "bytes=-0", "bytes=99999999999-"] {
            let answer = fetch(&url, "GET", &[("Range", header)]).await;
            assert_eq!(answer.status, 416, "{header}");
            assert_eq!(answer.header("content-range"), format!("bytes */{SIZE}"), "{header}");
            assert!(answer.body.is_empty(), "{header}");
        }
    }

    #[tokio::test]
    async fn a_range_the_server_does_not_serve_gets_the_whole_file() {
        let (_streams, _fake, url) = setup().await;
        for header in ["bytes=9-3", "items=0-5", "bytes=0-5,10-15", "bytes=a-b", "bytes=-", "bytes", ""] {
            let answer = fetch(&url, "GET", &[("Range", header)]).await;
            assert_eq!(answer.status, 200, "{header}");
            assert_eq!(answer.body.len() as u64, SIZE, "{header}");
        }
    }

    #[tokio::test]
    async fn head_gives_the_headers_and_no_body() {
        let (_streams, fake, url) = setup().await;
        let whole = fetch(&url, "HEAD", &[]).await;
        assert_eq!((whole.status, whole.header("content-length")), (200, SIZE.to_string().as_str()));
        assert!(whole.body.is_empty());
        let part = fetch(&url, "HEAD", &[("Range", "bytes=10-19")]).await;
        assert_eq!(part.status, 206);
        assert_eq!(part.header("content-range"), format!("bytes 10-19/{SIZE}"));
        assert_eq!(part.header("content-length"), "10");
        assert!(part.body.is_empty());
        assert!(fake.reads.lock().unwrap().is_empty(), "a HEAD read the phone");
    }

    #[tokio::test]
    async fn a_url_without_its_token_is_404() {
        let (_streams, _fake, url) = setup().await;
        let (port, path) = split(&url);
        let name = path.rsplit('/').next().unwrap();
        let base = format!("http://127.0.0.1:{port}");
        for wrong in [
            format!("{base}/{name}"),
            format!("{base}/"),
            format!("{base}/{}/{name}", "0".repeat(32)),
            format!("{base}/{}x/{name}", path.split('/').nth(1).unwrap()),
        ] {
            assert_eq!(fetch(&wrong, "GET", &[]).await.status, 404, "{wrong}");
        }
        let refused = fetch(&url, "POST", &[("Content-Length", "0")]).await;
        assert_eq!(refused.status, 405);
        assert_eq!(refused.header("allow"), "GET, HEAD");
    }

    #[tokio::test]
    async fn the_same_file_has_one_live_url() {
        let (streams, _fake, url) = setup().await;
        assert_eq!(streams.url(DEVICE, VIDEO).await.expect("again"), url);
        let other = streams.url("dev-2", VIDEO).await.expect("another phone");
        assert_ne!(other, url);
        assert_eq!(fetch(&other, "HEAD", &[]).await.status, 200);
    }

    #[tokio::test]
    async fn a_folder_or_a_missing_file_gets_no_url() {
        let (streams, _fake, _url) = setup().await;
        assert!(matches!(
            streams.url(DEVICE, "/Download").await,
            Err(UrlError::Read(Failure::Refused(FsRefusal::NotAFile)))
        ));
        assert!(matches!(
            streams.url(DEVICE, "/Photos/gone.mp4").await,
            Err(UrlError::Read(Failure::Refused(FsRefusal::NotFound)))
        ));
    }

    #[tokio::test]
    async fn a_disconnected_phone_ends_its_urls_only() {
        let (streams, _fake, url) = setup().await;
        let other = streams.url("dev-2", VIDEO).await.expect("another phone");
        streams.forget_disconnected(&HashSet::from(["dev-2"]));
        assert_eq!(fetch(&url, "HEAD", &[]).await.status, 404);
        assert_eq!(fetch(&other, "HEAD", &[]).await.status, 200);
        let fresh = streams.url(DEVICE, VIDEO).await.expect("a new url after a reconnect");
        assert_ne!(fresh, url);
        assert_eq!(fetch(&fresh, "HEAD", &[]).await.status, 200);
    }

    #[tokio::test(start_paused = true)]
    async fn a_url_ends_an_hour_after_its_last_request() {
        let (streams, _fake, url) = setup().await;
        let head = |url: String| async move { fetch(&url, "HEAD", &[]).await.status };
        tokio::time::advance(Duration::from_secs(40 * 60)).await;
        assert_eq!(head(url.clone()).await, 200);
        tokio::time::advance(Duration::from_secs(40 * 60)).await;
        assert_eq!(head(url.clone()).await, 200, "a request renews the hour");
        tokio::time::advance(IDLE + Duration::from_secs(1)).await;
        assert_eq!(head(url.clone()).await, 404);
        let fresh = streams.url(DEVICE, VIDEO).await.expect("a new url");
        assert_ne!(fresh, url);
        assert_eq!(head(fresh).await, 200);
    }

    #[tokio::test]
    async fn the_body_reads_in_megabyte_chunks_two_at_a_time() {
        let (_streams, fake, url) = setup().await;
        assert_eq!(fetch(&url, "GET", &[]).await.status, 200);
        let mut reads = fake.reads.lock().unwrap().clone();
        reads.sort_unstable();
        assert_eq!(reads, [(0, 1 << 20), (CHUNK, 1 << 20), (2 * CHUNK, u32::try_from(CHUNK / 2 + 7).unwrap())]);
        assert_eq!(fake.peak.load(Ordering::SeqCst), READS_AHEAD);
    }

    #[tokio::test]
    async fn a_range_reads_only_its_chunks() {
        let (_streams, fake, url) = setup().await;
        assert_eq!(fetch(&url, "GET", &[("Range", "bytes=1048570-1048590")]).await.status, 206);
        let mut reads = fake.reads.lock().unwrap().clone();
        reads.sort_unstable();
        assert_eq!(reads, [(1_048_570, 21)]);
    }

    #[tokio::test]
    async fn a_closed_connection_drops_its_pending_reads() {
        let (sender, mut dropped) = tokio::sync::mpsc::unbounded_channel();
        let fake = Fake { stall_from: Some(CHUNK), ..Fake::default() };
        *fake.dropped.lock().unwrap() = Some(sender);
        let (_streams, _fake, url) = setup_with(fake).await;
        let mut stream = send(&url, "GET", &[]).await;
        let mut seen = Vec::new();
        let mut buf = vec![0_u8; 64 * 1024];
        let mut head_end = None;
        loop {
            let read = stream.read(&mut buf).await.expect("read");
            assert!(read > 0, "the server closed early");
            seen.extend_from_slice(&buf[..read]);
            head_end = head_end.or_else(|| seen.windows(4).position(|window| window == b"\r\n\r\n").map(|at| at + 4));
            if head_end.is_some_and(|end| seen.len() - end >= usize::try_from(CHUNK).unwrap()) {
                break;
            }
        }
        drop(stream);
        let wait = Duration::from_secs(5);
        tokio::time::timeout(wait, dropped.recv()).await.expect("the pending read was not dropped").expect("open");
    }

    #[test]
    fn a_range_header_is_read_like_this() {
        assert_eq!(span(Some("bytes=0-"), 0), Span::Unsatisfiable);
        assert_eq!(span(Some("bytes=-1"), 0), Span::Unsatisfiable);
        assert_eq!(span(Some("bytes=0-0"), 1), Span::Part(0, 0));
        assert_eq!(span(None, 0), Span::Whole);
    }
}
