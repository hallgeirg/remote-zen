//! The one library every Remote Zen app links: saved hosts, the embedded
//! tailnet node, the trust store, and terminal/desktop sessions. Exposed to
//! Swift (and later other languages) through UniFFI.

mod desktop;
mod hosts;

use rz_common::{NewKeyPolicy, Socket, TrustError, TrustStore};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

uniffi::setup_scaffolding!();

mod mac_clipboard;
mod remote;
mod tailnet_view;
pub use desktop::Desktop;
pub use mac_clipboard::DesktopNotice;
pub use remote::{ClipboardRoute, RemoteOs, SessionCapabilities, SshLogin, resolve_ssh_login};
pub use tailnet_view::{LocalDevice, TailnetView, peer_matches_host};

// ------------------------------------------------------------------ errors

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum CoreError {
    /// First connection to a machine not reached through Tailscale: show the
    /// fingerprint and call `Core::trust` if the person accepts.
    #[error("first connection to {endpoint}")]
    UnknownIdentity { endpoint: String, fingerprint: String },
    /// The machine presents a different key or certificate than last time.
    #[error("the identity of {endpoint} changed")]
    IdentityChanged { endpoint: String, pinned: String, presented: String },
    #[error("{message}")]
    AuthFailed { message: String },
    #[error("{message}")]
    Connection { message: String },
}

impl From<TrustError> for CoreError {
    fn from(e: TrustError) -> Self {
        match e {
            TrustError::Unknown { endpoint, fingerprint } => CoreError::UnknownIdentity { endpoint, fingerprint },
            TrustError::Changed { endpoint, pinned, presented } => CoreError::IdentityChanged { endpoint, pinned, presented },
            TrustError::Storage(m) => CoreError::Connection { message: m },
        }
    }
}

impl From<rz_ssh::SshError> for CoreError {
    fn from(e: rz_ssh::SshError) -> Self {
        match e {
            rz_ssh::SshError::Trust(t) => t.into(),
            rz_ssh::SshError::AuthFailed(u) => CoreError::AuthFailed { message: format!("wrong SSH password or key for {u}") },
            other => conn(other),
        }
    }
}

impl From<rz_vnc::VncError> for CoreError {
    fn from(e: rz_vnc::VncError) -> Self {
        match e {
            rz_vnc::VncError::Trust(t) => t.into(),
            rz_vnc::VncError::AuthFailed(message) => CoreError::AuthFailed { message },
            other => conn(other),
        }
    }
}

impl From<rz_rdp::RdpError> for CoreError {
    fn from(e: rz_rdp::RdpError) -> Self {
        match e {
            rz_rdp::RdpError::Trust(t) => t.into(),
            rz_rdp::RdpError::AuthFailed(message) => CoreError::AuthFailed { message },
            other => conn(other),
        }
    }
}

pub(crate) fn conn<E: std::fmt::Display>(e: E) -> CoreError {
    CoreError::Connection { message: e.to_string() }
}

// ------------------------------------------------------------------ hosts

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, uniffi::Enum)]
pub enum DesktopKind {
    None,
    Vnc,
    Rdp,
}

/// A saved machine. One record, two ways in: Terminal (SSH) and Desktop (VNC/RDP).
/// Passwords are not stored here; the app keeps them in the Keychain by `id`.
#[derive(Clone, Debug, Serialize, Deserialize, uniffi::Record)]
pub struct Host {
    pub id: String,
    pub name: String,
    /// Host name or IP the person typed, or the MagicDNS name for tailnet machines.
    pub address: String,
    /// Set when the machine is on the tailnet: connect through the embedded node.
    pub tailnet: bool,
    pub ssh_enabled: bool,
    pub ssh_port: u16,
    pub ssh_user: String,
    pub desktop: DesktopKind,
    pub desktop_port: u16,
    /// macOS account (VNC to a Mac) or RDP user. Empty for VNC-password servers.
    pub desktop_user: String,
}

#[uniffi::export]
pub fn new_host_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

// ------------------------------------------------------------------ tailnet

#[derive(Clone, Debug, uniffi::Record)]
pub struct TailnetStatus {
    /// NoState, NeedsLogin, Starting, Running, Stopped… (Tailscale's backend states)
    pub state: String,
    pub auth_url: Option<String>,
    pub self_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct TailnetPeer {
    /// Display name: the device's host name, or its MagicDNS label when the
    /// device reports something useless ("localhost" on iOS).
    pub name: String,
    pub dns_name: String,
    pub os: String,
    pub online: bool,
    pub ip: Option<String>,
    /// On the same Tailscale account as this app: ready to use without adding.
    pub mine: bool,
    /// The account the device belongs to (who shared it, when not `mine`).
    pub owner: String,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct Services {
    pub ssh: bool,
    pub rdp: bool,
    pub vnc: bool,
}

// ------------------------------------------------------------------ views (implemented in Swift)

/// Terminal output goes here. Called from a background thread.
#[uniffi::export(with_foreign)]
pub trait TerminalOutput: Send + Sync {
    fn output(&self, data: Vec<u8>);
    fn closed(&self, reason: Option<String>);
}

/// Why a remote desktop session ended.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum DisconnectReason {
    Ended { message: Option<String> },
    ScreenLocked { message: String },
}

impl From<rz_common::SessionEnd> for DisconnectReason {
    fn from(end: rz_common::SessionEnd) -> Self {
        match end {
            rz_common::SessionEnd::Ended(message) => DisconnectReason::Ended { message },
            rz_common::SessionEnd::ScreenLocked(message) => DisconnectReason::ScreenLocked { message },
        }
    }
}

/// Remote desktop pictures go here. Called from a background thread.
#[uniffi::export(with_foreign)]
pub trait DesktopOutput: Send + Sync {
    fn resized(&self, width: u32, height: u32);
    /// BGRA pixels, `w * 4` bytes per row.
    fn frame(&self, x: u32, y: u32, w: u32, h: u32, bgra: Vec<u8>);
    /// BGRA pixels read in place: `address` is the rectangle's top-left pixel, rows
    /// are `stride` bytes apart. Spares the copies a `Vec` costs across the bridge.
    ///
    /// # Safety contract
    ///
    /// Enforced by `rz-core` before crossing the FFI boundary:
    /// - **Synchronous lifetime:** `address` is valid only while this call is in
    ///   progress; the receiver must copy pixels into its texture before returning
    ///   and must never store the address.
    /// - **Pixel format:** 4 bytes per pixel (BGRA).
    /// - **Dimensions:** `w > 0 && h > 0`.
    /// - **Stride:** `stride >= w * 4` and `stride <= u32::MAX`.
    /// - **Readable memory:** at least `(h - 1) * stride + w * 4` bytes are
    ///   readable starting at `address`.
    fn frame_in_place(&self, x: u32, y: u32, w: u32, h: u32, address: u64, stride: u32);
    fn clipboard(&self, text: String);
    fn closed(&self, reason: DisconnectReason);
    /// A Mac's displays, and the one being sent (None: all side by side). Called
    /// when the list or the choice changes; never for a Mac with one display.
    fn displays(&self, displays: Vec<RemoteDisplay>, shown: Option<u32>);
    /// Something the person should know about the session (shown once).
    fn notice(&self, notice: DesktopNotice);
}

/// One of a remote Mac's displays.
#[derive(Clone, Debug, uniffi::Record)]
pub struct RemoteDisplay {
    pub id: u32,
    pub main: bool,
    /// Its place on the remote desktop, for ordering left to right.
    pub x: i32,
    pub y: i32,
    /// Size in pixels.
    pub width: u32,
    pub height: u32,
    /// Its place in the picture of all displays side by side (pixels).
    pub fb_x: i32,
    pub fb_y: i32,
    /// Pixels per point (2 on Retina displays).
    pub scale: f64,
}

/// Picture quality for a Mac's desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PictureQuality {
    /// Apple's adaptive picture: a small fraction of the data, many more pictures a second.
    Adaptive,
    /// Every pixel exactly. Much more data.
    Full,
}

impl From<PictureQuality> for rz_vnc::Quality {
    fn from(q: PictureQuality) -> Self {
        match q {
            PictureQuality::Adaptive => rz_vnc::Quality::Adaptive,
            PictureQuality::Full => rz_vnc::Quality::Full,
        }
    }
}

/// How far an upload has got. Called from a background thread.
#[uniffi::export(with_foreign)]
pub trait UploadProgress: Send + Sync {
    fn progress(&self, sent: u64, total: u64);
}

struct TermAdapter(Arc<dyn TerminalOutput>);
impl rz_ssh::TerminalSink for TermAdapter {
    fn on_data(&self, d: Vec<u8>) {
        self.0.output(d)
    }
    fn on_closed(&self, r: Option<String>) {
        self.0.closed(r)
    }
}

struct DeskAdapter(Arc<dyn DesktopOutput>);
impl rz_common::FrameSink for DeskAdapter {
    fn on_resize(&self, w: u32, h: u32) {
        self.0.resized(w, h)
    }
    fn on_frame(&self, x: u32, y: u32, w: u32, h: u32, px: Vec<u8>) {
        self.0.frame(x, y, w, h, px)
    }
    /// Validates the `frame_in_place` safety contract before crossing the FFI
    /// boundary with a raw pointer (`bgra.as_ptr() as u64`) and `u32` stride:
    /// empty rectangles return silently, while invalid stride, overflow, or a
    /// truncated buffer are logged and dropped without calling `DesktopOutput`.
    fn on_frame_in_place(&self, x: u32, y: u32, w: u32, h: u32, bgra: &[u8], stride: usize) {
        if w == 0 || h == 0 {
            return;
        }
        let Ok(stride_u32) = u32::try_from(stride) else {
            eprintln!("remote-zen: dropping frame_in_place ({w}x{h}): stride {stride} exceeds u32::MAX");
            return;
        };
        let Some(row_bytes) = usize::try_from(w).ok().and_then(|w| w.checked_mul(4)) else {
            eprintln!("remote-zen: dropping frame_in_place ({w}x{h}): row byte size overflow");
            return;
        };
        if stride < row_bytes {
            eprintln!("remote-zen: dropping frame_in_place ({w}x{h}): stride {stride} < row bytes {row_bytes}");
            return;
        }
        let Some(required_len) = usize::try_from(h - 1)
            .ok()
            .and_then(|rows| rows.checked_mul(stride))
            .and_then(|offset| offset.checked_add(row_bytes))
        else {
            eprintln!("remote-zen: dropping frame_in_place ({w}x{h}, stride {stride}): buffer length overflow");
            return;
        };
        if bgra.len() < required_len {
            eprintln!(
                "remote-zen: dropping frame_in_place ({w}x{h}, stride {stride}): buffer len {} < required {required_len}",
                bgra.len()
            );
            return;
        }
        self.0.frame_in_place(x, y, w, h, bgra.as_ptr() as u64, stride_u32)
    }
    fn on_clipboard(&self, t: String) {
        self.0.clipboard(t)
    }
    fn on_closed(&self, r: Option<String>) {
        self.0.closed(DisconnectReason::Ended { message: r })
    }
    fn on_ended(&self, end: rz_common::SessionEnd) {
        self.0.closed(end.into())
    }
    fn on_displays(&self, d: Vec<rz_common::RemoteDisplay>, shown: Option<u32>) {
        let list = d.into_iter().map(|d| RemoteDisplay { id: d.id, main: d.main, x: d.x, y: d.y, width: d.width, height: d.height, fb_x: d.fb_x, fb_y: d.fb_y, scale: d.scale }).collect();
        self.0.displays(list, shown)
    }
}

// ------------------------------------------------------------------ core

#[derive(uniffi::Object)]
pub struct Core {
    dir: PathBuf,
    hosts: hosts::HostStore,
    trust: Arc<TrustStore>,
    rt: Arc<tokio::runtime::Runtime>,
    tailnet: Arc<Mutex<Option<Arc<rz_net::Node>>>>,
    local_device: Mutex<LocalDevice>,
}

#[uniffi::export]
impl Core {
    /// `data_dir`: where hosts, pins and the tailnet identity live (the app's
    /// Application Support folder).
    #[uniffi::constructor]
    pub fn new(data_dir: String) -> Arc<Core> {
        let dir = PathBuf::from(data_dir);
        let _ = std::fs::create_dir_all(&dir);
        let hosts = hosts::HostStore::open(dir.clone());
        Arc::new(Core {
            trust: Arc::new(TrustStore::open(dir.join("trust.txt"))),
            hosts,
            rt: Arc::new(tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("runtime")),
            tailnet: Arc::new(Mutex::new(None)),
            local_device: Mutex::new(LocalDevice::default()),
            dir,
        })
    }

    // ---- hosts

    pub fn hosts(&self) -> Vec<Host> {
        self.hosts.list()
    }

    /// Adds the host, or replaces the one with the same id.
    pub fn save_host(&self, host: Host) -> Result<(), CoreError> {
        self.hosts.save(host)
    }

    /// Sets the login a session asked for on the saved record (the fields given;
    /// `None` leaves one as it is) and returns the record. A session keeps the copy
    /// of the host it started with, and saving that copy whole would undo what
    /// changed since: another tab's login, or Terminal/Desktop turned on or off.
    pub fn set_host_login(&self, id: String, ssh_user: Option<String>, desktop_user: Option<String>) -> Result<Host, CoreError> {
        self.hosts.set_login(&id, ssh_user, desktop_user)
    }

    pub fn delete_host(&self, id: String) -> Result<(), CoreError> {
        self.hosts.delete(&id)
    }

    // ---- trust

    /// The person accepted this fingerprint (after `UnknownIdentity` or `IdentityChanged`).
    pub fn trust(&self, endpoint: String, fingerprint: String) -> Result<(), CoreError> {
        Ok(self.trust.trust(&endpoint, &fingerprint)?)
    }

    // ---- tailnet

    /// Starts the app's own tailnet node (no VPN). Safe to call again.
    pub fn tailnet_start(&self) -> Result<(), CoreError> {
        let mut t = self.tailnet.lock().unwrap();
        if t.is_some() {
            return Ok(());
        }
        let dir = self.dir.join("tailscale");
        std::fs::create_dir_all(&dir).map_err(conn)?;
        let log = std::fs::File::create(dir.join("tailscale.log")).map_err(conn)?;
        use std::os::fd::IntoRawFd;
        let node = rz_net::Node::new(dir.to_str().unwrap_or("."), &device_name(), false, Some(log.into_raw_fd())).map_err(conn)?;
        node.start().map_err(conn)?;
        *t = Some(Arc::new(node));
        Ok(())
    }

    pub fn tailnet_status(&self) -> TailnetStatus {
        let Some(node) = self.tailnet.lock().unwrap().clone() else {
            return TailnetStatus { state: "Off".into(), auth_url: None, self_name: None };
        };
        match node.status() {
            Ok(st) => TailnetStatus {
                state: st["BackendState"].as_str().unwrap_or("").to_string(),
                auth_url: st["AuthURL"].as_str().filter(|s| !s.is_empty()).map(String::from),
                self_name: st["Self"]["DNSName"].as_str().map(|s| s.trim_end_matches('.').to_string()).filter(|s| !s.is_empty()),
            },
            Err(e) => TailnetStatus { state: format!("Error: {e}"), auth_url: None, self_name: None },
        }
    }

    pub fn tailnet_peers(&self) -> Vec<TailnetPeer> {
        let Some(node) = self.tailnet.lock().unwrap().clone() else { return vec![] };
        node.peers()
            .unwrap_or_default()
            .into_iter()
            // Remote Zen itself on the person's other devices: nothing to connect to.
            .filter(|p| !p.name.starts_with("remote-zen"))
            .map(|p| {
                let label = p.dns.split('.').next().unwrap_or("").to_string();
                TailnetPeer {
                    name: if p.name.is_empty() || p.name == "localhost" { label } else { p.name },
                    dns_name: p.dns,
                    os: p.os,
                    online: p.online,
                    ip: p.ips.first().cloned(),
                    mine: p.mine,
                    owner: p.owner,
                }
            })
            .collect()
    }

    pub fn set_local_device(&self, device: LocalDevice) {
        *self.local_device.lock().unwrap() = device;
    }

    pub fn tailnet_view(&self) -> TailnetView {
        let local = self.local_device.lock().unwrap().clone();
        tailnet_view::build_tailnet_view(self.tailnet_peers(), &local)
    }

    pub fn peer_for_host(&self, host: Host) -> Option<TailnetPeer> {
        tailnet_view::peer_for_host_in_view(&self.tailnet_view(), &host)
    }

    /// Which remote OS the host runs, for special keys, Cmd-as-Ctrl and login copy.
    pub fn remote_os(&self, host: Host) -> RemoteOs {
        let peer = self.peer_for_host(host.clone());
        remote::remote_os_for_host(&host, peer.as_ref())
    }

    /// Which of SSH (22), RDP (3389), VNC (5900) answer on a tailnet machine. Takes up to 3 s.
    pub fn tailnet_scan(&self, peer: TailnetPeer) -> Services {
        let Some(node) = self.tailnet.lock().unwrap().clone() else { return Services { ssh: false, rdp: false, vnc: false } };
        let Some(ip) = peer.ip else { return Services { ssh: false, rdp: false, vnc: false } };
        let (tx, rx) = std::sync::mpsc::channel();
        for port in [22u16, 3389, 5900] {
            let (tx, node, addr) = (tx.clone(), node.clone(), format!("{ip}:{port}"));
            std::thread::spawn(move || {
                let _ = tx.send((port, node.dial(&addr).is_ok()));
            });
        }
        drop(tx);
        let mut s = Services { ssh: false, rdp: false, vnc: false };
        let end = std::time::Instant::now() + Duration::from_secs(3);
        while let Ok((port, ok)) = rx.recv_timeout(end.saturating_duration_since(std::time::Instant::now())) {
            match port {
                22 => s.ssh = ok,
                3389 => s.rdp = ok,
                _ => s.vnc = ok,
            }
        }
        s
    }

    // ---- sessions (blocking: call from a background task)

    /// Logs in over SSH and unlocks the SSH user's locked desktop sessions, so
    /// GNOME will share the screen. For when the desktop refused because it was
    /// locked and no SSH password was saved yet.
    pub fn unlock_desktop(&self, host: Host, ssh_password: String) -> Result<(), CoreError> {
        self.run_unlock(&host, ssh_password)
    }

    /// Copies dropped files and folders (local paths) into `~/Downloads` on the host
    /// over SSH, keeping names unique there. Returns where each one landed.
    pub fn upload_files(
        &self,
        host: Host,
        ssh_password: String,
        paths: Vec<String>,
        progress: Arc<dyn UploadProgress>,
    ) -> Result<Vec<String>, CoreError> {
        let items = paths.iter().map(|p| upload_item(std::path::Path::new(p))).collect::<Result<Vec<_>, _>>().map_err(conn)?;
        let (socket, policy) = self.dial(&host, host.ssh_port)?;
        Ok(rz_ssh::upload(
            &self.rt,
            socket,
            &format!("{}:{}", host.address, host.ssh_port),
            &host.ssh_user,
            &rz_ssh::SshAuth::Password(ssh_password),
            policy,
            self.trust.clone(),
            "Downloads",
            items,
            &|sent, total| progress.progress(sent, total),
        )?)
    }

    /// Runs one shell command on the host over SSH and returns what it printed.
    /// For small actions (opening Launchpad on a Mac, reading its version).
    pub fn ssh_command(&self, host: Host, ssh_password: String, command: String) -> Result<String, CoreError> {
        exec_ssh_command(&self.rt, &self.tailnet, &self.trust, &host, &ssh_password, &command)
    }

    pub fn open_terminal(
        &self,
        host: Host,
        password: Option<String>,
        private_key: Option<String>,
        cols: u32,
        rows: u32,
        view: Arc<dyn TerminalOutput>,
    ) -> Result<Arc<Terminal>, CoreError> {
        let (socket, policy) = self.dial(&host, host.ssh_port)?;
        let auth = match (private_key, password) {
            (Some(pem), _) => rz_ssh::SshAuth::Key { pem, passphrase: None },
            (None, Some(pw)) => rz_ssh::SshAuth::Password(pw),
            (None, None) => return Err(CoreError::AuthFailed { message: "no password or key for this host".into() }),
        };
        let opts = rz_ssh::SshOptions {
            endpoint: format!("{}:{}", host.address, host.ssh_port),
            user: host.ssh_user.clone(),
            auth,
            cols,
            rows,
            policy,
        };
        let s = rz_ssh::connect(&self.rt, socket, opts, self.trust.clone(), Arc::new(TermAdapter(view)))?;
        Ok(Arc::new(Terminal { s }))
    }

    /// `ssh_password`: the host's SSH login, if saved. For RDP it is used first to
    /// unlock the person's locked desktop session (GNOME won't share a locked
    /// screen); that step never stops the connection.
    pub fn open_desktop(
        &self,
        host: Host,
        password: Option<String>,
        ssh_password: Option<String>,
        width: u32,
        height: u32,
        quality: PictureQuality,
        view: Arc<dyn DesktopOutput>,
    ) -> Result<Arc<Desktop>, CoreError> {
        let remote_os = self.remote_os(host.clone());
        let side_channel = remote::resolve_ssh_login_ref(&host, remote_os, ssh_password.clone(), password.clone())
            .map(|login| self.ssh_side_channel(&host, login));
        if host.desktop == DesktopKind::Rdp && host.ssh_enabled {
            if let Some(pw) = ssh_password {
                if let Err(e) = self.run_unlock(&host, pw) {
                    eprintln!("remote-zen: unlocking {} over SSH: {e}", host.address);
                }
            }
        }
        let (socket, policy) = self.dial(&host, host.desktop_port)?;
        let sink = Arc::new(DeskAdapter(view.clone()));
        let password = password.unwrap_or_default();
        let backend: Arc<dyn desktop::DesktopBackend> = match host.desktop {
            DesktopKind::None => return Err(conn("this host has no desktop set up")),
            DesktopKind::Vnc => {
                let creds = rz_vnc::Credentials { username: host.desktop_user.clone(), password };
                // Encrypted logins (VeNCrypt, e.g. wayvnc on a Raspberry Pi) pin the server's certificate.
                let pin = rz_vnc::TlsPin { host: host.address.clone(), port: host.desktop_port, policy, store: self.trust.clone() };
                let s = rz_vnc::VncSession::connect_with(socket, &creds, Some(&pin), quality.into(), sink)?;
                Arc::new(desktop::VncBackend::new(s))
            }
            DesktopKind::Rdp => {
                let opts = rz_rdp::RdpOptions {
                    host: host.address.clone(),
                    port: host.desktop_port,
                    username: host.desktop_user.clone(),
                    password,
                    domain: None,
                    width: width.clamp(640, 8192) as u16,
                    height: height.clamp(480, 8192) as u16,
                    policy,
                };
                let s = rz_rdp::connect(socket, opts, self.trust.clone(), sink)?;
                Arc::new(desktop::RdpBackend::new(s))
            }
        };
        let capabilities = remote::session_capabilities(remote_os, host.desktop, backend.is_mac());
        Ok(Arc::new(Desktop::new(backend, capabilities, side_channel, view, mac_clipboard::Timings::default())))
    }
}

impl Core {
    fn run_unlock(&self, host: &Host, password: String) -> Result<(), CoreError> {
        let (socket, policy) = self.dial(host, host.ssh_port)?;
        let (status, out) = rz_ssh::exec(
            &self.rt,
            socket,
            &format!("{}:{}", host.address, host.ssh_port),
            &host.ssh_user,
            &rz_ssh::SshAuth::Password(password),
            policy,
            self.trust.clone(),
            rz_ssh::unlock::SCRIPT,
            Duration::from_secs(10),
        )?;
        // GNOME Shell drops the lock screen asynchronously; give it a moment.
        if rz_ssh::unlock::outcome(status, &out).map_err(conn)? > 0 {
            std::thread::sleep(Duration::from_millis(1500));
        }
        Ok(())
    }

    /// Opens the connection: through the embedded tailnet node when the host is a
    /// tailnet machine and the node is running, otherwise directly (which also
    /// covers the system Tailscale app). Over Tailscale, new identities are pinned
    /// silently; elsewhere the person confirms them once.
    fn dial(&self, host: &Host, port: u16) -> Result<(Socket, NewKeyPolicy), CoreError> {
        dial_host(&self.tailnet, host, port)
    }

    fn ssh_side_channel(&self, host: &Host, login: SshLogin) -> Arc<dyn remote::SideChannel> {
        let mut ssh_host = host.clone();
        ssh_host.ssh_user = login.user;
        Arc::new(SshSideChannel {
            rt: self.rt.clone(),
            tailnet: self.tailnet.clone(),
            trust: self.trust.clone(),
            host: ssh_host,
            password: login.password,
        })
    }
}

struct SshSideChannel {
    rt: Arc<tokio::runtime::Runtime>,
    tailnet: Arc<Mutex<Option<Arc<rz_net::Node>>>>,
    trust: Arc<TrustStore>,
    host: Host,
    password: String,
}

impl remote::SideChannel for SshSideChannel {
    fn run(&self, command: &str) -> Result<String, CoreError> {
        exec_ssh_command(&self.rt, &self.tailnet, &self.trust, &self.host, &self.password, command)
    }
}

fn exec_ssh_command(
    rt: &tokio::runtime::Runtime,
    tailnet: &Mutex<Option<Arc<rz_net::Node>>>,
    trust: &Arc<TrustStore>,
    host: &Host,
    ssh_password: &str,
    command: &str,
) -> Result<String, CoreError> {
    let (socket, policy) = dial_host(tailnet, host, host.ssh_port)?;
    let (status, out) = rz_ssh::exec(
        rt,
        socket,
        &format!("{}:{}", host.address, host.ssh_port),
        &host.ssh_user,
        &rz_ssh::SshAuth::Password(ssh_password.to_string()),
        policy,
        trust.clone(),
        command,
        Duration::from_secs(10),
    )?;
    if status != 0 {
        return Err(conn(format!("`{command}` failed: {}", out.trim())));
    }
    Ok(out)
}

fn dial_host(
    tailnet: &Mutex<Option<Arc<rz_net::Node>>>,
    host: &Host,
    port: u16,
) -> Result<(Socket, NewKeyPolicy), CoreError> {
    let addr = format!("{}:{}", host.address, port);
    if host.tailnet {
        let node = tailnet.lock().unwrap().clone();
        if let Some(node) = node {
            let running = node.status().ok().and_then(|st| st["BackendState"].as_str().map(String::from)).as_deref() == Some("Running");
            if running {
                // libtailscale's dial has no time limit of its own: give it the direct path's.
                let a = addr.clone();
                let s = rz_common::with_timeout(Duration::from_secs(10), move || node.dial(&a).map_err(std::io::Error::other))
                    .map_err(|e| conn(format!("{addr} via Tailscale: {e}")))?;
                return Ok((Socket::Unix(s), NewKeyPolicy::PinSilently));
            }
        }
    }
    let s = Socket::connect_tcp(&addr, Duration::from_secs(10)).map_err(|e| conn(format!("{addr}: {e}")))?;
    let via_tailscale = host.tailnet || host.address.ends_with(".ts.net") || is_cgnat_tailscale(&host.address);
    Ok((s, if via_tailscale { NewKeyPolicy::PinSilently } else { NewKeyPolicy::AskFirst }))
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

/// A dropped file, or a folder with everything in it (symbolic links are skipped).
fn upload_item(path: &std::path::Path) -> std::io::Result<rz_ssh::UploadItem> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "upload".into());
    let meta = std::fs::metadata(path)?;
    if !meta.is_dir() {
        let file = rz_ssh::UploadFile { local: path.to_path_buf(), remote: String::new(), size: meta.len() };
        return Ok(rz_ssh::UploadItem { name, is_dir: false, files: vec![file] });
    }
    let mut files = Vec::new();
    let mut todo = vec![path.to_path_buf()];
    while let Some(dir) = todo.pop() {
        for e in std::fs::read_dir(&dir)? {
            let e = e?;
            let t = e.file_type()?;
            if t.is_dir() {
                todo.push(e.path());
            } else if t.is_file() {
                let rel = e.path().strip_prefix(path).map(|r| r.to_string_lossy().into_owned()).unwrap_or_default();
                files.push(rz_ssh::UploadFile { local: e.path(), remote: rel, size: e.metadata()?.len() });
            }
        }
    }
    Ok(rz_ssh::UploadItem { name, is_dir: true, files })
}

fn device_name() -> String {
    let n = std::process::Command::new("hostname").arg("-s").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    match n {
        Some(n) if !n.is_empty() && n != "localhost" => format!("remote-zen-{n}"),
        _ => "remote-zen".into(),
    }
}

// ------------------------------------------------------------------ session objects

#[derive(uniffi::Object)]
pub struct Terminal {
    s: rz_ssh::SshSession,
}

#[uniffi::export]
impl Terminal {
    pub fn write(&self, data: Vec<u8>) {
        self.s.write(data)
    }
    pub fn resize(&self, cols: u32, rows: u32) {
        self.s.resize(cols, rows)
    }
    pub fn close(&self) {
        self.s.close()
    }

    /// Copies files and folders (local paths) into the folder the shell is in, over
    /// this session's connection, keeping names unique there. Returns that folder.
    /// Blocking: call from a background task.
    pub fn upload_files(&self, paths: Vec<String>, progress: Arc<dyn UploadProgress>) -> Result<String, CoreError> {
        let items = paths.iter().map(|p| upload_item(std::path::Path::new(p))).collect::<Result<Vec<_>, _>>().map_err(conn)?;
        let (folder, _) = self.s.upload(items, &|sent, total| progress.progress(sent, total))?;
        Ok(folder)
    }
}

// ------------------------------------------------------------------ dev helpers

/// Starts the built-in test VNC server on 127.0.0.1:`port` (0 = any) and
/// returns the port. For trying the desktop view without a real machine.
#[uniffi::export]
pub fn start_test_vnc_server(port: u16) -> Result<u16, CoreError> {
    let s = rz_vnc::fake_server::FakeServer::start(port, 1280, 800, None).map_err(conn)?;
    let p = s.port;
    std::mem::forget(s);
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rz_common::{FrameSink, SessionEnd};
    use std::io;
    use std::time::Instant;

    fn temp_core(name: &str) -> (Arc<Core>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("rz-core-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (Core::new(dir.to_string_lossy().into()), dir)
    }

    fn mac(id: &str) -> Host {
        Host {
            id: id.into(),
            name: "mac".into(),
            address: "mac.example.ts.net".into(),
            tailnet: true,
            ssh_enabled: true,
            ssh_port: 22,
            ssh_user: String::new(),
            desktop: DesktopKind::Vnc,
            desktop_port: 5900,
            desktop_user: String::new(),
        }
    }

    /// Issue #12: Terminal and Desktop open on the same host, each with its own copy.
    /// Logging in to one must not undo the other's login.
    #[test]
    fn logins_from_two_sessions_both_stay() {
        let (core, dir) = temp_core("two-logins");
        core.save_host(mac("h")).unwrap();
        let terminal = core.set_host_login("h".into(), Some("a".into()), None).unwrap();
        assert_eq!(terminal.ssh_user, "a");
        let desktop = core.set_host_login("h".into(), None, Some("b".into())).unwrap();
        assert_eq!((desktop.ssh_user.as_str(), desktop.desktop_user.as_str()), ("a", "b"));
        let h = &core.hosts()[0];
        assert_eq!((h.ssh_user.as_str(), h.desktop_user.as_str()), ("a", "b"));
        // and on disk
        let again = Core::new(dir.to_string_lossy().into());
        let h = &again.hosts()[0];
        assert_eq!((h.ssh_user.as_str(), h.desktop_user.as_str()), ("a", "b"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Changes made while a session is open (Edit Host, "Set up my devices") survive its login.
    #[test]
    fn login_keeps_changes_made_after_the_session_started() {
        let (core, dir) = temp_core("keeps-changes");
        core.save_host(mac("h")).unwrap();
        core.save_host(Host { ssh_enabled: false, desktop: DesktopKind::Rdp, ..mac("h") }).unwrap();
        let h = core.set_host_login("h".into(), None, Some("b".into())).unwrap();
        assert!(!h.ssh_enabled);
        assert_eq!(h.desktop, DesktopKind::Rdp);
        assert_eq!(core.hosts()[0].desktop, DesktopKind::Rdp);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn login_for_a_deleted_host_is_an_error() {
        let (core, dir) = temp_core("deleted");
        assert!(core.set_host_login("gone".into(), Some("a".into()), None).is_err());
        assert!(core.hosts().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[derive(Debug, PartialEq, Eq)]
    struct FrameInPlaceCall {
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        address: u64,
        stride: u32,
    }

    #[derive(Default)]
    struct TestDesktopOutput {
        resized: Mutex<Option<(u32, u32)>>,
        frames_in_place: Mutex<Vec<FrameInPlaceCall>>,
        closed: Mutex<Vec<DisconnectReason>>,
        clipboard: Mutex<Vec<String>>,
        notices: Mutex<Vec<DesktopNotice>>,
    }

    impl DesktopOutput for TestDesktopOutput {
        fn resized(&self, width: u32, height: u32) {
            *self.resized.lock().unwrap() = Some((width, height));
        }
        fn frame(&self, _x: u32, _y: u32, _w: u32, _h: u32, _bgra: Vec<u8>) {}
        fn frame_in_place(&self, x: u32, y: u32, w: u32, h: u32, address: u64, stride: u32) {
            self.frames_in_place.lock().unwrap().push(FrameInPlaceCall { x, y, w, h, address, stride });
        }
        fn clipboard(&self, text: String) {
            self.clipboard.lock().unwrap().push(text);
        }
        fn closed(&self, reason: DisconnectReason) {
            self.closed.lock().unwrap().push(reason);
        }
        fn displays(&self, _displays: Vec<RemoteDisplay>, _shown: Option<u32>) {}
        fn notice(&self, notice: DesktopNotice) {
            self.notices.lock().unwrap().push(notice);
        }
    }

    #[test]
    fn desk_adapter_maps_session_end_to_disconnect_reason() {
        let out = Arc::new(TestDesktopOutput::default());
        let adapter = DeskAdapter(out.clone());

        adapter.on_ended(SessionEnd::ScreenLocked("locked".into()));
        adapter.on_ended(SessionEnd::Ended(Some("server closed".into())));
        adapter.on_ended(SessionEnd::Ended(None));
        adapter.on_closed(Some("vnc closed".into()));
        adapter.on_closed(None);

        assert_eq!(
            *out.closed.lock().unwrap(),
            vec![
                DisconnectReason::ScreenLocked { message: "locked".into() },
                DisconnectReason::Ended { message: Some("server closed".into()) },
                DisconnectReason::Ended { message: None },
                DisconnectReason::Ended { message: Some("vnc closed".into()) },
                DisconnectReason::Ended { message: None },
            ]
        );
    }

    #[test]
    fn desk_adapter_frame_in_place_forwards_valid_tight_and_strided_rectangles() {
        let out = Arc::new(TestDesktopOutput::default());
        let adapter = DeskAdapter(out.clone());

        // Tightly packed: 4x3 BGRA, stride == w * 4 == 16, exact len == 48.
        let tight = [0xAAu8; 48];
        adapter.on_frame_in_place(10, 20, 4, 3, &tight, 16);

        // Strided (stride > w * 4) with exact minimum length: (2 - 1) * 20 + 3 * 4 == 32.
        let strided_exact = [0xBBu8; 32];
        adapter.on_frame_in_place(5, 6, 3, 2, &strided_exact, 20);

        // Single row with stride > w * 4 only requires w * 4 bytes.
        let single_row = [0xCCu8; 12];
        adapter.on_frame_in_place(1, 2, 3, 1, &single_row, 64);

        // Slice into a larger framebuffer (bgra.len() > required_len).
        let larger = [0xDDu8; 100];
        adapter.on_frame_in_place(7, 8, 2, 2, &larger[12..], 32);

        assert_eq!(
            *out.frames_in_place.lock().unwrap(),
            vec![
                FrameInPlaceCall { x: 10, y: 20, w: 4, h: 3, address: tight.as_ptr() as u64, stride: 16 },
                FrameInPlaceCall { x: 5, y: 6, w: 3, h: 2, address: strided_exact.as_ptr() as u64, stride: 20 },
                FrameInPlaceCall { x: 1, y: 2, w: 3, h: 1, address: single_row.as_ptr() as u64, stride: 64 },
                FrameInPlaceCall { x: 7, y: 8, w: 2, h: 2, address: larger[12..].as_ptr() as u64, stride: 32 },
            ]
        );
    }

    #[test]
    fn desk_adapter_frame_in_place_ignores_empty_rectangles() {
        let out = Arc::new(TestDesktopOutput::default());
        let adapter = DeskAdapter(out.clone());
        let buf = [0u8; 64];

        adapter.on_frame_in_place(0, 0, 0, 4, &buf, 16);
        adapter.on_frame_in_place(0, 0, 4, 0, &buf, 16);
        adapter.on_frame_in_place(0, 0, 0, 0, &[], 0);

        assert!(out.frames_in_place.lock().unwrap().is_empty());
    }

    #[test]
    fn desk_adapter_frame_in_place_rejects_invalid_stride() {
        let out = Arc::new(TestDesktopOutput::default());
        let adapter = DeskAdapter(out.clone());
        let buf = [0u8; 128];

        // stride < w * 4 (15 < 16)
        adapter.on_frame_in_place(0, 0, 4, 2, &buf, 15);
        // stride == 0 with non-empty rectangle
        adapter.on_frame_in_place(0, 0, 1, 1, &buf, 0);
        // stride > u32::MAX (on 64-bit targets)
        #[cfg(target_pointer_width = "64")]
        adapter.on_frame_in_place(0, 0, 1, 1, &buf, (u32::MAX as usize) + 1);

        assert!(out.frames_in_place.lock().unwrap().is_empty());
    }

    #[test]
    fn desk_adapter_frame_in_place_rejects_short_buffer() {
        let out = Arc::new(TestDesktopOutput::default());
        let adapter = DeskAdapter(out.clone());

        // Tightly packed, 1 byte short (needs 32).
        let short_tight = [0u8; 31];
        adapter.on_frame_in_place(0, 0, 4, 2, &short_tight, 16);

        // Strided, 1 byte short: (2 - 1) * 20 + 3 * 4 == 32, buffer is 31.
        let short_strided = [0u8; 31];
        adapter.on_frame_in_place(0, 0, 3, 2, &short_strided, 20);

        // Empty slice for non-empty rectangle.
        adapter.on_frame_in_place(0, 0, 1, 1, &[], 4);

        assert!(out.frames_in_place.lock().unwrap().is_empty());
    }

    #[test]
    fn desk_adapter_frame_in_place_rejects_arithmetic_overflow() {
        let out = Arc::new(TestDesktopOutput::default());
        let adapter = DeskAdapter(out.clone());
        let buf = [0u8; 64];

        // w * 4 overflows u32 and exceeds stride.
        adapter.on_frame_in_place(0, 0, u32::MAX, 1, &buf, u32::MAX as usize);
        adapter.on_frame_in_place(0, 0, (u32::MAX / 4) + 1, 1, &buf, u32::MAX as usize);

        // (h - 1) * stride overflows usize.
        adapter.on_frame_in_place(0, 0, 1, u32::MAX, &buf, usize::MAX);
        adapter.on_frame_in_place(0, 0, 1, 2, &buf, usize::MAX);

        // Large valid-typed h and stride whose required length exceeds buffer (and overflows 32-bit usize).
        adapter.on_frame_in_place(0, 0, 1, u32::MAX, &buf, u32::MAX as usize);

        assert!(out.frames_in_place.lock().unwrap().is_empty());
    }

    #[test]
    fn fake_server_close_reports_ended_disconnect_reason() {
        let srv = rz_vnc::fake_server::FakeServer::start(0, 320, 200, None).unwrap();
        let dir = std::env::temp_dir().join(format!("rz-core-test-{}", uuid::Uuid::new_v4()));
        let core = Core::new(dir.to_string_lossy().into_owned());
        let host = Host {
            id: new_host_id(),
            name: "test".into(),
            address: "127.0.0.1".into(),
            tailnet: false,
            ssh_enabled: false,
            ssh_port: 22,
            ssh_user: String::new(),
            desktop: DesktopKind::Vnc,
            desktop_port: srv.port,
            desktop_user: String::new(),
        };
        let out = Arc::new(TestDesktopOutput::default());
        let desktop = core
            .open_desktop(host, None, None, 320, 200, PictureQuality::Adaptive, out.clone())
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while out.resized.lock().unwrap().is_none() {
            assert!(Instant::now() < deadline, "timed out waiting for resize");
            std::thread::sleep(Duration::from_millis(10));
        }

        desktop.close();

        let deadline = Instant::now() + Duration::from_secs(5);
        while out.closed.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline, "timed out waiting for closed");
            std::thread::sleep(Duration::from_millis(10));
        }

        let reasons = out.closed.lock().unwrap();
        assert_eq!(reasons.len(), 1);
        assert!(matches!(reasons[0], DisconnectReason::Ended { .. }), "expected Ended, got {:?}", reasons[0]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct NoopDesktopOutput;
    impl DesktopOutput for NoopDesktopOutput {
        fn resized(&self, _width: u32, _height: u32) {}
        fn frame(&self, _x: u32, _y: u32, _w: u32, _h: u32, _bgra: Vec<u8>) {}
        fn frame_in_place(&self, _x: u32, _y: u32, _w: u32, _h: u32, _address: u64, _stride: u32) {}
        fn clipboard(&self, _text: String) {}
        fn closed(&self, _reason: DisconnectReason) {}
        fn displays(&self, _displays: Vec<RemoteDisplay>, _shown: Option<u32>) {}
        fn notice(&self, _notice: DesktopNotice) {}
    }

    struct RecordingSideChannel {
        commands: Mutex<Vec<String>>,
        response: Result<String, String>,
    }

    impl RecordingSideChannel {
        fn ok(out: &str) -> Arc<Self> {
            Arc::new(Self { commands: Mutex::new(Vec::new()), response: Ok(out.into()) })
        }

        fn err(msg: &str) -> Arc<Self> {
            Arc::new(Self { commands: Mutex::new(Vec::new()), response: Err(msg.into()) })
        }

        fn commands(&self) -> Vec<String> {
            self.commands.lock().unwrap().clone()
        }
    }

    impl remote::SideChannel for RecordingSideChannel {
        fn run(&self, command: &str) -> Result<String, CoreError> {
            self.commands.lock().unwrap().push(command.to_string());
            match &self.response {
                Ok(out) => Ok(out.clone()),
                Err(msg) => Err(CoreError::Connection { message: msg.clone() }),
            }
        }
    }

    #[test]
    fn core_remote_os_without_tailnet_uses_protocol_and_desktop_user() {
        let (core, dir) = temp_core("remote-os");
        assert_eq!(core.remote_os(Host { desktop: DesktopKind::Rdp, desktop_user: "alice".into(), ..mac("r") }), RemoteOs::Linux);
        assert_eq!(core.remote_os(Host { desktop: DesktopKind::Vnc, desktop_user: String::new(), ..mac("v1") }), RemoteOs::Linux);
        assert_eq!(core.remote_os(Host { desktop: DesktopKind::Vnc, desktop_user: "alice".into(), ..mac("v2") }), RemoteOs::Mac);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_desktop_against_fake_vnc_reports_capabilities() {
        let (core, dir) = temp_core("desktop-caps");
        let server = rz_vnc::fake_server::FakeServer::start(0, 640, 480, None).unwrap();
        let linux_host = Host {
            id: "vnc-lin".into(),
            name: "Linux VNC".into(),
            address: "127.0.0.1".into(),
            tailnet: false,
            ssh_enabled: false,
            ssh_port: 22,
            ssh_user: String::new(),
            desktop: DesktopKind::Vnc,
            desktop_port: server.port,
            desktop_user: String::new(),
        };
        let d = core
            .open_desktop(linux_host, None, None, 640, 480, PictureQuality::Adaptive, Arc::new(NoopDesktopOutput))
            .unwrap();
        assert_eq!(
            d.capabilities(),
            SessionCapabilities {
                remote_os: RemoteOs::Linux,
                mac_screen_sharing: false,
                resize: false,
                command_is_control: true,
                clipboard: ClipboardRoute::Protocol,
            }
        );
        assert_eq!(d.mac_major_version(), None);
        assert!(!d.open_app_grid());
        d.close();

        let mac_host = Host {
            id: "vnc-mac".into(),
            name: "Mac VNC".into(),
            address: "127.0.0.1".into(),
            tailnet: false,
            ssh_enabled: false,
            ssh_port: 22,
            ssh_user: String::new(),
            desktop: DesktopKind::Vnc,
            desktop_port: server.port,
            desktop_user: "hallgeir".into(),
        };
        let d = core
            .open_desktop(mac_host, None, None, 640, 480, PictureQuality::Adaptive, Arc::new(NoopDesktopOutput))
            .unwrap();
        assert_eq!(
            d.capabilities(),
            SessionCapabilities {
                remote_os: RemoteOs::Mac,
                mac_screen_sharing: false,
                resize: false,
                command_is_control: false,
                clipboard: ClipboardRoute::MacOverSsh,
            }
        );
        assert_eq!(d.mac_major_version(), None);
        assert!(!d.open_app_grid());
        d.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn desktop_side_channel_methods_run_expected_commands() {
        let server = rz_vnc::fake_server::FakeServer::start(0, 640, 480, None).unwrap();
        let socket = Socket::connect_tcp(&format!("127.0.0.1:{}", server.port), Duration::from_secs(5)).unwrap();
        let creds = rz_vnc::Credentials { username: String::new(), password: String::new() };
        let sink = Arc::new(DeskAdapter(Arc::new(NoopDesktopOutput)));
        let vnc = rz_vnc::VncSession::connect_with(socket, &creds, None, rz_vnc::Quality::Adaptive, sink).unwrap();

        let ok_sc = RecordingSideChannel::ok("26.1\n");
        let caps = remote::session_capabilities(RemoteOs::Mac, DesktopKind::Vnc, true);
        let desktop = Desktop::new(
            Arc::new(desktop::VncBackend::new(vnc)),
            caps,
            Some(ok_sc.clone()),
            Arc::new(NoopDesktopOutput),
            mac_clipboard::Timings::default(),
        );
        assert_eq!(desktop.capabilities(), caps);
        assert_eq!(desktop.mac_major_version(), Some(26));
        assert!(desktop.open_app_grid());
        assert_eq!(
            ok_sc.commands(),
            vec![remote::MAC_VERSION_COMMAND, remote::OPEN_APP_GRID_COMMAND]
        );
        desktop.close();

        let socket = Socket::connect_tcp(&format!("127.0.0.1:{}", server.port), Duration::from_secs(5)).unwrap();
        let sink = Arc::new(DeskAdapter(Arc::new(NoopDesktopOutput)));
        let vnc = rz_vnc::VncSession::connect_with(socket, &creds, None, rz_vnc::Quality::Adaptive, sink).unwrap();
        let err_sc = RecordingSideChannel::err("remote login disabled");
        let desktop = Desktop::new(
            Arc::new(desktop::VncBackend::new(vnc)),
            caps,
            Some(err_sc.clone()),
            Arc::new(NoopDesktopOutput),
            mac_clipboard::Timings::default(),
        );
        assert_eq!(desktop.mac_major_version(), None);
        assert!(!desktop.open_app_grid());
        assert_eq!(
            err_sc.commands(),
            vec![remote::MAC_VERSION_COMMAND, remote::OPEN_APP_GRID_COMMAND]
        );
        desktop.close();
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "rz-core-test-{label}-{}-{}",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }

        fn as_str(&self) -> String {
            self.0.to_string_lossy().into_owned()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sample_host(id: &str, name: &str, address: &str) -> Host {
        Host {
            id: id.into(),
            name: name.into(),
            address: address.into(),
            tailnet: false,
            ssh_enabled: true,
            ssh_port: 22,
            ssh_user: "alice".into(),
            desktop: DesktopKind::Vnc,
            desktop_port: 5900,
            desktop_user: "alice".into(),
        }
    }

    fn dir_entries(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn host_crud_reload_and_no_temp_files() {
        let dir = TempDir::new("crud");
        let core = Core::new(dir.as_str());
        assert!(core.hosts().is_empty());

        // Create
        let h1 = sample_host("id-1", "Mac Studio", "mac.local");
        core.save_host(h1).unwrap();
        let list = core.hosts();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "id-1");
        assert_eq!(list[0].name, "Mac Studio");
        assert_eq!(list[0].address, "mac.local");
        assert_eq!(dir_entries(dir.path()), vec!["hosts.json"]);

        // Update same ID in place
        let mut h1_updated = sample_host("id-1", "Mac Studio Updated", "100.64.0.10");
        h1_updated.tailnet = true;
        h1_updated.desktop = DesktopKind::Rdp;
        h1_updated.desktop_port = 3389;
        core.save_host(h1_updated).unwrap();
        let list = core.hosts();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Mac Studio Updated");
        assert_eq!(list[0].address, "100.64.0.10");
        assert!(list[0].tailnet);
        assert_eq!(list[0].desktop, DesktopKind::Rdp);
        assert_eq!(list[0].desktop_port, 3389);
        assert_eq!(dir_entries(dir.path()), vec!["hosts.json"]);

        // Add second host
        let h2 = sample_host("id-2", "Fedora Box", "fedora.ts.net");
        core.save_host(h2).unwrap();
        assert_eq!(core.hosts().len(), 2);

        // Reload in a fresh Core instance
        let reloaded = Core::new(dir.as_str());
        let list = reloaded.hosts();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "id-1");
        assert_eq!(list[0].name, "Mac Studio Updated");
        assert_eq!(list[1].id, "id-2");
        assert_eq!(list[1].address, "fedora.ts.net");

        // Delete one host and verify persistence + clean directory
        reloaded.delete_host("id-1".into()).unwrap();
        let list = reloaded.hosts();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "id-2");
        assert_eq!(dir_entries(dir.path()), vec!["hosts.json"]);

        // Deleting a non-existent ID is a clean no-op
        reloaded.delete_host("missing".into()).unwrap();
        assert_eq!(reloaded.hosts().len(), 1);

        let reloaded_again = Core::new(dir.as_str());
        assert_eq!(reloaded_again.hosts().len(), 1);
        assert_eq!(reloaded_again.hosts()[0].id, "id-2");
    }

    #[test]
    fn missing_and_corrupt_hosts_file_fall_back_to_empty() {
        // Missing hosts.json
        let missing_dir = TempDir::new("missing");
        let core = Core::new(missing_dir.as_str());
        assert!(core.hosts().is_empty());

        // Corrupt hosts.json
        let corrupt_dir = TempDir::new("corrupt");
        std::fs::write(corrupt_dir.path().join("hosts.json"), b"{not valid json").unwrap();
        let core = Core::new(corrupt_dir.as_str());
        assert!(core.hosts().is_empty());

        // Saving afterwards recovers cleanly and leaves no temp files
        core.save_host(sample_host("id-ok", "Recovered", "10.0.0.5")).unwrap();
        assert_eq!(dir_entries(corrupt_dir.path()), vec!["hosts.json"]);
        let reloaded = Core::new(corrupt_dir.as_str());
        assert_eq!(reloaded.hosts().len(), 1);
        assert_eq!(reloaded.hosts()[0].id, "id-ok");
    }

    #[test]
    fn failed_atomic_save_cleans_up_temp_file_and_keeps_state() {
        let dir = TempDir::new("atomic-fail");
        // Make hosts.json a directory so atomic rename over it fails on Unix.
        std::fs::create_dir(dir.path().join("hosts.json")).unwrap();

        let core = Core::new(dir.as_str());
        let err = core.save_host(sample_host("id-1", "Blocked", "10.0.0.9")).unwrap_err();
        assert!(matches!(err, CoreError::Connection { .. }));
        // No temp file left behind, and in-memory hosts list stays consistent.
        assert_eq!(dir_entries(dir.path()), vec!["hosts.json"]);
        assert!(core.hosts().is_empty());
    }

    #[test]
    fn from_trust_error_maps_all_variants() {
        let unknown = CoreError::from(TrustError::Unknown {
            endpoint: "ssh:host:22".into(),
            fingerprint: "AA:BB".into(),
        });
        assert!(matches!(
            unknown,
            CoreError::UnknownIdentity { ref endpoint, ref fingerprint }
            if endpoint == "ssh:host:22" && fingerprint == "AA:BB"
        ));

        let changed = CoreError::from(TrustError::Changed {
            endpoint: "rdp:host:3389".into(),
            pinned: "AA:BB".into(),
            presented: "CC:DD".into(),
        });
        assert!(matches!(
            changed,
            CoreError::IdentityChanged { ref endpoint, ref pinned, ref presented }
            if endpoint == "rdp:host:3389" && pinned == "AA:BB" && presented == "CC:DD"
        ));

        let storage = CoreError::from(TrustError::Storage("disk full".into()));
        assert!(matches!(
            storage,
            CoreError::Connection { ref message } if message == "disk full"
        ));
    }

    #[test]
    fn from_ssh_error_maps_all_variants() {
        let unknown = CoreError::from(rz_ssh::SshError::Trust(TrustError::Unknown {
            endpoint: "ssh:box:22".into(),
            fingerprint: "11:22".into(),
        }));
        assert!(matches!(
            unknown,
            CoreError::UnknownIdentity { ref endpoint, ref fingerprint }
            if endpoint == "ssh:box:22" && fingerprint == "11:22"
        ));

        let changed = CoreError::from(rz_ssh::SshError::Trust(TrustError::Changed {
            endpoint: "ssh:box:22".into(),
            pinned: "11:22".into(),
            presented: "33:44".into(),
        }));
        assert!(matches!(
            changed,
            CoreError::IdentityChanged { ref endpoint, ref pinned, ref presented }
            if endpoint == "ssh:box:22" && pinned == "11:22" && presented == "33:44"
        ));

        let storage = CoreError::from(rz_ssh::SshError::Trust(TrustError::Storage("readonly".into())));
        assert!(matches!(
            storage,
            CoreError::Connection { ref message } if message == "readonly"
        ));

        let auth = CoreError::from(rz_ssh::SshError::AuthFailed("alice".into()));
        assert!(matches!(
            auth,
            CoreError::AuthFailed { ref message } if message.contains("alice")
        ));

        let other = CoreError::from(rz_ssh::SshError::Other("connection reset".into()));
        assert!(matches!(
            other,
            CoreError::Connection { ref message } if message == "connection reset"
        ));
    }

    #[test]
    fn from_vnc_error_maps_all_variants() {
        let unknown = CoreError::from(rz_vnc::VncError::Trust(TrustError::Unknown {
            endpoint: "vnc:pi:5900".into(),
            fingerprint: "AA".into(),
        }));
        assert!(matches!(
            unknown,
            CoreError::UnknownIdentity { ref endpoint, ref fingerprint }
            if endpoint == "vnc:pi:5900" && fingerprint == "AA"
        ));

        let changed = CoreError::from(rz_vnc::VncError::Trust(TrustError::Changed {
            endpoint: "vnc:pi:5900".into(),
            pinned: "AA".into(),
            presented: "BB".into(),
        }));
        assert!(matches!(
            changed,
            CoreError::IdentityChanged { ref endpoint, ref pinned, ref presented }
            if endpoint == "vnc:pi:5900" && pinned == "AA" && presented == "BB"
        ));

        let auth = CoreError::from(rz_vnc::VncError::AuthFailed("wrong password".into()));
        assert!(matches!(
            auth,
            CoreError::AuthFailed { ref message } if message == "wrong password"
        ));

        let io_err = CoreError::from(rz_vnc::VncError::Io(io::Error::other("eof")));
        assert!(matches!(
            io_err,
            CoreError::Connection { ref message } if message.contains("eof")
        ));

        let refused = CoreError::from(rz_vnc::VncError::Refused("screen locked".into()));
        assert!(matches!(
            refused,
            CoreError::Connection { ref message } if message.contains("screen locked")
        ));

        let unsupported = CoreError::from(rz_vnc::VncError::UnsupportedSecurity(vec![99]));
        assert!(matches!(
            unsupported,
            CoreError::Connection { ref message } if message.contains("99")
        ));

        let proto = CoreError::from(rz_vnc::VncError::Protocol("bad header".into()));
        assert!(matches!(
            proto,
            CoreError::Connection { ref message } if message.contains("bad header")
        ));
    }

    #[test]
    fn from_rdp_error_maps_all_variants() {
        let unknown = CoreError::from(rz_rdp::RdpError::Trust(TrustError::Unknown {
            endpoint: "rdp:gnome:3389".into(),
            fingerprint: "FF".into(),
        }));
        assert!(matches!(
            unknown,
            CoreError::UnknownIdentity { ref endpoint, ref fingerprint }
            if endpoint == "rdp:gnome:3389" && fingerprint == "FF"
        ));

        let changed = CoreError::from(rz_rdp::RdpError::Trust(TrustError::Changed {
            endpoint: "rdp:gnome:3389".into(),
            pinned: "FF".into(),
            presented: "00".into(),
        }));
        assert!(matches!(
            changed,
            CoreError::IdentityChanged { ref endpoint, ref pinned, ref presented }
            if endpoint == "rdp:gnome:3389" && pinned == "FF" && presented == "00"
        ));

        let auth = CoreError::from(rz_rdp::RdpError::AuthFailed("invalid credentials".into()));
        assert!(matches!(
            auth,
            CoreError::AuthFailed { ref message } if message == "invalid credentials"
        ));

        let io_err = CoreError::from(rz_rdp::RdpError::Io(io::Error::other("broken pipe")));
        assert!(matches!(
            io_err,
            CoreError::Connection { ref message } if message.contains("broken pipe")
        ));

        let other = CoreError::from(rz_rdp::RdpError::Other("nla failed".into()));
        assert!(matches!(
            other,
            CoreError::Connection { ref message } if message == "nla failed"
        ));
    }

    // ---------------------------------------------------------- Mac clipboard over SSH (#17)

    use mac_clipboard::{PBPASTE_COMMAND, Timings, base64, pbcopy_command};
    use rz_common::keymap::hid_to_keysym;
    use rz_vnc::fake_server::{Event, FakeServer};
    use std::sync::Condvar;

    const CMD: u16 = 0xE3;
    const CTRL: u16 = 0xE0;
    const KEY_A: u16 = 0x04;
    const KEY_C: u16 = 0x06;
    const KEY_V: u16 = 0x19;
    const KEY_X: u16 = 0x1B;

    /// A side channel whose `pbcopy` blocks until `open` is called, and whose
    /// `pbpaste` answers `pasteboard`.
    struct GatedSideChannel {
        commands: Mutex<Vec<String>>,
        gate: Mutex<bool>,
        opened: Condvar,
        pbcopy_fails: bool,
        pasteboard: String,
    }

    impl GatedSideChannel {
        fn new(pbcopy_fails: bool, pasteboard: &str) -> Arc<Self> {
            Arc::new(Self {
                commands: Mutex::new(Vec::new()),
                gate: Mutex::new(false),
                opened: Condvar::new(),
                pbcopy_fails,
                pasteboard: pasteboard.into(),
            })
        }
        fn open(&self) {
            *self.gate.lock().unwrap() = true;
            self.opened.notify_all();
        }
        fn commands(&self) -> Vec<String> {
            self.commands.lock().unwrap().clone()
        }
    }

    impl remote::SideChannel for GatedSideChannel {
        fn run(&self, command: &str) -> Result<String, CoreError> {
            self.commands.lock().unwrap().push(command.to_string());
            if command.ends_with("pbcopy") {
                let gate = self.gate.lock().unwrap();
                let _gate = self.opened.wait_timeout_while(gate, Duration::from_secs(10), |open| !*open).unwrap();
                return if self.pbcopy_fails { Err(conn("exit status 1")) } else { Ok(String::new()) };
            }
            if command == PBPASTE_COMMAND {
                return Ok(self.pasteboard.clone());
            }
            Ok(String::new())
        }
    }

    fn mac_caps() -> SessionCapabilities {
        remote::session_capabilities(RemoteOs::Mac, DesktopKind::Vnc, true)
    }

    fn timings(paste_wait_ms: u64, copy_pull_delay_ms: u64) -> Timings {
        Timings { paste_wait: Duration::from_millis(paste_wait_ms), copy_pull_delay: Duration::from_millis(copy_pull_delay_ms) }
    }

    /// A desktop over VNC to `server`, with an injected side channel and output.
    fn desktop_on(
        server: &FakeServer,
        caps: SessionCapabilities,
        side_channel: Option<Arc<dyn remote::SideChannel>>,
        out: Arc<TestDesktopOutput>,
        timings: Timings,
    ) -> Desktop {
        let socket = Socket::connect_tcp(&format!("127.0.0.1:{}", server.port), Duration::from_secs(5)).unwrap();
        let creds = rz_vnc::Credentials { username: String::new(), password: String::new() };
        let sink = Arc::new(DeskAdapter(out.clone()));
        let vnc = rz_vnc::VncSession::connect_with(socket, &creds, None, rz_vnc::Quality::Adaptive, sink).unwrap();
        Desktop::new(Arc::new(desktop::VncBackend::new(vnc)), caps, side_channel, out, timings)
    }

    fn wait_until(what: &str, ok: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ok() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn keys(server: &FakeServer) -> Vec<(u32, bool)> {
        server
            .events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                Event::Key { keysym, down } => Some((*keysym, *down)),
                _ => None,
            })
            .collect()
    }

    fn sym(hid: u16) -> u32 {
        hid_to_keysym(hid).unwrap()
    }

    #[test]
    fn mac_paste_waits_for_pbcopy_and_releases_keys_in_order() {
        for modifier in [CMD, CTRL] {
            let server = FakeServer::start(0, 320, 200, None).unwrap();
            let sc = GatedSideChannel::new(false, "");
            let out = Arc::new(TestDesktopOutput::default());
            let desktop = desktop_on(&server, mac_caps(), Some(sc.clone()), out.clone(), timings(10_000, 10_000));

            let started = Instant::now();
            desktop.set_clipboard("hei på deg".into());
            assert!(started.elapsed() < Duration::from_secs(1), "set_clipboard must not wait for pbcopy");
            wait_until("pbcopy", || sc.commands() == vec![pbcopy_command(&base64("hei på deg".as_bytes()))]);

            desktop.key(modifier, None, true);
            desktop.key(KEY_V, Some("v".into()), true);
            desktop.key(KEY_V, Some("v".into()), false);
            desktop.key(modifier, None, false);
            desktop.key(KEY_A, Some("a".into()), true);
            desktop.key(KEY_A, Some("a".into()), false);

            wait_until("modifier down", || keys(&server) == vec![(sym(modifier), true)]);
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(keys(&server), vec![(sym(modifier), true)], "paste must wait for pbcopy");

            sc.open();
            let expected = vec![
                (sym(modifier), true),
                ('v' as u32, true),
                ('v' as u32, false),
                (sym(modifier), false),
                ('a' as u32, true),
                ('a' as u32, false),
            ];
            wait_until("held keys", || keys(&server).len() == expected.len());
            assert_eq!(keys(&server), expected);
            assert!(out.notices.lock().unwrap().is_empty());
            desktop.close();
        }
    }

    #[test]
    fn mac_paste_is_let_through_when_pbcopy_hangs() {
        let server = FakeServer::start(0, 320, 200, None).unwrap();
        let sc = GatedSideChannel::new(false, "");
        let out = Arc::new(TestDesktopOutput::default());
        let desktop = desktop_on(&server, mac_caps(), Some(sc.clone()), out.clone(), timings(150, 10_000));

        desktop.set_clipboard("text".into());
        wait_until("pbcopy", || sc.commands().len() == 1);
        let held_at = Instant::now();
        desktop.key(CMD, None, true);
        desktop.key(KEY_V, Some("v".into()), true);
        desktop.key(KEY_V, Some("v".into()), false);
        wait_until("paste after the wait", || keys(&server).len() == 3);
        assert!(held_at.elapsed() >= Duration::from_millis(150), "released before the wait was over");
        assert_eq!(keys(&server), vec![(sym(CMD), true), ('v' as u32, true), ('v' as u32, false)]);

        // Keys after the release go straight through, even while pbcopy still hangs.
        desktop.key(KEY_A, Some("a".into()), true);
        wait_until("next key", || keys(&server).len() == 4);
        sc.open();
        desktop.close();
    }

    #[test]
    fn mac_paste_without_pending_pbcopy_is_not_held() {
        let server = FakeServer::start(0, 320, 200, None).unwrap();
        let sc = GatedSideChannel::new(false, "");
        let out = Arc::new(TestDesktopOutput::default());
        let desktop = desktop_on(&server, mac_caps(), Some(sc.clone()), out.clone(), timings(10_000, 10_000));
        desktop.key(CMD, None, true);
        desktop.key(KEY_V, Some("v".into()), true);
        wait_until("paste", || keys(&server) == vec![(sym(CMD), true), ('v' as u32, true)]);
        assert!(sc.commands().is_empty());
        desktop.close();
    }

    #[test]
    fn mac_copy_and_cut_pull_the_clipboard_after_the_delay() {
        for key in [KEY_C, KEY_X] {
            let server = FakeServer::start(0, 320, 200, None).unwrap();
            let sc = GatedSideChannel::new(false, "from the mac");
            let out = Arc::new(TestDesktopOutput::default());
            let desktop = desktop_on(&server, mac_caps(), Some(sc.clone()), out.clone(), timings(10_000, 100));

            let pressed = Instant::now();
            desktop.key(CMD, None, true);
            desktop.key(key, Some("c".into()), true);
            wait_until("pulled clipboard", || !out.clipboard.lock().unwrap().is_empty());
            assert!(pressed.elapsed() >= Duration::from_millis(100), "pbpaste ran before the delay");
            assert_eq!(sc.commands(), vec![PBPASTE_COMMAND]);
            assert_eq!(*out.clipboard.lock().unwrap(), vec!["from the mac".to_string()]);
            // The copy itself reached the Mac at once.
            assert_eq!(keys(&server).len(), 2);
            desktop.close();
        }
    }

    #[test]
    fn mac_copy_needs_command_and_ignores_an_empty_clipboard() {
        let server = FakeServer::start(0, 320, 200, None).unwrap();
        let sc = GatedSideChannel::new(false, "");
        let out = Arc::new(TestDesktopOutput::default());
        let desktop = desktop_on(&server, mac_caps(), Some(sc.clone()), out.clone(), timings(10_000, 20));

        // Control+C and a plain C do not read the Mac's clipboard.
        desktop.key(CTRL, None, true);
        desktop.key(KEY_C, Some("c".into()), true);
        desktop.key(KEY_C, Some("c".into()), false);
        desktop.key(CTRL, None, false);
        desktop.key(KEY_C, Some("c".into()), true);
        desktop.key(KEY_C, Some("c".into()), false);
        // Command+C does, but an empty clipboard is not passed on.
        desktop.key(CMD, None, true);
        desktop.key(KEY_C, Some("c".into()), true);
        wait_until("pbpaste", || sc.commands() == vec![PBPASTE_COMMAND]);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(sc.commands(), vec![PBPASTE_COMMAND]);
        assert!(out.clipboard.lock().unwrap().is_empty());
        desktop.close();
    }

    #[test]
    fn mac_remote_login_notice_comes_once_per_session() {
        // No SSH login: nothing runs, the notice comes once.
        let server = FakeServer::start(0, 320, 200, None).unwrap();
        let out = Arc::new(TestDesktopOutput::default());
        let desktop = desktop_on(&server, mac_caps(), None, out.clone(), timings(10_000, 20));
        desktop.set_clipboard("one".into());
        desktop.set_clipboard("two".into());
        desktop.key(CMD, None, true);
        desktop.key(KEY_V, Some("v".into()), true);
        desktop.key(KEY_C, Some("c".into()), true);
        wait_until("keys", || keys(&server).len() == 3);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(*out.notices.lock().unwrap(), vec![DesktopNotice::MacClipboardNeedsRemoteLogin]);
        assert!(out.clipboard.lock().unwrap().is_empty());
        desktop.close();

        // pbcopy fails (Remote Login off): the notice comes once, and a paste is let through.
        let sc = GatedSideChannel::new(true, "");
        sc.open();
        let out = Arc::new(TestDesktopOutput::default());
        let desktop = desktop_on(&server, mac_caps(), Some(sc.clone()), out.clone(), timings(10_000, 10_000));
        desktop.set_clipboard("one".into());
        desktop.set_clipboard("two".into());
        wait_until("both pbcopy runs", || sc.commands().len() == 2);
        wait_until("notice", || !out.notices.lock().unwrap().is_empty());
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(*out.notices.lock().unwrap(), vec![DesktopNotice::MacClipboardNeedsRemoteLogin]);
        desktop.close();
    }

    #[test]
    fn mac_clipboard_text_over_the_limit_is_not_sent() {
        let server = FakeServer::start(0, 320, 200, None).unwrap();
        let sc = GatedSideChannel::new(false, "");
        sc.open();
        let out = Arc::new(TestDesktopOutput::default());
        let desktop = desktop_on(&server, mac_caps(), Some(sc.clone()), out.clone(), timings(10_000, 10_000));

        // 299 998 bytes are 400 000 base64 characters: too long, as before.
        let too_long = "a".repeat(299_998);
        assert_eq!(base64(too_long.as_bytes()).len(), mac_clipboard::MAX_CLIPBOARD_BASE64);
        desktop.set_clipboard(too_long);
        desktop.key(CMD, None, true);
        desktop.key(KEY_V, Some("v".into()), true);
        wait_until("paste goes through", || keys(&server).len() == 2);
        assert!(sc.commands().is_empty());
        assert!(out.notices.lock().unwrap().is_empty());

        // 299 997 bytes are 399 996 characters: sent.
        let fits = "a".repeat(299_997);
        desktop.set_clipboard(fits.clone());
        wait_until("pbcopy", || sc.commands() == vec![pbcopy_command(&base64(fits.as_bytes()))]);
        desktop.close();
    }

    #[test]
    fn protocol_clipboard_route_is_unchanged() {
        let server = FakeServer::start(0, 320, 200, None).unwrap();
        let sc = GatedSideChannel::new(false, "from ssh");
        let out = Arc::new(TestDesktopOutput::default());
        let caps = remote::session_capabilities(RemoteOs::Linux, DesktopKind::Vnc, false);
        assert_eq!(caps.clipboard, ClipboardRoute::Protocol);
        let desktop = desktop_on(&server, caps, Some(sc.clone()), out.clone(), timings(10_000, 20));

        desktop.set_clipboard("hello".into());
        wait_until("clipboard over VNC", || server.events.lock().unwrap().contains(&Event::Clipboard("hello".into())));
        wait_until("echo", || *out.clipboard.lock().unwrap() == vec!["echo: hello".to_string()]);
        desktop.key(CTRL, None, true);
        desktop.key(KEY_V, Some("v".into()), true);
        desktop.key(CMD, None, true);
        desktop.key(KEY_C, Some("c".into()), true);
        wait_until("keys", || keys(&server).len() == 4);
        std::thread::sleep(Duration::from_millis(60));
        assert!(sc.commands().is_empty(), "the protocol route never uses SSH");
        assert_eq!(*out.clipboard.lock().unwrap(), vec!["echo: hello".to_string()]);
        assert!(out.notices.lock().unwrap().is_empty());
        desktop.close();
    }
}
