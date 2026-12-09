//! The order phones are offered the PC's addresses in (CORE-API 11, `join.candidates`).
use std::net::Ipv4Addr;
use wl_server::network::{order, Adapter};

fn adapter(name: &str, ip: [u8; 4]) -> Adapter {
    Adapter { name: name.into(), ip: Ipv4Addr::from(ip) }
}

#[test]
fn the_default_route_adapter_comes_first_and_vpn_and_virtual_adapters_last() {
    // A PC with Tailscale and Hyper-V listed before the band WiFi.
    let adapters = vec![
        adapter("Tailscale", [100, 64, 0, 2]),
        adapter("vEthernet (Default Switch)", [172, 20, 0, 1]),
        adapter("VirtualBox Host-Only Network", [192, 168, 56, 1]),
        adapter("Ethernet", [192, 168, 1, 20]),
        adapter("Wi-Fi", [10, 0, 0, 8]),
    ];
    let wifi = Ipv4Addr::new(10, 0, 0, 8);
    assert_eq!(order(&adapters, Some(wifi)), ["10.0.0.8", "192.168.1.20", "100.64.0.2", "172.20.0.1", "192.168.56.1"]);
    // With no default route the real adapters keep their order and the virtual ones are still last.
    assert_eq!(order(&adapters, None)[..2], ["192.168.1.20", "10.0.0.8"]);
    // Tailscale (100.64.0.0/10) and host-only 192.168.56.x are virtual by address even under another name.
    let odd = vec![adapter("Ethernet 3", [100, 64, 0, 5]), adapter("Ethernet 4", [192, 168, 56, 9]), adapter("Wi-Fi", [10, 0, 0, 8])];
    assert_eq!(order(&odd, Some(Ipv4Addr::new(100, 64, 0, 5))), ["10.0.0.8", "100.64.0.5", "192.168.56.9"], "a VPN default route does not win");
    // 100.128.x.x is outside 100.64.0.0/10.
    assert_eq!(order(&[adapter("Ethernet", [100, 128, 0, 1])], None), ["100.128.0.1"]);
    // A host listed on two adapters shows once.
    assert_eq!(order(&[adapter("A", [10, 0, 0, 8]), adapter("B", [10, 0, 0, 8])], None), ["10.0.0.8"]);
}
