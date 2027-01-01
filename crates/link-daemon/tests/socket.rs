//! The API over the daemon's Unix socket, as on macOS, or its named pipe on Windows: a real `andromeda-linkd` (on Linux
//! in its own network namespace) serves two clients, which each get a method's reply and the property change it causes.
#![expect(clippy::expect_used, reason = "a failed step fails the test")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use link_api::Link1Proxy;

const WAIT: Duration = Duration::from_secs(20);
/// A phone whose one notification was on show when an earlier daemon stopped.
const PHONE: &str = "c07199387069c952a0a7f44df4100ef2";
const SHOWN: &str = r#"[{"id":"chat","app":"Messages","title":"Ann","text":"Hi",
    "actions":[{"id":"0","label":"Reply","reply":true}],"replies":["Yes"]}]"#;

struct Daemon(Child, PathBuf);

impl Drop for Daemon {
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
        drop(std::fs::remove_dir_all(&self.1));
    }
}

#[cfg(unix)]
fn address(dir: &Path) -> PathBuf {
    dir.join("link.sock")
}

#[cfg(windows)]
fn address(_dir: &Path) -> String {
    format!(r"\\.\pipe\andromeda-link-test-socket-{}", std::process::id())
}

#[cfg(unix)]
async fn connect(dir: &Path) -> zbus::Result<zbus::Connection> {
    link_api::connect_socket(&address(dir)).await
}

#[cfg(windows)]
async fn connect(dir: &Path) -> zbus::Result<zbus::Connection> {
    link_api::connect_pipe(&address(dir)).await
}

#[cfg(unix)]
fn daemon() -> Command {
    let mut command = Command::new("unshare");
    // The client's uid must map to itself, or the D-Bus handshake refuses it.
    command.args(["--user", "--map-current-user", "--net"]).arg(env!("CARGO_BIN_EXE_andromeda-linkd"));
    command
}

#[cfg(windows)]
fn daemon() -> Command {
    Command::new(env!("CARGO_BIN_EXE_andromeda-linkd"))
}

fn start(dir: &Path) -> Daemon {
    std::fs::create_dir_all(dir).expect("creating the test directory");
    let nowhere = format!("unix:path={}", dir.join("no-bus").display());
    let child = daemon()
        .env(link_api::SOCKET_ENV, address(dir))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("XDG_DOWNLOAD_DIR", dir.join("downloads"))
        .env("DBUS_SESSION_BUS_ADDRESS", &nowhere)
        .env("DBUS_SYSTEM_BUS_ADDRESS", &nowhere)
        .spawn()
        .expect("starting andromeda-linkd");
    Daemon(child, dir.to_owned())
}

async fn pairing_becomes(proxy: &Link1Proxy<'_>, changes: &mut zbus::proxy::PropertyStream<'_, bool>, on: bool) {
    tokio::time::timeout(WAIT, async {
        while let Some(change) = changes.next().await {
            if change.get().await.expect("reading Pairing") == on {
                return;
            }
        }
        panic!("the connection closed");
    })
    .await
    .unwrap_or_else(|_| panic!("no Pairing change to {on}; property reads {:?}", proxy.cached_pairing()));
}

#[tokio::test]
async fn method_reply_and_signal_cross_the_socket() {
    let dir = std::env::temp_dir().join(format!("link-socket-test-{}", std::process::id()));
    let notifications = dir.join("state").join("andromeda-link").join("notifications");
    std::fs::create_dir_all(&notifications).expect("creating the state directory");
    std::fs::write(notifications.join(format!("{PHONE}.json")), SHOWN).expect("writing the phone's notifications");
    let daemon = start(&dir);
    let deadline = Instant::now() + WAIT;
    let first = loop {
        if let Ok(connection) = connect(&dir).await {
            break connection;
        }
        assert!(Instant::now() < deadline, "andromeda-linkd serves no API at {:?}", address(&dir));
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let second = connect(&dir).await.expect("a second client");
    let caller = Link1Proxy::new(&first).await.expect("the first client's proxy");
    let watcher = Link1Proxy::new(&second).await.expect("the second client's proxy");
    let mut caller_changes = caller.receive_pairing_changed().await;
    let mut watcher_changes = watcher.receive_pairing_changed().await;

    let (code, uri) = caller.start_pairing().await.expect("StartPairing over the socket");
    assert!(!code.is_empty() && !uri.is_empty(), "StartPairing replied ({code:?}, {uri:?})");
    pairing_becomes(&caller, &mut caller_changes, true).await;
    pairing_becomes(&watcher, &mut watcher_changes, true).await;

    watcher.cancel_pairing().await.expect("CancelPairing from the second client");
    pairing_becomes(&caller, &mut caller_changes, false).await;

    let live = caller.live_notifications().await.expect("LiveNotifications over the socket");
    let [id, app, title, text] = ["chat", "Messages", "Ann", "Hi"].map(str::to_owned);
    let reply = ("0".to_owned(), "Reply".to_owned(), true);
    let (icon, replies, category) = (Vec::<u8>::new(), vec!["Yes".to_owned()], String::new());
    let shown = (PHONE.to_owned(), id, app, title, text, icon, vec![reply], replies, category);
    assert_eq!(live, [shown]);
    drop(daemon);
}
