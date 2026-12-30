use std::net::{IpAddr, SocketAddr};

/// Comma-separated addresses that reach this machine but are on none of its interfaces, such as its Tailscale address
/// when tailscaled runs with `--tun=userspace-networking`.
const EXTRA_ADDRESSES: &str = "LINK_EXTRA_ADDRESSES";

/// This machine's addresses another device could dial: not loopback, not IPv6 link-local (its scope is ours), not
/// a container or VM bridge. IPv4 before IPv6, and overlay networks (Tailscale's `100.64.0.0/10` and
/// `fd7a:115c:a1e0::/48`) right after the LAN, so a peer that keeps only the first few still reaches this machine from
/// anywhere.
pub fn local_addresses(port: u16) -> Vec<SocketAddr> {
    let interfaces = if_addrs::get_if_addrs().unwrap_or_else(|error| {
        log::warn!("listing interfaces: {error}");
        Vec::new()
    });
    let own = interfaces
        .iter()
        .filter(|interface| !interface.is_loopback() && !is_bridge(&interface.name))
        .map(if_addrs::Interface::ip)
        .filter(|ip| !matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local()));
    ranked(own, &std::env::var(EXTRA_ADDRESSES).unwrap_or_default(), port)
}

fn ranked(own: impl Iterator<Item = IpAddr>, extra: &str, port: u16) -> Vec<SocketAddr> {
    let mut addresses: Vec<SocketAddr> = own.map(|ip| SocketAddr::new(ip, port)).collect();
    for entry in extra.split(',').map(str::trim).filter(|entry| !entry.is_empty()) {
        match entry.parse() {
            Ok(ip) if addresses.iter().any(|known| known.ip() == ip) => {}
            Ok(ip) => addresses.push(SocketAddr::new(ip, port)),
            Err(error) => log::warn!("{EXTRA_ADDRESSES}: {entry}: {error}"),
        }
    }
    addresses.sort_by_key(|addr| rank(addr.ip()));
    addresses
}

/// Interfaces that only reach containers or VMs on this machine.
fn is_bridge(name: &str) -> bool {
    ["docker", "br-", "veth", "virbr", "podman", "cni", "vnet", "lxc"].iter().any(|prefix| name.starts_with(prefix))
}

/// Whether `ip` is on an overlay network (Tailscale), so possibly far away.
pub fn is_overlay(ip: IpAddr) -> bool {
    rank(ip.to_canonical()) % 2 == 1
}

/// LAN IPv4, overlay IPv4, LAN IPv6, overlay IPv6.
fn rank(ip: IpAddr) -> u8 {
    match ip {
        IpAddr::V4(v4) => u8::from(v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64),
        IpAddr::V6(v6) => 2 + u8::from(v6.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_extra_overlay_address_comes_once_after_the_lan_and_before_ipv6() {
        let own = || [IpAddr::from([0x2001, 0xdb8, 0, 0, 0, 0, 0, 1]), IpAddr::from([192, 168, 1, 5])].into_iter();
        let texts = |extra| ranked(own(), extra, 7).iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(texts("100.64.0.9, nonsense,192.168.1.5"), ["192.168.1.5:7", "100.64.0.9:7", "[2001:db8::1]:7"]);
        assert_eq!(texts(""), ["192.168.1.5:7", "[2001:db8::1]:7"]);
    }
}
