//! The PC's LAN addresses in the order a phone should try them (CORE-API 11, `join.candidates`): the adapter with the
//! default route first; VPN, Tailscale, Hyper-V, WSL and VirtualBox adapters last, because a phone on the band WiFi
//! cannot reach them.

use std::net::{Ipv4Addr, UdpSocket};

/// One IPv4 address of this PC and the name of its network adapter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adapter {
    pub name: String,
    pub ip: Ipv4Addr,
}

/// Adapter names that are not the band WiFi (lowercase fragments).
const VIRTUAL_NAMES: &[&str] =
    &["vethernet", "hyper-v", "wsl", "virtualbox", "vbox", "vmware", "vpn", "tailscale", "zerotier", "wireguard", "docker", "tap-windows"];

/// True for an address or adapter a phone on the band WiFi cannot reach: Tailscale (100.64.0.0/10), VirtualBox
/// host-only (192.168.56.x), or a VPN / Hyper-V / WSL / VirtualBox / VMware adapter by name.
fn is_virtual(a: &Adapter) -> bool {
    let [o1, o2, o3, _] = a.ip.octets();
    let tailscale = o1 == 100 && (64..=127).contains(&o2);
    let host_only = [o1, o2, o3] == [192, 168, 56];
    let name = a.name.to_ascii_lowercase();
    tailscale || host_only || VIRTUAL_NAMES.iter().any(|v| name.contains(v))
}

/// The addresses of `adapters`, best first: the one on `default_route` (the address the OS uses to reach the
/// internet), then the other real adapters, then the virtual ones; each group keeps the order given. No duplicates.
pub fn order(adapters: &[Adapter], default_route: Option<Ipv4Addr>) -> Vec<String> {
    let rank = |a: &Adapter| match (is_virtual(a), Some(a.ip) == default_route) {
        (false, true) => 0,
        (false, false) => 1,
        (true, _) => 2,
    };
    let mut sorted: Vec<&Adapter> = adapters.iter().collect();
    sorted.sort_by_key(|a| rank(a));
    let mut seen = std::collections::BTreeSet::new();
    sorted.into_iter().filter(|a| seen.insert(a.ip)).map(|a| a.ip.to_string()).collect()
}

/// Every up, non-loopback, non-link-local IPv4 address of this PC.
fn adapters() -> Vec<Adapter> {
    match if_addrs::get_if_addrs() {
        Ok(list) => list
            .into_iter()
            .filter_map(|i| match i.ip() {
                std::net::IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() => {
                    Some(Adapter { name: i.name, ip })
                }
                _ => None,
            })
            .collect(),
        Err(e) => {
            eprintln!("wedgeless: cannot list the network addresses ({e})");
            Vec::new()
        }
    }
}

/// The address the OS would send to the internet from: a UDP socket "connected" to a public address (nothing is
/// sent). `None` with no default route.
fn default_route() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// This PC's LAN addresses now, best first (`join.candidates`).
pub fn candidates() -> Vec<String> {
    order(&adapters(), default_route())
}
