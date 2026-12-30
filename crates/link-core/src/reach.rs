//! How the phone reaches a paired desktop: last-known addresses first, then mDNS.

use std::net::SocketAddr;
use std::time::Duration;

use tokio::task::JoinSet;

use crate::Error;
use crate::discovery;
use crate::store::Peer;
use crate::tls::ServerPin;
use crate::transport::{Dialed, Dialer};

/// Delay between starting successive candidates, so the most recent address usually wins without a race.
const STAGGER: Duration = Duration::from_millis(150);
pub const MDNS_WINDOW: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    LastKnown,
    Mdns,
    Bluetooth,
    /// The phone's own hotspot, at the address the desktop reported after joining it.
    Hotspot,
    /// The phone's Wi-Fi Direct group, likewise.
    WifiDirect,
    /// The desktop's relay, when no direct path answers.
    Relay,
    /// The phone's USB cable, through the desktop's `adb reverse`.
    Usb,
}

pub struct Reached {
    pub dialed: Dialed,
    pub addr: SocketAddr,
    pub via: Via,
}

pub async fn reach(
    dialer: &Dialer,
    peer: &Peer,
    multicast: Option<&dyn discovery::Multicast>,
) -> Result<Reached, Error> {
    let pin = ServerPin::Key(peer.spki()?.fingerprint());
    match race(dialer, &peer.addresses, pin).await {
        Ok((winner, addr)) => {
            return Ok(Reached { dialed: winner, addr, via: Via::LastKnown });
        }
        Err(error) => log::info!("last-known addresses of {}: {error}", peer.id),
    }
    let found = discovery::browse_with_multicast(MDNS_WINDOW, Some(&peer.id), multicast).await?;
    let candidates: Vec<SocketAddr> =
        found.into_iter().filter(|desktop| desktop.id == peer.id).flat_map(|desktop| desktop.addresses).collect();
    let (winner, addr) = race(dialer, &candidates, pin).await?;
    Ok(Reached { dialed: winner, addr, via: Via::Mdns })
}

/// Orders candidates so direct LAN addresses are always tried before overlay/VPN addresses (e.g. Tailscale):
/// a phone returning from mobile data onto home Wi-Fi otherwise keeps dialling the overlay address first and stays
/// trapped on double-encrypted VPN tunneling instead of direct low-latency LAN.
fn order_candidates(candidates: &[SocketAddr]) -> Vec<SocketAddr> {
    let mut direct = Vec::with_capacity(candidates.len());
    let mut overlay = Vec::new();
    for &addr in candidates {
        if crate::net::is_overlay(addr.ip()) {
            overlay.push(addr);
        } else {
            direct.push(addr);
        }
    }
    direct.extend(overlay);
    direct
}

/// Dials the candidates in order (direct LAN ahead of overlay/VPN), each [`STAGGER`] after the last; the first
/// completed handshake wins.
pub async fn race(dialer: &Dialer, candidates: &[SocketAddr], pin: ServerPin) -> Result<(Dialed, SocketAddr), Error> {
    let ordered = order_candidates(candidates);
    let mut attempts = JoinSet::new();
    for (index, &addr) in ordered.iter().enumerate() {
        let dialer = dialer.clone();
        let delay = STAGGER * u32::try_from(index).unwrap_or(u32::MAX);
        attempts.spawn(async move {
            tokio::time::sleep(delay).await;
            dialer.dial(addr, pin).await.map(|dialed| (dialed, addr))
        });
    }
    let mut last_error = Error::Unreachable;
    while let Some(joined) = attempts.join_next().await {
        match joined {
            Ok(Ok(winner)) => return Ok(winner),
            Ok(Err(error)) => last_error = error,
            Err(join) => log::warn!("dial task: {join}"),
        }
    }
    Err(last_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_lan_addresses_precede_overlay_addresses() {
        let tailscale: SocketAddr = "100.64.0.10:4717".parse().ok().unwrap_or_else(|| unreachable!());
        let lan: SocketAddr = "192.168.1.10:4717".parse().ok().unwrap_or_else(|| unreachable!());
        let tailscale_v6: SocketAddr = "[fd7a:115c:a1e0::1]:4717".parse().ok().unwrap_or_else(|| unreachable!());
        let lan_v6: SocketAddr = "[fe80::1]:4717".parse().ok().unwrap_or_else(|| unreachable!());
        assert_eq!(
            order_candidates(&[tailscale, tailscale_v6, lan, lan_v6]),
            vec![lan, lan_v6, tailscale, tailscale_v6]
        );
    }
}
