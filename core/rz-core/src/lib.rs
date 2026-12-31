//! The one library every Remote Zen app links: saved hosts, the embedded
//! tailnet node, the trust store, and terminal/desktop sessions. Exposed to
//! Swift (and later other languages) through UniFFI.

mod desktop;
mod dialer;
mod ffi;
mod hosts;
mod mac_clipboard;
mod remote;
mod tailnet_view;
mod terminal;

use dialer::Dialer;
use ffi::{DeskAdapter, TermAdapter};
use rz_common::{NewKeyPolicy, Socket, TrustStore};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

uniffi::setup_scaffolding!();

pub use desktop::Desktop;
pub(crate) use ffi::conn;
pub use ffi::{
    CoreError, DesktopKind, DesktopOutput, DisconnectReason, Host, PictureQuality, RemoteDisplay,
    Services, TailnetPeer, TailnetStatus, TerminalOutput, UploadProgress, new_host_id,
    start_test_vnc_server,
};
pub use mac_clipboard::DesktopNotice;
pub use remote::{ClipboardRoute, RemoteOs, SessionCapabilities, SshLogin, resolve_ssh_login};
pub use tailnet_view::{LocalDevice, TailnetView, peer_matches_host};
pub use terminal::Terminal;

// ------------------------------------------------------------------ core

#[derive(uniffi::Object)]
pub struct Core {
    dir: PathBuf,
    hosts: hosts::HostStore,
    trust: Arc<TrustStore>,
    rt: Arc<tokio::runtime::Runtime>,
    tailnet: Arc<Mutex<Option<Arc<rz_net::Node>>>>,
    dialer: Arc<dyn Dialer>,
    local_device: Mutex<LocalDevice>,
}

#[uniffi::export]
impl Core {
    /// `data_dir`: where hosts, pins and the tailnet identity live (the app's
    /// Application Support folder).
    #[uniffi::constructor]
    pub fn new(data_dir: String) -> Arc<Core> {
        let tailnet = Arc::new(Mutex::new(None));
        let dialer: Arc<dyn Dialer> = Arc::new(dialer::DefaultDialer::new(tailnet.clone()));
        Self::build(PathBuf::from(data_dir), tailnet, dialer)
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
    pub fn set_host_login(
        &self,
        id: String,
        ssh_user: Option<String>,
        desktop_user: Option<String>,
    ) -> Result<Host, CoreError> {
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
        let node = rz_net::Node::new(
            dir.to_str().unwrap_or("."),
            &dialer::device_name(),
            false,
            Some(log.into_raw_fd()),
        )
        .map_err(conn)?;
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
                self_name: st["Self"]["DNSName"]
                    .as_str()
                    .map(|s| s.trim_end_matches('.').to_string())
                    .filter(|s| !s.is_empty()),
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
        let Some(node) = self.tailnet.lock().unwrap().clone() else {
            return Services { ssh: false, rdp: false, vnc: false };
        };
        let Some(ip) = peer.ip else {
            return Services { ssh: false, rdp: false, vnc: false };
        };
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
        terminal::run_unlock(&self.rt, self.dialer.as_ref(), &self.trust, &host, ssh_password)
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
        let items = paths
            .iter()
            .map(|p| terminal::upload_item(std::path::Path::new(p)))
            .collect::<Result<Vec<_>, _>>()
            .map_err(conn)?;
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
        terminal::exec_ssh_command(&self.rt, self.dialer.as_ref(), &self.trust, &host, &ssh_password, &command)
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
        Ok(Arc::new(Terminal::new(s)))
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
        if host.desktop == DesktopKind::None {
            return Err(conn("this host has no desktop set up"));
        }
        let mut remote_os = self.remote_os(host.clone());
        let side_channel = remote::resolve_ssh_login_ref(&host, remote_os, ssh_password.clone(), password.clone())
            .map(|login| self.ssh_side_channel(&host, login));
        if host.desktop == DesktopKind::Rdp
            && host.ssh_enabled
            && let Some(pw) = ssh_password
            && let Err(e) = terminal::run_unlock(&self.rt, self.dialer.as_ref(), &self.trust, &host, pw)
        {
            eprintln!("remote-zen: unlocking {} over SSH: {e}", host.address);
        }
        let sink = Arc::new(DeskAdapter(view.clone()));
        let password = password.unwrap_or_default();
        let backend: Arc<dyn desktop::DesktopBackend> = match host.desktop {
            DesktopKind::None => unreachable!("checked above"),
            DesktopKind::Vnc => {
                let (socket, policy) = self.dial(&host, host.desktop_port)?;
                let creds = rz_vnc::Credentials { username: host.desktop_user.clone(), password };
                // Encrypted logins (VeNCrypt, e.g. wayvnc on a Raspberry Pi) pin the server's certificate.
                let pin = rz_vnc::TlsPin {
                    host: host.address.clone(),
                    port: host.desktop_port,
                    policy,
                    store: self.trust.clone(),
                };
                let s = rz_vnc::VncSession::connect_with(socket, &creds, Some(&pin), quality.into(), sink)?;
                Arc::new(desktop::VncBackend::new(s))
            }
            DesktopKind::Rdp => {
                let (socket, policy) = self.dial(&host, host.desktop_port)?;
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
            DesktopKind::TailRemote => {
                let s = self.open_tailremote(&host, password, sink)?;
                // The host says what it is, also when the tailnet doesn't know it.
                remote_os = if s.is_mac() { RemoteOs::Mac } else { RemoteOs::Linux };
                Arc::new(desktop::TailRemoteBackend(s))
            }
        };
        let capabilities = remote::session_capabilities(remote_os, host.desktop, backend.is_mac());
        Ok(Arc::new(Desktop::new(backend, capabilities, side_channel, view, mac_clipboard::Timings::default())))
    }
}

impl Core {
    fn build(
        dir: PathBuf,
        tailnet: Arc<Mutex<Option<Arc<rz_net::Node>>>>,
        dialer: Arc<dyn Dialer>,
    ) -> Arc<Core> {
        let _ = std::fs::create_dir_all(&dir);
        let hosts = hosts::HostStore::open(dir.clone());
        Arc::new(Core {
            trust: Arc::new(TrustStore::open(dir.join("trust.txt"))),
            hosts,
            rt: Arc::new(
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("runtime"),
            ),
            tailnet,
            dialer,
            local_device: Mutex::new(LocalDevice::default()),
            dir,
        })
    }

    /// Internal constructor that injects a custom [`Dialer`] for in-process testing.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new_with_dialer(data_dir: impl Into<PathBuf>, dialer: Arc<dyn Dialer>) -> Arc<Core> {
        Self::build(data_dir.into(), Arc::new(Mutex::new(None)), dialer)
    }

    #[cfg(test)]
    pub(crate) fn trust_store(&self) -> &Arc<TrustStore> {
        &self.trust
    }

    fn open_tailremote(
        &self,
        host: &Host,
        access_code: String,
        sink: Arc<DeskAdapter>,
    ) -> Result<rz_tailremote::TailRemoteSession, CoreError> {
        let decoder = desktop::video_decoder()?;
        let opts = rz_tailremote::TailRemoteOptions {
            host: host.address.clone(),
            port: host.desktop_port,
            access_code,
            fps: 60,
        };
        let (dialer, host) = (self.dialer.clone(), host.clone());
        let dial = move || match dialer::dial_through_tailscale_app(&*dialer, &host, host.desktop_port) {
            Err(CoreError::Connection { message }) => Err(std::io::Error::other(message)),
            r => r.map_err(|e| std::io::Error::other(e.to_string())),
        };
        Ok(rz_tailremote::connect(Box::new(dial), &opts, decoder, sink)?)
    }

    fn dial(&self, host: &Host, port: u16) -> Result<(Socket, NewKeyPolicy), CoreError> {
        self.dialer.dial(host, port)
    }

    fn ssh_side_channel(&self, host: &Host, login: SshLogin) -> Arc<dyn remote::SideChannel> {
        let mut ssh_host = host.clone();
        ssh_host.ssh_user = login.user;
        Arc::new(terminal::SshSideChannel {
            rt: self.rt.clone(),
            dialer: self.dialer.clone(),
            trust: self.trust.clone(),
            host: ssh_host,
            password: login.password,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mac_clipboard::{PBPASTE_COMMAND, Timings, base64, pbcopy_command};
    use rz_common::TrustOutcome;
    use rz_common::keymap::hid_to_keysym;
    use rz_vnc::fake_server::{Event, FakeServer};
    use std::sync::Condvar;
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

    #[derive(Default)]
    struct TestDesktopOutput {
        resized: Mutex<Option<(u32, u32)>>,
        frames: Mutex<Vec<(u32, u32, u32, u32)>>,
        closed: Mutex<Vec<DisconnectReason>>,
        clipboard: Mutex<Vec<String>>,
        notices: Mutex<Vec<DesktopNotice>>,
    }

    impl DesktopOutput for TestDesktopOutput {
        fn resized(&self, width: u32, height: u32) {
            *self.resized.lock().unwrap() = Some((width, height));
        }
        fn frame(&self, x: u32, y: u32, w: u32, h: u32, bgra: Vec<u8>) {
            assert_eq!(bgra.len(), (w * h * 4) as usize);
            self.frames.lock().unwrap().push((x, y, w, h));
        }
        fn frame_in_place(&self, x: u32, y: u32, w: u32, h: u32, address: u64, stride: u32) {
            assert_ne!(address, 0);
            assert!(stride >= w * 4);
            self.frames.lock().unwrap().push((x, y, w, h));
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

    struct RecordingLocalDialer {
        target_port: u16,
        calls: Mutex<Vec<(String, u16, NewKeyPolicy)>>,
    }

    impl RecordingLocalDialer {
        fn new(target_port: u16) -> Arc<Self> {
            Arc::new(Self { target_port, calls: Mutex::new(Vec::new()) })
        }

        fn calls(&self) -> Vec<(String, u16, NewKeyPolicy)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl Dialer for RecordingLocalDialer {
        fn dial(&self, host: &Host, port: u16) -> Result<(Socket, NewKeyPolicy), CoreError> {
            let policy = dialer::new_key_policy(host);
            self.calls.lock().unwrap().push((host.address.clone(), port, policy));
            let socket = Socket::connect_tcp(&format!("127.0.0.1:{}", self.target_port), Duration::from_secs(5))
                .map_err(conn)?;
            Ok((socket, policy))
        }
    }

    #[test]
    fn open_desktop_end_to_end_via_injected_dialer_and_fake_server() {
        let server = FakeServer::start(0, 320, 200, None).unwrap();
        let dir = TempDir::new("open-desktop-e2e");
        let dialer = RecordingLocalDialer::new(server.port);
        let core = Core::new_with_dialer(dir.path(), dialer.clone());

        let host = Host {
            id: new_host_id(),
            name: "Workstation".into(),
            address: "workstation.tail1234.ts.net".into(),
            tailnet: true,
            ssh_enabled: false,
            ssh_port: 22,
            ssh_user: String::new(),
            desktop: DesktopKind::Vnc,
            desktop_port: 5900,
            desktop_user: String::new(),
        };

        let out = Arc::new(TestDesktopOutput::default());
        let desktop = core
            .open_desktop(host, None, None, 320, 200, PictureQuality::Adaptive, out.clone())
            .unwrap();

        assert_eq!(
            dialer.calls(),
            vec![("workstation.tail1234.ts.net".into(), 5900, NewKeyPolicy::PinSilently)]
        );

        wait_until("resize", || *out.resized.lock().unwrap() == Some((320, 200)));
        wait_until("frame", || {
            out.frames.lock().unwrap().iter().any(|&(_, _, w, h)| w > 0 && h > 0)
        });

        desktop.pointer(42, 84, 1);
        desktop.key(KEY_A, Some("a".into()), true);
        desktop.key(KEY_A, Some("a".into()), false);
        desktop.set_clipboard("hello core".into());

        wait_until("pointer event", || {
            server.events.lock().unwrap().contains(&Event::Pointer { x: 42, y: 84, buttons: 1 })
        });
        wait_until("key events", || {
            let ev = server.events.lock().unwrap();
            ev.contains(&Event::Key { keysym: 'a' as u32, down: true })
                && ev.contains(&Event::Key { keysym: 'a' as u32, down: false })
        });
        wait_until("clipboard event", || {
            server.events.lock().unwrap().contains(&Event::Clipboard("hello core".into()))
        });
        wait_until("clipboard echo", || {
            *out.clipboard.lock().unwrap() == vec!["echo: hello core".to_string()]
        });

        desktop.close();
        wait_until("closed", || !out.closed.lock().unwrap().is_empty());
        let reasons = out.closed.lock().unwrap();
        assert_eq!(reasons.len(), 1);
        assert!(matches!(reasons[0], DisconnectReason::Ended { .. }), "expected Ended, got {:?}", reasons[0]);
    }

    #[test]
    fn open_desktop_rejects_desktop_kind_none_without_dialing() {
        let dir = TempDir::new("desktop-none");
        let dialer = RecordingLocalDialer::new(1);
        let core = Core::new_with_dialer(dir.path(), dialer.clone());

        let host = Host {
            id: new_host_id(),
            name: "Terminal Only".into(),
            address: "192.168.1.10".into(),
            tailnet: false,
            ssh_enabled: true,
            ssh_port: 22,
            ssh_user: "alice".into(),
            desktop: DesktopKind::None,
            desktop_port: 0,
            desktop_user: String::new(),
        };

        let err = core
            .open_desktop(host, None, None, 800, 600, PictureQuality::Adaptive, Arc::new(NoopDesktopOutput))
            .err()
            .expect("DesktopKind::None must fail");
        assert!(
            matches!(err, CoreError::Connection { ref message } if message.contains("no desktop")),
            "expected connection error mentioning no desktop, got {err:?}"
        );
        assert!(dialer.calls().is_empty(), "must not dial when DesktopKind::None");
    }

    /// Even a host marked as a tailnet one: its name may lead elsewhere, and
    /// TailRemote's access code would cross that network in the clear.
    #[test]
    fn the_tailscale_app_path_refuses_a_connection_that_goes_elsewhere() {
        let elsewhere = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let dialer = RecordingLocalDialer::new(elsewhere.local_addr().unwrap().port());
        let host = Host {
            id: new_host_id(),
            name: "Workstation".into(),
            address: "workstation".into(),
            tailnet: true,
            ssh_enabled: false,
            ssh_port: 22,
            ssh_user: String::new(),
            desktop: DesktopKind::TailRemote,
            desktop_port: 7444,
            desktop_user: String::new(),
        };
        let err = dialer::dial_through_tailscale_app(&*dialer, &host, host.desktop_port).expect_err("must be refused");
        assert!(matches!(err, CoreError::Connection { ref message } if message.contains("only over Tailscale")), "{err:?}");
        // It went past the embedded node, which can't carry the picture.
        assert_eq!(dialer.calls(), [("workstation".to_string(), 7444, NewKeyPolicy::AskFirst)]);
    }

    #[test]
    fn tofu_trust_pinning_flow_via_core_trust() {
        let dir = TempDir::new("tofu-trust");
        let core = Core::new(dir.as_str());
        let endpoint = "vnc:192.168.1.50:5900";
        let fp1 = "AA:BB:CC:DD";
        let fp2 = "11:22:33:44";

        // 1. Unknown endpoint under AskFirst returns UnknownIdentity.
        let err: CoreError = core
            .trust_store()
            .check(endpoint, fp1, NewKeyPolicy::AskFirst)
            .unwrap_err()
            .into();
        assert!(matches!(
            err,
            CoreError::UnknownIdentity { ref endpoint, ref fingerprint }
            if endpoint == "vnc:192.168.1.50:5900" && fingerprint == fp1
        ));

        // 2. Approving via Core::trust pins it on disk and subsequent checks match.
        core.trust(endpoint.into(), fp1.into()).unwrap();
        assert_eq!(
            core.trust_store().check(endpoint, fp1, NewKeyPolicy::AskFirst).unwrap(),
            TrustOutcome::Matched
        );

        // 3. Reloading Core from the same directory preserves the pin.
        let reloaded = Core::new(dir.as_str());
        assert_eq!(
            reloaded.trust_store().check(endpoint, fp1, NewKeyPolicy::AskFirst).unwrap(),
            TrustOutcome::Matched
        );

        // 4. Presenting a different fingerprint yields IdentityChanged.
        let changed: CoreError = reloaded
            .trust_store()
            .check(endpoint, fp2, NewKeyPolicy::AskFirst)
            .unwrap_err()
            .into();
        assert!(matches!(
            changed,
            CoreError::IdentityChanged { ref endpoint, ref pinned, ref presented }
            if endpoint == "vnc:192.168.1.50:5900" && pinned == fp1 && presented == fp2
        ));

        // 5. Re-approving via Core::trust updates the pin.
        reloaded.trust(endpoint.into(), fp2.into()).unwrap();
        assert_eq!(
            reloaded.trust_store().check(endpoint, fp2, NewKeyPolicy::AskFirst).unwrap(),
            TrustOutcome::Matched
        );

        // 6. Tailscale-authenticated endpoints pin silently on first sight, then detect changes.
        let ts_endpoint = "ssh:box.tail1234.ts.net:22";
        assert_eq!(
            reloaded.trust_store().check(ts_endpoint, fp1, NewKeyPolicy::PinSilently).unwrap(),
            TrustOutcome::NewlyPinned
        );
        assert_eq!(
            reloaded.trust_store().check(ts_endpoint, fp1, NewKeyPolicy::PinSilently).unwrap(),
            TrustOutcome::Matched
        );
        let ts_changed: CoreError = reloaded
            .trust_store()
            .check(ts_endpoint, fp2, NewKeyPolicy::PinSilently)
            .unwrap_err()
            .into();
        assert!(matches!(
            ts_changed,
            CoreError::IdentityChanged { ref endpoint, ref pinned, ref presented }
            if endpoint == ts_endpoint && pinned == fp1 && presented == fp2
        ));
    }

    #[test]
    fn fake_server_close_reports_ended_disconnect_reason() {
        let srv = FakeServer::start(0, 320, 200, None).unwrap();
        let dir = TempDir::new("close-reason");
        let core = Core::new(dir.as_str());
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

        wait_until("resize", || out.resized.lock().unwrap().is_some());

        desktop.close();

        wait_until("closed", || !out.closed.lock().unwrap().is_empty());

        let reasons = out.closed.lock().unwrap();
        assert_eq!(reasons.len(), 1);
        assert!(matches!(reasons[0], DisconnectReason::Ended { .. }), "expected Ended, got {:?}", reasons[0]);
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
        assert_eq!(
            core.remote_os(Host { desktop: DesktopKind::Rdp, desktop_user: "alice".into(), ..mac("r") }),
            RemoteOs::Linux
        );
        assert_eq!(
            core.remote_os(Host { desktop: DesktopKind::Vnc, desktop_user: String::new(), ..mac("v1") }),
            RemoteOs::Linux
        );
        assert_eq!(
            core.remote_os(Host { desktop: DesktopKind::Vnc, desktop_user: "alice".into(), ..mac("v2") }),
            RemoteOs::Mac
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_desktop_against_fake_vnc_reports_capabilities() {
        let (core, dir) = temp_core("desktop-caps");
        let server = FakeServer::start(0, 640, 480, None).unwrap();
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
        let server = FakeServer::start(0, 640, 480, None).unwrap();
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
            Timings::default(),
        );
        assert_eq!(desktop.capabilities(), caps);
        assert_eq!(desktop.mac_major_version(), Some(26));
        assert!(desktop.open_app_grid());
        assert_eq!(ok_sc.commands(), vec![remote::MAC_VERSION_COMMAND, remote::OPEN_APP_GRID_COMMAND]);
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
            Timings::default(),
        );
        assert_eq!(desktop.mac_major_version(), None);
        assert!(!desktop.open_app_grid());
        assert_eq!(err_sc.commands(), vec![remote::MAC_VERSION_COMMAND, remote::OPEN_APP_GRID_COMMAND]);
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
    fn a_tailremote_host_leaves_the_list_readable_for_older_apps() {
        /// What the app knew before TailRemote.
        #[derive(Debug, PartialEq, serde::Deserialize)]
        enum OldKind {
            None,
            Vnc,
            Rdp,
        }
        #[derive(serde::Deserialize)]
        struct OldHost {
            desktop: OldKind,
        }

        let dir = TempDir::new("older-app");
        let core = Core::new(dir.as_str());
        let kinds = [DesktopKind::Vnc, DesktopKind::Rdp, DesktopKind::TailRemote];
        for (id, desktop) in ["a", "b", "c"].into_iter().zip(kinds) {
            core.save_host(Host { desktop, ..sample_host(id, id, "studio.tail1234.ts.net") }).unwrap();
        }

        let old: Vec<OldHost> = serde_json::from_slice(&std::fs::read(dir.path().join("hosts.json")).unwrap()).unwrap();
        assert_eq!(old.into_iter().map(|h| h.desktop).collect::<Vec<_>>(), [OldKind::Vnc, OldKind::Rdp, OldKind::None]);
        assert_eq!(Core::new(dir.as_str()).hosts().iter().map(|h| h.desktop).collect::<Vec<_>>(), kinds);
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

    // ---------------------------------------------------------- Mac clipboard over SSH (#17)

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
        Timings {
            paste_wait: Duration::from_millis(paste_wait_ms),
            copy_pull_delay: Duration::from_millis(copy_pull_delay_ms),
        }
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
            wait_until("copy keys", || keys(&server).len() == 2);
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
