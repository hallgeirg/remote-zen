//! The Linux daemon owns the Tailscale identity. Read its device list
//! as the desktop user, without creating a second node or saving any state.
use serde_json::Value;
use std::io::BufReader;
use std::net::IpAddr;
use std::process::{Command, Stdio};

pub struct Device {
    pub id: String,
    pub name: String,
    pub address: String,
    pub ip: String,
    pub os: String,
    pub online: bool,
    pub computer: bool,
}

impl Device {
    pub fn matches(&self, query: &str) -> bool {
        [&self.name, &self.address, &self.ip, &self.os]
            .iter()
            .any(|s| s.to_lowercase().contains(query))
    }
}

pub enum Network {
    Running {
        local: String,
        online: bool,
        devices: Vec<Device>,
    },
    NeedsLogin,
    Stopped,
    Unavailable(&'static str),
}

fn field<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("").trim()
}

fn device(peer: &Value, me: &Value, suffix: &str, magic_dns: bool) -> Option<Device> {
    if !field(me, "ID").is_empty() && field(peer, "ID") == field(me, "ID") {
        return None;
    }
    // Never use an untrusted display name as a connection address.
    let ip = peer["TailscaleIPs"]
        .as_array()?
        .iter()
        .filter_map(|v| v.as_str()?.parse::<IpAddr>().ok())
        .min_by_key(IpAddr::is_ipv6)?
        .to_string();
    let dns = field(peer, "DNSName")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let (short, domain) = dns.split_once('.').unwrap_or(("", ""));
    let valid_dns = !short.is_empty()
        && !domain.is_empty()
        && dns.split('.').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    let name = if valid_dns {
        short
    } else {
        field(peer, "HostName")
    };
    let os = field(peer, "OS");
    // Tagged computers can have a different UserID. Match the complete DNS
    // suffix so that machines shared from another tailnet stay under All.
    let owner = me["UserID"].as_u64().filter(|id| *id != 0);
    let local = (owner.is_some() && owner == peer["UserID"].as_u64())
        || (valid_dns && !suffix.is_empty() && domain.eq_ignore_ascii_case(suffix));
    let computer = local
        && !matches!(
            os.to_ascii_lowercase().as_str(),
            "android" | "ios" | "ipados" | "tvos"
        )
        && name != "remote-zen"
        && !name.starts_with("remote-zen-");
    Some(Device {
        id: field(peer, "ID").to_owned(),
        name: if name.is_empty() {
            ip.clone()
        } else {
            name.to_owned()
        },
        address: if valid_dns && magic_dns {
            dns
        } else {
            ip.clone()
        },
        ip,
        os: match os {
            "linux" => "Linux",
            "windows" => "Windows",
            "android" => "Android",
            other => other,
        }
        .to_owned(),
        online: peer["Online"].as_bool().unwrap_or(false),
        computer,
    })
}

fn parse_status(status: &Value) -> Network {
    match field(status, "BackendState") {
        "NeedsLogin" => Network::NeedsLogin,
        "Stopped" => Network::Stopped,
        "NeedsMachineAuth" => {
            Network::Unavailable("A Tailscale administrator needs to approve this computer.")
        }
        "Starting" => {
            Network::Unavailable("Tailscale is starting. The list will refresh automatically.")
        }
        "Running" => {
            let me = &status["Self"];
            let net = &status["CurrentTailnet"];
            let suffix = status["MagicDNSSuffix"]
                .as_str()
                .unwrap_or_else(|| field(net, "MagicDNSSuffix"))
                .trim_end_matches('.');
            let magic_dns = net["MagicDNSEnabled"].as_bool().unwrap_or(false);
            let mut devices: Vec<_> = status["Peer"]
                .as_object()
                .into_iter()
                .flat_map(|p| p.values())
                .filter_map(|p| device(p, me, suffix, magic_dns))
                .collect();
            devices.sort_by_cached_key(|d| (!d.online, d.name.to_lowercase(), d.ip.clone()));
            Network::Running {
                local: field(me, "HostName").to_owned(),
                online: me["Online"].as_bool().unwrap_or(true),
                devices,
            }
        }
        _ => Network::Unavailable(
            "Could not read Tailscale status. Check the local tailscaled service.",
        ),
    }
}

fn command(limit: &str) -> Command {
    let mut c = Command::new("timeout");
    c.args(["-k", "1s", limit, "tailscale"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    c
}

pub fn status() -> Network {
    // Some CLI versions can return nonzero with a useful NeedsLogin status.
    let Ok(out) = command("6s").args(["status", "--json"]).output() else {
        return Network::Unavailable("Tailscale needs the Linux coreutils timeout command.");
    };
    match out.status.code() {
        Some(126 | 127) => {
            Network::Unavailable("Install the Tailscale CLI and start tailscaled, then refresh.")
        }
        Some(124 | 137) => {
            Network::Unavailable("Tailscale took too long to respond. Try refreshing.")
        }
        _ => match serde_json::from_slice(&out.stdout) {
            Ok(v) => parse_status(&v),
            Err(_) => Network::Unavailable(
                "Cannot reach Tailscale. Check that tailscaled is running and refresh.",
            ),
        },
    }
}

fn login_url(url: &str) -> bool {
    url.strip_prefix("https://login.tailscale.com/a/")
        .is_some_and(|code| {
            !code.is_empty()
                && code
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        })
}

/// Only after an explicit click. Don't log the CLI output (it may contain
/// a one-time sign-in URL), run sudo, reset preferences or switch accounts.
pub fn bring_up() -> Result<(), &'static str> {
    const FALLBACK: &str =
        "Could not start Tailscale. Run ‘sudo tailscale up’ in a terminal, then refresh here.";
    let mut child = command("130s")
        .args(["up", "--json", "--timeout=2m"])
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| FALLBACK)?;
    let output = BufReader::new(child.stdout.take().unwrap());
    let mut opened = false;
    for item in serde_json::Deserializer::from_reader(output).into_iter::<Value>() {
        let Ok(item) = item else { break };
        let url = field(&item, "AuthURL");
        if !opened && !url.is_empty() {
            if !login_url(url) {
                break;
            }
            let browser = Command::new("xdg-open")
                .arg(url)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            let Ok(mut browser) = browser else { break };
            std::thread::spawn(move || {
                let _ = browser.wait();
            });
            opened = true;
        }
    }
    if child.wait().is_ok_and(|s| s.success()) {
        Ok(())
    } else {
        Err(FALLBACK)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn orders_computers_and_keeps_shared_and_mobile_nodes_searchable() {
        let status = json!({
            "BackendState":"Running", "MagicDNSSuffix":"example.ts.net",
            "CurrentTailnet":{"MagicDNSEnabled":true},
            "Self":{"ID":"here","HostName":"local","UserID":1,"Online":true},
            "Peer":{
                "self":{"ID":"here","UserID":1,"TailscaleIPs":["100.64.0.1"]},
                "mine":{"ID":"machine-A","HostName":"My Mac","DNSName":"mac.example.ts.net.","OS":"macOS","Online":true,
                        "UserID":1,"TailscaleIPs":["fd7a:115c:a1e0::2","100.64.0.2"]},
                "old":{"HostName":"old","UserID":1,"TailscaleIPs":["100.64.0.3"]},
                "tagged":{"DNSName":"lab.example.ts.net.","UserID":2,"Online":true,"TailscaleIPs":["100.64.0.4"]},
                "phone":{"OS":"iOS","UserID":1,"Online":true,"TailscaleIPs":["100.64.0.5"]},
                "app":{"DNSName":"remote-zen-mac.example.ts.net.","UserID":1,"TailscaleIPs":["100.64.0.6"]},
                "shared":{"DNSName":"guest.notexample.ts.net.","UserID":2,"TailscaleIPs":["100.64.0.7"]},
                "invalid":{"HostName":"bad","UserID":1,"TailscaleIPs":["not an address"]}
            }
        });
        let Network::Running {
            local,
            online,
            devices,
        } = parse_status(&status)
        else {
            panic!()
        };
        assert!(online && local == "local");
        assert_eq!(devices.len(), 6);
        let computers: Vec<_> = devices.iter().filter(|d| d.computer).collect();
        assert_eq!(
            computers
                .iter()
                .map(|d| d.name.as_str())
                .collect::<Vec<_>>(),
            ["lab", "mac", "old"]
        );
        assert_eq!(computers[1].id, "machine-A");
        assert!(computers[1].matches("macos") && computers[1].matches("100.64.0.2"));
        assert_eq!(computers[1].address, "mac.example.ts.net");
        assert_eq!(computers[2].address, "100.64.0.3");
    }

    #[test]
    fn falls_back_to_ip_and_never_assumes_unknown_users_are_the_same() {
        let mut p = json!({"DNSName":"foo.example.ts.net.", "TailscaleIPs":["fd7a:115c:a1e0::c"]});
        let d = device(&p, &Value::Null, "", false).unwrap();
        assert_eq!(d.address, "fd7a:115c:a1e0::c");
        assert!(!d.computer);
        p["DNSName"] = json!("example.org:5901");
        assert_eq!(
            device(&p, &Value::Null, "", true).unwrap().address,
            d.address
        );
    }

    #[test]
    fn distinguishes_login_stopped_empty_and_unavailable() {
        for (state, label) in [
            ("NeedsLogin", 0),
            ("Stopped", 1),
            ("Running", 2),
            ("NeedsMachineAuth", 3),
            ("", 3),
        ] {
            let network = parse_status(&json!({"BackendState":state, "Peer":null}));
            assert_eq!(
                match network {
                    Network::NeedsLogin => 0,
                    Network::Stopped => 1,
                    Network::Running { devices, .. } => {
                        assert!(devices.is_empty());
                        2
                    }
                    Network::Unavailable(_) => 3,
                },
                label
            );
        }
    }

    #[test]
    fn only_opens_tailscale_sign_in_links() {
        assert!(login_url("https://login.tailscale.com/a/abc1234"));
        for url in [
            "https://login.tailscale.com.example/a/abc",
            "file:///tmp/login",
            "https://login.tailscale.com/a/",
            "https://login.tailscale.com/a/../../foo",
            "https://login.tailscale.com/a/abc?next=elsewhere",
        ] {
            assert!(!login_url(url));
        }
    }
}
