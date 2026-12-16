//! Spike S3: the app joins the tailnet as its own node (userspace, no VPN profile)
//! through Tailscale's embeddable library, and dials hosts through it.

use anyhow::{Result, anyhow, bail};
use serde_json::Value;
use std::ffi::{CStr, CString, c_char, c_int};
use std::os::fd::FromRawFd;
use std::os::unix::net::UnixStream;

unsafe extern "C" {
    fn tailscale_new() -> c_int;
    fn tailscale_start(sd: c_int) -> c_int;
    fn tailscale_close(sd: c_int) -> c_int;
    fn tailscale_set_dir(sd: c_int, dir: *const c_char) -> c_int;
    fn tailscale_set_hostname(sd: c_int, h: *const c_char) -> c_int;
    fn tailscale_set_authkey(sd: c_int, k: *const c_char) -> c_int;
    fn tailscale_set_ephemeral(sd: c_int, e: c_int) -> c_int;
    fn tailscale_set_logfd(sd: c_int, fd: c_int) -> c_int;
    fn tailscale_dial(sd: c_int, network: *const c_char, addr: *const c_char, out: *mut c_int) -> c_int;
    fn tailscale_status_json(sd: c_int, out: *mut *mut c_char) -> c_int;
    fn tailscale_errmsg(sd: c_int, buf: *mut c_char, len: usize) -> c_int;
    fn free(p: *mut std::ffi::c_void);
}

pub struct Node {
    sd: c_int,
}

#[derive(Debug, Clone)]
pub struct Peer {
    pub node_id: String,
    pub name: String,
    pub dns: String,
    pub os: String,
    pub online: bool,
    pub ips: Vec<String>,
    /// Owned by the same Tailscale account as this node.
    pub mine: bool,
    /// Public host keys published by a Tailscale SSH server in the netmap.
    pub ssh_host_keys: Vec<String>,
    /// The owning account's display name (or login), e.g. for devices shared with us.
    pub owner: String,
}

fn cs(s: &str) -> CString {
    CString::new(s).expect("no NUL in string")
}

impl Node {
    /// `state_dir` keeps the node's identity between runs (in the app: the app container).
    pub fn new(state_dir: &str, hostname: &str, ephemeral: bool, log_fd: Option<c_int>) -> Result<Self> {
        let sd = unsafe { tailscale_new() };
        let n = Node { sd };
        n.check(unsafe { tailscale_set_dir(sd, cs(state_dir).as_ptr()) })?;
        n.check(unsafe { tailscale_set_hostname(sd, cs(hostname).as_ptr()) })?;
        n.check(unsafe { tailscale_set_ephemeral(sd, ephemeral as c_int) })?;
        n.check(unsafe { tailscale_set_logfd(sd, log_fd.unwrap_or(-1)) })?;
        if let Ok(k) = std::env::var("TS_AUTHKEY") {
            n.check(unsafe { tailscale_set_authkey(sd, cs(&k).as_ptr()) })?;
        }
        Ok(n)
    }

    /// Starts the node without blocking; poll `status()` for login and readiness.
    pub fn start(&self) -> Result<()> {
        self.check(unsafe { tailscale_start(self.sd) })
    }

    pub fn status(&self) -> Result<Value> {
        let mut p: *mut c_char = std::ptr::null_mut();
        self.check(unsafe { tailscale_status_json(self.sd, &mut p) })?;
        let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
        unsafe { free(p.cast()) };
        Ok(serde_json::from_str(&s)?)
    }

    pub fn peers(&self) -> Result<Vec<Peer>> {
        let st = self.status()?;
        let me = st["Self"]["UserID"].as_i64();
        let mut out: Vec<Peer> = st["Peer"]
            .as_object()
            .map(|m| {
                m.values()
                    // Sharee nodes are other accounts' devices that may connect to us
                    // (Funnel ingress and the like), not machines we can use.
                    .filter(|v| !v["ShareeNode"].as_bool().unwrap_or(false))
                    .map(|v| peer(v, me, &st["User"]))
                    .collect()
            })
            .unwrap_or_default();
        out.sort_by(|a, b| b.online.cmp(&a.online).then(a.name.cmp(&b.name)));
        Ok(out)
    }

    /// TCP connection through the tailnet. Returns a socket the rest of the core
    /// (VNC/RDP/SSH stacks) can read and write like any stream.
    pub fn dial(&self, addr: &str) -> Result<UnixStream> {
        let mut fd: c_int = -1;
        self.check(unsafe { tailscale_dial(self.sd, cs("tcp").as_ptr(), cs(addr).as_ptr(), &mut fd) })?;
        Ok(unsafe { UnixStream::from_raw_fd(fd) })
    }

    fn check(&self, rc: c_int) -> Result<()> {
        if rc == 0 {
            return Ok(());
        }
        let mut buf = vec![0u8; 512];
        unsafe { tailscale_errmsg(self.sd, buf.as_mut_ptr().cast(), buf.len()) };
        let msg = CStr::from_bytes_until_nul(&buf).map(|c| c.to_string_lossy().into_owned()).unwrap_or_default();
        if msg.is_empty() { bail!("tailscale error {rc}") } else { Err(anyhow!(msg)) }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        unsafe { tailscale_close(self.sd) };
    }
}

fn peer(v: &Value, me: Option<i64>, users: &Value) -> Peer {
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    let uid = v["UserID"].as_i64();
    let user = uid.map(|u| &users[u.to_string()]);
    let owner = user
        .and_then(|u| u["DisplayName"].as_str().filter(|n| !n.is_empty()).or(u["LoginName"].as_str()))
        .unwrap_or("")
        .to_string();
    Peer {
        node_id: s("ID"),
        name: s("HostName"),
        dns: s("DNSName").trim_end_matches('.').to_string(),
        os: s("OS"),
        online: v["Online"].as_bool().unwrap_or(false),
        ips: v["TailscaleIPs"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default(),
        mine: me.is_some() && uid == me,
        ssh_host_keys: v["sshHostKeys"].as_array().into_iter().flatten()
            .filter_map(|k| k.as_str().filter(|s| !s.is_empty()).map(str::to_owned))
            .collect(),
        owner,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_and_mine() {
        let users = serde_json::json!({
            "1": {"LoginName": "me@example.com", "DisplayName": "Me"},
            "2": {"LoginName": "friend@github", "DisplayName": ""},
        });
        let mine = peer(&serde_json::json!({"HostName": "nas", "UserID": 1, "ID": "stable-nas"}), Some(1), &users);
        assert!(mine.mine);
        assert!(mine.ssh_host_keys.is_empty());
        let ssh = peer(&serde_json::json!({"UserID": 1, "sshHostKeys": [null, "", "ssh-ed25519 example"]}), Some(1), &users);
        assert_eq!(ssh.ssh_host_keys, ["ssh-ed25519 example"]);
        assert_eq!(mine.node_id, "stable-nas");
        assert_eq!(mine.owner, "Me");
        let shared = peer(&serde_json::json!({"HostName": "pi", "UserID": 2}), Some(1), &users);
        assert!(!shared.mine);
        assert_eq!(shared.owner, "friend@github");
        let unknown = peer(&serde_json::json!({"HostName": "x"}), None, &users);
        assert!(!unknown.mine);
    }
}
