//! Link over Bluetooth LE: each L2CAP connection-oriented channel on [`L2CAP_PSM`] becomes a message link of the
//! desktop's QUIC socket, so a phone without IP runs its usual QUIC session over Bluetooth. See "Bluetooth" in
//! `ARCHITECTURE.md`.

use std::io;
use std::path::Path;
use std::sync::Arc;

use bluer::l2cap::{SeqPacket, Socket, SocketAddr as L2capAddr};
use bluer::{Address, AddressType};
use link_core::bluetooth::L2CAP_PSM;
use link_core::path::{FdLink, LinkKind, MessageLink, PathSocket};
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::sync::{Notify, watch};

use crate::bluetooth::{ADAPTER_RETRY, Accept, Adapter, accepting};

/// Above any QUIC packet, so one SDU always holds one packet.
const MTU: u16 = 2048;
const BACKLOG: i32 = 4;
const PSM_TRIES: usize = 10;
const PSM_RETRY: std::time::Duration = std::time::Duration::from_millis(500);
const ADAPTER: &str = "/org/bluez/hci0";
const ADVERTISEMENT_PATH: &str = "/org/andromeda/Link1/Advertisement";
/// E2E only: a Unix `SOCK_SEQPACKET` socket stands in for L2CAP, so the link path runs without radios.
const TEST_SOCKET: &str = "ANDROMEDA_LINK_TEST_L2CAP_SOCKET";

struct L2cap(SeqPacket);

impl MessageLink for L2cap {
    fn kind(&self) -> LinkKind {
        LinkKind::Bluetooth
    }

    async fn send(&self, packet: &[u8]) -> io::Result<()> {
        self.0.send(packet).await.map(drop)
    }

    async fn recv(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.recv(buf).await
    }
}

/// Accepts links on the test socket when one is set, else on the radio when `radio` (`BlueZ` took the RFCOMM
/// profile), and advertises while `accept` asks. Logs and gives up when neither works: RFCOMM still carries
/// Bluetooth. Returns whether it listens.
pub async fn start(socket: Arc<PathSocket>, radio: bool, accept: watch::Receiver<Accept>) -> bool {
    if let Some(path) = std::env::var_os(TEST_SOCKET) {
        return test_listen(path.as_ref(), socket)
            .inspect_err(|error| log::error!("the test L2CAP socket: {error}"))
            .is_ok();
    }
    if !radio {
        return false;
    }
    let mut listening = listen();
    // A linkd that just gave up the RFCOMM profile may hold the PSM a moment longer.
    for _ in 0..PSM_TRIES {
        if !listening.as_ref().is_err_and(|error| error.kind() == io::ErrorKind::AddrInUse) {
            break;
        }
        tokio::time::sleep(PSM_RETRY).await;
        listening = listen();
    }
    let listener = match listening {
        Ok(listener) => listener,
        Err(error) => {
            log::info!("Bluetooth LE unavailable: {error}");
            return false;
        }
    };
    log::info!("Bluetooth LE: listening on PSM {L2CAP_PSM:#x}");
    let advertising = tokio::spawn(keep_advertising(accept));
    tokio::spawn(async move {
        while let Ok((link, from)) = listener.accept().await {
            log::info!("Bluetooth LE link from {}", from.addr);
            socket.accept_link(L2cap(link));
        }
        log::warn!("Bluetooth LE: the listener stopped");
        advertising.abort();
    });
    true
}

/// A phone connects only to an adapter that advertises, and its companion scan finds the desktop by this
/// advertisement. `BlueZ` drops it when `bluetoothd` exits or it calls `Release`; both register it again. It carries
/// the adapter's fixed address, so it runs only while a phone is paired or a pairing window is open.
async fn keep_advertising(mut accept: watch::Receiver<Accept>) {
    let released = Arc::new(Notify::new());
    let mut failing = false;
    while accepting(&mut accept, true).await {
        let registered = match Adapter::watch().await {
            Ok(adapter) => advertise(released.clone()).await.map(|bus| (adapter, bus)),
            Err(error) => Err(error),
        };
        match registered {
            Ok((mut adapter, bus)) => {
                log::info!("Bluetooth LE: advertising");
                failing = false;
                tokio::select! {
                    () = released.notified() => log::info!("Bluetooth LE: BlueZ released the advertisement"),
                    () = adapter.gone() => log::info!("Bluetooth LE: bluetoothd left"),
                    _ = accepting(&mut accept, false) => {
                        log::info!("Bluetooth LE: no phone to reach, advertising stopped");
                        continue;
                    }
                }
                drop(bus);
            }
            Err(error) if !failing => {
                log::info!("Bluetooth LE advertising unavailable, retrying: {error}");
                failing = true;
            }
            Err(_) => {}
        }
        tokio::time::sleep(ADAPTER_RETRY).await;
    }
}

fn listen() -> io::Result<bluer::l2cap::SeqPacketListener> {
    let l2cap = Socket::<SeqPacket>::new_seq_packet()?;
    l2cap.bind(L2capAddr::new(Address::any(), AddressType::LePublic, L2CAP_PSM))?;
    l2cap.set_recv_mtu(MTU)?;
    l2cap.listen(BACKLOG.unsigned_abs())
}

/// The returned bus connection keeps the advertisement registered; dropping it ends the advertisement.
async fn advertise(released: Arc<Notify>) -> zbus::Result<zbus::Connection> {
    let bus = zbus::Connection::system().await?;
    bus.object_server().at(ADVERTISEMENT_PATH, Advertisement { released }).await?;
    let manager = zbus::Proxy::new(&bus, "org.bluez", ADAPTER, "org.bluez.LEAdvertisingManager1").await?;
    let path = zbus::ObjectPath::try_from(ADVERTISEMENT_PATH)?;
    let options = std::collections::HashMap::<&str, zbus::Variant<'_>>::new();
    manager.call::<_, _, ()>("RegisterAdvertisement", &(path, options)).await?;
    Ok(bus)
}

/// Connectable and nothing else: the phone dials the adapter's address it already knows, so no name or service
/// tells nearby scanners what this desktop runs.
struct Advertisement {
    released: Arc<Notify>,
}

// zbus needs `&self` on each method, even where the body does not use it.
#[allow(clippy::unused_self)]
#[zbus::interface(name = "org.bluez.LEAdvertisement1")]
impl Advertisement {
    fn release(&self) {
        self.released.notify_one();
    }

    #[zbus(property, name = "Type")]
    fn kind(&self) -> &'static str {
        "peripheral"
    }
}

fn test_listen(path: &Path, socket: Arc<PathSocket>) -> io::Result<()> {
    drop(std::fs::remove_file(path));
    let flags = SocketFlags::CLOEXEC | SocketFlags::NONBLOCK;
    let listener = rustix::net::socket_with(AddressFamily::UNIX, SocketType::SEQPACKET, flags, None)?;
    rustix::net::bind(&listener, &SocketAddrUnix::new(path)?)?;
    rustix::net::listen(&listener, BACKLOG)?;
    // Sound for OwnedFd, whose descriptor never changes; `register` would need unsafe, which the workspace forbids.
    #[allow(deprecated)]
    let listener = AsyncFd::new(listener)?;
    tokio::spawn(async move {
        loop {
            let accepted = listener
                .async_io(Interest::READABLE, |fd| {
                    rustix::net::accept_with(fd, SocketFlags::CLOEXEC).map_err(io::Error::from)
                })
                .await;
            match accepted.and_then(FdLink::new) {
                Ok(link) => {
                    log::info!("Bluetooth LE link from the test socket");
                    socket.accept_link(link);
                }
                Err(error) => return log::error!("the test L2CAP socket: {error}"),
            }
        }
    });
    Ok(())
}
