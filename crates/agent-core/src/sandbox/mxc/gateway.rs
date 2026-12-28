//! A private-network target for the network check: this computer's default gateway, if it
//! takes a connection from here.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::time::Duration;

use windows::Win32::Foundation::NO_ERROR;
use windows::Win32::NetworkManagement::IpHelper::{GetBestRoute, MIB_IPFORWARDROW};

use crate::sandbox::network::{address_kind, AddressKind};

/// Where routers serve their admin page. Only one port is tried.
const PORT: u16 = 80;
/// A gateway is one hop away.
const TIMEOUT: Duration = Duration::from_secs(1);
/// `MIB_IPROUTE_TYPE_INDIRECT`: a route through a gateway, not straight to the destination.
const INDIRECT: u32 = 4;

/// The default gateway's address and port, shown reachable by one connection from this
/// process that sends no data. `Err` says why there is none: a sandboxed command that can't
/// reach such a target proves nothing.
pub(super) fn target() -> Result<SocketAddrV4, String> {
    reachable(default_gateway().ok_or("this computer has no default gateway")?)
}

fn reachable(gateway: Ipv4Addr) -> Result<SocketAddrV4, String> {
    if address_kind(IpAddr::V4(gateway)) != AddressKind::Private {
        return Err("the default gateway isn't on a private network".into());
    }
    let target = SocketAddrV4::new(gateway, PORT);
    TcpStream::connect_timeout(&SocketAddr::V4(target), TIMEOUT)
        .map(|_| target)
        .map_err(|e| format!("the default gateway doesn't take connections on port {PORT} ({e})"))
}

/// The next hop towards the internet. Only the routing table is read; nothing is sent.
fn default_gateway() -> Option<Ipv4Addr> {
    let internet = u32::from_ne_bytes([1, 1, 1, 1]);
    let mut route = MIB_IPFORWARDROW::default();
    // SAFETY: `route` is a valid row for the call to fill in.
    if unsafe { GetBestRoute(internet, None, &mut route) } != NO_ERROR.0 {
        return None;
    }
    // SAFETY: every view of the union is a 32-bit integer.
    let kind = unsafe { route.Anonymous1.dwForwardType };
    // Addresses are in network order.
    (kind == INDIRECT).then(|| Ipv4Addr::from(route.dwForwardNextHop.to_ne_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Refused before anything is connected to.
    #[test]
    fn only_a_private_gateway_is_a_target() {
        for gateway in [
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::new(169, 254, 0, 1),
            Ipv4Addr::new(1, 1, 1, 1),
        ] {
            let e = reachable(gateway).unwrap_err();
            assert!(e.contains("private network"), "{gateway}: {e}");
        }
    }

    /// Whatever this host's network is, the routing table is read without trouble.
    #[test]
    fn a_default_gateway_is_an_address() {
        if let Some(gateway) = default_gateway() {
            assert!(
                !gateway.is_unspecified() && !gateway.is_loopback(),
                "{gateway}"
            );
        }
    }
}
