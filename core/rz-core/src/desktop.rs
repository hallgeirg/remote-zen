//! Internal desktop backend seam and UniFFI `Desktop` session handle.
//!
//! `rz-vnc`, `rz-rdp` and `rz-tailremote` sit behind [`DesktopBackend`], so [`Desktop`]
//! delegates directly without protocol-matching across every method and VNC
//! write errors are logged consistently in one place.

use crate::{ClipboardRoute, DesktopOutput, PictureQuality, SessionCapabilities, mac_clipboard, remote};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Common interface implemented by desktop protocol adapters (`rz-vnc`, `rz-rdp`,
/// `rz-tailremote`).
///
/// Protocol-specific operations (`resize` for RDP; `is_mac`, `set_quality`,
/// `set_display` for macOS Screen Sharing over VNC) have explicit no-op/false
/// defaults so each adapter only implements what its protocol supports.
pub(crate) trait DesktopBackend: Send + Sync {
    fn pointer(&self, x: u16, y: u16, buttons: u8);
    fn key(&self, hid_usage: u16, text: Option<String>, down: bool);
    fn type_text(&self, text: String);
    fn set_clipboard(&self, text: String);
    fn resize(&self, _width: u32, _height: u32) {}
    fn is_mac(&self) -> bool {
        false
    }
    fn set_quality(&self, _quality: PictureQuality) {}
    fn set_display(&self, _id: Option<u32>) {}
    fn close(&self);
}

/// Logs a VNC send failure visibly unless the session has already been closed.
fn report_vnc_result(
    op: &str,
    result: Result<(), rz_vnc::VncError>,
    closed: bool,
    mut log: impl FnMut(&str),
) -> bool {
    if let Err(err) = result
        && !closed
    {
        log(&format!("remote-zen: VNC {op} failed: {err}"));
        return true;
    }
    false
}

/// Adapter implementing [`DesktopBackend`] for [`rz_vnc::VncSession`].
pub(crate) struct VncBackend {
    session: rz_vnc::VncSession,
    closed: AtomicBool,
}

impl VncBackend {
    pub(crate) fn new(session: rz_vnc::VncSession) -> Self {
        Self { session, closed: AtomicBool::new(false) }
    }

    fn handle(&self, op: &str, result: Result<(), rz_vnc::VncError>) {
        report_vnc_result(op, result, self.closed.load(Ordering::Relaxed), |msg| {
            eprintln!("{msg}");
        });
    }
}

impl DesktopBackend for VncBackend {
    fn pointer(&self, x: u16, y: u16, buttons: u8) {
        self.handle("pointer", self.session.pointer(x, y, buttons));
    }

    fn key(&self, hid_usage: u16, text: Option<String>, down: bool) {
        self.handle("key", self.session.key(hid_usage, text.as_deref(), down));
    }

    fn type_text(&self, text: String) {
        self.handle("type_text", self.session.type_text(&text));
    }

    fn set_clipboard(&self, text: String) {
        self.handle("set_clipboard", self.session.set_clipboard(&text));
    }

    fn is_mac(&self) -> bool {
        self.session.info.apple
    }

    fn set_quality(&self, quality: PictureQuality) {
        self.handle("set_quality", self.session.set_quality(quality.into()));
    }

    fn set_display(&self, id: Option<u32>) {
        self.handle("set_display", self.session.set_display(id));
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        self.session.close();
    }
}

/// Adapter implementing [`DesktopBackend`] for [`rz_rdp::RdpSession`].
pub(crate) struct RdpBackend {
    session: rz_rdp::RdpSession,
}

impl RdpBackend {
    pub(crate) fn new(session: rz_rdp::RdpSession) -> Self {
        Self { session }
    }
}

impl DesktopBackend for RdpBackend {
    fn pointer(&self, x: u16, y: u16, buttons: u8) {
        self.session.pointer(x, y, buttons);
    }

    fn key(&self, hid_usage: u16, text: Option<String>, down: bool) {
        self.session.key(hid_usage, text, down);
    }

    fn type_text(&self, text: String) {
        self.session.type_text(text);
    }

    fn set_clipboard(&self, text: String) {
        self.session.set_clipboard(text);
    }

    fn resize(&self, width: u32, height: u32) {
        self.session.resize(width, height);
    }

    fn close(&self) {
        self.session.close();
    }
}

/// Adapter implementing [`DesktopBackend`] for [`rz_tailremote::TailRemoteSession`].
pub(crate) struct TailRemoteBackend(pub(crate) rz_tailremote::TailRemoteSession);

impl DesktopBackend for TailRemoteBackend {
    fn pointer(&self, x: u16, y: u16, buttons: u8) {
        self.0.pointer(x, y, buttons);
    }

    fn key(&self, hid_usage: u16, text: Option<String>, down: bool) {
        self.0.key(hid_usage, text.as_deref(), down);
    }

    fn type_text(&self, text: String) {
        self.0.type_text(&text);
    }

    /// Not in the prototype: the host has a clipboard, but nothing here uses it yet.
    fn set_clipboard(&self, _text: String) {}

    fn close(&self) {
        self.0.close();
    }
}

/// The platform's H.264 decoder for TailRemote's video.
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) fn video_decoder() -> Result<Box<dyn rz_tailremote::VideoDecoder>, crate::CoreError> {
    struct VideoToolbox(rz_rdp::VtDecoder);

    impl rz_tailremote::VideoDecoder for VideoToolbox {
        fn decode(&mut self, access_unit: &[u8], show: Option<&mut rz_tailremote::ShowPicture<'_>>) -> Result<(), String> {
            self.0.decode_bgra(access_unit, show.map(|s| s as _)).map_err(|e| e.to_string())
        }
    }

    Ok(Box::new(VideoToolbox(rz_rdp::VtDecoder::new_bgra())))
}

#[cfg(not(any(target_os = "macos", target_os = "ios")))]
pub(crate) fn video_decoder() -> Result<Box<dyn rz_tailremote::VideoDecoder>, crate::CoreError> {
    Err(crate::conn("TailRemote needs a video decoder this platform doesn't have here yet"))
}

struct BackendKeySink(Arc<dyn DesktopBackend>);

impl mac_clipboard::KeySink for BackendKeySink {
    fn key(&self, hid_usage: u16, text: Option<String>, down: bool) {
        self.0.key(hid_usage, text, down);
    }
}

#[derive(uniffi::Object)]
pub struct Desktop {
    backend: Arc<dyn DesktopBackend>,
    capabilities: SessionCapabilities,
    side_channel: Option<Arc<dyn remote::SideChannel>>,
    /// Set when the clipboard goes over SSH (a Mac over VNC).
    mac_clipboard: Option<Arc<mac_clipboard::MacClipboard>>,
}

impl Desktop {
    pub(crate) fn new(
        backend: Arc<dyn DesktopBackend>,
        capabilities: SessionCapabilities,
        side_channel: Option<Arc<dyn remote::SideChannel>>,
        output: Arc<dyn DesktopOutput>,
        timings: mac_clipboard::Timings,
    ) -> Self {
        let mac_clipboard = (capabilities.clipboard == ClipboardRoute::MacOverSsh).then(|| {
            mac_clipboard::MacClipboard::new(
                side_channel.clone(),
                Arc::new(BackendKeySink(backend.clone())),
                output,
                timings,
            )
        });
        Self { backend, capabilities, side_channel, mac_clipboard }
    }

    #[cfg(test)]
    pub(crate) fn is_mac(&self) -> bool {
        self.backend.is_mac()
    }
}

#[uniffi::export]
impl Desktop {
    /// Pointer position in remote pixels; `buttons` per rz_common::buttons (1 left, 2 middle, 4 right, 8/16 wheel).
    pub fn pointer(&self, x: u16, y: u16, buttons: u8) {
        self.backend.pointer(x, y, buttons);
    }

    /// A key as a USB HID usage, with the text it types on the local layout.
    /// On a Mac over VNC, a paste waits (up to 3 s) for text sent with
    /// `set_clipboard`, and a copy or cut brings the Mac's clipboard back.
    pub fn key(&self, hid_usage: u16, text: Option<String>, down: bool) {
        match &self.mac_clipboard {
            Some(mc) => mc.key(hid_usage, text, down),
            None => self.backend.key(hid_usage, text, down),
        }
    }

    pub fn type_text(&self, text: String) {
        self.backend.type_text(text);
    }

    /// Text copied on this device, for pasting on the remote desktop. On a Mac
    /// over VNC it goes over SSH in the background; returns at once.
    pub fn set_clipboard(&self, text: String) {
        if let Some(mc) = &self.mac_clipboard {
            mc.set_clipboard(text);
            return;
        }
        self.backend.set_clipboard(text);
    }

    pub fn resize(&self, width: u32, height: u32) {
        self.backend.resize(width, height);
    }

    /// Capabilities of this connected desktop session.
    pub fn capabilities(&self) -> SessionCapabilities {
        self.capabilities
    }

    /// Reads the remote Mac's major macOS version over SSH (blocking; call from a background task).
    pub fn mac_major_version(&self) -> Option<u32> {
        remote::read_mac_major_version(self.capabilities.remote_os, self.side_channel.as_deref())
    }

    /// Opens Apps (macOS 26+) or Launchpad over SSH (blocking; call from a background task).
    /// Returns `false` when the client should fall back to Spotlight.
    pub fn open_app_grid(&self) -> bool {
        remote::open_app_grid_via_side_channel(self.capabilities.remote_os, self.side_channel.as_deref())
    }

    /// Picture quality on a Mac (others: nothing changes).
    pub fn set_quality(&self, quality: PictureQuality) {
        self.backend.set_quality(quality);
    }

    /// Shows one of a Mac's displays (an id from `DesktopOutput::displays`), or all (None).
    pub fn set_display(&self, id: Option<u32>) {
        self.backend.set_display(id);
    }

    pub fn close(&self) {
        self.backend.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DesktopKind, DesktopNotice, DisconnectReason, RemoteDisplay, RemoteOs};
    use rz_common::{FrameSink, Socket};
    use std::io;
    use std::sync::Mutex;
    use std::time::Duration;

    struct NoopOutput;
    impl DesktopOutput for NoopOutput {
        fn resized(&self, _w: u32, _h: u32) {}
        fn frame(&self, _x: u32, _y: u32, _w: u32, _h: u32, _bgra: Vec<u8>) {}
        fn frame_in_place(&self, _x: u32, _y: u32, _w: u32, _h: u32, _address: u64, _stride: u32) {}
        fn clipboard(&self, _text: String) {}
        fn closed(&self, _reason: DisconnectReason) {}
        fn displays(&self, _displays: Vec<RemoteDisplay>, _shown: Option<u32>) {}
        fn notice(&self, _notice: DesktopNotice) {}
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Call {
        Pointer(u16, u16, u8),
        Key(u16, Option<String>, bool),
        TypeText(String),
        SetClipboard(String),
        Resize(u32, u32),
        IsMac,
        SetQuality(PictureQuality),
        SetDisplay(Option<u32>),
        Close,
    }

    struct RecordingBackend {
        calls: Arc<Mutex<Vec<Call>>>,
        mac: bool,
    }

    impl RecordingBackend {
        fn new(mac: bool) -> (Arc<Self>, Arc<Mutex<Vec<Call>>>) {
            let calls = Arc::new(Mutex::new(Vec::new()));
            (Arc::new(Self { calls: calls.clone(), mac }), calls)
        }
    }

    impl DesktopBackend for RecordingBackend {
        fn pointer(&self, x: u16, y: u16, buttons: u8) {
            self.calls.lock().unwrap().push(Call::Pointer(x, y, buttons));
        }

        fn key(&self, hid_usage: u16, text: Option<String>, down: bool) {
            self.calls.lock().unwrap().push(Call::Key(hid_usage, text, down));
        }

        fn type_text(&self, text: String) {
            self.calls.lock().unwrap().push(Call::TypeText(text));
        }

        fn set_clipboard(&self, text: String) {
            self.calls.lock().unwrap().push(Call::SetClipboard(text));
        }

        fn resize(&self, width: u32, height: u32) {
            self.calls.lock().unwrap().push(Call::Resize(width, height));
        }

        fn is_mac(&self) -> bool {
            self.calls.lock().unwrap().push(Call::IsMac);
            self.mac
        }

        fn set_quality(&self, quality: PictureQuality) {
            self.calls.lock().unwrap().push(Call::SetQuality(quality));
        }

        fn set_display(&self, id: Option<u32>) {
            self.calls.lock().unwrap().push(Call::SetDisplay(id));
        }

        fn close(&self) {
            self.calls.lock().unwrap().push(Call::Close);
        }
    }

    /// Implements only the required `DesktopBackend` methods to verify default no-ops.
    struct MinimalBackend {
        closed: Arc<AtomicBool>,
    }

    impl DesktopBackend for MinimalBackend {
        fn pointer(&self, _x: u16, _y: u16, _buttons: u8) {}
        fn key(&self, _hid_usage: u16, _text: Option<String>, _down: bool) {}
        fn type_text(&self, _text: String) {}
        fn set_clipboard(&self, _text: String) {}
        fn close(&self) {
            self.closed.store(true, Ordering::Relaxed);
        }
    }

    #[test]
    fn desktop_delegates_all_methods_to_backend() {
        let (backend, calls) = RecordingBackend::new(true);
        let caps = remote::session_capabilities(RemoteOs::Linux, DesktopKind::Vnc, false);
        let desktop = Desktop::new(backend, caps, None, Arc::new(NoopOutput), mac_clipboard::Timings::default());

        desktop.pointer(120, 340, 1);
        desktop.key(0x04, Some("a".into()), true);
        desktop.key(0x04, None, false);
        desktop.type_text("hello".into());
        desktop.set_clipboard("copied".into());
        desktop.resize(1920, 1080);
        assert!(desktop.is_mac());
        desktop.set_quality(PictureQuality::Full);
        desktop.set_display(Some(42));
        desktop.set_display(None);
        desktop.close();

        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                Call::Pointer(120, 340, 1),
                Call::Key(0x04, Some("a".into()), true),
                Call::Key(0x04, None, false),
                Call::TypeText("hello".into()),
                Call::SetClipboard("copied".into()),
                Call::Resize(1920, 1080),
                Call::IsMac,
                Call::SetQuality(PictureQuality::Full),
                Call::SetDisplay(Some(42)),
                Call::SetDisplay(None),
                Call::Close,
            ]
        );
    }

    #[test]
    fn default_trait_methods_are_safe_noops_and_not_mac() {
        let closed = Arc::new(AtomicBool::new(false));
        let caps = remote::session_capabilities(RemoteOs::Linux, DesktopKind::Rdp, false);
        let desktop = Desktop::new(
            Arc::new(MinimalBackend { closed: closed.clone() }),
            caps,
            None,
            Arc::new(NoopOutput),
            mac_clipboard::Timings::default(),
        );

        assert!(!desktop.is_mac());
        desktop.resize(1280, 720);
        desktop.set_quality(PictureQuality::Adaptive);
        desktop.set_display(Some(1));
        desktop.close();
        assert!(closed.load(Ordering::Relaxed));
    }

    #[test]
    fn vnc_error_helper_logs_when_open_and_suppresses_after_close() {
        let mut logged = Vec::new();
        assert!(!report_vnc_result("pointer", Ok(()), false, |m| logged.push(m.to_string())));
        assert!(logged.is_empty());

        let err = rz_vnc::VncError::Io(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"));
        assert!(report_vnc_result("pointer", Err(err), false, |m| logged.push(m.to_string())));
        assert_eq!(logged.len(), 1);
        assert!(logged[0].contains("pointer"), "expected op name in log: {}", logged[0]);
        assert!(logged[0].contains("broken pipe"), "expected error text in log: {}", logged[0]);

        let err = rz_vnc::VncError::Io(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"));
        assert!(!report_vnc_result("key", Err(err), true, |m| logged.push(m.to_string())));
        assert_eq!(logged.len(), 1);
    }

    struct NoopSink;
    impl FrameSink for NoopSink {
        fn on_resize(&self, _w: u32, _h: u32) {}
        fn on_frame(&self, _x: u32, _y: u32, _w: u32, _h: u32, _bgra: Vec<u8>) {}
        fn on_clipboard(&self, _text: String) {}
        fn on_closed(&self, _reason: Option<String>) {}
    }

    #[test]
    fn vnc_backend_adapts_live_vnc_session_and_handles_post_close_calls() {
        let srv = rz_vnc::fake_server::FakeServer::start(0, 320, 200, None).unwrap();
        let socket = Socket::connect_tcp(&format!("127.0.0.1:{}", srv.port), Duration::from_secs(5)).unwrap();
        let creds = rz_vnc::Credentials::default();
        let session = rz_vnc::VncSession::connect_with(socket, &creds, None, rz_vnc::Quality::Adaptive, Arc::new(NoopSink)).unwrap();

        let backend = VncBackend::new(session);
        assert!(!backend.is_mac());
        let caps = remote::session_capabilities(RemoteOs::Linux, DesktopKind::Vnc, backend.is_mac());
        let desktop = Desktop::new(
            Arc::new(backend),
            caps,
            None,
            Arc::new(NoopOutput),
            mac_clipboard::Timings::default(),
        );

        desktop.pointer(10, 20, 1);
        desktop.key(0x04, Some("a".into()), true);
        desktop.type_text("hi".into());
        desktop.set_clipboard("clip".into());
        desktop.resize(800, 600);
        desktop.set_quality(PictureQuality::Full);
        desktop.set_display(None);
        desktop.close();
        // Calling methods after close must not panic and suppresses error logs.
        desktop.pointer(0, 0, 0);
    }
}
