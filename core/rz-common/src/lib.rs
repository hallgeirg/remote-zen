//! Pieces shared by every protocol: the trust store (pinned TLS certificates and
//! SSH host keys) and `Socket`, a connection that is either plain TCP or a
//! stream through the embedded Tailscale node.

use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

// ------------------------------------------------------------------ sockets

/// A connected byte stream. Tailscale connections arrive as one end of a
/// Unix socket pair; direct ones as TCP.
#[derive(Debug)]
pub enum Socket {
    Tcp(TcpStream),
    Unix(UnixStream),
}

impl Socket {
    pub fn connect_tcp(addr: &str, timeout: Duration) -> io::Result<Socket> {
        use std::net::ToSocketAddrs;
        let mut last = io::Error::new(io::ErrorKind::NotFound, format!("no address for {addr}"));
        for a in addr.to_socket_addrs()? {
            match TcpStream::connect_timeout(&a, timeout) {
                Ok(s) => {
                    s.set_nodelay(true)?;
                    return Ok(Socket::Tcp(s));
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }
    pub fn try_clone(&self) -> io::Result<Socket> {
        Ok(match self {
            Socket::Tcp(s) => Socket::Tcp(s.try_clone()?),
            Socket::Unix(s) => Socket::Unix(s.try_clone()?),
        })
    }
    pub fn set_read_timeout(&self, d: Option<Duration>) -> io::Result<()> {
        match self {
            Socket::Tcp(s) => s.set_read_timeout(d),
            Socket::Unix(s) => s.set_read_timeout(d),
        }
    }
    pub fn shutdown(&self) {
        let _ = match self {
            Socket::Tcp(s) => s.shutdown(std::net::Shutdown::Both),
            Socket::Unix(s) => s.shutdown(std::net::Shutdown::Both),
        };
    }
}

impl Read for Socket {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match self {
            Socket::Tcp(s) => s.read(b),
            Socket::Unix(s) => s.read(b),
        }
    }
}
impl Write for Socket {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Socket::Tcp(s) => s.write(b),
            Socket::Unix(s) => s.write(b),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Socket::Tcp(s) => s.flush(),
            Socket::Unix(s) => s.flush(),
        }
    }
}

/// Runs blocking `work` (a dial without a time limit of its own) on a thread of
/// its own and gives up after `timeout` with `ErrorKind::TimedOut`. Work that
/// finishes later is dropped there, so a late connection is closed, not leaked.
/// Work that stops without an answer (it panicked) is `ErrorKind::Other`, not a
/// timeout.
pub fn with_timeout<T: Send + 'static>(
    timeout: Duration,
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new().name("rz-dial".into()).spawn(move || {
        // After a timeout nobody receives: the result is dropped here, which closes it.
        let _ = tx.send(work());
    })?;
    match rx.recv_timeout(timeout) {
        Ok(r) => r,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            Err(io::Error::new(io::ErrorKind::TimedOut, format!("no answer in {} seconds", timeout.as_secs())))
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err(io::Error::other("the connection attempt stopped without an answer"))
        }
    }
}

// ------------------------------------------------------------------ trust

/// What to do with a certificate or host key never seen for this endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewKeyPolicy {
    /// The path already proves who the peer is (Tailscale/WireGuard): pin silently.
    PinSilently,
    /// Refuse with `TrustError::Unknown`; the UI shows the fingerprint once and
    /// calls `TrustStore::trust` if the person accepts, then reconnects.
    AskFirst,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustOutcome {
    Matched,
    NewlyPinned,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TrustError {
    #[error("first connection to {endpoint}: confirm fingerprint {fingerprint}")]
    Unknown { endpoint: String, fingerprint: String },
    #[error("the identity of {endpoint} changed (pinned {pinned}, now {presented})")]
    Changed { endpoint: String, pinned: String, presented: String },
    #[error("trust store: {0}")]
    Storage(String),
}

/// Endpoint → SHA-256 fingerprint. Endpoints look like `rdp:host:3389`,
/// `ssh:host:22`, `vnc:host:5900`. One line per pin; synced later (M4).
#[derive(Debug)]
pub struct TrustStore {
    path: PathBuf,
    pins: Mutex<BTreeMap<String, String>>,
}

pub fn fingerprint(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

impl TrustStore {
    pub fn open(path: PathBuf) -> TrustStore {
        let mut pins = BTreeMap::new();
        if let Ok(text) = std::fs::read_to_string(&path) {
            for line in text.lines() {
                if let Some((k, fp)) = line.split_once(' ') {
                    pins.insert(k.to_string(), fp.to_string());
                }
            }
        }
        TrustStore { path, pins: Mutex::new(pins) }
    }

    pub fn check(&self, endpoint: &str, fingerprint: &str, policy: NewKeyPolicy) -> Result<TrustOutcome, TrustError> {
        let mut pins = self.pins.lock().unwrap();
        match pins.get(endpoint) {
            Some(p) if p == fingerprint => Ok(TrustOutcome::Matched),
            Some(p) => Err(TrustError::Changed {
                endpoint: endpoint.into(),
                pinned: p.clone(),
                presented: fingerprint.into(),
            }),
            None if policy == NewKeyPolicy::PinSilently => {
                pins.insert(endpoint.into(), fingerprint.into());
                Self::save(&self.path, &pins)?;
                Ok(TrustOutcome::NewlyPinned)
            }
            None => Err(TrustError::Unknown { endpoint: endpoint.into(), fingerprint: fingerprint.into() }),
        }
    }

    /// The person accepted (or re-accepted after a change) this fingerprint.
    pub fn trust(&self, endpoint: &str, fingerprint: &str) -> Result<(), TrustError> {
        let mut pins = self.pins.lock().unwrap();
        pins.insert(endpoint.into(), fingerprint.into());
        Self::save(&self.path, &pins)
    }

    pub fn forget(&self, endpoint: &str) -> Result<(), TrustError> {
        let mut pins = self.pins.lock().unwrap();
        pins.remove(endpoint);
        Self::save(&self.path, &pins)
    }

    fn save(path: &PathBuf, pins: &BTreeMap<String, String>) -> Result<(), TrustError> {
        let body: String = pins.iter().map(|(k, v)| format!("{k} {v}\n")).collect();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| TrustError::Storage(e.to_string()))?;
        }
        std::fs::write(path, body).map_err(|e| TrustError::Storage(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_flow() {
        let p = std::env::temp_dir().join(format!("rz-trust-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let s = TrustStore::open(p.clone());
        assert!(matches!(s.check("ssh:a:22", "AA", NewKeyPolicy::AskFirst), Err(TrustError::Unknown { .. })));
        s.trust("ssh:a:22", "AA").unwrap();
        assert_eq!(s.check("ssh:a:22", "AA", NewKeyPolicy::AskFirst), Ok(TrustOutcome::Matched));
        assert_eq!(s.check("rdp:b:3389", "BB", NewKeyPolicy::PinSilently), Ok(TrustOutcome::NewlyPinned));
        // survives a reload
        let s = TrustStore::open(p.clone());
        assert_eq!(s.check("rdp:b:3389", "BB", NewKeyPolicy::AskFirst), Ok(TrustOutcome::Matched));
        assert!(matches!(s.check("rdp:b:3389", "CC", NewKeyPolicy::PinSilently), Err(TrustError::Changed { .. })));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn with_timeout_returns_work_that_finishes_in_time() {
        assert_eq!(with_timeout(Duration::from_secs(5), || Ok(7)).unwrap(), 7);
        let e = with_timeout::<()>(Duration::from_secs(5), || Err(io::Error::other("refused"))).unwrap_err();
        assert_eq!(e.to_string(), "refused");
    }

    /// Issue #12: a tailnet dial to an offline machine must not hang the session.
    #[test]
    fn with_timeout_gives_up_and_closes_a_late_result() {
        use std::sync::mpsc;
        struct Conn(mpsc::Sender<()>);
        impl Drop for Conn {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let (release, wait) = mpsc::channel::<()>();
        let (dropped_tx, dropped) = mpsc::channel();
        let started = std::time::Instant::now();
        let r = with_timeout(Duration::from_millis(50), move || {
            let _ = wait.recv(); // a dial that hasn't answered yet
            Ok(Conn(dropped_tx))
        });
        assert_eq!(r.err().map(|e| e.kind()), Some(io::ErrorKind::TimedOut));
        assert!(started.elapsed() < Duration::from_secs(5));
        // The dial answers after all: its connection is dropped, not kept open.
        release.send(()).unwrap();
        dropped.recv_timeout(Duration::from_secs(5)).expect("late connection closed");
    }

    /// Work that dies without answering is a failure of its own, not a timeout.
    #[test]
    fn with_timeout_reports_work_that_stops_without_an_answer() {
        let started = std::time::Instant::now();
        let e = with_timeout::<()>(Duration::from_secs(30), || panic!("dial thread crashed")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Other);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn frame_sink_default_on_ended_delegates_to_on_closed() {
        struct RecordingSink(Mutex<Vec<Option<String>>>);
        impl FrameSink for RecordingSink {
            fn on_resize(&self, _: u32, _: u32) {}
            fn on_frame(&self, _: u32, _: u32, _: u32, _: u32, _: Vec<u8>) {}
            fn on_clipboard(&self, _: String) {}
            fn on_closed(&self, reason: Option<String>) {
                self.0.lock().unwrap().push(reason);
            }
        }

        let sink = RecordingSink(Mutex::new(Vec::new()));
        sink.on_ended(SessionEnd::Ended(None));
        sink.on_ended(SessionEnd::Ended(Some("connection lost".into())));
        sink.on_ended(SessionEnd::ScreenLocked("screen locked".into()));

        assert_eq!(
            *sink.0.lock().unwrap(),
            vec![None, Some("connection lost".into()), Some("screen locked".into())]
        );
    }
}

// ------------------------------------------------------------------ display

/// Why a remote desktop session ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionEnd {
    /// Normal end, or an error; the text is shown as today.
    Ended(Option<String>),
    /// GNOME refused to share a locked screen (ERRINFO_RPC_INITIATED_DISCONNECT).
    ScreenLocked(String),
}

/// Receives a remote desktop's picture. Called from a background thread.
pub trait FrameSink: Send + Sync {
    /// The remote screen size changed (also called once at the start).
    fn on_resize(&self, width: u32, height: u32);
    /// New pixels for a rectangle: BGRA, tightly packed (`w * 4` bytes per row).
    fn on_frame(&self, x: u32, y: u32, w: u32, h: u32, bgra: Vec<u8>);
    /// New pixels for a rectangle, read in place: `bgra` starts at the rectangle's
    /// top-left pixel, rows are `stride` bytes apart. Spares a copy of every picture
    /// (at 4K a moving window is ~20 MB a picture). By default copies and calls
    /// [`Self::on_frame`].
    ///
    /// # Safety contract
    ///
    /// Callers and FFI adapters rely on the following invariants:
    /// - **Synchronous lifetime:** `bgra` (and any raw pointer derived from it) is
    ///   valid only for the duration of the call; receivers must copy pixels before
    ///   returning and must never retain the pointer.
    /// - **Pixel format:** 4 bytes per pixel (BGRA).
    /// - **Dimensions:** `w > 0 && h > 0`.
    /// - **Stride:** `stride >= w * 4` and `stride <= u32::MAX`.
    /// - **Buffer length:** `bgra.len() >= (h - 1) * stride + w * 4` (computed
    ///   without arithmetic overflow).
    fn on_frame_in_place(&self, x: u32, y: u32, w: u32, h: u32, bgra: &[u8], stride: usize) {
        let row = w as usize * 4;
        let mut px = Vec::with_capacity(row * h as usize);
        for r in 0..h as usize {
            px.extend_from_slice(&bgra[r * stride..r * stride + row]);
        }
        self.on_frame(x, y, w, h, px);
    }
    /// Text the remote side put on its clipboard.
    fn on_clipboard(&self, text: String);
    fn on_closed(&self, reason: Option<String>);
    /// The session ended. By default forwards to [`Self::on_closed`] so
    /// protocols and sinks that only care about the text need no changes.
    fn on_ended(&self, end: SessionEnd) {
        match end {
            SessionEnd::Ended(r) => self.on_closed(r),
            SessionEnd::ScreenLocked(m) => self.on_closed(Some(m)),
        }
    }
    /// The remote machine's displays (Macs with several), and the one being sent
    /// (None: all of them side by side). Called when the list or the choice changes.
    fn on_displays(&self, displays: Vec<RemoteDisplay>, shown: Option<u32>) {
        let _ = (displays, shown);
    }
}

/// One of the remote machine's displays.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteDisplay {
    pub id: u32,
    pub main: bool,
    /// Where it sits on the remote desktop (points), for ordering.
    pub x: i32,
    pub y: i32,
    /// Size in pixels.
    pub width: u32,
    pub height: u32,
    /// Where it sits in the picture of all displays side by side (pixels).
    pub fb_x: i32,
    pub fb_y: i32,
    /// Pixels per point (2 on Retina displays).
    pub scale: f64,
}

/// Mouse buttons, RFB bit order: left, middle, right, wheel up, wheel down,
/// wheel left, wheel right.
pub mod buttons {
    pub const LEFT: u8 = 1;
    pub const MIDDLE: u8 = 2;
    pub const RIGHT: u8 = 4;
    pub const WHEEL_UP: u8 = 8;
    pub const WHEEL_DOWN: u8 = 16;
    pub const WHEEL_LEFT: u8 = 32;
    pub const WHEEL_RIGHT: u8 = 64;
}

pub mod keymap;
pub mod tls;
