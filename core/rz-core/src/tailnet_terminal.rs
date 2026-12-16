//! Interactive SSH over the embedded tailnet only. Never fall back to the
//! system resolver, saved passwords, or an unrelated device with a reused name.
use super::{Core, CoreError, Host, TermAdapter, Terminal, TerminalOutput, conn};
use rz_common::{NewKeyPolicy, Socket};
use rz_ssh::{SshAuth, SshError, SshOptions};
use std::sync::Arc;

pub(super) fn target<'a>(
    peers: &'a [rz_net::Peer],
    host: &Host,
    node_id: &str,
) -> Result<&'a rz_net::Peer, CoreError> {
    let address = host.address.trim_end_matches('.');
    if !host.tailnet
        || !host.ssh_enabled
        || host.ssh_port != 22
        || address.is_empty()
        || node_id.is_empty()
        || host.ssh_user.trim().is_empty()
    {
        return Err(conn("Check the Tailscale host and SSH user."));
    }
    let mut matching = peers.iter().filter(|p| p.dns.eq_ignore_ascii_case(address));
    let peer = matching
        .next()
        .ok_or_else(|| conn("SSH host is no longer on this tailnet."))?;
    if matching.next().is_some() || peer.node_id != node_id || !peer.mine {
        return Err(conn(
            "The Tailscale device or its owner changed. Check the saved host.",
        ));
    }
    Ok(peer)
}

#[uniffi::export]
impl Core {
    /// Use either the provisioned key on this device or Tailscale SSH. No
    /// SSH password is sent, even if another login is saved for this host.
    pub fn open_tailnet_terminal(
        &self,
        host: Host,
        node_id: String,
        cols: u32,
        rows: u32,
        view: Arc<dyn TerminalOutput>,
    ) -> Result<Arc<Terminal>, CoreError> {
        let node = self
            .tailnet
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| conn("Start Tailscale in the app first."))?;
        if self.tailnet_status().state != "Running" {
            return Err(conn("Connect to Tailscale in the app first."));
        }
        let peers = node.peers().map_err(conn)?;
        let peer = target(&peers, &host, &node_id)?;
        let device_auth = match self.ssh_setup()? {
            Some(setup) => setup.auth(&node, &host, peer)?,
            None => None,
        };
        let device_key = device_auth.is_some();
        let auth = if let Some(auth) = device_auth {
            auth
        } else {
            if peer.ssh_host_keys.is_empty() {
                return Err(conn("This device is not advertising Tailscale SSH."));
            }
            let notices = view.clone();
            SshAuth::Tailscale {
                host_keys: peer.ssh_host_keys.clone(),
                approval: Arc::new(move |url| notices.ssh_approval(url)),
            }
        };
        let ip = peer
            .ips
            .iter()
            .find_map(|s| s.parse::<std::net::IpAddr>().ok())
            .ok_or_else(|| conn("Tailscale has no address for this device."))?;
        let address = std::net::SocketAddr::new(ip, host.ssh_port);
        let socket = Socket::Unix(node.dial(&address.to_string()).map_err(conn)?);
        let opts = SshOptions {
            endpoint: format!("{}:{}", host.address, host.ssh_port),
            user: host.ssh_user,
            auth,
            cols,
            rows,
            policy: NewKeyPolicy::PinSilently,
        };
        match rz_ssh::connect(&self.rt, socket, opts, self.trust.clone(), Arc::new(TermAdapter(view))) {
            Ok(s) => Ok(Arc::new(Terminal { s })),
            Err(SshError::AuthFailed(_)) if device_key => Err(conn(
                "This computer did not accept the device key. Check the SSH account and its authorized keys.",
            )),
            Err(SshError::AuthFailed(_)) => Err(CoreError::AuthFailed {
                message: "Tailscale SSH did not authorize this user. Check the account and tailnet policy.".into(),
            }),
            Err(SshError::Trust(_)) => Err(conn("The SSH server identity differs from the saved key. Check the host before reconnecting.")),
            Err(e) => Err(conn(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DesktopKind;

    #[test]
    fn login_is_bound_to_one_existing_tailnet_peer() {
        let mut host = Host {
            id: "saved".into(),
            name: "Home".into(),
            address: "home.example.ts.net".into(),
            tailnet: true,
            ssh_enabled: true,
            ssh_port: 22,
            ssh_user: "me".into(),
            desktop: DesktopKind::None,
            desktop_port: 0,
            desktop_user: String::new(),
        };
        let peer = || rz_net::Peer {
            node_id: "node1".into(),
            dns: "home.example.ts.net".into(),
            name: String::new(),
            os: "linux".into(),
            mine: true,
            owner: String::new(),
            online: true,
            ips: vec![],
            ssh_host_keys: vec![],
        };
        assert!(target(&[peer()], &host, "node1").is_ok());
        assert!(target(&[peer()], &host, "other").is_err());
        assert!(target(&[peer(), peer()], &host, "node1").is_err());
        assert!(
            target(
                &[rz_net::Peer {
                    mine: false,
                    ..peer()
                }],
                &host,
                "node1"
            )
            .is_err()
        );
        host.tailnet = false;
        assert!(target(&[peer()], &host, "node1").is_err());
        host.tailnet = true;
        host.ssh_port = 2222;
        assert!(target(&[peer()], &host, "node1").is_err());
        host.ssh_port = 22;
        host.address = "home".into();
        assert!(target(&[peer()], &host, "node1").is_err());
    }
}
