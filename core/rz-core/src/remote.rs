//! Remote OS detection, SSH side-channel login resolution, and session capabilities.
//!
//! `rz-core` decides what kind of remote desktop a host runs, which SSH login
//! small side-channel commands (macOS version lookup, opening Apps/Launchpad)
//! should use, and what capabilities a live `Desktop` session has.

use crate::{CoreError, DesktopKind, Host, TailnetPeer};

/// Command used to read the remote Mac's macOS version (e.g. `15.3.1` or `26.0`).
pub(crate) const MAC_VERSION_COMMAND: &str = "sw_vers -productVersion";

/// Command used to open the Mac's app grid (Apps on macOS 26+, Launchpad earlier).
pub(crate) const OPEN_APP_GRID_COMMAND: &str = "open -a Apps 2>/dev/null || open -a Launchpad";

/// Operating system of the remote desktop, used for special keys and Cmd-as-Ctrl.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum RemoteOs {
    Mac,
    Linux,
}

/// Login credentials for small SSH side-channel commands and file uploads.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct SshLogin {
    pub user: String,
    pub password: String,
}

/// How clipboard text is synchronised with the remote desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ClipboardRoute {
    /// Through the desktop protocol itself (VNC ServerCutText / RDP CLIPRDR).
    Protocol,
    /// macOS Screen Sharing ignores VNC clipboard messages, so clipboard goes over SSH.
    MacOverSsh,
}

/// What a connected `Desktop` session supports and how the client should adapt to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Record)]
pub struct SessionCapabilities {
    pub remote_os: RemoteOs,
    /// macOS Screen Sharing: picture quality and display choice apply.
    pub mac_screen_sharing: bool,
    /// The remote desktop can resize to match the client window (RDP).
    pub resize: bool,
    /// Map Command shortcuts to Control on the remote desktop (Linux).
    pub command_is_control: bool,
    pub clipboard: ClipboardRoute,
}

/// Internal seam for running small shell commands on the remote host over SSH.
pub(crate) trait SideChannel: Send + Sync {
    fn run(&self, command: &str) -> Result<String, CoreError>;
}

/// Pure rule for determining a host's remote OS:
/// - RDP always yields `Linux`.
/// - Otherwise, if a matched tailnet peer exists, its OS containing `"mac"` (case-insensitive)
///   yields `Mac`, else `Linux`.
/// - Without a matched peer, an empty `desktop_user` yields `Linux`, else `Mac`.
pub(crate) fn remote_os_for_host(host: &Host, peer: Option<&TailnetPeer>) -> RemoteOs {
    if host.desktop == DesktopKind::Rdp {
        return RemoteOs::Linux;
    }
    if let Some(p) = peer {
        return if p.os.to_lowercase().contains("mac") {
            RemoteOs::Mac
        } else {
            RemoteOs::Linux
        };
    }
    if host.desktop_user.is_empty() {
        RemoteOs::Linux
    } else {
        RemoteOs::Mac
    }
}

/// Resolves the SSH login for small commands and file uploads on `host`.
///
/// - Without `ssh_enabled`: `None`.
/// - Non-empty `ssh_user` + `ssh_password`: `Some((ssh_user, ssh_password))`.
/// - `Mac` + `Vnc` + non-empty `desktop_user` + `desktop_password`: `Some((desktop_user, desktop_password))`.
/// - Otherwise: `None`.
#[uniffi::export]
pub fn resolve_ssh_login(
    host: Host,
    os: RemoteOs,
    ssh_password: Option<String>,
    desktop_password: Option<String>,
) -> Option<SshLogin> {
    resolve_ssh_login_ref(&host, os, ssh_password, desktop_password)
}

pub(crate) fn resolve_ssh_login_ref(
    host: &Host,
    os: RemoteOs,
    ssh_password: Option<String>,
    desktop_password: Option<String>,
) -> Option<SshLogin> {
    if !host.ssh_enabled {
        return None;
    }
    if !host.ssh_user.is_empty()
        && let Some(password) = ssh_password
    {
        return Some(SshLogin { user: host.ssh_user.clone(), password });
    }
    if os == RemoteOs::Mac
        && host.desktop == DesktopKind::Vnc
        && !host.desktop_user.is_empty()
        && let Some(password) = desktop_password
    {
        return Some(SshLogin { user: host.desktop_user.clone(), password });
    }
    None
}

/// Derives `SessionCapabilities` for a connected desktop session.
pub(crate) fn session_capabilities(
    remote_os: RemoteOs,
    desktop: DesktopKind,
    mac_screen_sharing: bool,
) -> SessionCapabilities {
    let clipboard = if remote_os == RemoteOs::Mac && desktop == DesktopKind::Vnc {
        ClipboardRoute::MacOverSsh
    } else {
        ClipboardRoute::Protocol
    };
    SessionCapabilities {
        remote_os,
        mac_screen_sharing,
        resize: desktop == DesktopKind::Rdp,
        command_is_control: remote_os == RemoteOs::Linux,
        clipboard,
    }
}

/// Reads the remote Mac's major macOS version over `side_channel` (e.g. `15` or `26`).
pub(crate) fn read_mac_major_version(
    remote_os: RemoteOs,
    side_channel: Option<&dyn SideChannel>,
) -> Option<u32> {
    if remote_os != RemoteOs::Mac {
        return None;
    }
    let sc = side_channel?;
    let out = sc.run(MAC_VERSION_COMMAND).ok()?;
    out.trim().split('.').next()?.parse::<u32>().ok()
}

/// Opens Apps (macOS 26+) or Launchpad over `side_channel`. Returns `false` if the
/// side channel is unavailable, the remote OS is not Mac, or the command fails.
pub(crate) fn open_app_grid_via_side_channel(
    remote_os: RemoteOs,
    side_channel: Option<&dyn SideChannel>,
) -> bool {
    if remote_os != RemoteOs::Mac {
        return false;
    }
    let Some(sc) = side_channel else {
        return false;
    };
    sc.run(OPEN_APP_GRID_COMMAND).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn host(desktop: DesktopKind, desktop_user: &str, ssh_enabled: bool, ssh_user: &str) -> Host {
        Host {
            id: "h1".into(),
            name: "test".into(),
            address: "box.tail.ts.net".into(),
            tailnet: true,
            ssh_enabled,
            ssh_port: 22,
            ssh_user: ssh_user.into(),
            desktop,
            desktop_port: match desktop {
                DesktopKind::Rdp => 3389,
                DesktopKind::Vnc => 5900,
                DesktopKind::TailRemote => 7443,
                DesktopKind::None => 0,
            },
            desktop_user: desktop_user.into(),
        }
    }

    fn peer(os: &str) -> TailnetPeer {
        TailnetPeer {
            name: "box".into(),
            dns_name: "box.tail.ts.net".into(),
            os: os.into(),
            online: true,
            ip: Some("100.64.0.2".into()),
            mine: true,
            owner: String::new(),
        }
    }

    struct FakeSideChannel {
        commands: Mutex<Vec<String>>,
        response: Result<String, String>,
    }

    impl FakeSideChannel {
        fn ok(output: &str) -> Self {
            Self { commands: Mutex::new(Vec::new()), response: Ok(output.into()) }
        }

        fn err(message: &str) -> Self {
            Self { commands: Mutex::new(Vec::new()), response: Err(message.into()) }
        }

        fn commands(&self) -> Vec<String> {
            self.commands.lock().unwrap().clone()
        }
    }

    impl SideChannel for FakeSideChannel {
        fn run(&self, command: &str) -> Result<String, CoreError> {
            self.commands.lock().unwrap().push(command.to_string());
            match &self.response {
                Ok(out) => Ok(out.clone()),
                Err(msg) => Err(CoreError::Connection { message: msg.clone() }),
            }
        }
    }

    #[test]
    fn remote_os_follows_swift_rules() {
        let cases = [
            // RDP always yields Linux, regardless of peer OS or desktop_user.
            ("rdp with mac peer", host(DesktopKind::Rdp, "alice", true, "alice"), Some(peer("macOS")), RemoteOs::Linux),
            ("rdp without peer and with user", host(DesktopKind::Rdp, "alice", true, ""), None, RemoteOs::Linux),
            ("rdp without peer and without user", host(DesktopKind::Rdp, "", false, ""), None, RemoteOs::Linux),
            // VNC with matched tailnet peer uses peer.os (case-insensitive "mac").
            ("vnc with macOS peer, empty user", host(DesktopKind::Vnc, "", true, ""), Some(peer("macOS")), RemoteOs::Mac),
            ("vnc with uppercase MAC peer", host(DesktopKind::Vnc, "", true, ""), Some(peer("MACOS")), RemoteOs::Mac),
            ("vnc with linux peer, non-empty user", host(DesktopKind::Vnc, "alice", true, ""), Some(peer("linux")), RemoteOs::Linux),
            ("vnc with windows peer, non-empty user", host(DesktopKind::Vnc, "alice", true, ""), Some(peer("windows")), RemoteOs::Linux),
            // VNC without matched peer falls back to desktop_user.is_empty().
            ("vnc without peer, empty user", host(DesktopKind::Vnc, "", true, ""), None, RemoteOs::Linux),
            ("vnc without peer, non-empty user", host(DesktopKind::Vnc, "alice", true, ""), None, RemoteOs::Mac),
            // DesktopKind::None follows the same non-RDP branch.
            ("none with mac peer", host(DesktopKind::None, "", true, "alice"), Some(peer("macOS")), RemoteOs::Mac),
            ("none without peer, empty user", host(DesktopKind::None, "", true, "alice"), None, RemoteOs::Linux),
            ("none without peer, non-empty user", host(DesktopKind::None, "alice", true, "alice"), None, RemoteOs::Mac),
        ];

        for (label, h, p, expected) in cases {
            assert_eq!(remote_os_for_host(&h, p.as_ref()), expected, "case: {label}");
        }
    }

    #[test]
    fn resolve_ssh_login_follows_swift_rules() {
        let cases = [
            (
                "ssh disabled returns None even when all creds present",
                host(DesktopKind::Vnc, "macuser", false, "sshuser"),
                RemoteOs::Mac,
                Some("sshpw"),
                Some("deskpw"),
                None,
            ),
            (
                "explicit ssh login takes priority over desktop login",
                host(DesktopKind::Vnc, "macuser", true, "sshuser"),
                RemoteOs::Mac,
                Some("sshpw"),
                Some("deskpw"),
                Some(SshLogin { user: "sshuser".into(), password: "sshpw".into() }),
            ),
            (
                "explicit ssh login works on linux rdp",
                host(DesktopKind::Rdp, "rdpuser", true, "sshuser"),
                RemoteOs::Linux,
                Some("sshpw"),
                Some("deskpw"),
                Some(SshLogin { user: "sshuser".into(), password: "sshpw".into() }),
            ),
            (
                "missing ssh password falls back to desktop login on mac vnc",
                host(DesktopKind::Vnc, "macuser", true, "sshuser"),
                RemoteOs::Mac,
                None,
                Some("deskpw"),
                Some(SshLogin { user: "macuser".into(), password: "deskpw".into() }),
            ),
            (
                "empty ssh user falls back to desktop login on mac vnc",
                host(DesktopKind::Vnc, "macuser", true, ""),
                RemoteOs::Mac,
                Some("sshpw"),
                Some("deskpw"),
                Some(SshLogin { user: "macuser".into(), password: "deskpw".into() }),
            ),
            (
                "mac vnc desktop fallback needs non-empty desktop user",
                host(DesktopKind::Vnc, "", true, ""),
                RemoteOs::Mac,
                None,
                Some("deskpw"),
                None,
            ),
            (
                "mac vnc desktop fallback needs desktop password",
                host(DesktopKind::Vnc, "macuser", true, ""),
                RemoteOs::Mac,
                None,
                None,
                None,
            ),
            (
                "linux vnc does not fall back to desktop login",
                host(DesktopKind::Vnc, "linuser", true, ""),
                RemoteOs::Linux,
                None,
                Some("deskpw"),
                None,
            ),
            (
                "rdp does not fall back to desktop login even if os is mac",
                host(DesktopKind::Rdp, "macuser", true, ""),
                RemoteOs::Mac,
                None,
                Some("deskpw"),
                None,
            ),
            (
                "desktop none does not fall back to desktop login",
                host(DesktopKind::None, "macuser", true, ""),
                RemoteOs::Mac,
                None,
                Some("deskpw"),
                None,
            ),
            (
                "linux without ssh password returns None",
                host(DesktopKind::Rdp, "linuser", true, "sshuser"),
                RemoteOs::Linux,
                None,
                Some("deskpw"),
                None,
            ),
        ];

        for (label, h, os, ssh_pw, desk_pw, expected) in cases {
            let got = resolve_ssh_login(h, os, ssh_pw.map(String::from), desk_pw.map(String::from));
            assert_eq!(got, expected, "case: {label}");
        }
    }

    #[test]
    fn session_capabilities_table() {
        let cases = [
            (
                "mac screen sharing over vnc",
                RemoteOs::Mac,
                DesktopKind::Vnc,
                true,
                SessionCapabilities {
                    remote_os: RemoteOs::Mac,
                    mac_screen_sharing: true,
                    resize: false,
                    command_is_control: false,
                    clipboard: ClipboardRoute::MacOverSsh,
                },
            ),
            (
                "mac non-apple vnc",
                RemoteOs::Mac,
                DesktopKind::Vnc,
                false,
                SessionCapabilities {
                    remote_os: RemoteOs::Mac,
                    mac_screen_sharing: false,
                    resize: false,
                    command_is_control: false,
                    clipboard: ClipboardRoute::MacOverSsh,
                },
            ),
            (
                "linux vnc",
                RemoteOs::Linux,
                DesktopKind::Vnc,
                false,
                SessionCapabilities {
                    remote_os: RemoteOs::Linux,
                    mac_screen_sharing: false,
                    resize: false,
                    command_is_control: true,
                    clipboard: ClipboardRoute::Protocol,
                },
            ),
            (
                "linux rdp",
                RemoteOs::Linux,
                DesktopKind::Rdp,
                false,
                SessionCapabilities {
                    remote_os: RemoteOs::Linux,
                    mac_screen_sharing: false,
                    resize: true,
                    command_is_control: true,
                    clipboard: ClipboardRoute::Protocol,
                },
            ),
        ];

        for (label, os, desktop, apple, expected) in cases {
            assert_eq!(session_capabilities(os, desktop, apple), expected, "case: {label}");
        }
    }

    #[test]
    fn mac_major_version_uses_side_channel_and_parses_major() {
        let parse_cases = [
            ("standard version", "15.3.1\n", Some(15)),
            ("macos 26", "26.0\n", Some(26)),
            ("surrounding whitespace", "  14.7.2 \r\n", Some(14)),
            ("major only", "26", Some(26)),
            ("empty output", "   \n", None),
            ("garbage output", "not-a-version\n", None),
        ];

        for (label, output, expected) in parse_cases {
            let sc = FakeSideChannel::ok(output);
            assert_eq!(read_mac_major_version(RemoteOs::Mac, Some(&sc)), expected, "case: {label}");
            assert_eq!(sc.commands(), vec![MAC_VERSION_COMMAND], "case: {label}");
        }

        let failing = FakeSideChannel::err("connection refused");
        assert_eq!(read_mac_major_version(RemoteOs::Mac, Some(&failing)), None);
        assert_eq!(failing.commands(), vec![MAC_VERSION_COMMAND]);

        assert_eq!(read_mac_major_version(RemoteOs::Mac, None), None);

        let linux_sc = FakeSideChannel::ok("26.0\n");
        assert_eq!(read_mac_major_version(RemoteOs::Linux, Some(&linux_sc)), None);
        assert!(linux_sc.commands().is_empty(), "Linux should not invoke sw_vers");
    }

    #[test]
    fn open_app_grid_uses_side_channel() {
        let ok_sc = FakeSideChannel::ok("");
        assert!(open_app_grid_via_side_channel(RemoteOs::Mac, Some(&ok_sc)));
        assert_eq!(ok_sc.commands(), vec![OPEN_APP_GRID_COMMAND]);

        let err_sc = FakeSideChannel::err("exit status 1");
        assert!(!open_app_grid_via_side_channel(RemoteOs::Mac, Some(&err_sc)));
        assert_eq!(err_sc.commands(), vec![OPEN_APP_GRID_COMMAND]);

        assert!(!open_app_grid_via_side_channel(RemoteOs::Mac, None));

        let linux_sc = FakeSideChannel::ok("");
        assert!(!open_app_grid_via_side_channel(RemoteOs::Linux, Some(&linux_sc)));
        assert!(linux_sc.commands().is_empty(), "Linux should not invoke macOS open");
    }
}
