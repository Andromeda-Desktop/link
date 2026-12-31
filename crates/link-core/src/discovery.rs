//! mDNS/DNS-SD: the desktop advertises `_andromeda-link._udp`, the phone browses for it.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use mdns_sd::{IfKind, IfPredicate, ServiceDaemon, ServiceEvent, ServiceInfo};

use crate::Error;
use crate::identity::DeviceId;

pub const SERVICE_TYPE: &str = "_andromeda-link._udp.local.";

/// The fallback for address changes that no [`recheck_interfaces`] call reports.
const IP_CHECK_SECS: u32 = 60;

/// Makes `daemon` take up interface addresses added since its last check and announce its services on them now.
pub fn recheck_interfaces(daemon: &ServiceDaemon) -> Result<(), Error> {
    // An empty list adds no selection; the crate still applies the existing ones to the current addresses.
    Ok(daemon.enable_interface(Vec::<IfKind>::new())?)
}

/// The one mDNS responder a long-running process shares: physical interfaces only, interfaces rechecked every minute.
pub fn responder() -> Result<ServiceDaemon, Error> {
    let daemon = ServiceDaemon::new()?;
    daemon.set_ip_check_interval(IP_CHECK_SECS)?;
    daemon
        .disable_interface(IfKind::Predicate(IfPredicate::new(|intf| intf.is_loopback() || is_virtual(&intf.name))))?;
    Ok(daemon)
}

/// Container, VM and VPN links, where no phone listens. A plain bridge (`br0`, `br-lan`) can be the LAN.
fn is_virtual(name: &str) -> bool {
    const PREFIXES: [&str; 14] = [
        "veth",
        "docker",
        "virbr",
        "ve-",
        "vb-",
        "podman",
        "cni-",
        "lxcbr",
        "lxdbr",
        "tun",
        "tap",
        "wg",
        "tailscale",
        "zt",
    ];
    // Docker names a user network's bridge br-<first 12 hex digits of the network id>.
    let docker_bridge =
        name.strip_prefix("br-").is_some_and(|id| id.len() == 12 && id.bytes().all(|b| b.is_ascii_hexdigit()));
    docker_bridge || PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

/// A registered advertisement on a shared responder; dropping it sends the goodbye.
pub struct Advertiser {
    daemon: ServiceDaemon,
    id: DeviceId,
    port: u16,
    fullname: String,
    pairing: bool,
}

#[derive(Debug, Clone)]
pub struct Found {
    pub id: DeviceId,
    pub pairing: bool,
    pub addresses: Vec<SocketAddr>,
}

impl Advertiser {
    pub fn start(daemon: &ServiceDaemon, id: &DeviceId, port: u16, pairing: bool) -> Result<Self, Error> {
        let fullname = register(daemon, id, port, pairing)?;
        Ok(Self { daemon: daemon.clone(), id: id.clone(), port, fullname, pairing })
    }

    /// Re-announces with `pair=1` while a pairing window is open; an unchanged state sends nothing.
    pub fn set_pairing(&mut self, open: bool) -> Result<(), Error> {
        if open != self.pairing {
            register(&self.daemon, &self.id, self.port, open)?;
            self.pairing = open;
        }
        Ok(())
    }

    /// Re-announces with `port`.
    pub fn set_port(&mut self, port: u16) -> Result<(), Error> {
        register(&self.daemon, &self.id, port, self.pairing)?;
        self.port = port;
        Ok(())
    }
}

impl Drop for Advertiser {
    fn drop(&mut self) {
        if let Err(error) = self.daemon.unregister(&self.fullname) {
            log::debug!("mdns unregister: {error}");
        }
    }
}

fn register(daemon: &ServiceDaemon, id: &DeviceId, port: u16, pairing: bool) -> Result<String, Error> {
    let mut properties = vec![("v", "1")];
    if pairing {
        properties.push(("pair", "1"));
    }
    let host = format!("{id}.local.");
    let mut info = ServiceInfo::new(SERVICE_TYPE, id.as_str(), &host, "", port, &properties[..])?.enable_addr_auto();
    // The names carry the key's device id, so a probe only meets this desktop's own earlier records. mdns-sd then
    // renames the instance without end and keeps every renamed record, and `to_found` cannot parse a renamed id.
    info.set_requires_probe(false);
    let fullname = info.get_fullname().to_owned();
    daemon.register(info)?;
    Ok(fullname)
}

/// Platform multicast reception, reference counted across concurrent browses by the provider.
pub trait Multicast: Send + Sync {
    /// Returns true if this browse acquired a reference and must release it.
    fn acquire(&self) -> bool;
    fn release(&self);
}

struct MulticastLease<'a>(&'a dyn Multicast);

impl Drop for MulticastLease<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// The mDNS thread owns a command sender itself, so dropping `ServiceDaemon` alone does not stop it.
struct BrowseDaemon(ServiceDaemon);

impl Drop for BrowseDaemon {
    fn drop(&mut self) {
        if let Err(error) = self.0.shutdown() {
            log::debug!("mdns shutdown: {error}");
        }
    }
}

/// Browses for up to `window`, returning early once `want` resolves.
pub async fn browse(window: Duration, want: Option<&DeviceId>) -> Result<Vec<Found>, Error> {
    browse_with_multicast(window, want, None).await
}

pub(crate) async fn browse_with_multicast(
    window: Duration,
    want: Option<&DeviceId>,
    multicast: Option<&dyn Multicast>,
) -> Result<Vec<Found>, Error> {
    // Do not construct the lease unless acquire succeeds (then even ServiceDaemon::new failing releases it).
    let _lease = multicast.filter(|platform| platform.acquire()).map(MulticastLease);
    let daemon = BrowseDaemon(ServiceDaemon::new()?);
    let events = daemon.0.browse(SERVICE_TYPE)?;
    let deadline = tokio::time::Instant::now() + window;
    let mut found: Vec<Found> = Vec::new();
    while let Ok(Ok(event)) = tokio::time::timeout_at(deadline, events.recv_async()).await {
        let ServiceEvent::ServiceResolved(service) = event else {
            continue;
        };
        let Some(desktop) = to_found(&service) else { continue };
        let done = want.is_some_and(|id| *id == desktop.id);
        found.retain(|known| known.id != desktop.id);
        found.push(desktop);
        if done {
            break;
        }
    }
    Ok(found)
}

fn to_found(service: &mdns_sd::ResolvedService) -> Option<Found> {
    let instance = service.get_fullname().strip_suffix(SERVICE_TYPE)?.strip_suffix('.')?;
    let id = DeviceId::parse(instance).ok()?;
    let port = service.get_port();
    let addresses = service
        .get_addresses()
        .iter()
        .map(mdns_sd::ScopedIp::to_ip_addr)
        .filter(|ip| !matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local()))
        .map(|ip| SocketAddr::new(ip, port))
        .collect();
    Some(Found { id, pairing: service.get_property_val_str("pair") == Some("1"), addresses })
}

#[cfg(test)]
mod virtual_links {
    use super::is_virtual;

    #[test]
    fn skips_container_vm_and_vpn_links_but_keeps_lan_bridges() {
        for name in
            ["veth1a2b", "docker0", "br-0123456789ab", "virbr0", "ve-box", "podman0", "tailscale0", "wg0", "tun0"]
        {
            assert!(is_virtual(name), "{name}");
        }
        for name in ["wlan0", "wlp2s0", "enp3s0", "eth0", "br0", "br-lan", "bridge0"] {
            assert!(!is_virtual(name), "{name}");
        }
    }
}

#[cfg(test)]
mod browse_lifetime {
    use std::future::Future;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Waker};
    use std::time::Instant;

    use super::*;

    struct Lock {
        allowed: bool,
        held: AtomicUsize,
        releases: AtomicUsize,
    }

    impl Lock {
        fn new(allowed: bool) -> Self {
            Self { allowed, held: AtomicUsize::new(0), releases: AtomicUsize::new(0) }
        }
    }

    impl Multicast for Lock {
        fn acquire(&self) -> bool {
            if self.allowed {
                self.held.fetch_add(1, Ordering::SeqCst);
            }
            self.allowed
        }

        fn release(&self) {
            assert_ne!(self.held.fetch_sub(1, Ordering::SeqCst), 0, "release without acquire");
            self.releases.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn cancelling_overlapping_browses_releases_one_reference_each() {
        let multicast = Lock::new(true);
        let window = Duration::from_secs(30);
        let mut first = Box::pin(browse_with_multicast(window, None, Some(&multicast)));
        let mut other = Box::pin(browse_with_multicast(window, None, Some(&multicast)));
        let mut task = Context::from_waker(Waker::noop());

        assert_eq!(multicast.held.load(Ordering::SeqCst), 0);
        assert!(first.as_mut().poll(&mut task).is_pending());
        assert!(other.as_mut().poll(&mut task).is_pending());
        assert_eq!(multicast.held.load(Ordering::SeqCst), 2);
        drop(first);
        assert_eq!(multicast.held.load(Ordering::SeqCst), 1);
        drop(other);
        assert_eq!(multicast.held.load(Ordering::SeqCst), 0);
        assert_eq!(multicast.releases.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    async fn completing_a_browse_releases_only_an_acquired_reference() {
        for allowed in [true, false] {
            let multicast = Lock::new(allowed);
            browse_with_multicast(Duration::ZERO, None, Some(&multicast)).await.expect("browse");
            assert_eq!(multicast.held.load(Ordering::SeqCst), 0);
            assert_eq!(multicast.releases.load(Ordering::SeqCst), usize::from(allowed));
        }
    }

    #[test]
    #[expect(clippy::expect_used, reason = "a failed step fails the test")]
    fn dropping_the_guard_requests_shutdown_even_with_a_cloned_handle() {
        let guard = BrowseDaemon(ServiceDaemon::new_with_port(0).expect("daemon"));
        let observer = guard.0.clone();
        drop(guard);

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            // An Exit command can overtake the reply to a status request sent while it is shutting down.
            let stopped = match observer.status() {
                Ok(status) => {
                    matches!(status.recv_timeout(Duration::from_millis(10)), Ok(mdns_sd::DaemonStatus::Shutdown))
                }
                Err(mdns_sd::Error::DaemonShutdown) => true,
                Err(_) => false,
            };
            if stopped {
                break;
            }
            assert!(Instant::now() < deadline, "mDNS browse daemon still running");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
