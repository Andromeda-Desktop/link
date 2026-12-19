//! The phone's Andromeda Terminal: one andromeda-ptyd connection per phone, opened by a `term-up` that carries a ptyd
//! `Hello`. Phone frames reach ptyd only when a viewer may send them; ptyd's bytes go to the phone unchanged on one
//! stream per connection.

use andromeda_ptyd_proto::proto::{ClientMsg, split_frame};
use link_core::identity::DeviceId;
use link_core::proto::message::{Message, TermClosed, TermEnd};
use link_core::session::SessionHandle;
use std::collections::HashMap;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Phone frames waiting for the ptyd socket; a phone that outruns ptyd this far loses its connection.
#[cfg(unix)]
const QUEUE: usize = 256;

/// What a `term-up` frame may do.
#[derive(Debug, PartialEq, Eq)]
pub enum Up {
    /// A ptyd `Hello`: it opens a new connection.
    Hello,
    /// A frame a viewer may send on an open connection.
    Viewer,
    /// Not exactly one well-formed frame of a viewer type.
    Refused,
}

pub fn classify(frame: &[u8]) -> Up {
    let Ok(Some((tag, payload, used))) = split_frame(frame) else { return Up::Refused };
    if used != frame.len() {
        return Up::Refused;
    }
    let Ok(message) = ClientMsg::decode(tag, payload) else { return Up::Refused };
    match message {
        ClientMsg::Hello { .. } => Up::Hello,
        ClientMsg::Watch
        | ClientMsg::View { .. }
        | ClientMsg::Unview { .. }
        | ClientMsg::Input { .. }
        | ClientMsg::FrameAck { .. }
        | ClientMsg::History { .. }
        | ClientMsg::Key { .. }
        | ClientMsg::Mouse { .. }
        | ClientMsg::Paste { .. }
        | ClientMsg::SpawnView { .. }
        | ClientMsg::Close { .. }
        | ClientMsg::AnswerAsk { .. }
        | ClientMsg::TakeSize { .. }
        | ClientMsg::ReleaseSize { .. } => Up::Viewer,
        // The rest belong to the window, the watcher or an agent adapter.
        ClientMsg::Spawn { .. }
        | ClientMsg::Attach { .. }
        | ClientMsg::Snapshot { .. }
        | ClientMsg::List
        | ClientMsg::Detach { .. }
        | ClientMsg::PutWorkspace { .. }
        | ClientMsg::CloseWorkspace { .. }
        | ClientMsg::SetWorkspace { .. }
        | ClientMsg::AgentPost { .. } => Up::Refused,
    }
}

struct Link {
    conn: u64,
    frames: mpsc::Sender<Vec<u8>>,
    task: JoinHandle<()>,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Default)]
pub struct Terminals {
    links: HashMap<DeviceId, Link>,
    last_conn: u64,
}

impl Terminals {
    /// Passes one phone frame to ptyd. A `Hello` replaces the phone's connection with a new one; other frames need a
    /// live connection.
    pub fn up(&mut self, from: &DeviceId, session: &SessionHandle, frame: Vec<u8>) {
        match classify(&frame) {
            Up::Refused => {
                log::info!("{from}: dropped a term-up frame a viewer may not send");
                return;
            }
            Up::Hello => {
                self.last_conn += 1;
                let conn = self.last_conn;
                self.links.remove(from);
                #[cfg(not(unix))]
                {
                    session.post(Message::TermClosed(TermClosed { conn, reason: TermEnd::Unavailable }));
                    return;
                }
                #[cfg(unix)]
                {
                    let (frames, queue) = mpsc::channel(QUEUE);
                    let task = tokio::spawn(run(from.clone(), conn, session.clone(), queue));
                    self.links.insert(from.clone(), Link { conn, frames, task });
                }
            }
            Up::Viewer => {}
        }
        let Some(link) = self.links.get(from) else {
            log::debug!("{from}: dropped a term-up frame with no ptyd connection");
            return;
        };
        match link.frames.try_send(frame) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                log::warn!("{from}: terminal input outran ptyd; closing its connection");
                session.post(Message::TermClosed(TermClosed { conn: link.conn, reason: TermEnd::Ended }));
                self.links.remove(from);
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                log::debug!("{from}: dropped a term-up frame after its ptyd connection ended");
                self.links.remove(from);
            }
        }
    }

    /// Ends this phone's ptyd connection because it lost the grant, and tells the phone when the connection was live.
    pub fn revoke(&mut self, id: &DeviceId, session: Option<&SessionHandle>) {
        let Some(link) = self.links.remove(id) else { return };
        if let Some(session) = session.filter(|_| !link.frames.is_closed()) {
            session.post(Message::TermClosed(TermClosed { conn: link.conn, reason: TermEnd::Revoked }));
        }
    }

    /// Ends this phone's ptyd connection: it left or unpaired.
    pub fn close(&mut self, id: &DeviceId) {
        self.links.remove(id);
    }
}

#[cfg(unix)]
async fn run(from: DeviceId, conn: u64, session: SessionHandle, queue: mpsc::Receiver<Vec<u8>>) {
    let reason = match pump(conn, &session, queue).await {
        Ok(()) => TermEnd::Ended,
        Err(Failure::Unavailable(e)) => {
            log::info!("{from}: ptyd unavailable: {e}");
            TermEnd::Unavailable
        }
        Err(Failure::Ended(e)) => {
            log::info!("{from}: terminal connection ended: {e}");
            TermEnd::Ended
        }
    };
    session.post(Message::TermClosed(TermClosed { conn, reason }));
}

#[cfg(unix)]
enum Failure {
    Unavailable(std::io::Error),
    Ended(String),
}

#[cfg(unix)]
async fn pump(conn: u64, session: &SessionHandle, mut queue: mpsc::Receiver<Vec<u8>>) -> Result<(), Failure> {
    use link_core::control::{STEP_TIMEOUT, write_frame};
    use link_core::proto::message::TermStream;
    use link_core::wire::TERM_PRIORITY;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::timeout;

    let ended = |e: &dyn std::fmt::Display| Failure::Ended(e.to_string());
    let path = socket_path().map_err(Failure::Unavailable)?;
    let socket = connect(&path).await.map_err(Failure::Unavailable)?;
    let (mut reader, mut writer) = socket.into_split();
    let mut stream =
        timeout(STEP_TIMEOUT, session.connection().open_uni()).await.map_err(|e| ended(&e))?.map_err(|e| ended(&e))?;
    stream.set_priority(TERM_PRIORITY);
    write_frame(&mut stream, Message::TermStream(TermStream { conn }), session.tap()).await.map_err(|e| ended(&e))?;
    let mut buf = vec![0; 64 * 1024];
    loop {
        tokio::select! {
            frame = queue.recv() => {
                // None: the hub dropped this connection, which aborts the task first.
                let Some(frame) = frame else { return Ok(()) };
                writer.write_all(&frame).await.map_err(|e| ended(&e))?;
            }
            read = reader.read(&mut buf) => {
                let n = read.map_err(|e| ended(&e))?;
                if n == 0 {
                    stream.finish().map_err(|e| ended(&e))?;
                    return Ok(());
                }
                stream.write_all(&buf[..n]).await.map_err(|e| ended(&e))?;
            }
        }
    }
}

/// Connects to ptyd. Linux starts it from its systemd socket; on macOS this starts the Terminal app's own ptyd, as the
/// Terminal window does, so the phone reaches Terminal with no window open.
#[cfg(unix)]
async fn connect(path: &std::path::Path) -> std::io::Result<tokio::net::UnixStream> {
    use link_core::control::STEP_TIMEOUT;
    use tokio::net::UnixStream;
    use tokio::time::timeout;

    let first = timeout(STEP_TIMEOUT, UnixStream::connect(path)).await.map_err(|_| std::io::ErrorKind::TimedOut)?;
    #[cfg(target_os = "macos")]
    if first.is_err() && start_ptyd(path) {
        for _ in 0..50 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            if let Ok(socket) = UnixStream::connect(path).await {
                return Ok(socket);
            }
        }
    }
    first
}

/// Starts the installed Terminal app's ptyd on `path`, in its own process group so it outlives a Link restart with its
/// sessions; it exits by itself 30 s after its last client.
#[cfg(target_os = "macos")]
fn start_ptyd(path: &std::path::Path) -> bool {
    use std::os::unix::process::CommandExt;

    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let roots = [Some(std::path::PathBuf::from("/Applications")), home.map(|home| home.join("Applications"))];
    let Some(dir) = roots
        .into_iter()
        .flatten()
        .map(|root| root.join("Andromeda Terminal.app/Contents/MacOS"))
        .find(|dir| dir.join("andromeda-ptyd").is_file())
    else {
        log::info!("ptyd: Andromeda Terminal is not installed");
        return false;
    };
    let started = std::process::Command::new(dir.join("andromeda-ptyd"))
        .arg("--socket")
        .arg(path)
        .arg("--launch")
        .arg(dir.join("andromeda-terminal"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn();
    match started {
        Ok(mut child) => {
            std::thread::spawn(move || drop(child.wait()));
            true
        }
        Err(e) => {
            log::warn!("ptyd: starting {}: {e}", dir.display());
            false
        }
    }
}

/// ptyd's socket, as PROTOCOL.md names it.
#[cfg(unix)]
fn socket_path() -> std::io::Result<std::path::PathBuf> {
    if let Some(path) = std::env::var_os("ANDROMEDA_PTYD_SOCKET") {
        return Ok(path.into());
    }
    Ok(runtime_dir()?.join("andromeda/ptyd-1.sock"))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn runtime_dir() -> std::io::Result<std::path::PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is not set"))?;
    Ok(runtime.into())
}

/// The per-user temporary folder, where the Terminal app keeps its sockets (libdesk `sys::userRuntimeDir`).
#[cfg(target_os = "macos")]
#[allow(unsafe_code, reason = "FFI: confstr into a buffer this function owns")]
fn runtime_dir() -> std::io::Result<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;

    let mut dir = [0u8; libc::PATH_MAX as usize];
    // SAFETY: confstr writes at most `dir.len()` bytes, NUL included, into `dir`.
    let n = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, dir.as_mut_ptr().cast(), dir.len()) };
    if n == 0 || n > dir.len() {
        return Err(std::io::Error::last_os_error());
    }
    Ok(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&dir[..n - 1])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use andromeda_ptyd_proto::proto::WinSize;

    #[test]
    fn only_whole_viewer_frames_pass() {
        let size = WinSize { cols: 80, rows: 24, xpixel: 0, ypixel: 0 };
        let view = ClientMsg::View { id: 7 }.encode();
        assert_eq!(classify(&ClientMsg::Hello { version: 1 }.encode()), Up::Hello);
        assert_eq!(classify(&view), Up::Viewer);
        assert_eq!(classify(&ClientMsg::Input { id: 7, bytes: b"ls\r".to_vec() }.encode()), Up::Viewer);
        assert_eq!(classify(&ClientMsg::TakeSize { id: 7, size }.encode()), Up::Viewer);
        assert_eq!(classify(&ClientMsg::ReleaseSize { id: 7 }.encode()), Up::Viewer);
        assert_eq!(classify(&ClientMsg::List.encode()), Up::Refused);
        assert_eq!(classify(&ClientMsg::Attach { id: 7 }.encode()), Up::Refused);
        assert_eq!(classify(&view[..view.len() - 1]), Up::Refused);
        let mut two = view.clone();
        two.extend_from_slice(&ClientMsg::Attach { id: 7 }.encode());
        assert_eq!(classify(&two), Up::Refused);
    }
}
