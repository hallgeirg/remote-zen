//! The Linux app's session layer, without any UI: connect to one VNC server the
//! person named, keep its picture in memory, forward input, disconnect.
//!
//! Host verification is the core's: a VeNCrypt (TLS) server's certificate goes
//! through `rz_common::TrustStore` with `NewKeyPolicy::AskFirst`, as the Apple
//! app does for a direct (non-Tailscale) connection. A new certificate is never
//! pinned here; the UI shows its fingerprint and calls [`trust`] only when the
//! person accepts. A changed certificate is refused.

use rz_common::{FrameSink, NewKeyPolicy, Socket, TrustError, TrustStore};
use rz_vnc::{Credentials, PasswordMethod, Quality, TlsPin, VncError, VncSession};
use std::net::IpAddr;
use zeroize::Zeroize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

pub const DEFAULT_PORT: u16 = 5900;
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// RFB security type numbers, for the status line.
const SEC_VENCRYPT: u8 = 19;
const SEC_ARD: u8 = 30;

/// Where a host is: what the person typed, split into host and port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
}

impl Endpoint {
    /// `host`, `host:port`, `[v6]:port` or a bare IPv6 address. Port 5900 if none.
    pub fn parse(text: &str) -> Result<Endpoint, String> {
        // Host names compare case-insensitively; the trust-store key must not split on case.
        let lowered = text.trim().to_ascii_lowercase();
        let t = lowered.as_str();
        if t.is_empty() {
            return Err("Type a host name or address.".into());
        }
        if let Some(rest) = t.strip_prefix('[') {
            let (host, after) = rest.split_once(']').ok_or("Missing ] after the IPv6 address.")?;
            let port = match after.strip_prefix(':') {
                Some(p) => parse_port(p)?,
                None if after.is_empty() => DEFAULT_PORT,
                None => return Err(format!("Unexpected text after the address: {after}")),
            };
            return Ok(Endpoint { host: host.to_string(), port });
        }
        match t.matches(':').count() {
            0 => Ok(Endpoint { host: t.to_string(), port: DEFAULT_PORT }),
            1 => {
                let (h, p) = t.split_once(':').unwrap();
                if h.is_empty() {
                    return Err("Type a host name before the port.".into());
                }
                Ok(Endpoint { host: h.to_string(), port: parse_port(p)? })
            }
            _ => Ok(Endpoint { host: t.to_string(), port: DEFAULT_PORT }), // bare IPv6
        }
    }

    /// For `connect_tcp` (IPv6 in brackets).
    pub fn socket_addr(&self) -> String {
        if self.host.contains(':') { format!("[{}]:{}", self.host, self.port) } else { format!("{}:{}", self.host, self.port) }
    }

    /// The trust-store key the core uses for a VNC server's certificate.
    pub fn trust_key(&self) -> String {
        format!("vnc:{}:{}", self.host, self.port)
    }
}

fn parse_port(p: &str) -> Result<u16, String> {
    match p.parse::<u16>() {
        Ok(0) | Err(_) => Err(format!("Not a port number: {p}")),
        Ok(n) => Ok(n),
    }
}

/// The trust store file: `$XDG_DATA_HOME/remote-zen/trust.txt` (or `~/.local/share/...`).
pub fn default_trust_path() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("remote-zen").join("trust.txt")
}

/// What a failed connect means for the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectError {
    /// First TLS connection to this server: ask the person about this fingerprint.
    Untrusted { endpoint: String, fingerprint: String },
    /// The server's certificate is not the pinned one. Refused.
    Changed { endpoint: String, pinned: String, presented: String },
    /// Wrong password or username.
    Login(String),
    /// Anything else (no route, refused, protocol, unsupported login).
    Other(String),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectError::Untrusted { endpoint, fingerprint } => write!(f, "First connection to {endpoint}. Certificate fingerprint {fingerprint}"),
            ConnectError::Changed { endpoint, pinned, presented } => {
                write!(f, "The certificate of {endpoint} changed. Pinned {pinned}, now {presented}. Refused.")
            }
            ConnectError::Login(m) => write!(f, "Login failed: {m}"),
            ConnectError::Other(m) => write!(f, "{m}"),
        }
    }
}

impl From<VncError> for ConnectError {
    fn from(e: VncError) -> Self {
        match e {
            VncError::Trust(TrustError::Unknown { endpoint, fingerprint }) => ConnectError::Untrusted { endpoint, fingerprint },
            VncError::Trust(TrustError::Changed { endpoint, pinned, presented }) => ConnectError::Changed { endpoint, pinned, presented },
            VncError::AuthFailed(m) => ConnectError::Login(m),
            other => ConnectError::Other(other.to_string()),
        }
    }
}

/// The picture and session state the reader thread writes and the UI reads.
#[derive(Default)]
pub struct Screen {
    pub width: u32,
    pub height: u32,
    /// RGBA, `width * 4` bytes a row.
    pub rgba: Vec<u8>,
    /// Bumped on every change, so the UI uploads a texture only when needed.
    pub generation: u64,
    pub frames: u64,
    /// Set when the connection ended: `Some(None)` closed cleanly, `Some(Some(reason))` with an error.
    pub closed: Option<Option<String>>,
    pub remote_clipboard: Option<String>,
}

pub type Repaint = Arc<dyn Fn() + Send + Sync>;

struct Sink {
    screen: Arc<Mutex<Screen>>,
    repaint: Repaint,
}

impl FrameSink for Sink {
    fn on_resize(&self, width: u32, height: u32) {
        let mut s = self.screen.lock().unwrap();
        s.width = width;
        s.height = height;
        s.rgba = vec![0; width as usize * height as usize * 4];
        s.generation += 1;
        drop(s);
        (self.repaint)();
    }

    fn on_frame(&self, x: u32, y: u32, w: u32, h: u32, bgra: Vec<u8>) {
        self.on_frame_in_place(x, y, w, h, &bgra, w as usize * 4);
    }

    fn on_frame_in_place(&self, x: u32, y: u32, w: u32, h: u32, bgra: &[u8], stride: usize) {
        let mut s = self.screen.lock().unwrap();
        let (sw, sh) = (s.width as usize, s.height as usize);
        let (x, y) = (x as usize, y as usize);
        if x >= sw || y >= sh {
            return;
        }
        let w = (w as usize).min(sw - x);
        let h = (h as usize).min(sh - y);
        for r in 0..h {
            let src = &bgra[r * stride..r * stride + w * 4];
            let start = ((y + r) * sw + x) * 4;
            let dst = &mut s.rgba[start..start + w * 4];
            for (d, p) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                // BGRX in, RGBA out (the X byte is not alpha: always opaque).
                d[0] = p[2];
                d[1] = p[1];
                d[2] = p[0];
                d[3] = 255;
            }
        }
        s.generation += 1;
        s.frames += 1;
        drop(s);
        (self.repaint)();
    }

    fn on_clipboard(&self, text: String) {
        // Kept for the UI to show; never written to this machine's clipboard by itself.
        self.screen.lock().unwrap().remote_clipboard = Some(text);
    }

    fn on_closed(&self, reason: Option<String>) {
        let mut s = self.screen.lock().unwrap();
        s.closed = Some(reason);
        s.generation += 1;
        drop(s);
        (self.repaint)();
    }
}

/// An open session.
pub struct Connection {
    pub endpoint: Endpoint,
    pub session: VncSession,
    pub screen: Arc<Mutex<Screen>>,
}

impl Connection {
    /// Server name as the server reports it.
    pub fn server_name(&self) -> &str {
        &self.session.info.name
    }

    /// How this connection is protected, in words for the status line.
    pub fn security(&self) -> String {
        match self.session.info.security_used {
            SEC_VENCRYPT => "TLS (VeNCrypt), certificate pinned".into(),
            SEC_ARD => "Apple login (encrypted login, server identity not verified)".into(),
            2 => "VNC password (not encrypted, server identity not verified)".into(),
            1 => "No login (not encrypted, server identity not verified)".into(),
            n => format!("security type {n} (server identity not verified)"),
        }
    }

    pub fn disconnect(&self) {
        self.session.close();
    }
}

/// Connects to one server. Blocking: call it off the UI thread.
pub fn connect(endpoint: &Endpoint, username: &str, password: &str, store: Arc<TrustStore>, repaint: Repaint) -> Result<Connection, ConnectError> {
    let creds = Credentials { username: username.to_string(), password: password.to_string() };
    login(dial(endpoint)?, endpoint, creds, None, store, repaint)
}

fn dial(endpoint: &Endpoint) -> Result<Socket, ConnectError> {
    Socket::connect_tcp(&endpoint.socket_addr(), CONNECT_TIMEOUT)
        .map_err(|e| ConnectError::Other(format!("Could not reach {}: {e}", endpoint.socket_addr())))
}

fn login(socket: Socket, endpoint: &Endpoint, mut creds: Credentials, expected: Option<PasswordMethod>, store: Arc<TrustStore>, repaint: Repaint) -> Result<Connection, ConnectError> {
    let pin = TlsPin { host: endpoint.host.clone(), port: endpoint.port, policy: NewKeyPolicy::AskFirst, store };
    let screen = Arc::new(Mutex::new(Screen::default()));
    let sink = Arc::new(Sink { screen: screen.clone(), repaint });
    let result = VncSession::connect_with_method(socket, &creds, Some(&pin), Quality::default(), sink, expected);
    creds.password.zeroize();
    Ok(Connection { endpoint: endpoint.clone(), session: result?, screen })
}

#[derive(Default)]
struct Handshake {
    socket: Option<Socket>,
    cancelled: bool,
}

/// Dropping a pending login closes the handshake socket. A late DNS or TCP
/// completion must also stop before sending credentials.
pub struct Pending {
    result: Receiver<Result<Connection, ConnectError>>,
    deadline: Instant,
    interrupt: Arc<Mutex<Handshake>>,
}

impl Pending {
    pub fn start(endpoint: Endpoint, username: String, password: String, store: Arc<TrustStore>, repaint: Repaint) -> Result<Self, ConnectError> {
        Self::start_login(endpoint, None, Credentials { username, password }, None, store, repaint)
    }

    /// Dial a selected peer's Tailscale IP directly. Keep the original hostname
    /// for certificate verification, even when system DNS points somewhere else.
    pub fn start_login(
        endpoint: Endpoint, peer_ip: Option<IpAddr>, creds: Credentials,
        expected: Option<PasswordMethod>, store: Arc<TrustStore>, repaint: Repaint,
    ) -> Result<Self, ConnectError> {
        let (tx, result) = channel();
        let interrupt = Arc::new(Mutex::new(Handshake::default()));
        let pending = Self { result, deadline: Instant::now() + Duration::from_secs(20), interrupt };
        let watch = pending.interrupt.clone();
        std::thread::Builder::new().name("rz-connect".into()).spawn(move || {
            let destination = match peer_ip {
                Some(ip) => Endpoint { host: ip.to_string(), port: endpoint.port },
                None => endpoint.clone(),
            };
            let attempt = dial(&destination).and_then(|socket| {
                let copy = socket.try_clone().map_err(|e| ConnectError::Other(e.to_string()))?;
                {
                    let mut handshake = watch.lock().unwrap();
                    if handshake.cancelled {
                        return Err(ConnectError::Other("Cancelled".into()));
                    }
                    handshake.socket = Some(copy);
                }
                login(socket, &endpoint, creds, expected, store, repaint.clone())
            });
            let _ = tx.send(attempt);
            repaint();
        }).map_err(|e| ConnectError::Other(e.to_string()))?;
        Ok(pending)
    }

    pub fn poll(&self, now: Instant) -> Option<Result<Connection, ConnectError>> {
        match self.result.try_recv() {
            Ok(result) => {
                // The established session now owns the socket, with no idle timeout.
                self.interrupt.lock().unwrap().socket.take();
                Some(result)
            }
            Err(TryRecvError::Empty) if now < self.deadline => None,
            Err(TryRecvError::Empty) => Some(Err(ConnectError::Other(
                "No response within 20 seconds. Check that the computer is awake and screen sharing is enabled.".into()
            ))),
            Err(TryRecvError::Disconnected) => Some(Err(ConnectError::Other("Connection worker stopped.".into()))),
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        let mut handshake = self.interrupt.lock().unwrap();
        handshake.cancelled = true;
        if let Some(socket) = handshake.socket.take() {
            socket.shutdown();
        }
    }
}

/// Pins a certificate the person accepted after seeing its fingerprint.
pub fn trust(store: &TrustStore, endpoint: &str, fingerprint: &str) -> Result<(), String> {
    store.trust(endpoint, fingerprint).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints() {
        assert_eq!(Endpoint::parse("Mac.LOCAL").unwrap().host, "mac.local");
        assert_eq!(Endpoint::parse("mac.local").unwrap(), Endpoint { host: "mac.local".into(), port: 5900 });
        assert_eq!(Endpoint::parse(" 10.0.0.2:5901 ").unwrap(), Endpoint { host: "10.0.0.2".into(), port: 5901 });
        assert_eq!(Endpoint::parse("[::1]:5902").unwrap(), Endpoint { host: "::1".into(), port: 5902 });
        assert_eq!(Endpoint::parse("fe80::1").unwrap().port, 5900);
        assert!(Endpoint::parse("").is_err());
        assert!(Endpoint::parse("host:0").is_err());
        assert!(Endpoint::parse("host:x").is_err());
        assert!(Endpoint::parse(":5900").is_err());
        assert_eq!(Endpoint::parse("[::1]:5902").unwrap().socket_addr(), "[::1]:5902");
        assert_eq!(Endpoint::parse("h:5901").unwrap().trust_key(), "vnc:h:5901");
    }

    #[test]
    fn trust_errors_map_to_prompts_and_refusals() {
        let e: ConnectError = VncError::Trust(TrustError::Unknown { endpoint: "vnc:h:1".into(), fingerprint: "ab".into() }).into();
        assert_eq!(e, ConnectError::Untrusted { endpoint: "vnc:h:1".into(), fingerprint: "ab".into() });
        let e: ConnectError = VncError::Trust(TrustError::Changed { endpoint: "vnc:h:1".into(), pinned: "a".into(), presented: "b".into() }).into();
        assert!(matches!(e, ConnectError::Changed { .. }));
        assert!(e.to_string().contains("Refused"));
    }
}
