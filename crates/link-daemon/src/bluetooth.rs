//! Link over Bluetooth, desktop side: an RFCOMM profile registered with `BlueZ`, whose connections arrive as
//! descriptors the listener adds as links of the QUIC endpoint. See "Bluetooth" in `ARCHITECTURE.md`.

#[cfg(target_os = "linux")]
use std::collections::HashMap;

use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
#[cfg(target_os = "linux")]
use zbus::{OwnedObjectPath, OwnedVariant, Variant};

#[cfg(target_os = "macos")]
#[path = "bluetooth_mac.rs"]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::with_main_run_loop;

#[cfg(unix)]
pub use link_core::bluetooth::SERVICE_UUID;
#[cfg(target_os = "linux")]
const PROFILE_PATH: &str = "/org/andromeda/Link1/Bluetooth";
/// The RFCOMM channel the service record names; fixed, since the record must name the channel it listens on.
#[cfg(unix)]
const CHANNEL: u16 = 22;
#[cfg(target_os = "linux")]
/// The SDP record: `BlueZ`'s own for a custom UUID lacks what Android needs to accept it ("Bad Service Class ID list
/// attribute"), so the phone would never find the channel.
const SERVICE_RECORD: &str = r#"<?xml version="1.0" encoding="UTF-8" ?>
<record>
  <attribute id="0x0001"><sequence><uuid value="5c3b1e5a-7d2f-4a8e-9b61-3f0c2d4e8a17" /></sequence></attribute>
  <attribute id="0x0004">
    <sequence>
      <sequence><uuid value="0x0100" /></sequence>
      <sequence><uuid value="0x0003" /><uint8 value="0x16" /></sequence>
    </sequence>
  </attribute>
  <attribute id="0x0005"><sequence><uuid value="0x1002" /></sequence></attribute>
  <attribute id="0x0100"><text value="Andromeda Link" /></attribute>
</record>"#;
#[cfg(target_os = "linux")]
const ADAPTER: &str = "/org/bluez/hci0";
#[cfg(target_os = "linux")]
const BEACON_PATH: &str = "/org/andromeda/Link1/Bluetooth/beacon";
/// E2E only: a Unix socket stands in for RFCOMM, so the RFCOMM path runs without radios.
#[cfg(unix)]
const TEST_SOCKET: &str = "ANDROMEDA_LINK_TEST_BLUETOOTH_SOCKET";
#[cfg(unix)]
const TEST_ADDRESS: &str = "00:00:00:00:00:01";
/// Connections waiting for the listener; more are refused.
const BACKLOG: usize = 4;

/// Where Bluetooth connections come from. With no adapter, `address` is None and nothing arrives.
pub struct Bluetooth {
    pub address: Option<String>,
    pub incoming: mpsc::Receiver<Connection>,
    /// The desktop takes QUIC over an LE L2CAP channel too, beside RFCOMM.
    pub le: bool,
    /// `BlueZ` serves Link on the adapter, not the test socket.
    #[cfg(target_os = "linux")]
    radio: bool,
}

/// A connected RFCOMM socket. Windows has no Bluetooth backend yet, so no connection exists there.
#[cfg(unix)]
pub type Connection = std::os::fd::OwnedFd;
#[cfg(windows)]
pub enum Connection {}

impl Bluetooth {
    /// Opens the adapter to unbonded devices as each [`Accept`] asks; the test socket needs no radio. `restored` is
    /// dropped once the sender is gone and the adapter has its own setting back.
    #[cfg_attr(not(target_os = "linux"), expect(clippy::unused_self, reason = "only BlueZ refuses unbonded devices"))]
    pub fn unbonded(&self, restored: mpsc::Sender<()>) -> watch::Sender<Accept> {
        #[cfg(target_os = "linux")]
        if self.radio {
            return accept_unbonded(restored);
        }
        // macOS asks the user itself when an unpaired device connects.
        drop(restored);
        watch::channel(Accept::default()).0
    }

    /// Advertises over Bluetooth LE while it holds true, so a phone that types the pairing code finds this desktop
    /// with no shared network. The advertisement's service data under [`SERVICE_UUID`] is the adapter address.
    #[cfg_attr(not(target_os = "linux"), expect(clippy::unused_self, reason = "only BlueZ advertises"))]
    pub fn pairing_beacon(&self) -> watch::Sender<bool> {
        let (tx, rx) = watch::channel(false);
        #[cfg(target_os = "linux")]
        if let (true, Some(address)) = (self.radio, &self.address) {
            tokio::spawn(beacon(address.clone(), rx));
        }
        #[cfg(not(target_os = "linux"))]
        drop(rx);
        tx
    }

    /// Whether `BlueZ` serves Link on the adapter, not the test socket.
    #[cfg(target_os = "linux")]
    pub fn on_radio(&self) -> bool {
        self.radio
    }

    /// Resolves once the adapter serves Link, which on Linux waits for `BlueZ` as long as it takes.
    #[cfg_attr(
        windows,
        expect(clippy::unused_async, clippy::unused_async_trait_impl, reason = "the backends register asynchronously")
    )]
    pub async fn start() -> Self {
        let (tx, incoming) = mpsc::channel(BACKLOG);
        #[cfg(unix)]
        if let Some(path) = std::env::var_os(TEST_SOCKET) {
            let address = test_socket(path.as_ref(), tx)
                .inspect_err(|error| log::error!("the test Bluetooth socket: {error}"))
                .ok()
                .map(|()| TEST_ADDRESS.to_owned());
            return Self {
                address,
                incoming,
                le: false,
                #[cfg(target_os = "linux")]
                radio: false,
            };
        }
        #[cfg(target_os = "linux")]
        let registered = {
            let (registered, first) = tokio::sync::oneshot::channel();
            tokio::spawn(keep_registered(tx, registered));
            first.await
        };
        #[cfg(target_os = "macos")]
        let registered = mac::register(tx).await;
        #[cfg(windows)]
        let registered: Result<String, _> = {
            drop(tx);
            Err("no Bluetooth backend on Windows yet")
        };
        let address = registered
            .inspect(|address| log::info!("Bluetooth: listening on {address}"))
            .inspect_err(|error| log::info!("Bluetooth unavailable: {error}"))
            .ok();
        Self {
            #[cfg(target_os = "linux")]
            radio: address.is_some(),
            address,
            incoming,
            le: false,
        }
    }
}

/// The longest wait between tries to register while `BlueZ` refuses or is missing: a computer without Bluetooth
/// tries for as long as linkd runs.
#[cfg(target_os = "linux")]
const REGISTER_RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(60);

/// Keeps the Link profile registered while linkd runs: `BlueZ` refuses it while another user's linkd, such as the
/// login screen's, holds it, and forgets it when `bluetoothd` restarts. The adapter's address goes to `first` once.
#[cfg(target_os = "linux")]
async fn keep_registered(tx: mpsc::Sender<Connection>, first: tokio::sync::oneshot::Sender<String>) {
    let mut first = Some(first);
    let mut wait = ADAPTER_RETRY;
    let mut failing = false;
    loop {
        // Watched before it registers, so a `bluetoothd` that leaves in between is seen.
        let registered = match Adapter::watch().await {
            Ok(adapter) => register(tx.clone()).await.map(|registered| (adapter, registered)),
            Err(error) => Err(error),
        };
        match registered {
            Ok((mut adapter, (bus, address))) => {
                match first.take() {
                    Some(first) => drop(first.send(address)),
                    None => log::info!("Bluetooth: listening again"),
                }
                (wait, failing) = (ADAPTER_RETRY, false);
                adapter.gone().await;
                log::info!("Bluetooth: bluetoothd left");
                // The profile lives as long as this connection to the system bus.
                drop(bus);
            }
            Err(error) => {
                if !std::mem::replace(&mut failing, true) {
                    log::info!("Bluetooth unavailable, retrying: {error}");
                }
            }
        }
        tokio::time::sleep(wait).await;
        if failing {
            wait = (wait * 2).min(REGISTER_RETRY_MAX);
        }
    }
}

#[cfg(target_os = "linux")]
async fn register(tx: mpsc::Sender<Connection>) -> zbus::Result<(zbus::Connection, String)> {
    let bus = zbus::Connection::system().await?;
    let adapter = zbus::Proxy::new(&bus, "org.bluez", ADAPTER, "org.bluez.Adapter1").await?;
    let address: String = adapter.get_property("Address").await?;
    bus.object_server().at(PROFILE_PATH, Profile { incoming: tx }).await?;
    let manager = zbus::Proxy::new(&bus, "org.bluez", "/org/bluez", "org.bluez.ProfileManager1").await?;
    // Link's TLS authenticates both ends with the paired keys, so BlueZ is not asked to bond or to prompt.
    let options: HashMap<&str, Variant<'_>> = HashMap::from([
        ("Name", Variant::from("Andromeda Link")),
        ("Role", Variant::from("server")),
        ("RequireAuthentication", Variant::from(false)),
        ("RequireAuthorization", Variant::from(false)),
        ("AutoConnect", Variant::from(false)),
        ("Channel", Variant::from(CHANNEL)),
        ("ServiceRecord", Variant::from(SERVICE_RECORD)),
    ]);
    let path = zbus::ObjectPath::try_from(PROFILE_PATH)?;
    manager.call::<_, _, ()>("RegisterProfile", &(path, SERVICE_UUID, options)).await?;
    Ok((bus, address.to_ascii_uppercase()))
}

#[cfg(target_os = "linux")]
struct Profile {
    incoming: mpsc::Sender<Connection>,
}

#[cfg(target_os = "linux")]
// zbus hands methods owned arguments and needs `&self` on each, even where the body uses neither.
#[allow(clippy::unused_self, clippy::needless_pass_by_value)]
#[zbus::interface(name = "org.bluez.Profile1")]
impl Profile {
    fn release(&self) {
        log::info!("BlueZ released the Link profile");
    }

    fn new_connection(
        &self,
        device: OwnedObjectPath,
        fd: zbus::OwnedFd,
        properties: HashMap<String, OwnedVariant>,
    ) -> zbus::fdo::Result<()> {
        log::info!("Bluetooth connection from {}", device.as_str());
        log::debug!("its RFCOMM properties: {properties:?}");
        self.incoming
            .try_send(fd.into())
            .map_err(|_| zbus::fdo::Error::LimitsExceeded("too many Bluetooth connections waiting".to_owned()))
    }

    fn request_disconnection(&self, device: OwnedObjectPath) {
        log::info!("BlueZ asks to disconnect {}", device.as_str());
    }
}

/// When the adapter accepts connections from devices it has no Bluetooth bond with (`BlueZ` otherwise refuses them):
/// while any phone is paired with Link, since a phone paired by QR code has no bond and Link's TLS admits only paired
/// phones anyway; and during a pairing window, until `until`, so a phone with no IP path can pair over Bluetooth.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Accept {
    pub paired: bool,
    pub until: Option<Instant>,
}

impl Accept {
    /// Whether to accept at `now`, and when that answer next changes by itself.
    #[cfg_attr(
        all(not(target_os = "linux"), not(test)),
        expect(dead_code, reason = "only BlueZ refuses unbonded devices")
    )]
    fn at(self, now: Instant) -> (bool, Option<Instant>) {
        let window = self.until.filter(|until| now < *until);
        (self.paired || window.is_some(), window.filter(|_| !self.paired))
    }
}

#[cfg(target_os = "linux")]
/// Keeps the adapter's `Connectable` as each [`Accept`] sent asks, turning it back on when something else turns it
/// off or the adapter powers on again. Restores the setting only if it was the one to change it.
fn accept_unbonded(restored: mpsc::Sender<()>) -> watch::Sender<Accept> {
    let (tx, rx) = watch::channel(Accept::default());
    tokio::spawn(async move {
        keep_connectable(rx, BluezRadio(None)).await;
        drop(restored);
    });
    tx
}

/// The adapter's `Connectable`, as [`keep_connectable`] sees it.
#[cfg(target_os = "linux")]
trait Radio: Send {
    /// Sets it and returns what it was; None when that failed.
    fn set(&mut self, on: bool) -> impl Future<Output = Option<bool>> + Send;
    /// Resolves when something else may have changed it.
    fn changed(&mut self) -> impl Future<Output = ()> + Send;
}

/// The system's adapter, looked for again after `bluetoothd` leaves.
#[cfg(target_os = "linux")]
struct BluezRadio(Option<Adapter>);

#[cfg(target_os = "linux")]
impl Radio for BluezRadio {
    async fn set(&mut self, on: bool) -> Option<bool> {
        if self.0.is_none() {
            self.0 = Adapter::watch()
                .await
                .inspect_err(|error| log::info!("Bluetooth: the adapter's Connectable: {error}"))
                .ok();
        }
        let adapter = self.0.as_ref()?;
        connectable(&adapter.proxy, on)
            .await
            .inspect_err(|error| log::info!("Bluetooth: the adapter's Connectable: {error}"))
            .ok()
    }

    async fn changed(&mut self) {
        if next_change(&mut self.0).await.is_none() {
            self.0 = None;
        }
    }
}

#[cfg(target_os = "linux")]
async fn keep_connectable(mut rx: watch::Receiver<Accept>, mut radio: impl Radio) {
    // This task turned it on and has not yet turned it back off.
    let mut opened = false;
    loop {
        let (want, until) = rx.borrow_and_update().at(Instant::now());
        let mut failed = false;
        if want || opened {
            match radio.set(want).await {
                Some(was) => opened = want && (opened || !was),
                None => failed = true,
            }
        }
        tokio::select! {
            changed = rx.changed() => if changed.is_err() { break },
            () = sleep_until(until) => {}
            () = tokio::time::sleep(ADAPTER_RETRY), if failed => {}
            () = radio.changed() => {}
        }
    }
    if opened {
        radio.set(false).await;
    }
}

/// Waits until [`Accept`] is `want`; false when the hub is gone, which ends whoever follows it.
#[cfg(target_os = "linux")]
pub(crate) async fn accepting(rx: &mut watch::Receiver<Accept>, want: bool) -> bool {
    loop {
        let (accept, until) = rx.borrow_and_update().at(Instant::now());
        if accept == want {
            return true;
        }
        tokio::select! {
            changed = rx.changed() => if changed.is_err() { return false },
            () = sleep_until(until) => {}
        }
    }
}

#[cfg(target_os = "linux")]
async fn next_change(adapter: &mut Option<Adapter>) -> Option<()> {
    use futures_util::StreamExt as _;
    match adapter {
        Some(found) => found.changes.next().await,
        None => std::future::pending().await,
    }
}

#[cfg(target_os = "linux")]
async fn sleep_until(until: Option<Instant>) {
    match until {
        Some(until) => tokio::time::sleep_until(until).await,
        None => std::future::pending().await,
    }
}

/// How long to wait before looking for the adapter again while it is missing (`bluetoothd` restarting, no adapter).
#[cfg(target_os = "linux")]
pub(crate) const ADAPTER_RETRY: std::time::Duration = std::time::Duration::from_secs(5);

/// The adapter and a stream that yields when its `Connectable` or `Powered` changes; it ends with `bluetoothd`.
#[cfg(target_os = "linux")]
pub(crate) struct Adapter {
    proxy: zbus::Proxy<'static>,
    changes: futures_util::stream::BoxStream<'static, ()>,
}

#[cfg(target_os = "linux")]
impl Adapter {
    /// Returns once `bluetoothd` leaves the bus.
    pub(crate) async fn gone(&mut self) {
        use futures_util::StreamExt as _;
        while self.changes.next().await.is_some() {}
    }

    pub(crate) async fn watch() -> zbus::Result<Self> {
        use futures_util::StreamExt as _;
        let bus = zbus::Connection::system().await?;
        let proxy = zbus::Proxy::new_owned(bus, "org.bluez", ADAPTER, "org.bluez.Adapter1").await?;
        let connectable = proxy.receive_property_changed::<bool>("Connectable").await.map(|_| true);
        let powered = proxy.receive_property_changed::<bool>("Powered").await.map(|_| true);
        let lost =
            proxy.receive_owner_changed().await?.filter(|owner| std::future::ready(owner.is_none())).map(|_| false);
        let changes = futures_util::stream::select(futures_util::stream::select(connectable, powered), lost)
            .take_while(|alive| std::future::ready(*alive))
            .map(|_| ())
            .boxed();
        Ok(Self { proxy, changes })
    }
}

#[cfg(target_os = "linux")]
/// Sets whether the adapter accepts connections from unbonded devices and returns what it was.
async fn connectable(adapter: &zbus::Proxy<'_>, on: bool) -> zbus::Result<bool> {
    let was: bool = adapter.get_property("Connectable").await?;
    if was != on {
        adapter.set_property("Connectable", on).await.map_err(zbus::Error::from)?;
        log::info!(
            "Bluetooth: {} connections from unbonded devices",
            if on { "accepting" } else { "no longer accepting" }
        );
    }
    Ok(was)
}

#[cfg(target_os = "linux")]
async fn beacon(address: String, mut on: watch::Receiver<bool>) {
    let mut advertising: Option<zbus::Connection> = None;
    loop {
        let want = *on.borrow_and_update();
        if want && advertising.is_none() {
            advertising = advertise(&address)
                .await
                .inspect_err(|error| log::info!("Bluetooth: no pairing advertisement: {error}"))
                .ok();
        } else if let Some(bus) = advertising.take_if(|_| !want) {
            // BlueZ drops a client's advertisements when its bus connection closes.
            drop(bus);
            log::info!("Bluetooth: pairing advertisement stopped");
        }
        let retry = want && advertising.is_none();
        tokio::select! {
            changed = on.changed() => if changed.is_err() { break },
            () = tokio::time::sleep(ADAPTER_RETRY), if retry => {}
        }
    }
}

#[cfg(target_os = "linux")]
async fn advertise(address: &str) -> zbus::Result<zbus::Connection> {
    let data = address
        .split(':')
        .map(|byte| u8::from_str_radix(byte, 16))
        .collect::<Result<Vec<u8>, _>>()
        .map_err(|_| zbus::Error::Failure(format!("adapter address {address}")))?;
    let bus = zbus::Connection::system().await?;
    bus.object_server().at(BEACON_PATH, Beacon { data }).await?;
    let manager = zbus::Proxy::new(&bus, "org.bluez", ADAPTER, "org.bluez.LEAdvertisingManager1").await?;
    let path = zbus::ObjectPath::try_from(BEACON_PATH)?;
    manager.call::<_, _, ()>("RegisterAdvertisement", &(path, HashMap::<&str, Variant<'_>>::new())).await?;
    log::info!("Bluetooth: advertising the pairing window");
    Ok(bus)
}

/// A non-connectable LE advertisement: [`SERVICE_UUID`] with the adapter address as service data. 24 of the 31 bytes.
#[cfg(target_os = "linux")]
struct Beacon {
    data: Vec<u8>,
}

#[cfg(target_os = "linux")]
#[allow(clippy::unused_self)]
#[zbus::interface(name = "org.bluez.LEAdvertisement1")]
impl Beacon {
    fn release(&self) {}

    #[zbus(property, name = "Type")]
    fn kind(&self) -> &'static str {
        "broadcast"
    }

    #[zbus(property)]
    fn service_data(&self) -> HashMap<String, Variant<'static>> {
        HashMap::from([(SERVICE_UUID.to_owned(), Variant::from(self.data.clone()))])
    }
}

#[cfg(unix)]
fn test_socket(path: &std::path::Path, tx: mpsc::Sender<Connection>) -> std::io::Result<()> {
    drop(std::fs::remove_file(path));
    let listener = tokio::net::UnixListener::bind(path)?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let Ok(stream) = stream.into_std() else { continue };
            if tx.send(stream.into()).await.is_err() {
                return;
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Accept, Instant};
    use std::time::Duration;

    #[test]
    fn a_paired_phone_keeps_the_adapter_open_and_a_window_opens_it_until_it_ends() {
        let now = Instant::now();
        let later = now + Duration::from_secs(60);
        let earlier = now.checked_sub(Duration::from_secs(1)).unwrap_or(now);
        assert_eq!(Accept { paired: false, until: None }.at(now), (false, None));
        assert_eq!(Accept { paired: true, until: None }.at(now), (true, None));
        assert_eq!(Accept { paired: false, until: Some(later) }.at(now), (true, Some(later)));
        assert_eq!(Accept { paired: false, until: Some(earlier) }.at(now), (false, None));
        assert_eq!(Accept { paired: true, until: Some(later) }.at(now), (true, None));
    }

    /// The LE advertisement follows this: none before a window or a pairing, and it ends with them.
    #[cfg(target_os = "linux")]
    #[tokio::test(start_paused = true)]
    async fn waits_for_a_window_or_a_paired_phone_and_for_their_end() {
        use super::accepting;
        let (tx, mut rx) = tokio::sync::watch::channel(Accept::default());
        let soon = Duration::from_secs(1);
        assert!(tokio::time::timeout(soon, accepting(&mut rx, true)).await.is_err(), "no phone and no window");
        tx.send_replace(Accept { paired: false, until: Some(Instant::now() + Duration::from_secs(120)) });
        assert_eq!(tokio::time::timeout(soon, accepting(&mut rx, true)).await, Ok(true));
        let opened = Instant::now();
        assert!(accepting(&mut rx, false).await);
        assert!(opened.elapsed() >= Duration::from_secs(120), "the window was still open");
        tx.send_replace(Accept { paired: true, until: None });
        assert!(accepting(&mut rx, true).await);
        assert!(tokio::time::timeout(Duration::from_secs(600), accepting(&mut rx, false)).await.is_err());
        drop(tx);
        assert!(!accepting(&mut rx, false).await, "the hub is gone");
    }

    /// An adapter that starts off, records every set and refuses the next `refuse` of them.
    #[cfg(target_os = "linux")]
    #[derive(Clone, Default)]
    struct FakeRadio(std::sync::Arc<std::sync::Mutex<FakeState>>);

    #[cfg(target_os = "linux")]
    #[derive(Default)]
    struct FakeState {
        on: bool,
        refuse: u32,
        sets: Vec<bool>,
    }

    #[cfg(target_os = "linux")]
    impl super::Radio for FakeRadio {
        fn set(&mut self, on: bool) -> impl Future<Output = Option<bool>> + Send {
            let mut state = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.sets.push(on);
            let was = if state.refuse > 0 {
                state.refuse -= 1;
                None
            } else {
                Some(std::mem::replace(&mut state.on, on))
            };
            std::future::ready(was)
        }

        fn changed(&mut self) -> impl Future<Output = ()> + Send {
            std::future::pending()
        }
    }

    #[cfg(target_os = "linux")]
    impl FakeRadio {
        /// Refuses the next `refuse` sets, and returns the ones seen since the last call and whether it is on.
        fn take(&self, refuse: u32) -> (Vec<bool>, bool) {
            let mut state = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.refuse = refuse;
            (std::mem::take(&mut state.sets), state.on)
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test(start_paused = true)]
    async fn a_failed_restore_is_tried_again_and_leaving_restores_once() {
        use super::{ADAPTER_RETRY, keep_connectable};
        let radio = FakeRadio::default();
        let (tx, rx) = tokio::sync::watch::channel(Accept::default());
        let task = tokio::spawn(keep_connectable(rx, radio.clone()));
        let soon = Duration::from_millis(1);
        tx.send_replace(Accept { paired: true, until: None });
        tokio::time::sleep(soon).await;
        assert_eq!(radio.take(1), (vec![true], true));
        tx.send_replace(Accept::default());
        tokio::time::sleep(soon).await;
        assert_eq!(radio.take(0), (vec![false], true), "the restore was refused");
        tokio::time::sleep(ADAPTER_RETRY).await;
        assert_eq!(radio.take(0), (vec![false], false), "not tried again");
        tokio::time::sleep(ADAPTER_RETRY * 3).await;
        assert_eq!(radio.take(0), (vec![], false), "tried again after it worked");

        tx.send_replace(Accept { paired: true, until: None });
        tokio::time::sleep(soon).await;
        radio.take(0);
        drop(tx);
        assert!(task.await.is_ok());
        assert_eq!(radio.take(0), (vec![false], false), "left the adapter open");
    }
}
