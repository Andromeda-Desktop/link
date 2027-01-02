//! `andromeda-linkd`: the desktop side of Link. No UI; clients drive it over `org.andromeda.Link1`, on the session bus
//! or, where there is none, on a Unix socket or a named pipe.

mod asking;
#[cfg(windows)]
mod autostart;
mod bluetooth;
mod browse;
mod capabilities;
mod control;
mod dbus;
mod desktop_media;
#[cfg(windows)]
mod dpapi;
#[cfg_attr(target_os = "macos", path = "hotspot_mac.rs")]
#[cfg_attr(windows, path = "hotspot_none.rs")]
mod hotspot;
mod http;
mod hub;
#[cfg(unix)]
mod ifaddrs;
#[cfg(target_os = "linux")]
mod iwd;
#[cfg(target_os = "linux")]
mod l2cap;
mod lan;
mod listener;
mod local;
mod localsend;
mod low_delay;
mod media;
mod messages;
mod mirror;
mod mpris;
mod notifications;
mod pair;
mod paths;
mod quickshare;
mod relay;
mod remote;
mod save;
mod sealed;
mod socket;
mod stream;
#[cfg(windows)]
mod supervisor;
mod term;
#[cfg_attr(windows, path = "usb_none.rs")]
mod usb;
#[cfg_attr(any(target_os = "macos", windows), path = "wifi_direct_none.rs")]
mod wifi_direct;
#[cfg(windows)]
mod win_media;
#[cfg(windows)]
mod win_net;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use anyhow::Context;
use link_core::identity::Identity;
use link_core::inbox::Inbox;
use link_core::path::PathSocket;
use link_core::proto::CloseCode;
use link_core::store::Store;
use link_core::transfer;
use link_core::transport::{DEFAULT_PORT, PathServer};
#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{mpsc, oneshot};

/// The program: the daemon without `args`, else the command they name. On macOS the Link app's own executable runs
/// it as `--daemon`, so macOS knows the daemon as Andromeda Link.
pub fn main(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,zbus=warn,tracing=warn"))
        .format_timestamp(None)
        .init();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    match args.next().as_deref() {
        #[cfg(target_os = "macos")]
        None => bluetooth::with_main_run_loop(move || runtime.block_on(run()))?,
        #[cfg(not(target_os = "macos"))]
        None => {
            let ended = runtime.block_on(run());
            #[cfg(target_os = "linux")]
            if let Err(error) = &ended
                && error.is::<sealed::KeyUnreadable>()
            {
                log::error!("{error:#}");
                std::process::exit(link_api::KEY_UNREADABLE);
            }
            ended
        }
        Some("doctor") => runtime.block_on(doctor()),
        Some("pair") => runtime.block_on(pair::pair()),
        Some(other) => anyhow::bail!("unknown command {other:?}; the commands are doctor and pair"),
    }
}

/// Prints each paired device's state, path, round trip, losses and outbox depth, read from the running daemon.
async fn doctor() -> anyhow::Result<()> {
    let bus = link_api::connect().await.context("connecting to the session bus")?;
    let link = link_api::Link1Proxy::new(&bus).await?;
    let devices = link.doctor().await.context("asking andromeda-linkd (is it running?)")?;
    if devices.is_empty() {
        println!("no paired devices");
        return Ok(());
    }
    println!("{:<20} {:<12} {:<9} {:>9} {:>6} {:>6}  id", "device", "state", "path", "rtt", "lost", "outbox");
    for (id, name, state, path, rtt, lost, outbox) in devices {
        let rtt = if rtt == 0 { "-".to_owned() } else { format!("{:.1} ms", f64::from(rtt) / 1000.0) };
        let path = if path.is_empty() { "-" } else { &path };
        println!("{name:<20.20} {state:<12} {path:<9} {rtt:>9} {lost:>6} {outbox:>6}  {id}");
    }
    Ok(())
}

#[expect(clippy::too_many_lines, reason = "startup wires every backend in order")]
async fn run() -> anyhow::Result<()> {
    let paths = paths::Paths::create()?;
    #[cfg(windows)]
    autostart::register();
    // Off the startup path: on macOS the first look into Downloads waits for the user to answer a privacy prompt.
    let downloads = paths.downloads.clone();
    std::thread::spawn(move || save::sweep(&downloads));
    let identity = sealed::load(&paths.sealed_identity, &paths.identity).context("loading the device key")?;
    let mut store = Store::load(&paths.devices).context("loading the device store")?;
    let server = Arc::new(bind(&identity, store.port)?);
    let (endpoint, puncher) = (server.endpoint.clone(), server.puncher.clone());
    let port = endpoint.local_addr()?.port();
    if store.port != port {
        store.port = port;
        store.save(&paths.devices)?;
    }
    #[cfg(unix)]
    let transport = match link_api::socket_path() {
        Some(path) => Transport::Socket(path),
        None => Transport::Bus(zbus::Connection::session().await.context("connecting to the session bus")?),
    };
    #[cfg(windows)]
    let transport = Transport::Socket(link_api::pipe_name().context("naming the API pipe")?);
    let name = dbus::device_name().await;
    log::info!("{} listening on port {port} as {:?}", identity.device_id(), name);

    let (state_dir, downloads) = (paths.state.clone(), paths.downloads.clone());
    let inbox = Inbox::new(paths.downloads.clone(), &paths.state).context("opening the transfer state")?;
    let (transfers, transfer_actor, transfer_events) = transfer::transfers(inbox);
    let (signals, localsend_signals) = tokio::sync::mpsc::unbounded_channel();
    let (localsend_actor, localsend, nearby) =
        localsend::LocalSend::new(&paths.state, paths.downloads.clone(), name.clone(), signals)?;
    let transfers = hub::Transfers { handle: transfers, events: transfer_events, localsend, localsend_signals };
    let (desktop_media, media_requests) = desktop_media::channel();
    wifi_direct::remove_stale().await;
    let mdns = link_core::discovery::responder().inspect_err(|error| log::warn!("mdns: {error}")).ok();
    let (mut hub, handle, snapshots, events) =
        hub::Hub::new(identity.spki().clone(), store, paths, desktop_media, transfers, puncher, mdns.clone());
    #[cfg(windows)]
    win_net::start(handle.clone(), mdns.clone(), endpoint.clone());
    if port != DEFAULT_PORT {
        tokio::spawn(take_default_port(server.socket.clone(), handle.clone()));
    }
    let (bluetooth_ready, bluetooth) = oneshot::channel();
    let (restored, mut adapter_restored) = mpsc::channel(1);
    let bluetooth_start = tokio::spawn({
        let hub = handle.clone();
        #[cfg(target_os = "linux")]
        let socket = server.socket.clone();
        // The API must not wait for Bluetooth: macOS blocks the adapter's first use until the user answers.
        async move {
            #[cfg_attr(not(target_os = "linux"), expect(unused_mut, reason = "only BlueZ takes LE channels"))]
            let mut bluetooth = bluetooth::Bluetooth::start().await;
            let accept = bluetooth.unbonded(restored);
            #[cfg(target_os = "linux")]
            {
                bluetooth.le = l2cap::start(socket, bluetooth.on_radio(), accept.subscribe()).await;
            }
            if let Some(address) = &bluetooth.address {
                hub.set_bluetooth(address.clone(), accept, bluetooth.pairing_beacon()).await;
            }
            drop(bluetooth_ready.send(bluetooth));
        }
    });
    usb::start(server.socket.clone(), handle.clone()).await;
    let relay = relay::spec(&state_dir.join("relay"));
    let (relay_seen_tx, relay_seen) = tokio::sync::watch::channel(None);
    if let Some(spec) = &relay {
        relay::start(server.clone(), spec.clone(), relay_seen_tx);
    }
    if let Transport::Bus(bus) = &transport {
        dbus::serve(bus, handle.clone(), snapshots.clone(), nearby.clone()).await?;
    }
    let (quick_share, qs_handle, qs_watches, qs_events) =
        quickshare::QuickShare::new(&name, &state_dir, downloads, mdns.clone())?;
    if let Transport::Bus(bus) = &transport {
        quickshare::serve(bus, qs_handle.clone(), qs_watches.clone(), name.clone()).await?;
        // Clients query on NameOwnerChanged: every interface is exported before the name is owned.
        bus.request_name(dbus::NAME).await?;
    }
    let api = socket::Api {
        hub: handle.clone(),
        snapshots,
        nearby,
        quick_share: qs_handle,
        quick_share_watches: qs_watches,
        name: name.clone(),
    };
    let listener =
        listener::Listener::new(server, bluetooth, relay, relay_seen, handle.clone(), identity.spki().clone(), name);
    #[cfg(unix)]
    let mut terminate = signal(SignalKind::terminate())?;
    #[cfg(windows)]
    let mut terminate = tokio::signal::windows::ctrl_shutdown()?;
    #[cfg(not(target_os = "linux"))]
    let replaced = std::future::pending::<()>;
    #[cfg(not(target_os = "linux"))]
    let follow_addresses = |_| std::future::pending::<()>();
    #[cfg(windows)]
    let session = supervisor::run();
    #[cfg(not(windows))]
    let session = std::future::pending::<()>();
    let closing = endpoint.clone();
    let stop = async move {
        let stopped = tokio::select! {
            () = replaced() => Err(anyhow::anyhow!("an upgrade replaced andromeda-linkd; exiting to run the new one")),
            _ = terminate.recv() => Ok(()),
            _ = tokio::signal::ctrl_c() => Ok(()),
        };
        // Before the listener drops the USB and Bluetooth links a session may run over, so every phone hears the close
        // and redials the next daemon at once instead of sleeping on a dead session.
        closing.close(quinn::VarInt::from_u32(CloseCode::Done as u32), b"shutdown");
        drop(tokio::time::timeout(SHUTDOWN_CLOSE, closing.wait_idle()).await);
        stopped
    };
    let rest = async {
        tokio::select! {
            result = stop => result,
            () = follow_addresses(mdns) => Ok(()),
            () = transfer_actor.run() => Ok(()),
            result = listener.run() => result,
            result = serve_api(transport, api, (events, qs_events), media_requests) => result,
            () = localsend_actor.run() => Ok(()),
            result = quick_share.run() => result,
            () = session => Ok(()),
        }
    };
    let result = Box::pin(hub.run_beside(rest)).await;
    drop(hub);
    bluetooth_start.abort();
    endpoint.close(quinn::VarInt::from_u32(0), b"shutdown");
    // A connection whose only path was a link dropped above drains only at its idle timeout. The hub's end also closes
    // the adapter to unbonded devices, which would stay open if the process left first.
    let ended = async { tokio::join!(endpoint.wait_idle(), adapter_restored.recv()) };
    drop(tokio::time::timeout(SHUTDOWN_CLOSE, ended).await);
    result
}

enum Transport {
    #[cfg_attr(windows, expect(dead_code, reason = "Windows has no session bus"))]
    Bus(zbus::Connection),
    Socket(socket::Address),
}

/// Forwards state and events to the API's clients; desktop media control is MPRIS on the bus, media keys otherwise.
async fn serve_api(
    transport: Transport,
    api: socket::Api,
    (events, qs_events): (mpsc::Receiver<hub::Event>, mpsc::Receiver<quickshare::Event>),
    media_requests: mpsc::Receiver<desktop_media::Request>,
) -> anyhow::Result<()> {
    match transport {
        Transport::Socket(path) => {
            let hub = api.hub.clone();
            tokio::select! {
                result = socket::serve(&path, api, events, qs_events) => result,
                result = desktop_media::now_playing(hub, media_requests) => result,
            }
        }
        Transport::Bus(bus) => tokio::select! {
            result = dbus::forward(&bus, api.snapshots, events, api.nearby) => result,
            result = quickshare::forward(&bus, api.quick_share_watches, qs_events) => result,
            result = desktop_media::run(bus.clone(), api.hub, media_requests) => result,
        },
    }
}

/// How long shutdown waits for every session's close to go out before the links under them drop.
const SHUTDOWN_CLOSE: std::time::Duration = std::time::Duration::from_secs(1);

/// Binds [`DEFAULT_PORT`], the one the firewall opens, else the port of the last run, where phones dial first, else
/// any. On IPv4 alone where the kernel has no IPv6, as the phone does.
fn bind(identity: &Identity, last: u16) -> anyhow::Result<PathServer> {
    let any: IpAddr = match std::net::UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)) {
        Ok(_) => Ipv6Addr::UNSPECIFIED.into(),
        Err(error) => {
            log::info!("no IPv6 here ({error}); listening on IPv4 alone");
            Ipv4Addr::UNSPECIFIED.into()
        }
    };
    let addr = |port| SocketAddr::from((any, port));
    PathServer::bind(identity, addr(DEFAULT_PORT))
        .or_else(|error| {
            log::warn!("port {DEFAULT_PORT}: {error}; choosing another");
            match last {
                0 | DEFAULT_PORT => Err(error),
                last => PathServer::bind(identity, addr(last)),
            }
        })
        .or_else(|_| PathServer::bind(identity, addr(0)))
        .context("binding the QUIC endpoint")
}

/// How often linkd tries [`DEFAULT_PORT`] while another process holds it.
const PORT_RETRY: std::time::Duration = std::time::Duration::from_secs(2);

/// Listens on [`DEFAULT_PORT`] too once its holder leaves (another user's linkd, such as the login screen's, or one
/// that is still closing): a firewall drops phones that dial any other port.
async fn take_default_port(socket: Arc<PathSocket>, hub: hub::HubHandle) {
    let taken = async {
        let address = SocketAddr::new(quinn::AsyncUdpSocket::local_addr(&*socket)?.ip(), DEFAULT_PORT);
        let udp = loop {
            tokio::time::sleep(PORT_RETRY).await;
            if let Ok(udp) = std::net::UdpSocket::bind(address) {
                break udp;
            }
        };
        socket.listen_also(udp)
    };
    match taken.await {
        Ok(()) => {
            log::info!("port {DEFAULT_PORT} is free; listening on it");
            hub.set_port(DEFAULT_PORT).await;
        }
        Err(error) => log::error!("listening on port {DEFAULT_PORT} too: {error}"),
    }
}

/// Never resolves; on each kernel address change it makes the mDNS responder recheck, so after resume or a network
/// change the advertisement carries the new address at once.
#[cfg(target_os = "linux")]
async fn follow_addresses(mdns: Option<mdns_sd::ServiceDaemon>) {
    use rustix::net::{AddressFamily, SocketFlags, SocketType, netlink};
    const RTMGRP_IPV4_IFADDR: u32 = 0x10;
    const RTMGRP_IPV6_IFADDR: u32 = 0x100;
    let Some(mdns) = mdns else { return std::future::pending().await };
    let watch = || -> std::io::Result<_> {
        let fd = rustix::net::socket_with(
            AddressFamily::NETLINK,
            SocketType::RAW,
            SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
            None,
        )?;
        rustix::net::bind(&fd, &netlink::SocketAddrNetlink::new(0, RTMGRP_IPV4_IFADDR | RTMGRP_IPV6_IFADDR))?;
        // Sound for OwnedFd, whose descriptor never changes; `register` would need unsafe, which the workspace forbids.
        #[allow(deprecated)]
        tokio::io::unix::AsyncFd::new(fd)
    };
    let fd = match watch() {
        Ok(fd) => fd,
        Err(error) => {
            log::warn!("cannot watch interface addresses; mDNS sees changes within a minute: {error}");
            return std::future::pending().await;
        }
    };
    let mut buf = [0u8; 8192];
    loop {
        let Ok(mut ready) = fd.readable().await else {
            return std::future::pending().await;
        };
        // One recheck covers a burst of messages; their content does not matter.
        while rustix::io::read(fd.get_ref(), &mut buf).is_ok() {}
        ready.clear_ready();
        if let Err(error) = link_core::discovery::recheck_interfaces(&mdns) {
            log::warn!("mdns: {error}");
        }
    }
}

/// Resolves when a package upgrade replaced this program's file, so the service manager restarts it into the new one.
#[cfg(target_os = "linux")]
async fn replaced() {
    use rustix::fs::inotify;
    let deleted =
        || std::fs::read_link("/proc/self/exe").is_ok_and(|exe| exe.to_string_lossy().ends_with(" (deleted)"));
    // Replacing or removing the file lowers its link count, which inotify reports as ATTRIB.
    let watch = || -> std::io::Result<_> {
        let fd = inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC)?;
        inotify::add_watch(&fd, std::fs::read_link("/proc/self/exe")?, inotify::WatchFlags::ATTRIB)?;
        // Sound for OwnedFd, whose descriptor never changes; `register` would need unsafe, which the workspace forbids.
        #[allow(deprecated)]
        tokio::io::unix::AsyncFd::new(fd)
    };
    let fd = match watch() {
        Ok(fd) => fd,
        Err(error) => {
            log::warn!("cannot watch the program file for upgrades: {error}");
            return std::future::pending().await;
        }
    };
    let mut buf = [0u8; 1024];
    loop {
        if deleted() {
            return;
        }
        let Ok(mut ready) = fd.readable().await else {
            return std::future::pending().await;
        };
        while rustix::io::read(fd.get_ref(), &mut buf).is_ok() {}
        ready.clear_ready();
    }
}
