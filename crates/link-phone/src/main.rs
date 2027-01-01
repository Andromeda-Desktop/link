//! `andromeda-link-phone`: a headless phone built on link-core, standing in for the Android app in E2E tests.
//! Every command prints one JSON object per result on stdout.

mod files;
mod flood;
mod held;
mod library;
mod mirror;
mod present;
mod relay;
mod term;
mod transcript;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand, ValueEnum};
use link_core::identity::{DeviceId, Identity};
use link_core::inbox::Inbox;
use link_core::phone::{PairTarget, Phone};
use link_core::proto::CloseCode;
use link_core::proto::message::{Hotspot, Message, Share, ShareKind};
use link_core::uri::PairingUri;
use link_core::{Error, discovery};
use serde_json::json;

#[derive(Parser)]
#[command(about = "Headless Link phone for end-to-end tests")]
struct Cli {
    /// Directory holding this phone's key and paired desktops; needed by pair, connect, and unpair.
    #[arg(long)]
    state: Option<PathBuf>,
    #[arg(long, default_value = "Headless phone")]
    name: String,
    /// Appends every control message as a JSON line with its CBOR in hex.
    #[arg(long)]
    transcript: Option<PathBuf>,
    /// Where received files go; default `<state>/Downloads`.
    #[arg(long)]
    downloads: Option<PathBuf>,
    /// Stands in for RFCOMM: when no IP path answers, reach the desktop's Bluetooth side through this Unix socket
    /// (the daemon's `ANDROMEDA_LINK_TEST_BLUETOOTH_SOCKET`).
    #[arg(long)]
    bluetooth_socket: Option<PathBuf>,
    /// Stands in for an LE L2CAP channel, tried before `--bluetooth-socket`: a Unix `SOCK_SEQPACKET` socket (the
    /// daemon's `ANDROMEDA_LINK_TEST_L2CAP_SOCKET`).
    #[arg(long, requires = "bluetooth_socket")]
    l2cap_socket: Option<PathBuf>,
    /// Stands in for the phone's local-only hotspot: `<ssid>:<passphrase>` is what starting it returns.
    #[arg(long)]
    hotspot: Option<String>,
    /// Stands in for screen capture: an Annex B H.264 file (HEVC when it ends in .h265 or .hevc) with access unit delimiters, streamed when a desktop asks.
    #[arg(long)]
    mirror_file: Option<PathBuf>,
    /// The size `--mirror-file` is encoded at, as `<width>x<height>`.
    #[arg(long, default_value = "720x1280")]
    mirror_size: String,
    /// Stands in for Wi-Fi Direct: `<ssid>:<passphrase>` is what creating the group returns.
    #[arg(long)]
    wifi_direct: Option<String>,
    /// A folder a desktop with the browse switch on sees, as `<name>=<path>`; repeatable.
    #[arg(long = "browse-root")]
    browse_roots: Vec<String>,
    /// A folder whose subfolders the `Photos` root shows as albums, standing in for Android's media store.
    #[arg(long)]
    photos: Option<PathBuf>,
    /// A folder standing in for Android's package manager: each subfolder is an app named by its package, with its
    /// `.apk` files, its `label` and its `icon.png`.
    #[arg(long)]
    apps: Option<PathBuf>,
    /// A JSON array of `{"name", "numbers"}`, the contacts a desktop with the messages switch on sees.
    #[arg(long)]
    contacts: Option<PathBuf>,
    /// A JSON array of texts, newest first, that a desktop with the messages switch on sees; sent texts go into it.
    #[arg(long)]
    texts: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Pairs with a desktop by typed code (found by mDNS unless --addr is given) or by QR URI.
    Pair {
        #[arg(long, conflicts_with = "uri")]
        code: Option<String>,
        #[arg(long)]
        uri: Option<String>,
        #[arg(long)]
        addr: Vec<SocketAddr>,
    },
    /// Reaches the paired desktop `times` times, holding each session for `hold` seconds.
    Connect {
        #[arg(long, default_value_t = 1)]
        times: u32,
        #[arg(long, default_value_t = 0)]
        hold: u64,
    },
    /// Stays present with the paired desktop, as the app does in the foreground: keep-alive, redial with backoff.
    /// Prints every event as a JSON line; each stdin line `<text|link> <text>` is shared with the desktop.
    /// Other stdin lines: `send <path>...`, `accept <transfer>`, `decline <transfer>`, `cancel <transfer>`, `contacts-changed`, `texts-changed`.
    Hold {
        /// Stop after this long; otherwise at SIGTERM or SIGINT.
        #[arg(long)]
        seconds: Option<u64>,
        /// How to answer the desktop's file offers; `ask` waits for an `accept` or `decline` line.
        #[arg(long, value_enum, default_value_t = OnOffer::Ask)]
        on_offer: OnOffer,
        /// The status to report, as `<battery>,<charging 0|1>,<network>`; a `status` line changes it.
        #[arg(long)]
        status: Option<String>,
    },
    /// Hostile: sends `count` messages of one kind back to back and prints what the desktop answered.
    Flood {
        #[arg(long, value_enum)]
        kind: flood::Kind,
        #[arg(long, default_value_t = 50)]
        count: u32,
    },
    /// Sends files to the paired desktop, connecting on demand, and waits for the result.
    SendFile {
        paths: Vec<PathBuf>,
        /// The name the desktop sees, per path in order; `%XX` escapes a byte, so `%00` is NUL.
        #[arg(long = "as-name")]
        names: Vec<String>,
        /// Hostile: send this many bytes past the announced size of the first path (the desktop must auto-accept).
        #[arg(long)]
        oversize: Option<u64>,
    },
    /// Shares text or a link with the paired desktop, connecting on demand.
    Share {
        #[arg(long, value_parser = parse_kind)]
        kind: ShareKind,
        #[arg(long)]
        text: String,
        /// Skip the sender's checks, to prove the desktop enforces them.
        #[arg(long)]
        unchecked: bool,
    },
    /// Posts one notification without the sender's checks, as a hostile phone would, and reports whether the desktop
    /// closed the connection within 10 s. The JSON is `hold`'s `notify` line.
    NotifyUnchecked {
        #[arg(long)]
        json: String,
    },
    /// Opens a terminal tab running `argv` through the desktop's ptyd and prints each ptyd message as a JSON line.
    Term {
        #[arg(long, default_value_t = 10)]
        seconds: u64,
        /// Hostile: send a frame a viewer may not send (`List`) first.
        #[arg(long)]
        refused: bool,
        #[arg(last = true, required = true)]
        argv: Vec<String>,
    },
    /// Tells the paired desktop this phone unpaired, then forgets it.
    Unpair,
    /// Lists desktops answering mDNS.
    Discover {
        #[arg(long, default_value_t = 3)]
        seconds: u64,
    },
    /// Validates every message of a transcript against a CDDL schema.
    CheckTranscript { schema: PathBuf, transcript: PathBuf },
    /// A relay that terminates TLS on both legs and forwards the control stream: the MITM pairing must defeat.
    Relay {
        #[arg(long)]
        listen: SocketAddr,
        #[arg(long)]
        target: SocketAddr,
    },
}

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let cli = Cli::parse();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let result = runtime.block_on(run(cli));
    // `hold`'s stdin reader blocks in read(2) on a thread the runtime would otherwise wait for.
    runtime.shutdown_background();
    result
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.command {
        Command::Discover { seconds } => return discover(seconds).await,
        Command::CheckTranscript { schema, transcript } => return transcript::check(&schema, &transcript),
        Command::Relay { listen, target } => return relay::run(listen, target).await,
        _ => {}
    }
    let state = cli.state.context("--state is required for this command")?;
    let mut phone = open(&state, cli.name, cli.transcript.as_deref())?;
    if let Some(socket) = cli.bluetooth_socket {
        phone.set_bluetooth(std::sync::Arc::new(SocketOpener { rfcomm: socket, l2cap: cli.l2cap_socket }));
    }
    let roots = cli
        .browse_roots
        .iter()
        .map(|root| root.split_once('=').map(|(name, path)| (name.to_owned(), PathBuf::from(path))))
        .collect::<Option<Vec<_>>>()
        .context("--browse-root is <name>=<path>")?;
    let library = cli.photos.map(|dir| Arc::new(library::Folders(dir)) as Arc<dyn link_core::browse::Library>);
    let apps = cli.apps.map(|dir| Arc::new(library::Packages(dir)) as Arc<dyn link_core::apps::Apps>);
    phone.set_browse_roots(link_core::browse::Roots::new(roots, library).with_apps(apps));
    if let Some(hotspot) = cli.hotspot {
        let (ssid, passphrase) = hotspot.split_once(':').context("--hotspot is <ssid>:<passphrase>")?;
        let hotspot = Hotspot { ssid: ssid.to_owned(), passphrase: passphrase.to_owned().into(), mhz: None };
        phone.set_hotspot(std::sync::Arc::new(FixedHotspot(hotspot)));
    }
    if let Some(group) = cli.wifi_direct {
        let (ssid, passphrase) = group.split_once(':').context("--wifi-direct is <ssid>:<passphrase>")?;
        let group = Hotspot { ssid: ssid.to_owned(), passphrase: passphrase.to_owned().into(), mhz: None };
        phone.set_wifi_direct(std::sync::Arc::new(FixedWifiDirect(group)));
    }
    let inbox = || Inbox::new(cli.downloads.clone().unwrap_or_else(|| state.join("Downloads")), &state);
    match cli.command {
        Command::Hold { seconds, on_offer, status } => {
            let id = only_desktop(&phone)?;
            let status = status.as_deref().map(present::parse_status).transpose()?;
            let mirror = match cli.mirror_file.clone() {
                Some(file) => {
                    let (width, height) =
                        cli.mirror_size.split_once('x').context("--mirror-size is <width>x<height>")?;
                    Some(mirror::Source { file, width: width.parse()?, height: height.parse()? })
                }
                None => None,
            };
            let messages = (cli.contacts.is_some() || cli.texts.is_some()).then(|| {
                Arc::new(library::Book { contacts: cli.contacts, texts: cli.texts })
                    as Arc<dyn link_core::messages::Messages>
            });
            let options = present::Options { seconds, on_offer, status, mirror, messages };
            return Box::pin(present::hold(phone, inbox()?, id, options)).await;
        }
        Command::Term { seconds, refused, argv } => {
            let id = only_desktop(&phone)?;
            let plan = if refused { term::Plan::Refused(argv) } else { term::Plan::Spawn(argv) };
            return term::run(phone, id, plan, seconds).await;
        }
        Command::Flood { kind, count } => {
            let id = only_desktop(&phone)?;
            return flood::flood(phone, id, kind, count).await;
        }
        Command::SendFile { paths, names, oversize } => {
            let id = only_desktop(&phone)?;
            let names = files::names(&paths, &names)?;
            if let Some(extra) = oversize {
                return files::send_oversize(phone, id, &paths, &names, extra).await;
            }
            return Box::pin(files::send(phone, inbox()?, id, &paths, names)).await;
        }
        Command::Share { kind, text, unchecked } => {
            let id = only_desktop(&phone)?;
            let share = Share { kind, text, item: None };
            if unchecked {
                return present::share_unchecked(phone, id, share).await;
            }
            return Box::pin(present::share(phone, inbox()?, id, share)).await;
        }
        Command::NotifyUnchecked { json } => {
            let id = only_desktop(&phone)?;
            let posted = held::notification(&serde_json::from_str(&json).context("--json")?)?;
            return present::send_unchecked(phone, id, Message::NotificationPosted(posted)).await;
        }
        _ => {}
    }
    let result = match cli.command {
        Command::Pair { code, uri, addr } => pair(&mut phone, code, uri, addr).await,
        Command::Connect { times, hold } => connect(&mut phone, times, hold).await,
        Command::Unpair => unpair(&mut phone).await,
        _ => unreachable!("handled above"),
    };
    phone.finish().await;
    result
}

fn open(state: &Path, name: String, transcript: Option<&Path>) -> anyhow::Result<Phone> {
    std::fs::create_dir_all(state)?;
    let identity = Identity::load_or_create(&state.join("identity.pk8"))?;
    let tap = transcript.map(transcript::tap).transpose()?;
    Ok(Phone::new(identity, state.join("devices.json"), name, tap)?)
}

/// Connects the stand-ins for a desktop's RFCOMM and L2CAP channels, whatever the address. Its LE scan finds the
/// test desktop's adapter, as if it always advertised a pairing window.
struct SocketOpener {
    rfcomm: PathBuf,
    l2cap: Option<PathBuf>,
}

impl link_core::bluetooth::BluetoothOpener for SocketOpener {
    fn open(&self, _address: &str, _pair: bool) -> std::io::Result<std::os::fd::OwnedFd> {
        Ok(std::os::unix::net::UnixStream::connect(&self.rfcomm)?.into())
    }

    fn open_l2cap(&self, _address: &str) -> std::io::Result<std::os::fd::OwnedFd> {
        use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
        let path = self.l2cap.as_ref().ok_or(std::io::ErrorKind::Unsupported)?;
        #[cfg(target_os = "linux")]
        let fd = rustix::net::socket_with(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::CLOEXEC, None)?;
        // macOS has no SOCK_CLOEXEC.
        #[cfg(not(target_os = "linux"))]
        let fd = {
            let fd = rustix::net::socket_with(AddressFamily::UNIX, SocketType::SEQPACKET, SocketFlags::empty(), None)?;
            rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)?;
            fd
        };
        rustix::net::connect(&fd, &SocketAddrUnix::new(path)?)?;
        Ok(fd)
    }

    fn scan_pairing(&self) -> std::io::Result<Vec<String>> {
        Ok(vec!["00:00:00:00:00:01".to_owned()])
    }
}

/// A hotspot that is always up with the given credentials; starting and stopping it are logged for the E2E.
struct FixedHotspot(Hotspot);

impl link_core::hotspot::HotspotProvider for FixedHotspot {
    fn start(&self) -> std::io::Result<Hotspot> {
        log::info!("hotspot started");
        Ok(self.0.clone())
    }

    fn stop(&self) {
        log::info!("hotspot stopped");
    }
}

/// A Wi-Fi Direct group that is always up with the given credentials; creating and stopping it are logged for the E2E.
struct FixedWifiDirect(Hotspot);

impl link_core::hotspot::WifiDirectProvider for FixedWifiDirect {
    /// The test's fixed group, which `nm_mock.py` knows, not the one asked for.
    fn start(&self, _: &Hotspot) -> std::io::Result<Hotspot> {
        log::info!("wifi-direct group created");
        Ok(self.0.clone())
    }

    fn stop(&self) {
        log::info!("wifi-direct stopped");
    }
}

async fn discover(seconds: u64) -> anyhow::Result<()> {
    for desktop in discovery::browse(Duration::from_secs(seconds), None).await? {
        println!(
            "{}",
            json!({ "id": desktop.id.as_str(), "pairing": desktop.pairing, "addresses": desktop.addresses })
        );
    }
    Ok(())
}

async fn pair(
    phone: &mut Phone,
    code: Option<String>,
    uri: Option<String>,
    addr: Vec<SocketAddr>,
) -> anyhow::Result<()> {
    let target = match (code, uri) {
        (Some(code), None) => PairTarget::Code { code, candidates: addr },
        (None, Some(uri)) => PairTarget::Uri(PairingUri::parse(&uri)?),
        _ => bail!("give --code or --uri"),
    };
    let session = phone.pair(target).await.context("pairing")?;
    session.close();
    println!("{}", json!({ "paired": session.desktop.id, "name": session.desktop.name, "addr": session.addr }));
    Ok(())
}

async fn connect(phone: &mut Phone, times: u32, hold: u64) -> anyhow::Result<()> {
    let id = only_desktop(phone)?;
    for attempt in 1..=times {
        let session = match phone.connect(&id).await {
            Ok(session) => session,
            Err(Error::Closed(CloseCode::Unpaired)) => {
                println!("{}", json!({ "forgotten": id, "reason": "unpaired by the desktop" }));
                return Ok(());
            }
            Err(error) => bail!("reaching {id}: {error}"),
        };
        let via = present::via_name(session.via);
        let line = json!({
            "attempt": attempt, "connected": id, "name": session.desktop.name, "addr": session.addr, "via": via,
            "resumed": session.resumed,
        });
        println!("{line}");
        tokio::time::sleep(Duration::from_secs(hold)).await;
        session.close();
    }
    Ok(())
}

async fn unpair(phone: &mut Phone) -> anyhow::Result<()> {
    let id = only_desktop(phone)?;
    let told = phone.unpair(&id).await?;
    println!("{}", json!({ "unpaired": id, "desktop_told": told }));
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OnOffer {
    Accept,
    Decline,
    Ask,
}

fn parse_kind(text: &str) -> Result<ShareKind, String> {
    ShareKind::parse(text).ok_or_else(|| "text or link".to_owned())
}

fn only_desktop(phone: &Phone) -> anyhow::Result<DeviceId> {
    match phone.desktops() {
        [peer] => Ok(peer.id.clone()),
        [] => bail!("not paired"),
        _ => bail!("paired with more than one desktop"),
    }
}
