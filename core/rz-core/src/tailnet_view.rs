//! Tailnet peer filtering, local-device recognition, and saved-host matching.
//!
//! `rz-core` owns which tailnet devices are shown, which are hidden (this machine
//! and Apple mobile devices), and which peer corresponds to a saved `Host`. The
//! platform layer only supplies raw interface addresses and host names in
//! [`LocalDevice`].

use crate::{Host, TailnetPeer};

/// Raw identity of the machine running this app, collected by the platform layer.
#[derive(Clone, Debug, Default, PartialEq, Eq, uniffi::Record)]
pub struct LocalDevice {
    /// Numeric IPv4/IPv6 addresses of local network interfaces.
    pub addresses: Vec<String>,
    /// Raw host / computer names (normalised with `slug` inside `rz-core`).
    pub names: Vec<String>,
}

/// Partitioned view of the tailnet's peers after excluding `remote-zen*` nodes.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct TailnetView {
    /// Connectable peers: excludes this machine and Apple mobile devices.
    pub peers: Vec<TailnetPeer>,
    /// This machine's own Tailscale device, if present in the tailnet.
    pub this_device: Option<TailnetPeer>,
    /// Peers kept out of the main lists: this machine plus iPhones, iPads and Apple TVs.
    pub hidden: Vec<TailnetPeer>,
}

/// Whether a saved host points at `peer` (by MagicDNS name, first label, or IP).
#[uniffi::export]
pub fn peer_matches_host(peer: TailnetPeer, host: Host) -> bool {
    peer_matches_host_ref(&peer, &host)
}

pub(crate) fn peer_matches_host_ref(peer: &TailnetPeer, host: &Host) -> bool {
    let addr = host.address.to_lowercase();
    let addr = addr.trim_matches('.');
    if addr.is_empty() {
        return false;
    }
    let dns = peer.dns_name.to_lowercase();
    if addr == dns {
        return true;
    }
    if dns.split('.').find(|s| !s.is_empty()).is_some_and(|first| addr == first) {
        return true;
    }
    peer.ip.as_deref().is_some_and(|ip| addr == ip.to_lowercase())
}

/// An iPhone, iPad or Apple TV: nothing on it can be logged in to remotely.
pub(crate) fn is_apple_mobile(peer: &TailnetPeer) -> bool {
    matches!(peer.os.to_lowercase().as_str(), "ios" | "ipados" | "tvos")
}

/// `"Erling’s MacBook Pro 16\" M1"` → `"erlings-macbook-pro-16-m1"`, as Tailscale does it.
pub(crate) fn slug(s: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in s.to_lowercase().chars() {
        if matches!(ch, '\'' | '’' | '‘' | '"' | '“' | '”') {
            continue;
        }
        if ch.is_ascii_alphanumeric() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            out.push(ch);
            dash = false;
        } else {
            dash = true;
        }
    }
    out
}

fn strip_numeric_suffix(label: &str) -> Option<&str> {
    let (prefix, suffix) = label.rsplit_once('-')?;
    if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
        Some(prefix)
    } else {
        None
    }
}

pub(crate) fn is_this_device(peer: &TailnetPeer, local: &LocalDevice) -> bool {
    if !peer.mine {
        return false;
    }
    if let Some(ip) = peer.ip.as_deref()
        && local
            .addresses
            .iter()
            .filter_map(|a| a.split('%').next())
            .any(|a| !a.is_empty() && a == ip)
    {
        return true;
    }

    let names: Vec<String> = local
        .names
        .iter()
        .map(|n| slug(n))
        .filter(|s| !s.is_empty() && s != "localhost")
        .collect();
    if names.is_empty() {
        return false;
    }

    if names.iter().any(|n| n == &slug(&peer.name)) {
        return true;
    }

    let Some(first_label) = peer.dns_name.split('.').find(|s| !s.is_empty()) else {
        return false;
    };
    let label = slug(first_label);
    if names.iter().any(|n| n == &label) {
        return true;
    }
    // A name clash on the tailnet gets a number appended ("erlings-mac-mini-1").
    if let Some(base) = strip_numeric_suffix(&label) {
        return names.iter().any(|n| n == base);
    }
    false
}

pub(crate) fn build_tailnet_view(peers: Vec<TailnetPeer>, local: &LocalDevice) -> TailnetView {
    let mut visible = Vec::new();
    let mut hidden = Vec::new();
    let mut this_device = None;

    for peer in peers {
        // Remote Zen itself on the person's other devices: nothing to connect to.
        if peer.name.starts_with("remote-zen") {
            continue;
        }
        let is_this = is_this_device(&peer, local);
        if is_this && this_device.is_none() {
            this_device = Some(peer.clone());
        }
        if is_this || is_apple_mobile(&peer) {
            hidden.push(peer);
        } else {
            visible.push(peer);
        }
    }

    TailnetView {
        peers: visible,
        this_device,
        hidden,
    }
}

pub(crate) fn peer_for_host_in_view(view: &TailnetView, host: &Host) -> Option<TailnetPeer> {
    view.peers.iter().find(|p| peer_matches_host_ref(p, host)).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DesktopKind;

    fn make_peer(name: &str, dns_name: &str, os: &str, ip: Option<&str>, mine: bool) -> TailnetPeer {
        TailnetPeer {
            name: name.to_string(),
            dns_name: dns_name.to_string(),
            os: os.to_string(),
            online: true,
            ip: ip.map(String::from),
            mine,
            owner: if mine { "Me".into() } else { "Other".into() },
        }
    }

    fn make_host(address: &str) -> Host {
        Host {
            id: "host-1".into(),
            name: "Saved".into(),
            address: address.into(),
            tailnet: true,
            ssh_enabled: true,
            ssh_port: 22,
            ssh_user: String::new(),
            desktop: DesktopKind::Vnc,
            desktop_port: 5900,
            desktop_user: String::new(),
        }
    }

    #[test]
    fn slug_matches_swift_rules() {
        let cases = [
            ("Erling’s MacBook Pro 16\" M1", "erlings-macbook-pro-16-m1"),
            ("Erling's Mac mini", "erlings-mac-mini"),
            ("‘Quoted’ “Name”", "quoted-name"),
            ("  Leading & Trailing!!  ", "leading-trailing"),
            ("a---b___c   d", "a-b-c-d"),
            ("MacBook Pro (2024)", "macbook-pro-2024"),
            ("localhost", "localhost"),
            ("   '''   ", ""),
            ("Blåbær Mac", "bl-b-r-mac"),
            ("Studio.local", "studio-local"),
        ];
        for (input, expected) in cases {
            assert_eq!(slug(input), expected, "slug({input:?})");
        }
    }

    #[test]
    fn apple_mobile_filter_matches_swift_rules() {
        let cases = [
            ("iOS", true),
            ("ios", true),
            ("iPadOS", true),
            ("ipados", true),
            ("tvOS", true),
            ("tvos", true),
            ("macOS", false),
            ("linux", false),
            ("windows", false),
            ("android", false),
            ("", false),
        ];
        for (os, expected) in cases {
            let p = make_peer("dev", "dev.tail.ts.net", os, Some("100.64.0.1"), true);
            assert_eq!(is_apple_mobile(&p), expected, "is_apple_mobile(os={os:?})");
        }
    }

    #[test]
    fn is_this_device_matches_swift_rules() {
        let cases: Vec<(&str, TailnetPeer, LocalDevice, bool)> = vec![
            (
                "not mine even with matching ip and name",
                make_peer("Erling's Mac", "erlings-mac.tail.ts.net", "macOS", Some("100.64.0.1"), false),
                LocalDevice {
                    addresses: vec!["100.64.0.1".into()],
                    names: vec!["Erling's Mac".into()],
                },
                false,
            ),
            (
                "mine with matching ip and empty names (iOS)",
                make_peer("iphone", "iphone.tail.ts.net", "iOS", Some("100.64.0.2"), true),
                LocalDevice {
                    addresses: vec!["127.0.0.1".into(), "100.64.0.2".into()],
                    names: vec![],
                },
                true,
            ),
            (
                "mine with matching ip carrying zone suffix",
                make_peer("mac", "mac.tail.ts.net", "macOS", Some("fe80::1"), true),
                LocalDevice {
                    addresses: vec!["fe80::1%en0".into()],
                    names: vec![],
                },
                true,
            ),
            (
                "mine with no ip match and empty names",
                make_peer("mac", "mac.tail.ts.net", "macOS", Some("100.64.0.9"), true),
                LocalDevice {
                    addresses: vec!["100.64.0.1".into()],
                    names: vec![],
                },
                false,
            ),
            (
                "mine ignores localhost and blank local names",
                make_peer("localhost", "localhost.tail.ts.net", "macOS", Some("100.64.0.9"), true),
                LocalDevice {
                    addresses: vec![],
                    names: vec!["localhost".into(), "   ".into()],
                },
                false,
            ),
            (
                "mine matches peer name via slug",
                make_peer("Erling’s MacBook Pro", "other.tail.ts.net", "macOS", Some("100.64.0.9"), true),
                LocalDevice {
                    addresses: vec![],
                    names: vec!["Erling's MacBook Pro".into()],
                },
                true,
            ),
            (
                "mine matches MagicDNS first label",
                make_peer("MacBookPro", "erlings-macbook-pro.tail.ts.net", "macOS", Some("100.64.0.9"), true),
                LocalDevice {
                    addresses: vec![],
                    names: vec!["Erling's MacBook Pro".into()],
                },
                true,
            ),
            (
                "mine matches MagicDNS label with -<digits> collision tail",
                make_peer("MacMini", "erlings-mac-mini-1.tail.ts.net", "macOS", Some("100.64.0.9"), true),
                LocalDevice {
                    addresses: vec![],
                    names: vec!["Erling's Mac mini".into()],
                },
                true,
            ),
            (
                "mine matches MagicDNS label with multi-digit collision tail",
                make_peer("MacMini", "erlings-mac-mini-42.tail.ts.net", "macOS", Some("100.64.0.9"), true),
                LocalDevice {
                    addresses: vec![],
                    names: vec!["Erling's Mac mini".into()],
                },
                true,
            ),
            (
                "mine rejects non-numeric suffix",
                make_peer("MacMini", "erlings-mac-mini-1a.tail.ts.net", "macOS", Some("100.64.0.9"), true),
                LocalDevice {
                    addresses: vec![],
                    names: vec!["Erling's Mac mini".into()],
                },
                false,
            ),
            (
                "mine rejects unrelated machine",
                make_peer("studio", "studio.tail.ts.net", "macOS", Some("100.64.0.9"), true),
                LocalDevice {
                    addresses: vec!["100.64.0.1".into()],
                    names: vec!["Erling's Mac mini".into()],
                },
                false,
            ),
            (
                "mine with empty dns_name and non-matching name",
                make_peer("other", "", "macOS", None, true),
                LocalDevice {
                    addresses: vec![],
                    names: vec!["studio".into()],
                },
                false,
            ),
        ];

        for (label, peer, local, expected) in cases {
            assert_eq!(is_this_device(&peer, &local), expected, "case: {label}");
        }
    }

    #[test]
    fn peer_matches_host_matches_swift_rules() {
        let studio = make_peer("Studio", "Studio.Tail1234.ts.net", "macOS", Some("100.64.0.42"), true);
        let ipv6_peer = make_peer("v6", "v6.tail.ts.net", "linux", Some("FD7A:115C:A1E0::1"), true);
        let no_ip_peer = make_peer("noip", "noip.tail.ts.net", "linux", None, true);
        let empty_dns_peer = make_peer("onlyip", "", "linux", Some("100.64.0.77"), true);

        let cases = [
            ("exact MagicDNS lowercase", &studio, "studio.tail1234.ts.net", true),
            ("exact MagicDNS mixed case", &studio, "STUDIO.TAIL1234.TS.NET", true),
            ("MagicDNS with trailing dot", &studio, "studio.tail1234.ts.net.", true),
            ("short name with leading and trailing dots", &studio, ".Studio.", true),
            ("short name (first label)", &studio, "studio", true),
            ("short name uppercase", &studio, "STUDIO", true),
            ("IPv4 match", &studio, "100.64.0.42", true),
            ("IPv6 case-insensitive match", &ipv6_peer, "fd7a:115c:a1e0::1", true),
            ("empty host address", &studio, "", false),
            ("dots-only host address", &studio, "...", false),
            ("partial prefix does not match", &studio, "stud", false),
            ("different host does not match", &studio, "workstation.tail1234.ts.net", false),
            ("missing peer ip does not match ip address", &no_ip_peer, "100.64.0.42", false),
            ("empty dns still matches by ip", &empty_dns_peer, "100.64.0.77", true),
            ("empty dns does not match hostname", &empty_dns_peer, "onlyip", false),
        ];

        for (label, peer, address, expected) in cases {
            assert_eq!(
                peer_matches_host(peer.clone(), make_host(address)),
                expected,
                "case: {label}"
            );
        }
    }

    #[test]
    fn build_tailnet_view_partitions_and_peer_for_host_searches_visible_peers() {
        let local = LocalDevice {
            addresses: vec!["100.64.0.10".into()],
            names: vec!["Erling's MacBook Pro".into()],
        };
        let rz_self = make_peer("remote-zen-mac", "remote-zen-mac.tail.ts.net", "macOS", Some("100.64.0.1"), true);
        let this_mac = make_peer("MacBookPro", "erlings-macbook-pro-1.tail.ts.net", "macOS", Some("100.64.0.10"), true);
        let iphone = make_peer("iPhone", "iphone.tail.ts.net", "iOS", Some("100.64.0.11"), true);
        let ipad = make_peer("iPad", "ipad.tail.ts.net", "iPadOS", Some("100.64.0.12"), true);
        let appletv = make_peer("Living Room", "apple-tv.tail.ts.net", "tvOS", Some("100.64.0.13"), true);
        let linux_box = make_peer("devbox", "devbox.tail.ts.net", "linux", Some("100.64.0.20"), true);
        let shared_mac = make_peer("friend-mac", "friend-mac.tail.ts.net", "macOS", Some("100.64.0.30"), false);

        let view = build_tailnet_view(
            vec![
                rz_self,
                this_mac.clone(),
                iphone.clone(),
                ipad.clone(),
                appletv.clone(),
                linux_box.clone(),
                shared_mac.clone(),
            ],
            &local,
        );

        assert_eq!(view.this_device, Some(this_mac.clone()));
        assert_eq!(view.hidden, vec![this_mac, iphone, ipad, appletv]);
        assert_eq!(view.peers, vec![linux_box.clone(), shared_mac.clone()]);

        // peer_for_host matches visible peers via MagicDNS, short name, and IP.
        assert_eq!(peer_for_host_in_view(&view, &make_host("devbox.tail.ts.net")), Some(linux_box.clone()));
        assert_eq!(peer_for_host_in_view(&view, &make_host("devbox")), Some(linux_box.clone()));
        assert_eq!(peer_for_host_in_view(&view, &make_host("100.64.0.20")), Some(linux_box));
        assert_eq!(peer_for_host_in_view(&view, &make_host("friend-mac")), Some(shared_mac));

        // Hidden devices (this_device and Apple mobiles) are not returned by peer_for_host.
        assert_eq!(peer_for_host_in_view(&view, &make_host("100.64.0.10")), None);
        assert_eq!(peer_for_host_in_view(&view, &make_host("iphone")), None);
    }
}
