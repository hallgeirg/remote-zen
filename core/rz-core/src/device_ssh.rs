//! Optional local setup for the privately provisioned iOS app. Public metadata
//! stays in the app container. A terminal can use a key, never create one.
use super::{Core, CoreError, Host, conn, tailnet_terminal::target};
use rz_ssh::DeviceKey;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

#[derive(uniffi::Record)]
pub struct TerminalAccount {
    pub user: String,
    pub node_id: String,
    pub device_key: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Setup {
    version: u8,
    request_id: String,
    client_node: String,
    accounts: Vec<Account>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Account {
    host_id: String,
    dns: String,
    node_id: String,
    user: String,
    access: Access,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum Access {
    Tailscale,
    DeviceKey { server_key: String },
}

#[derive(Serialize)]
struct Reply<'a> {
    version: u8,
    request_id: &'a str,
    client_node: &'a str,
    public_keys: BTreeMap<&'a str, String>,
}

fn invalid() -> CoreError {
    conn("Check the SSH setup for this device and account.")
}

fn locked() -> CoreError {
    conn("SSH key unavailable. Unlock this device or check the local key setup.")
}

fn label(s: &str) -> bool {
    (1..=255).contains(&s.len())
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub(super) fn load(dir: &Path) -> Result<Option<Setup>, CoreError> {
    if !cfg!(target_os = "ios") {
        return Ok(None);
    }
    let path = dir.join("ssh-v1/accounts.json");
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(m) if m.is_file() && m.len() <= 64 * 1024 => {}
        _ => return Err(invalid()),
    }
    Setup::parse(&std::fs::read(path).map_err(|_| invalid())?).map(Some)
}

impl Setup {
    fn parse(bytes: &[u8]) -> Result<Self, CoreError> {
        let setup: Self = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        if setup.version != 1
            || uuid::Uuid::parse_str(&setup.request_id).is_err()
            || !label(&setup.client_node)
            || !(1..=32).contains(&setup.accounts.len())
        {
            return Err(invalid());
        }
        let mut ids = HashSet::new();
        let mut nodes = HashSet::new();
        let mut names = HashSet::new();
        for a in &setup.accounts {
            if ![&a.host_id, &a.node_id, &a.dns, &a.user]
                .iter()
                .all(|s| label(s))
                || !a.dns.contains('.')
                || a.dns.ends_with('.')
                || a.node_id == setup.client_node
                || !ids.insert(&a.host_id)
                || !nodes.insert(&a.node_id)
                || !names.insert(a.dns.to_ascii_lowercase())
                || matches!(&a.access, Access::DeviceKey { server_key } if !rz_ssh::valid_device_host_key(server_key))
            {
                return Err(invalid());
            }
        }
        Ok(setup)
    }

    fn account(&self, host: &Host) -> Result<Option<&Account>, CoreError> {
        let Some(a) = self.accounts.iter().find(|a| a.host_id == host.id) else {
            return Ok(None);
        };
        if !host.tailnet
            || !host.ssh_enabled
            || host.ssh_port != 22
            || !host.address.eq_ignore_ascii_case(&a.dns)
            || !(host.ssh_user.is_empty() || host.ssh_user == a.user)
        {
            return Err(invalid());
        }
        Ok(Some(a))
    }

    fn client(&self, node: &rz_net::Node) -> Result<(), CoreError> {
        let status = node.status().map_err(|_| invalid())?;
        self.check_client(&status)
    }

    fn check_client(&self, status: &serde_json::Value) -> Result<(), CoreError> {
        if status["BackendState"] != "Running" || status["Self"]["ID"] != self.client_node {
            return Err(invalid());
        }
        Ok(())
    }

    /// Bind the Keychain entry to the source, saved host, verified destination,
    /// account and public server key. Renewing a request does not rotate a key.
    fn scope(&self, a: &Account, server_key: &str) -> String {
        rz_common::fingerprint(
            format!(
                "ssh-v1|{}|{}|{}|{}|22|{}|{}",
                self.client_node,
                a.host_id,
                a.dns.to_ascii_lowercase(),
                a.node_id,
                a.user,
                server_key
            )
            .as_bytes(),
        )
    }

    fn prepare(
        &self,
        request: &str,
        hosts: &[Host],
        peers: &[rz_net::Peer],
        create: impl Fn(&str) -> Result<DeviceKey, CoreError>,
    ) -> Result<Reply<'_>, CoreError> {
        if request != self.request_id {
            return Err(invalid());
        }
        // Validate the entire request before touching the Keychain.
        for a in &self.accounts {
            let mut matches = hosts.iter().filter(|h| h.id == a.host_id);
            let mut h = matches.next().ok_or_else(invalid)?.clone();
            if matches.next().is_some() || self.account(&h)?.is_none() {
                return Err(invalid());
            }
            h.ssh_user = a.user.clone();
            let peer = target(peers, &h, &a.node_id)?;
            if peer.ssh_host_keys.is_empty() != matches!(a.access, Access::DeviceKey { .. }) {
                return Err(invalid());
            }
        }
        let mut public_keys = BTreeMap::new();
        for a in &self.accounts {
            if let Access::DeviceKey { server_key } = &a.access {
                let key = create(&self.scope(a, server_key))?;
                public_keys.insert(a.host_id.as_str(), key.public().map_err(|_| locked())?);
            }
        }
        Ok(Reply {
            version: 1,
            request_id: &self.request_id,
            client_node: &self.client_node,
            public_keys,
        })
    }

    /// The live peer is checked again on every connection, even after setup.
    pub(super) fn auth(
        &self,
        node: &rz_net::Node,
        host: &Host,
        peer: &rz_net::Peer,
    ) -> Result<Option<rz_ssh::SshAuth>, CoreError> {
        let Some(a) = self.account(host)? else {
            return Ok(None);
        };
        self.client(node)?;
        if a.node_id != peer.node_id || a.user != host.ssh_user {
            return Err(invalid());
        }
        match &a.access {
            Access::DeviceKey { server_key } if peer.ssh_host_keys.is_empty() => {
                let key = keychain(&self.scope(a, server_key), false)?;
                Ok(Some(rz_ssh::SshAuth::DeviceKey {
                    key,
                    host_keys: vec![server_key.clone()],
                }))
            }
            Access::Tailscale if !peer.ssh_host_keys.is_empty() => Ok(None),
            _ => Err(invalid()),
        }
    }
}

impl Core {
    pub(super) fn ssh_setup(&self) -> Result<Option<&Setup>, CoreError> {
        self.device_ssh
            .as_ref()
            .map(Option::as_ref)
            .map_err(|_| invalid())
    }
}

#[uniffi::export]
impl Core {
    /// Display only. Never reads a password or a signing key.
    pub fn terminal_account(&self, host: Host) -> Result<Option<TerminalAccount>, CoreError> {
        let Some(setup) = self.ssh_setup()? else {
            return Ok(None);
        };
        Ok(setup.account(&host)?.map(|a| TerminalAccount {
            user: a.user.clone(),
            node_id: a.node_id.clone(),
            device_key: matches!(a.access, Access::DeviceKey { .. }),
        }))
    }

    /// A paired developer device places a one-time, matching request in the
    /// private app container. No input is accepted via the network or clipboard.
    pub fn prepare_device_ssh(&self) -> Result<(), CoreError> {
        let Some(setup) = self.ssh_setup()? else {
            return Ok(());
        };
        let root = self.dir.join("ssh-v1");
        let marker = root.join("enroll");
        if !marker.try_exists().map_err(|_| invalid())? {
            return Ok(());
        }
        let node = self.tailnet.lock().unwrap().clone().ok_or_else(invalid)?;
        setup.client(&node)?;
        let peers = node.peers().map_err(|_| invalid())?;
        let request = std::fs::read_to_string(&marker).map_err(|_| invalid())?;
        let reply = setup.prepare(request.trim(), &self.hosts(), &peers, |id| {
            keychain(id, true)
        })?;
        let bytes = serde_json::to_vec(&reply).map_err(|_| invalid())?;
        let tmp = root.join(format!("public-{}.tmp", uuid::Uuid::new_v4()));
        std::fs::write(&tmp, bytes).map_err(|_| invalid())?;
        std::fs::rename(tmp, root.join("public.json")).map_err(|_| invalid())?;
        std::fs::remove_file(marker).map_err(|_| invalid())?;
        Ok(())
    }
}

#[cfg(target_os = "ios")]
fn keychain(id: &str, create: bool) -> Result<DeviceKey, CoreError> {
    use security_framework::{
        access_control::{ProtectionMode, SecAccessControl},
        passwords::{PasswordOptions, get_generic_password, set_generic_password_options},
        random::SecRandom,
    };
    use zeroize::Zeroizing;

    const SERVICE: &str = "app.remotezen.ssh.device.v1";
    const NOT_FOUND: i32 = -25300;
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = SERIAL.lock().map_err(|_| locked())?;
    let bytes = match get_generic_password(SERVICE, id) {
        Ok(data) => Zeroizing::new(data),
        Err(e) if create && e.code() == NOT_FOUND => {
            let mut seed = Zeroizing::new([0_u8; 32]);
            SecRandom::default()
                .copy_bytes(&mut seed[..])
                .map_err(|_| locked())?;
            let mut options = PasswordOptions::new_generic_password(SERVICE, id);
            let protection = SecAccessControl::create_with_protection(
                Some(ProtectionMode::AccessibleWhenUnlockedThisDeviceOnly),
                0,
            )
            .map_err(|_| locked())?;
            options.set_access_control(protection);
            set_generic_password_options(&seed[..], options).map_err(|_| locked())?;
            Zeroizing::new(get_generic_password(SERVICE, id).map_err(|_| locked())?)
        }
        Err(_) => return Err(locked()),
    };
    Ok(DeviceKey::from_seed(
        bytes.as_slice().try_into().map_err(|_| locked())?,
    ))
}

#[cfg(not(target_os = "ios"))]
fn keychain(_: &str, _: bool) -> Result<DeviceKey, CoreError> {
    Err(locked())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const REQUEST: &str = "07660c03-8ba2-43b4-b1d1-d45a5044ad06";

    fn public(n: u8) -> String {
        DeviceKey::from_seed(&[n; 32]).public().unwrap()
    }

    fn profile() -> serde_json::Value {
        json!({
            "version": 1, "request_id": REQUEST, "client_node": "client",
            "accounts": [
                {"host_id":"one", "node_id":"n1", "dns":"one.example.invalid", "user":"someone",
                    "access": {"kind":"device-key", "server_key":public(10)}},
                {"host_id":"two", "node_id":"n2", "dns":"two.example.invalid", "user":"someone_else",
                    "access":{"kind":"tailscale"}}
            ]
        })
    }

    fn hosts() -> Vec<Host> {
        ["one", "two"]
            .map(|name| Host {
                id: name.into(),
                name: name.into(),
                address: format!("{name}.example.invalid"),
                tailnet: true,
                ssh_enabled: true,
                ssh_port: 22,
                ssh_user: String::new(),
                desktop: crate::DesktopKind::Vnc,
                desktop_port: 5900,
                desktop_user: "different".into(),
            })
            .to_vec()
    }

    fn peers() -> Vec<rz_net::Peer> {
        hosts()
            .into_iter()
            .enumerate()
            .map(|(i, h)| rz_net::Peer {
                node_id: format!("n{}", i + 1),
                dns: h.address,
                name: h.name,
                mine: true,
                ips: vec![],
                os: String::new(),
                owner: String::new(),
                online: true,
                ssh_host_keys: if i == 0 { vec![] } else { vec![public(11)] },
            })
            .collect()
    }

    #[test]
    fn only_public_device_keys_are_returned_and_account_scopes_are_distinct() {
        let s = Setup::parse(profile().to_string().as_bytes()).unwrap();
        let first = &s.accounts[0];
        let scope = s.scope(first, &public(10));
        assert_ne!(s.scope(first, &public(11)), scope);
        assert_ne!(s.scope(&s.accounts[1], &public(10)), scope);
        let reply = s
            .prepare(REQUEST, &hosts(), &peers(), |id| {
                assert_eq!(id, scope);
                Ok(DeviceKey::from_seed(&[7; 32]))
            })
            .unwrap();
        assert_eq!(
            serde_json::to_value(reply).unwrap(),
            json!({
                "version": 1, "request_id": REQUEST, "client_node": "client",
                "public_keys":{"one":public(7)}
            })
        );
        assert!(
            s.prepare(REQUEST, &hosts(), &peers(), |_| Err(locked()))
                .is_err()
        );
    }

    #[test]
    fn malformed_requests_do_not_enable_key_authentication() {
        for (pointer, bad) in [
            ("/version", json!(2)),
            ("/request_id", json!("")),
            ("/accounts/1/host_id", json!("one")),
            ("/accounts/1/node_id", json!("n1")),
            ("/accounts/1/dns", json!("ONE.EXAMPLE.INVALID")),
            ("/accounts/0/user", json!("someone\nelse")),
            ("/accounts/1/node_id", json!("client")),
            ("/accounts/0/access/server_key", json!("ssh-ed25519 bogus")),
            (
                "/accounts/0/access",
                json!({"kind":"device-key", "server_key":public(10), "extra":"unexpected"}),
            ),
        ] {
            let mut input = profile();
            *input.pointer_mut(pointer).unwrap() = bad;
            assert!(
                Setup::parse(input.to_string().as_bytes()).is_err(),
                "{pointer}"
            );
        }
    }

    #[test]
    fn verify_every_target_before_contacting_the_keychain() {
        let s = Setup::parse(profile().to_string().as_bytes()).unwrap();
        let client =
            |state, client| s.check_client(&json!({"BackendState":state, "Self":{"ID":client}}));
        assert!(client("Running", "client").is_ok());
        assert!(client("Running", "another-device").is_err());
        assert!(client("Stopped", "client").is_err());
        let refuse = |id: &str, hosts: &[Host], peers: &[rz_net::Peer]| {
            assert!(
                s.prepare(id, hosts, peers, |_| panic!("unexpected Keychain use"))
                    .is_err()
            );
        };
        refuse("old", &hosts(), &peers());
        refuse(REQUEST, &hosts()[..1], &peers());
        refuse(REQUEST, &hosts(), &peers()[..1]);
        let mut changed = peers();
        changed[1].mine = false;
        refuse(REQUEST, &hosts(), &changed);
        changed[1].mine = true;
        changed[1].ssh_host_keys.clear();
        refuse(REQUEST, &hosts(), &changed);
        let mut saved = hosts();
        saved[0].ssh_user = "different".into();
        refuse(REQUEST, &saved, &peers());
        saved[0].ssh_user = "someone".into();
        saved[0].ssh_port = 2222;
        refuse(REQUEST, &saved, &peers());
        saved[0].ssh_port = 22;
        saved[0].address = "other.example.invalid".into();
        refuse(REQUEST, &saved, &peers());
    }
}
