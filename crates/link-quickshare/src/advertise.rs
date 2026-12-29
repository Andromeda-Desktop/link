//! Being findable: the mDNS service a sending phone connects to, and the BLE advertisement that makes an Android
//! phone look for it in the first place.

use std::collections::HashMap;
use std::net::{SocketAddr, SocketAddrV6};
use std::time::Duration;

use mdns_sd::{ScopedIp, ServiceDaemon, ServiceEvent, ServiceInfo};
use ring::rand::{SecureRandom, SystemRandom};
use zbus::{ObjectPath, OwnedVariant, Variant};

use crate::endpoint::{self, Endpoint, SERVICE_TYPE};
use crate::error::{Error, Result};

const ADDRESS_LIMIT_MS: u64 = 5000;
const BLE_SERVICE: &str = "fe2c";
const BLE_PATH: &str = "/org/andromeda/QuickShare/advertisement";
/// Android's "a Quick Share receiver is nearby" marker; the random tail makes each advertisement distinct.
const BLE_PREFIX: [u8; 5] = [0xFC, 0x12, 0x8E, 0x01, 0x42];

/// Registered on `daemon` while alive; dropping it sends the mDNS goodbye.
pub struct Mdns {
    daemon: ServiceDaemon,
    fullname: String,
}

impl Mdns {
    pub fn advertise(daemon: &ServiceDaemon, own: &Endpoint, port: u16) -> Result<Self> {
        let host = format!("{}.local.", own.id_str());
        let txt = own.txt_record()?;
        let properties = [("n", txt.as_str())];
        let mut info = ServiceInfo::new(SERVICE_TYPE, &own.instance_name(), &host, "", port, &properties[..])
            .map_err(mdns_error)?
            .enable_addr_auto();
        // The instance name encodes the endpoint info that senders decode; a conflict rename would corrupt it.
        info.set_requires_probe(false);
        let fullname = info.get_fullname().to_owned();
        daemon.register(info).map_err(mdns_error)?;
        Ok(Self { daemon: daemon.clone(), fullname })
    }
}

impl Drop for Mdns {
    fn drop(&mut self) {
        if let Err(error) = self.daemon.unregister(&self.fullname) {
            log::debug!("mdns unregister: {error}");
        }
    }
}

pub struct Found {
    pub name: String,
    pub addresses: Vec<SocketAddr>,
}

/// Receivers seen within `window`, or only until one named `want` resolves with an IPv4 address.
pub async fn browse(window: Duration, want: Option<&str>) -> Result<Vec<Found>> {
    let daemon = ServiceDaemon::new().map_err(mdns_error)?;
    let browser = Browser::start(&daemon)?;
    let deadline = tokio::time::Instant::now() + window;
    let mut found: Vec<Found> = Vec::new();
    while let Ok(Some(nearby)) = tokio::time::timeout_at(deadline, browser.next()).await {
        let Nearby::Found { name, addresses, .. } = nearby else { continue };
        let done = want == Some(name.as_str()) && addresses.iter().any(SocketAddr::is_ipv4);
        // A service resolves again as more of its addresses arrive; keep the latest.
        found.retain(|known| known.name != name);
        found.push(Found { name, addresses });
        if done {
            break;
        }
    }
    drop(browser);
    drop(daemon.shutdown());
    Ok(found)
}

pub enum Nearby {
    /// `id` is the mDNS instance name, stable while the device stays visible.
    Found {
        id: String,
        name: String,
        addresses: Vec<SocketAddr>,
    },
    Lost {
        id: String,
    },
}

/// Receivers as they appear and leave on `daemon`, for as long as it lives.
pub struct Browser {
    daemon: ServiceDaemon,
    events: mdns_sd::Receiver<ServiceEvent>,
}

impl Browser {
    pub fn start(daemon: &ServiceDaemon) -> Result<Self> {
        let events = daemon.browse(SERVICE_TYPE).map_err(mdns_error)?;
        Ok(Self { daemon: daemon.clone(), events })
    }

    pub async fn next(&self) -> Option<Nearby> {
        loop {
            match self.events.recv_async().await.ok()? {
                ServiceEvent::ServiceResolved(service) => {
                    let Some(info) = service.get_property_val_str("n").and_then(decode_txt) else { continue };
                    let Ok(peer) = endpoint::parse_info(&info) else { continue };
                    let port = service.get_port();
                    let addresses: Vec<SocketAddr> =
                        service.get_addresses().iter().map(|ip| socket_addr(ip, port)).collect();
                    if !addresses.iter().any(SocketAddr::is_ipv4) {
                        self.ask_addresses(service.get_hostname());
                    }
                    let id = instance(service.get_fullname());
                    return Some(Nearby::Found { id, name: peer.name, addresses });
                }
                ServiceEvent::ServiceRemoved(_, fullname) => return Some(Nearby::Lost { id: instance(&fullname) }),
                _ => {}
            }
        }
    }

    /// An answer over IPv6 carries no IPv4 address, and mdns-sd asks no more once a service has any address. The answer
    /// to this comes as another `ServiceResolved`.
    fn ask_addresses(&self, host: &str) {
        match self.daemon.resolve_hostname(host, Some(ADDRESS_LIMIT_MS)) {
            // The search runs only while its receiver lives.
            Ok(answers) => drop(tokio::spawn(async move { while answers.recv_async().await.is_ok() {} })),
            Err(error) => log::warn!("mdns addresses of {host}: {error}"),
        }
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        drop(self.daemon.stop_browse(SERVICE_TYPE));
    }
}

/// A link-local address reaches its device only through the interface it was heard on.
fn socket_addr(ip: &ScopedIp, port: u16) -> SocketAddr {
    match ip {
        ScopedIp::V6(v6) if v6.addr().is_unicast_link_local() => {
            SocketAddrV6::new(*v6.addr(), port, 0, v6.scope_id().index).into()
        }
        _ => SocketAddr::new(ip.to_ip_addr(), port),
    }
}

fn instance(fullname: &str) -> String {
    fullname.strip_suffix(SERVICE_TYPE).map_or(fullname, |name| name.trim_end_matches('.')).to_owned()
}

fn decode_txt(value: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(value.trim_end_matches('=')).ok()
}

fn mdns_error<E: std::fmt::Display>(error: E) -> Error {
    Error::Io(std::io::Error::other(error.to_string()))
}

struct Advertisement {
    data: Vec<u8>,
}

// BlueZ reads these as D-Bus properties, which zbus requires to take `&self`.
#[allow(clippy::unused_self)]
#[zbus::interface(name = "org.bluez.LEAdvertisement1")]
impl Advertisement {
    fn release(&self) {
        log::info!("BlueZ released the Quick Share advertisement");
    }

    #[zbus(property, name = "Type")]
    fn kind(&self) -> String {
        "broadcast".to_owned()
    }

    #[zbus(property, name = "ServiceUUIDs")]
    fn service_uuids(&self) -> Vec<String> {
        vec![BLE_SERVICE.to_owned()]
    }

    #[zbus(property)]
    fn service_data(&self) -> HashMap<String, OwnedVariant> {
        let value = Variant::from(self.data.clone()).try_to_owned().ok();
        value.map(|v| HashMap::from([(BLE_SERVICE.to_owned(), v)])).unwrap_or_default()
    }
}

/// Registered with `BlueZ` while alive; the system bus connection going away withdraws it.
pub struct Ble {
    _bus: zbus::Connection,
}

impl Ble {
    pub async fn advertise(adapter: &str) -> Result<Self> {
        let mut data = BLE_PREFIX.to_vec();
        data.extend_from_slice(&[0; 12]);
        let mut tail = [0; 10];
        SystemRandom::new().fill(&mut tail).map_err(|_| Error::Random)?;
        data.extend_from_slice(&tail);

        let bus = zbus::Connection::system().await.map_err(bus_error)?;
        bus.object_server().at(BLE_PATH, Advertisement { data }).await.map_err(bus_error)?;
        let manager =
            zbus::Proxy::new(&bus, "org.bluez", adapter, "org.bluez.LEAdvertisingManager1").await.map_err(bus_error)?;
        let path = ObjectPath::try_from(BLE_PATH).map_err(bus_error)?;
        let options: HashMap<String, OwnedVariant> = HashMap::new();
        manager.call::<_, _, ()>("RegisterAdvertisement", &(path, options)).await.map_err(bus_error)?;
        Ok(Self { _bus: bus })
    }
}

fn bus_error<E: std::fmt::Display>(error: E) -> Error {
    Error::Io(std::io::Error::other(error.to_string()))
}
