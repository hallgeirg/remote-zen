//! UniFFI-exported types, errors, callback traits, and protocol sink adapters.

use crate::mac_clipboard::DesktopNotice;
use rz_common::TrustError;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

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

impl From<rz_tailremote::TailRemoteError> for CoreError {
    fn from(e: rz_tailremote::TailRemoteError) -> Self {
        match e {
            rz_tailremote::TailRemoteError::AuthFailed(message) => CoreError::AuthFailed { message },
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
    /// A TailRemote host (WebRTC). Experimental: picture, mouse and keyboard only.
    TailRemote,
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

pub(crate) struct TermAdapter(pub(crate) Arc<dyn TerminalOutput>);

impl rz_ssh::TerminalSink for TermAdapter {
    fn on_data(&self, d: Vec<u8>) {
        self.0.output(d)
    }
    fn on_closed(&self, r: Option<String>) {
        self.0.closed(r)
    }
}

pub(crate) struct DeskAdapter(pub(crate) Arc<dyn DesktopOutput>);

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
        let list = d
            .into_iter()
            .map(|d| RemoteDisplay {
                id: d.id,
                main: d.main,
                x: d.x,
                y: d.y,
                width: d.width,
                height: d.height,
                fb_x: d.fb_x,
                fb_y: d.fb_y,
                scale: d.scale,
            })
            .collect();
        self.0.displays(list, shown)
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
    use std::sync::Mutex;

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
    struct RecordingDesktopOutput {
        frames_in_place: Mutex<Vec<FrameInPlaceCall>>,
        closed: Mutex<Vec<DisconnectReason>>,
    }

    impl DesktopOutput for RecordingDesktopOutput {
        fn resized(&self, _width: u32, _height: u32) {}
        fn frame(&self, _x: u32, _y: u32, _w: u32, _h: u32, _bgra: Vec<u8>) {}
        fn frame_in_place(&self, x: u32, y: u32, w: u32, h: u32, address: u64, stride: u32) {
            self.frames_in_place.lock().unwrap().push(FrameInPlaceCall { x, y, w, h, address, stride });
        }
        fn clipboard(&self, _text: String) {}
        fn closed(&self, reason: DisconnectReason) {
            self.closed.lock().unwrap().push(reason);
        }
        fn displays(&self, _displays: Vec<RemoteDisplay>, _shown: Option<u32>) {}
        fn notice(&self, _notice: DesktopNotice) {}
    }

    #[test]
    fn desk_adapter_maps_session_end_to_disconnect_reason() {
        let out = Arc::new(RecordingDesktopOutput::default());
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
        let out = Arc::new(RecordingDesktopOutput::default());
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
        let out = Arc::new(RecordingDesktopOutput::default());
        let adapter = DeskAdapter(out.clone());
        let buf = [0u8; 64];

        adapter.on_frame_in_place(0, 0, 0, 4, &buf, 16);
        adapter.on_frame_in_place(0, 0, 4, 0, &buf, 16);
        adapter.on_frame_in_place(0, 0, 0, 0, &[], 0);

        assert!(out.frames_in_place.lock().unwrap().is_empty());
    }

    #[test]
    fn desk_adapter_frame_in_place_rejects_invalid_stride() {
        let out = Arc::new(RecordingDesktopOutput::default());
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
        let out = Arc::new(RecordingDesktopOutput::default());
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
        let out = Arc::new(RecordingDesktopOutput::default());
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
}
