//! Internal dialing seam, tailnet/TCP connection routing, and TOFU key policy.

use crate::{CoreError, Host, conn};
use rz_common::{NewKeyPolicy, Socket};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DIAL_TIMEOUT: Duration = Duration::from_secs(10);

/// Internal seam for opening a byte stream to a host and deciding its TOFU
/// key policy. Production code uses [`DefaultDialer`]; tests can inject a fake
/// dialer via `Core::new_with_dialer`.
pub(crate) trait Dialer: Send + Sync {
    fn dial(&self, host: &Host, port: u16) -> Result<(Socket, NewKeyPolicy), CoreError>;
}

/// Production dialer: uses the embedded Tailscale node when `host.tailnet` is
/// set and the node is running, otherwise connects directly over TCP.
pub(crate) struct DefaultDialer {
    tailnet: Arc<Mutex<Option<Arc<rz_net::Node>>>>,
}

impl DefaultDialer {
    pub(crate) fn new(tailnet: Arc<Mutex<Option<Arc<rz_net::Node>>>>) -> Self {
        Self { tailnet }
    }
}

impl Dialer for DefaultDialer {
    fn dial(&self, host: &Host, port: u16) -> Result<(Socket, NewKeyPolicy), CoreError> {
        let addr = format!("{}:{}", host.address, port);
        if host.tailnet {
            let node = self.tailnet.lock().unwrap().clone();
            if let Some(node) = node {
                let running = node
                    .status()
                    .ok()
                    .and_then(|st| st["BackendState"].as_str().map(String::from))
                    .as_deref()
                    == Some("Running");
                if running {
                    // libtailscale's dial has no time limit of its own: give it the direct path's.
                    let a = addr.clone();
                    let s = rz_common::with_timeout(DIAL_TIMEOUT, move || {
                        node.dial(&a).map_err(std::io::Error::other)
                    })
                    .map_err(|e| conn(format!("{addr} via Tailscale: {e}")))?;
                    return Ok((Socket::Unix(s), NewKeyPolicy::PinSilently));
                }
            }
        }
        let s = Socket::connect_tcp(&addr, DIAL_TIMEOUT).map_err(|e| conn(format!("{addr}: {e}")))?;
        Ok((s, new_key_policy(host)))
    }
}

/// Connects through the Tailscale app, for TailRemote: its picture comes over UDP,
/// which the embedded node can't carry. Refuses a connection that leaves the
/// tailnet, whatever the host's record says, because the access code crosses it in
/// plain HTTP.
pub(crate) fn dial_through_tailscale_app(dialer: &dyn Dialer, host: &Host, port: u16) -> Result<Socket, CoreError> {
    let (socket, _) = dialer.dial(&Host { tailnet: false, ..host.clone() }, port)?;
    if let Socket::Tcp(s) = &socket
        && let (Ok(local), Ok(peer)) = (s.local_addr(), s.peer_addr())
        && runs_over_tailscale(local.ip(), peer.ip(), &interface_addresses())
    {
        return Ok(socket);
    }
    Err(conn("TailRemote works only over Tailscale: connect the Tailscale app on this device, and use the machine's tailnet name or address"))
}

/// Whether a connection from `local` to `peer` goes out through Tailscale's own
/// network interface, given every interface's name and addresses. The IPv4 range
/// alone doesn't tell: network operators and other VPNs use it too. The IPv6 prefix
/// is Tailscale's own, and its interface always has an address from it.
fn runs_over_tailscale(local: IpAddr, peer: IpAddr, interfaces: &[(String, IpAddr)]) -> bool {
    let tailscale_address = |a: IpAddr| is_cgnat_tailscale(&a.to_string());
    let Some((ours, _)) = interfaces.iter().find(|(_, a)| *a == local) else { return false };
    tailscale_address(local)
        && tailscale_address(peer)
        && interfaces.iter().any(|(name, a)| name == ours && a.is_ipv6() && tailscale_address(*a))
}

fn interface_addresses() -> Vec<(String, IpAddr)> {
    let Ok(all) = nix::ifaddrs::getifaddrs() else { return vec![] };
    all.filter_map(|i| {
        let a = i.address?;
        let ip = a.as_sockaddr_in().map(|a| a.ip().into()).or_else(|| a.as_sockaddr_in6().map(|a| a.ip().into()))?;
        Some((i.interface_name, ip))
    })
    .collect()
}

/// Decides whether a never-seen-before host key or TLS certificate for `host`
/// should be pinned silently (Tailscale/WireGuard already authenticates the
/// peer) or require explicit user confirmation (`AskFirst`).
pub(crate) fn new_key_policy(host: &Host) -> NewKeyPolicy {
    let via_tailscale =
        host.tailnet || host.address.ends_with(".ts.net") || is_cgnat_tailscale(&host.address);
    if via_tailscale { NewKeyPolicy::PinSilently } else { NewKeyPolicy::AskFirst }
}

fn is_cgnat_tailscale(a: &str) -> bool {
    match a.parse::<std::net::Ipv4Addr>() {
        Ok(ip) => {
            let o = ip.octets();
            o[0] == 100 && (64..128).contains(&o[1])
        }
        Err(_) => a.starts_with("fd7a:115c:a1e0:"),
    }
}

pub(crate) fn device_name() -> String {
    let n = std::process::Command::new("hostname")
        .arg("-s")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    match n {
        Some(n) if !n.is_empty() && n != "localhost" => format!("remote-zen-{n}"),
        _ => "remote-zen".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DesktopKind;
    use std::net::TcpListener;

    fn host_with(address: &str, tailnet: bool) -> Host {
        Host {
            id: "h1".into(),
            name: "test".into(),
            address: address.into(),
            tailnet,
            ssh_enabled: true,
            ssh_port: 22,
            ssh_user: "alice".into(),
            desktop: DesktopKind::Vnc,
            desktop_port: 5900,
            desktop_user: String::new(),
        }
    }

    #[test]
    fn new_key_policy_pins_silently_for_tailscale_targets() {
        let cases = [
            ("tailnet flag with lan ip", host_with("192.168.1.20", true)),
            ("tailnet flag with bare hostname", host_with("mac-studio", true)),
            ("magicdns .ts.net without flag", host_with("mac.tail1234.ts.net", false)),
            ("cgnat lower bound 100.64.0.0", host_with("100.64.0.0", false)),
            ("cgnat typical tailscale ipv4", host_with("100.100.100.100", false)),
            ("cgnat upper bound 100.127.255.255", host_with("100.127.255.255", false)),
            ("tailscale ipv6 prefix", host_with("fd7a:115c:a1e0::1", false)),
            ("tailscale ipv6 full address", host_with("fd7a:115c:a1e0:ab12:4843:cd96:624c:1", false)),
        ];

        for (label, host) in cases {
            assert_eq!(new_key_policy(&host), NewKeyPolicy::PinSilently, "case: {label}");
        }
    }

    #[test]
    fn new_key_policy_asks_first_for_lan_and_public_targets() {
        let cases = [
            ("private lan 192.168.x.x", host_with("192.168.1.50", false)),
            ("private lan 10.x.x.x", host_with("10.0.0.5", false)),
            ("loopback ipv4", host_with("127.0.0.1", false)),
            ("public ipv4", host_with("1.1.1.1", false)),
            ("just below cgnat 100.63.255.255", host_with("100.63.255.255", false)),
            ("just above cgnat 100.128.0.0", host_with("100.128.0.0", false)),
            ("public hostname", host_with("server.example.com", false)),
            ("local mdns hostname", host_with("mac.local", false)),
            ("non-tailscale ipv6", host_with("fe80::1", false)),
            ("other ula ipv6", host_with("fd00::1", false)),
        ];

        for (label, host) in cases {
            assert_eq!(new_key_policy(&host), NewKeyPolicy::AskFirst, "case: {label}");
        }
    }

    #[test]
    fn a_connection_runs_over_tailscale_only_through_its_own_interface() {
        let ip = |a: &str| a.parse::<IpAddr>().unwrap();
        let on = |list: &[(&str, &str)]| list.iter().map(|(n, a)| (n.to_string(), ip(a))).collect::<Vec<_>>();
        let tailscale = [("utun4", "100.101.102.103"), ("utun4", "fd7a:115c:a1e0::1"), ("en0", "192.168.1.20")];
        // Network operators and other VPNs number their customers from the same IPv4 range.
        let operator = [("pdp_ip0", "100.70.1.2"), ("pdp_ip0", "2001:db8::2"), ("en0", "192.168.1.20")];
        let both = [&tailscale[..], &operator[..]].concat();

        assert!(runs_over_tailscale(ip("100.101.102.103"), ip("100.100.1.1"), &on(&tailscale)));
        assert!(runs_over_tailscale(ip("fd7a:115c:a1e0::1"), ip("fd7a:115c:a1e0::2"), &on(&tailscale)));
        assert!(runs_over_tailscale(ip("100.101.102.103"), ip("100.100.1.1"), &on(&both)));

        assert!(!runs_over_tailscale(ip("100.70.1.2"), ip("100.100.1.1"), &on(&operator)), "Tailscale is off");
        assert!(!runs_over_tailscale(ip("100.70.1.2"), ip("100.100.1.1"), &on(&both)), "past Tailscale's interface");
        assert!(!runs_over_tailscale(ip("192.168.1.20"), ip("100.100.1.1"), &on(&tailscale)), "from the local network");
        assert!(!runs_over_tailscale(ip("100.101.102.103"), ip("1.1.1.1"), &on(&tailscale)), "to the internet");
        assert!(!runs_over_tailscale(ip("100.101.102.103"), ip("100.100.1.1"), &[]), "unknown interfaces");
    }

    #[test]
    fn interface_addresses_include_loopback() {
        assert!(interface_addresses().iter().any(|(_, a)| *a == IpAddr::from([127, 0, 0, 1])));
    }

    #[test]
    fn default_dialer_connects_over_tcp_and_applies_policy() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let dialer = DefaultDialer::new(Arc::new(Mutex::new(None)));

        let lan_host = host_with("127.0.0.1", false);
        let (socket, policy) = dialer.dial(&lan_host, port).unwrap();
        assert!(matches!(socket, Socket::Tcp(_)));
        assert_eq!(policy, NewKeyPolicy::AskFirst);
        let _ = listener.accept().unwrap();

        // With `tailnet: true` and no running embedded node, DefaultDialer falls
        // back to direct TCP (e.g. system Tailscale app) and still pins silently.
        let tailnet_host = host_with("127.0.0.1", true);
        let (socket, policy) = dialer.dial(&tailnet_host, port).unwrap();
        assert!(matches!(socket, Socket::Tcp(_)));
        assert_eq!(policy, NewKeyPolicy::PinSilently);
        let _ = listener.accept().unwrap();
    }
}
