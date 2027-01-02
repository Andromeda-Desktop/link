//! The phone role: pairing with desktops, reaching them, and the sessions it opens. Shared by the headless phone and
//! the Android app.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};

use link_proto::message::{
    APPS, BT_LE, BT_PAIRING, CALLS, CAMERA, CAPABILITIES, CLIP_CLOCK, CLIP_ITEMS, CONTROL, FEATURE, FS_STAT, FS_WRITE,
    HEARTBEAT, HEARTBEAT_ON_DEMAND, Hello, Hotspot, LATE_HASH, MESSAGES, MIC, MIRROR_CODECS, MIRROR_LAG, MIRROR_PAUSE,
    Message, PAIRING, PHONE_TOGGLES, PHOTOS_PAGE, PHOTOS_RECENT, PairMethod, SHARE_OUTBOX, SHARING_ASK, SOUND, SPEAKER,
    SYSTEM, SYSTEM_CONTROL, TEXTS_MMS, USB, WEBCAM, bluetooth_address, public_address, relay_entry,
};
use link_proto::pairing::Secret;
use link_proto::{CloseCode, VERSION};
use ring::rand::{SecureRandom, SystemRandom};

use crate::bluetooth::BluetoothOpener;
use crate::browse::Roots;
use crate::control::{Control, Tap};
use crate::hotspot::{HotspotProvider, WifiDirectProvider};
use crate::identity::{DeviceId, Identity, Spki};
use crate::pairing::pair_as_client;
use crate::path::{FdLink, Hop, LinkId, LinkKind, MessageLink, PathSocket, Route, StreamLink, USB_PORT, link_address};
use crate::reach::{self, Reached, Via};
use crate::relay::{self, Relay};
use crate::store::{Feature, Peer, Store};
use crate::tls::{self, ServerPin};
use crate::transport::{DEFAULT_PORT, Dialed, Dialer};
use crate::uri::PairingUri;
use crate::wire::Connection;
use crate::{Error, discovery};

pub enum PairTarget {
    /// The typed code, and where to find the desktop (empty: the one desktop advertising an open window).
    Code {
        code: String,
        candidates: Vec<SocketAddr>,
    },
    Uri(PairingUri),
}

/// A live connection to a desktop, after both hellos.
pub struct Session {
    pub connection: Connection,
    pub control: Control,
    pub desktop: Peer,
    /// None over Bluetooth or the relay.
    pub addr: Option<SocketAddr>,
    pub via: Via,
    pub resumed: bool,
    /// The connection's path, for a QUIC session.
    pub route: Option<Route>,
    /// The relay connection the session runs through, for [`Via::Relay`].
    pub relay: Option<Relay>,
}

pub struct Phone {
    identity: Identity,
    store: Store,
    store_path: PathBuf,
    name: String,
    dialer: Dialer,
    present_dialer: Dialer,
    /// Under both dialers, so a session can run over a Bluetooth LE link.
    socket: Arc<PathSocket>,
    /// Links added to `socket`, to give each its own address.
    links: Arc<AtomicU16>,
    bluetooth: Option<Arc<dyn BluetoothOpener>>,
    hotspot: Option<Arc<dyn HotspotProvider>>,
    wifi_direct: Option<Arc<dyn WifiDirectProvider>>,
    multicast: Option<Arc<dyn discovery::Multicast>>,
    browse_roots: Roots,
    present: bool,
    tap: Option<Tap>,
}

impl Phone {
    /// Where the store is saved; other phone state lives beside it.
    pub fn store_path(&self) -> &Path {
        &self.store_path
    }

    pub fn new(identity: Identity, store_path: PathBuf, name: String, tap: Option<Tap>) -> Result<Self, Error> {
        let store = Store::load(&store_path)?;
        let udp = std::net::UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0))
            .or_else(|_| std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)))?;
        let socket = PathSocket::new(udp)?;
        let dialer = Dialer::on_path(&identity, socket.clone())?;
        let present_dialer = dialer.present();
        Ok(Self {
            identity,
            store,
            store_path,
            name,
            dialer,
            present_dialer,
            socket,
            links: Arc::default(),
            bluetooth: None,
            hotspot: None,
            wifi_direct: None,
            multicast: None,
            browse_roots: Roots::default(),
            present: false,
            tap,
        })
    }

    /// Whether connections opened from now on keep themselves alive.
    pub fn set_present(&mut self, present: bool) {
        self.present = present;
    }

    /// Lets sessions fall back to Bluetooth when no IP path answers.
    pub fn set_bluetooth(&mut self, opener: Arc<dyn BluetoothOpener>) {
        self.bluetooth = Some(opener);
    }

    /// Lets a Bluetooth session move to this phone's hotspot for transfers too large for Bluetooth.
    pub fn set_hotspot(&mut self, provider: Arc<dyn HotspotProvider>) {
        self.hotspot = Some(provider);
    }

    pub fn hotspot(&self) -> Option<Arc<dyn HotspotProvider>> {
        self.hotspot.clone()
    }

    /// Lets a Bluetooth session try a Wi-Fi Direct group before the hotspot, with desktops that can join one.
    pub fn set_wifi_direct(&mut self, provider: Arc<dyn WifiDirectProvider>) {
        self.wifi_direct = Some(provider);
    }

    pub fn wifi_direct(&self) -> Option<Arc<dyn WifiDirectProvider>> {
        self.wifi_direct.clone()
    }

    /// Lets mDNS enable multicast reception only while there is a browse.
    pub fn set_multicast(&mut self, multicast: Arc<dyn discovery::Multicast>) {
        self.multicast = Some(multicast);
    }

    /// The platform lease provider, for an IP probe that runs off the client actor.
    pub fn multicast(&self) -> Option<Arc<dyn discovery::Multicast>> {
        self.multicast.clone()
    }

    /// The folders a desktop with the browse switch on sees at `/`.
    pub fn set_browse_roots(&mut self, roots: Roots) {
        self.browse_roots = roots;
    }

    pub fn browse_roots(&self) -> &Roots {
        &self.browse_roots
    }

    /// The dialer sessions opened now use, for a caller that reaches a desktop off the actor.
    pub fn dialer(&self) -> &Dialer {
        if self.present { &self.present_dialer } else { &self.dialer }
    }

    /// The UDP socket under both dialers.
    pub fn socket(&self) -> &Arc<PathSocket> {
        &self.socket
    }

    pub fn desktops(&self) -> &[Peer] {
        &self.store.peers
    }

    /// Pairs with `target` and remembers the desktop.
    pub async fn pair(&mut self, target: PairTarget) -> Result<Session, Error> {
        let opened = self.dialing().pair(target, self.spki()).await?;
        self.opened(opened)
    }

    /// This phone's public key, which a desktop pairs with.
    pub fn spki(&self) -> &Spki {
        self.identity.spki()
    }

    /// Reaches a paired desktop. A desktop that answers `unpaired` is forgotten, as the protocol requires.
    pub async fn connect(&mut self, id: &DeviceId) -> Result<Session, Error> {
        let peer = self.store.peer(id).cloned().ok_or(Error::UnknownDevice)?;
        let result = match self.dialing().open(&peer).await {
            Ok(opened) => self.opened(opened),
            Err(error) => Err(error),
        };
        if matches!(result, Err(Error::Closed(CloseCode::Unpaired))) {
            self.forget(id)?;
        }
        result
    }

    /// Tells the desktop, then forgets it. Returns whether the desktop was told; it is forgotten either way.
    pub async fn unpair(&mut self, id: &DeviceId) -> Result<bool, Error> {
        let told = match self.connect(id).await {
            Ok(mut session) => {
                session.control.send(Message::Unpair).await?;
                drop(session.connection.closed().await);
                true
            }
            Err(error) => {
                log::info!("unpairing {id} without telling it: {error}");
                false
            }
        };
        self.forget(id)?;
        Ok(told)
    }

    /// What a dial needs from this phone now, for a dial that runs off the client actor.
    pub fn dialing(&self) -> Dialing {
        Dialing {
            dialer: self.dialer().clone(),
            socket: self.socket.clone(),
            links: self.links.clone(),
            bluetooth: self.bluetooth.clone(),
            multicast: self.multicast(),
            tap: self.tap.clone(),
            hello: self.hello(),
        }
    }

    /// Finishes a dial: the phone remembers what the desktop said.
    pub fn opened(&mut self, opened: Opened) -> Result<Session, Error> {
        let Opened { connection, control, hello, desktop, addr, via, resumed, route, relay } = opened;
        let desktop = if matches!(via, Via::Hotspot | Via::WifiDirect) {
            // The phone's own hotspot or group is gone once it stops: neither the address it reached nor the ones the desktop
            // announces on it are worth dialling later.
            let addresses = hello.addresses.into_iter().filter(|entry| entry.parse::<SocketAddr>().is_err()).collect();
            self.remember(&desktop, &Hello { addresses, ..hello }, None)?
        } else {
            self.remember(&desktop, &hello, addr)?
        };
        Ok(Session { connection, control, desktop, addr, via, resumed, route, relay })
    }

    /// Waits until every connection has sent its close; call before the process exits.
    pub async fn finish(&self) {
        self.dialer.finish().await;
    }

    /// Opens a Bluetooth link to `peer` when run, a blocking call for a worker thread: an LE L2CAP channel where its
    /// hello lists [`BT_LE`] (the flag), else RFCOMM to a paired desktop.
    pub fn standby_opener(
        &self,
        peer: &Peer,
    ) -> Option<(bool, impl FnOnce() -> std::io::Result<OwnedFd> + Send + 'static)> {
        let (address, opener) = (peer.bluetooth.clone()?, self.bluetooth.clone()?);
        let le = takes_le(peer);
        Some((le, move || if le { opener.open_l2cap(&address) } else { opener.open(&address, false) }))
    }

    /// Proves the USB cable reaches `peer` with a pinned handshake that then closes, and opens a second stream there
    /// for the live session to move onto: 127.0.0.1 may lead to another desktop, which would reset the session.
    pub fn usb_probe(
        &mut self,
        peer: &Peer,
    ) -> Result<impl Future<Output = Result<OwnedFd, Error>> + Send + 'static, Error> {
        let (socket, dialer, addr) = (self.socket.clone(), self.dialer().clone(), next_address(&self.links));
        let pin = ServerPin::Key(peer.spki()?.fingerprint());
        Ok(async move {
            let link = socket.add_link(StreamLink::new(usb_stream().await?, LinkKind::Usb)?, addr);
            match dialer.dial_hop(Hop::Link(link), pin).await {
                Ok(probe) => {
                    socket.tie(link, probe.connection.clone());
                    Connection::from(probe.connection).close(CloseCode::Done);
                }
                Err(error) => {
                    socket.close_link(link);
                    return Err(error);
                }
            }
            Ok(usb_stream().await?)
        })
    }

    /// Adds `link` as a standby link that ends with `connection`; the connection's route can move onto it.
    pub fn add_standby(&mut self, link: impl MessageLink, connection: quinn::Connection) -> Result<LinkId, Error> {
        let link = self.socket.add_link(link, next_address(&self.links));
        self.socket.tie(link, connection);
        Ok(link)
    }

    /// Whether link `id` still runs.
    pub fn has_link(&self, id: LinkId) -> bool {
        self.socket.has_link(id)
    }

    fn hello(&self) -> Hello {
        let features = [
            FS_STAT,
            APPS,
            FS_WRITE,
            CAMERA,
            PHOTOS_RECENT,
            PHOTOS_PAGE,
            MESSAGES,
            TEXTS_MMS,
            CALLS,
            CONTROL,
            CAPABILITIES,
            SYSTEM,
            SYSTEM_CONTROL,
            PHONE_TOGGLES,
            CLIP_ITEMS,
            CLIP_CLOCK,
            SHARE_OUTBOX,
            HEARTBEAT,
            HEARTBEAT_ON_DEMAND,
            LATE_HASH,
            MIRROR_CODECS,
            MIRROR_LAG,
            MIRROR_PAUSE,
            USB,
            SPEAKER,
            MIC,
            SOUND,
            WEBCAM,
            SHARING_ASK,
        ]
        .map(str::to_owned);
        Hello { version: VERSION, name: self.name.clone(), addresses: features.to_vec() }
    }

    fn remember(&mut self, desktop: &Spki, hello: &Hello, addr: Option<SocketAddr>) -> Result<Peer, Error> {
        let id = desktop.device_id();
        let mut peer = self.store.peer(&id).cloned().unwrap_or_else(|| Peer::new(desktop, hello.name.clone()));
        peer.name.clone_from(&hello.name);
        if let Some(addr) = addr {
            peer.remember(addr);
        }
        peer.learn(hello.addresses.iter().filter_map(|text| text.parse().ok()));
        if let Some(bluetooth) = hello.addresses.iter().find_map(|text| bluetooth_address(text)) {
            peer.bluetooth = Some(bluetooth);
        }
        peer.relay = hello.addresses.iter().find_map(|entry| relay_entry(entry)).map(str::to_owned);
        peer.public = hello.addresses.iter().find_map(|entry| public_address(entry));
        peer.bt_pairing = hello.addresses.iter().any(|entry| entry == BT_PAIRING);
        peer.features = hello.addresses.iter().filter(|entry| entry.starts_with(FEATURE)).cloned().collect();
        peer.touch();
        self.store.upsert(peer.clone());
        self.store.save(&self.store_path)?;
        Ok(peer)
    }

    pub fn set_sharing(&mut self, id: &DeviceId, feature: Feature, on: bool) -> Result<(), Error> {
        let peer = self.store.peer_mut(id).ok_or(Error::UnknownDevice)?;
        peer.grants.set(feature, on);
        self.store.save(&self.store_path)
    }

    /// The group credentials for desktop `id`, made and saved on first use.
    pub fn group_for(&mut self, id: &DeviceId) -> Result<Hotspot, Error> {
        let peer = self.store.peer_mut(id).ok_or(Error::UnknownDevice)?;
        if let Some(group) = &peer.group {
            return Ok(group.clone());
        }
        // Android takes only names that start with "DIRECT-" and two characters.
        let group = Hotspot {
            ssid: format!("DIRECT-{}-Link", random_text(2)?),
            passphrase: random_text(16)?.into(),
            mhz: None,
        };
        peer.group = Some(group.clone());
        self.store.save(&self.store_path)?;
        Ok(group)
    }

    pub fn forget(&mut self, id: &DeviceId) -> Result<(), Error> {
        self.store.remove(id);
        self.store.save(&self.store_path)
    }
}

/// What dialing a desktop needs from the phone, so a dial or a pairing runs off the client actor; [`Phone::opened`]
/// finishes it.
#[derive(Clone)]
pub struct Dialing {
    dialer: Dialer,
    socket: Arc<PathSocket>,
    links: Arc<AtomicU16>,
    bluetooth: Option<Arc<dyn BluetoothOpener>>,
    multicast: Option<Arc<dyn discovery::Multicast>>,
    tap: Option<Tap>,
    hello: Hello,
}

/// A connection to a desktop after both hellos, before the phone remembers what the desktop said.
pub struct Opened {
    connection: Connection,
    control: Control,
    hello: Hello,
    desktop: Spki,
    addr: Option<SocketAddr>,
    via: Via,
    resumed: bool,
    route: Option<Route>,
    relay: Option<Relay>,
}

impl Opened {
    pub fn close(&self, code: CloseCode) {
        self.connection.close(code);
    }
}

/// A refusal from the pinned desktop applies to the peer, not just to one route.
fn peer_refused(error: &Error) -> bool {
    matches!(error, Error::Closed(CloseCode::Paused | CloseCode::Unpaired))
}

/// How long a dial over Bluetooth waits for an LE channel before it tries RFCOMM.
const LE_CONNECT: std::time::Duration = std::time::Duration::from_secs(8);

/// Whether `peer`'s last hello listed [`BT_LE`]: it takes QUIC over an LE L2CAP channel.
fn takes_le(peer: &Peer) -> bool {
    peer.features.iter().any(|feature| feature == BT_LE)
}

impl Dialing {
    /// Pairs with the desktop `target` names; `own` is this phone's key.
    pub async fn pair(&self, target: PairTarget, own: &Spki) -> Result<Opened, Error> {
        let ((dialed, addr, via), secret, method) = match target {
            PairTarget::Code { code, candidates } => {
                if code.len() != 6 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(Error::BadCode);
                }
                (self.reach_by_code(candidates).await?, Secret::new(code.into_bytes()), PairMethod::Code)
            }
            PairTarget::Uri(uri) => {
                let secret = Secret::new(uri.secret.to_vec());
                (self.reach_by_qr(uri).await?, secret, PairMethod::Qr)
            }
        };
        let server = tls::peer_spki(dialed.connection.peer_identity())?;
        let (connection, route) = (Connection::from(dialed.connection), dialed.route);
        let mut control = Control::open(&connection, self.tap.clone()).await?;
        let mut hello = self.hello.clone();
        hello.addresses.push(PAIRING.to_owned());
        let hello = control.hello_as_client(hello).await?;
        pair_as_client(&connection, &server, &mut control, &secret, method, own).await?;
        Ok(Opened { connection, control, hello, desktop: server, addr, via, resumed: false, route, relay: None })
    }

    /// Reaches the desktop a QR code names. The code may be older than the desktop's port, network or Bluetooth
    /// adapter, so after its own addresses this tries [`DEFAULT_PORT`] there, the USB cable, the desktop's mDNS
    /// addresses, and Bluetooth at the adapter it names or at those that advertise a pairing window. The desktop's
    /// key is in the code, so no other desktop is taken for it.
    async fn reach_by_qr(&self, uri: PairingUri) -> Result<PairingDial, Error> {
        let pin = ServerPin::Key(uri.fingerprint);
        let id = DeviceId::from_fingerprint(&uri.fingerprint);
        let mut tried = uri.addresses;
        for ip in tried.iter().map(SocketAddr::ip).collect::<Vec<_>>() {
            let addr = SocketAddr::new(ip, DEFAULT_PORT);
            if !tried.contains(&addr) {
                tried.push(addr);
            }
        }
        // Both run beside the first dials, so a stale code costs little more time than a fresh one.
        let multicast = self.multicast.clone();
        let browse = tokio::spawn(async move {
            discovery::browse_with_multicast(reach::MDNS_WINDOW, Some(&id), multicast.as_deref())
                .await
                .inspect_err(|error| log::info!("pairing: no mDNS browse: {error}"))
                .unwrap_or_default()
                .into_iter()
                .filter(|desktop| desktop.id == id)
                .flat_map(|desktop| desktop.addresses)
                .collect::<Vec<_>>()
        });
        let scan = uri.bluetooth.is_none().then(|| self.scan_pairing());

        let mut error = match reach::race(&self.dialer, &tried, pin).await {
            Ok((dialed, addr)) => return Ok((dialed, Some(addr), Via::LastKnown)),
            Err(error) => error,
        };
        if let Some(dialed) = self.pair_usb(pin).await {
            log::info!("pairing: no IP path ({error}); reached over USB");
            return Ok((dialed, None, Via::Usb));
        }
        let mut found = browse.await.unwrap_or_default();
        found.retain(|addr| !tried.contains(addr));
        if !found.is_empty() {
            log::info!("pairing: the code's addresses do not answer ({error}); trying the desktop's mDNS addresses");
            match reach::race(&self.dialer, &found, pin).await {
                Ok((dialed, addr)) => return Ok((dialed, Some(addr), Via::Mdns)),
                Err(mdns) => error = mdns,
            }
            tried.extend(found);
        }
        let adapters = match (uri.bluetooth, scan) {
            (Some(address), _) => vec![address],
            (None, Some(scan)) => scanned(scan).await?,
            (None, None) => Vec::new(),
        };
        let Some(opener) = &self.bluetooth else { return Err(error) };
        // RFCOMM asks the user to pair Bluetooth, which only the right desktop may ask for.
        let rfcomm = adapters.len() == 1;
        for address in adapters {
            log::info!("pairing: no IP path ({error}); trying Bluetooth at {address}");
            match self.pair_bluetooth(opener, address, pin, rfcomm, &tried).await {
                Ok(dialed) => return Ok((dialed, None, Via::Bluetooth)),
                Err(bluetooth) => error = bluetooth,
            }
        }
        Err(error)
    }

    /// Reaches the desktop whose code the user typed: at `candidates`, else the one that shows a pairing window by
    /// mDNS, else the one that advertises it over Bluetooth LE. The USB cable comes last, since it may lead to another
    /// desktop.
    async fn reach_by_code(&self, candidates: Vec<SocketAddr>) -> Result<PairingDial, Error> {
        let (candidates, scan) = if candidates.is_empty() {
            let (candidates, scan) = self.pairing_desktop().await?;
            (candidates, Some(scan))
        } else {
            (candidates, None)
        };
        let ip = match reach::race(&self.dialer, &candidates, ServerPin::Any).await {
            Ok((dialed, addr)) => return Ok((dialed, Some(addr), Via::LastKnown)),
            Err(error) => error,
        };
        let adapters = match scan {
            Some(scan) => scanned(scan).await?,
            None => Vec::new(),
        };
        let error = match (adapters.as_slice(), &self.bluetooth) {
            ([address], Some(opener)) => {
                log::info!("pairing: no IP path ({ip}); trying Bluetooth at {address}");
                match self.pair_bluetooth(opener, address.clone(), ServerPin::Any, true, &candidates).await {
                    Ok(dialed) => return Ok((dialed, None, Via::Bluetooth)),
                    Err(error) => error,
                }
            }
            ([_, _, ..], _) => Error::ManyPairingDesktops,
            _ if candidates.is_empty() => Error::NoPairingDesktop,
            _ => ip,
        };
        match self.pair_usb(ServerPin::Any).await {
            Some(dialed) => {
                log::info!("pairing: no other path ({error}); reached over USB");
                Ok((dialed, None, Via::Usb))
            }
            None => Err(error),
        }
    }

    /// A pairing dial to the adapter at `address`: over an LE channel, else, with `rfcomm`, over RFCOMM. `tried` are the
    /// IP addresses that did not answer, for the error.
    async fn pair_bluetooth(
        &self,
        opener: &Arc<dyn BluetoothOpener>,
        address: String,
        pin: ServerPin,
        rfcomm: bool,
        tried: &[SocketAddr],
    ) -> Result<Dialed, Error> {
        // The LE channel needs no Bluetooth bond: the desktop's pairing agent confirms a bond only for a phone that
        // already has a Link session, which a phone pairing over Bluetooth cannot have.
        let le = (address.clone(), opener.clone());
        let l2cap = tokio::task::spawn_blocking(move || le.1.open_l2cap(&le.0)).await.map_err(|_| Error::Stopped)?;
        let error = match l2cap {
            Ok(fd) => match self.dial_link(FdLink::new(fd)?, pin).await {
                Ok(dialed) => return Ok(dialed),
                Err(error) => error,
            },
            Err(error) => error.into(),
        };
        log::info!("pairing: no session over Bluetooth LE: {error}");
        if !rfcomm {
            return Err(error);
        }
        let opener = opener.clone();
        let channel =
            tokio::task::spawn_blocking(move || opener.open(&address, true)).await.map_err(|_| Error::Stopped)?;
        let fd = channel.map_err(|bluetooth| {
            let tried: Vec<String> = tried.iter().map(ToString::to_string).collect();
            let ip = if tried.is_empty() { "no address".to_owned() } else { tried.join(", ") };
            Error::PairUnreached { ip, bluetooth: bluetooth.to_string() }
        })?;
        self.dial_link(StreamLink::new(fd, LinkKind::Bluetooth)?, pin).await
    }

    fn scan_pairing(&self) -> PairingScan {
        let opener = self.bluetooth.clone();
        tokio::task::spawn_blocking(move || opener.map(|opener| opener.scan_pairing()))
    }

    /// A pairing dial over the USB cable; none when no desktop's `adb reverse` reaches this phone.
    async fn pair_usb(&self, pin: ServerPin) -> Option<Dialed> {
        let link = StreamLink::new(usb_stream().await.ok()?, LinkKind::Usb).ok()?;
        self.dial_link(link, pin).await.inspect_err(|error| log::info!("pairing: USB: {error}")).ok()
    }

    /// The one desktop with an open pairing window by mDNS, if any, and an LE scan for desktops that advertise one,
    /// which runs meanwhile and counts only when IP fails. Never two desktops: a wrong code spends the other's window.
    async fn pairing_desktop(&self) -> Result<(Vec<SocketAddr>, PairingScan), Error> {
        let scan = self.scan_pairing();
        // With no network, mDNS fails: the scan may still find the desktop.
        let browsed = discovery::browse_with_multicast(reach::MDNS_WINDOW, None, self.multicast.as_deref())
            .await
            .unwrap_or_else(|error| {
                log::info!("pairing: no mDNS browse: {error}");
                Vec::new()
            });
        let open: Vec<_> = browsed.into_iter().filter(|desktop| desktop.pairing).collect();
        match open.as_slice() {
            [desktop] => Ok((desktop.addresses.clone(), scan)),
            [] => Ok((Vec::new(), scan)),
            _ => Err(Error::ManyPairingDesktops),
        }
    }

    /// Over IP when any address answers, else over Bluetooth when the desktop has an adapter and the platform can
    /// open one, else through the desktop's relay when it has one.
    pub async fn open(&self, peer: &Peer) -> Result<Opened, Error> {
        match reach::reach(&self.dialer, peer, self.multicast.as_deref()).await {
            Ok(reached) => self.open_reached(peer, reached).await,
            Err(error) => self.connect_indirect(peer, error).await,
        }
    }

    /// With no IP path (`ip` tells why): over the USB cable when a desktop's `adb reverse` reaches it, else over Bluetooth when the desktop has an adapter and the platform can open one,
    /// else through the desktop's relay when it has one.
    pub async fn connect_indirect(&self, peer: &Peer, ip: Error) -> Result<Opened, Error> {
        match self.connect_usb(peer).await {
            Ok(session) => return Ok(session),
            Err(error) if peer_refused(&error) => return Err(error),
            Err(usb) => log::debug!("{}: no USB path: {usb}", peer.id),
        }
        let mut error = ip;
        if peer.bluetooth.is_some() && self.bluetooth.is_some() {
            log::info!("{}: no IP path ({error}); trying Bluetooth", peer.id);
            match self.connect_bluetooth(peer).await {
                Ok(session) => return Ok(session),
                Err(error) if peer_refused(&error) => return Err(error),
                Err(bluetooth) => error = bluetooth,
            }
        }
        let Some(spec) = peer.relay.clone() else { return Err(error) };
        log::info!("{}: no direct path ({error}); trying the relay {spec}", peer.id);
        self.connect_relay(peer, &spec).await
    }

    /// A session through the relay in `spec`, on a relay connection that ends with it.
    async fn connect_relay(&self, peer: &Peer, spec: &str) -> Result<Opened, Error> {
        let (host, key) = relay::parse(spec).ok_or(Error::Unreachable)?;
        let desktop = relay::tag(&peer.spki()?);
        let addr = tokio::net::lookup_host(&host).await?.next().ok_or(Error::Unreachable)?;
        let dialer = self.dialer.tuned(|transport| {
            transport.initial_mtu(relay::MTU).keep_alive_interval(Some(relay::KEEP_ALIVE));
        });
        let outer = dialer.dial(addr, ServerPin::Key(key)).await?.connection;
        let (relay, _) = Relay::new(outer.clone());
        let link = relay.link(desktop);
        let session =
            self.connect_link(peer, link, Via::Relay).await.map(|session| Opened { relay: Some(relay), ..session });
        let inner = session.as_ref().ok().map(|session| session.connection.quic().clone());
        tokio::spawn(async move {
            if let Some(inner) = inner {
                inner.closed().await;
                // The inner close goes out as a datagram on `outer` once its link sends it; closing `outer` first
                // would drop it.
                tokio::time::sleep(inner.rtt() * 3 + outer.rtt() * 3).await;
            }
            Connection::from(outer).close(CloseCode::Done);
        });
        session
    }

    /// A session over the USB cable: refused at once when no desktop's `adb reverse` reaches this phone, and the pinned
    /// handshake fails when another desktop's does.
    async fn connect_usb(&self, peer: &Peer) -> Result<Opened, Error> {
        let link = StreamLink::new(usb_stream().await?, LinkKind::Usb)?;
        self.connect_link(peer, link, Via::Usb).await
    }

    /// A session over Bluetooth now, without trying IP first: the phone just lost Wi-Fi. QUIC over an LE L2CAP
    /// channel where the phone and desktop have one, else over RFCOMM.
    pub async fn connect_bluetooth(&self, peer: &Peer) -> Result<Opened, Error> {
        let (Some(address), Some(opener)) = (peer.bluetooth.clone(), self.bluetooth.clone()) else {
            return Err(Error::Unreachable);
        };
        if takes_le(peer) {
            let le = (address.clone(), opener.clone());
            // Some phones' LE connect ignores the close meant to end it; the RFCOMM fallback must not wait on it.
            let l2cap = tokio::time::timeout(LE_CONNECT, tokio::task::spawn_blocking(move || le.1.open_l2cap(&le.0)))
                .await
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))
                .and_then(|joined| joined.map_err(|_| std::io::Error::other("the LE connect task ended")))
                .and_then(|opened| opened);
            let tried = match l2cap {
                Ok(fd) => self.connect_link(peer, FdLink::new(fd)?, Via::Bluetooth).await,
                Err(error) => Err(error.into()),
            };
            match tried {
                Ok(session) => return Ok(session),
                Err(error) if peer_refused(&error) => return Err(error),
                Err(error) => log::info!("{}: no QUIC over Bluetooth LE ({error}); trying RFCOMM", peer.id),
            }
        }
        let fd =
            tokio::task::spawn_blocking(move || opener.open(&address, false)).await.map_err(|_| Error::Stopped)??;
        self.connect_link(peer, StreamLink::new(fd, LinkKind::Bluetooth)?, Via::Bluetooth).await
    }

    /// Dials the desktop pinned to `fingerprint` over `link`, which ends with the connection.
    pub(crate) async fn dial_link(&self, link: impl MessageLink, pin: ServerPin) -> Result<Dialed, Error> {
        let link = self.socket.add_link(link, next_address(&self.links));
        match self.dialer.dial_hop(Hop::Link(link), pin).await {
            Ok(dialed) => {
                self.socket.tie(link, dialed.connection.clone());
                Ok(dialed)
            }
            Err(error) => {
                self.socket.close_link(link);
                Err(error)
            }
        }
    }

    async fn connect_link(&self, peer: &Peer, link: impl MessageLink, via: Via) -> Result<Opened, Error> {
        let Dialed { connection, resumed, route } =
            self.dial_link(link, ServerPin::Key(peer.spki()?.fingerprint())).await?;
        let connection = Connection::from(connection);
        let mut control = Control::open(&connection, self.tap.clone()).await?;
        let hello = control.hello_as_client(self.hello.clone()).await?;
        Ok(Opened { connection, control, hello, desktop: peer.spki()?, addr: None, via, resumed, route, relay: None })
    }

    /// Finishes a dial to a desktop reached over IP, by this phone or by a probe running beside it.
    pub async fn open_reached(&self, peer: &Peer, reached: Reached) -> Result<Opened, Error> {
        let Dialed { connection, resumed, route } = reached.dialed;
        let connection = Connection::from(connection);
        let mut control = Control::open(&connection, self.tap.clone()).await?;
        let hello = control.hello_as_client(self.hello.clone()).await?;
        let (addr, via) = (Some(reached.addr), reached.via);
        Ok(Opened { connection, control, hello, desktop: peer.spki()?, addr, via, resumed, route, relay: None })
    }
}

/// The address of the next link added to the phone's socket.
fn next_address(links: &AtomicU16) -> SocketAddr {
    link_address(links.fetch_add(1, Ordering::Relaxed).wrapping_add(1))
}

impl Session {
    pub fn close(&self) {
        self.connection.close(CloseCode::Done);
    }
}

/// A dial to a desktop that is about to pair, its IP address if it has one, and its path.
type PairingDial = (Dialed, Option<SocketAddr>, Via);

/// An LE scan for desktops advertising a pairing window: none without a platform opener.
type PairingScan = tokio::task::JoinHandle<Option<std::io::Result<Vec<String>>>>;

/// The distinct addresses the scan found.
async fn scanned(scan: PairingScan) -> Result<Vec<String>, Error> {
    let mut found = match scan.await.map_err(|_| Error::Stopped)? {
        Some(Ok(found)) => found,
        Some(Err(error)) => {
            log::info!("pairing: no Bluetooth scan: {error}");
            Vec::new()
        }
        None => Vec::new(),
    };
    found.sort();
    found.dedup();
    Ok(found)
}

/// `length` characters without look-alikes, which Android accepts in a group name and passphrase.
fn random_text(length: usize) -> Result<String, Error> {
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut text = String::with_capacity(length);
    let mut byte = [0u8];
    while text.len() < length {
        SystemRandom::new().fill(&mut byte).map_err(|_| Error::Unexpected("no randomness for a Wi-Fi Direct group"))?;
        // Bytes from 224 = 4 x 56 up are skipped, so every character is equally likely.
        if usize::from(byte[0]) < ALPHABET.len() * 4 {
            text.push(char::from(ALPHABET[usize::from(byte[0]) % ALPHABET.len()]));
        }
    }
    Ok(text)
}

/// A TCP stream to 127.0.0.1:[`USB_PORT`], which `adb reverse` carries to the desktop on the USB cable.
async fn usb_stream() -> std::io::Result<OwnedFd> {
    let stream = tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, USB_PORT)).await?;
    // QUIC packets go out whole and at once; Nagle would hold the small ones back.
    stream.set_nodelay(true)?;
    Ok(OwnedFd::from(stream.into_std()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn each_desktop_keeps_its_own_group_after_a_restart() {
        let path = std::env::temp_dir().join(format!("link-phone-group-{}.json", std::process::id()));
        let (first, second) = (Identity::generate().expect("key"), Identity::generate().expect("key"));
        let mut store = Store::default();
        for desktop in [&first, &second] {
            store.upsert(Peer::new(desktop.spki(), "desktop".to_owned()));
        }
        store.save(&path).expect("save");
        let (first, second) = (first.spki().device_id(), second.spki().device_id());
        let open =
            || Phone::new(Identity::generate().expect("key"), path.clone(), "phone".to_owned(), None).expect("phone");
        let mut phone = open();
        let group = phone.group_for(&first).expect("group");
        let other = phone.group_for(&second).expect("group");
        let again = open().group_for(&first).expect("group");
        drop(std::fs::remove_file(&path));
        assert_eq!(group, again);
        assert_ne!(group, other);
        assert!(group.ssid.starts_with("DIRECT-") && group.passphrase.len() == 16, "{group:?}");
    }
}
