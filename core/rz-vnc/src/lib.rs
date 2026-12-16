//! Desktop control over VNC (RFB 3.8, plus Apple's 3.889 variant).
//!
//! Logins: Apple (type 30, macOS account), VNC password (type 2), none (type 1),
//! VeNCrypt (type 19: TLS with a pinned certificate, then username and password,
//! as wayvnc on Raspberry Pi OS asks for).
//! Encodings: ZRLE, CopyRect, Raw, DesktopSize, and for Macs Apple's MVS (an
//! adaptive-quality DCT picture, see `mvs`), pushed updates and the display
//! list (choose which display is sent). Pixels are BGRX (Metal's
//! BGRA8Unorm layout). A reader thread decodes updates into the framebuffer
//! and reports changed rectangles to a `FrameSink`; input is written from the
//! caller's thread.

pub mod ard;
pub mod fake_server;
pub mod mvs;
mod stream;
#[doc(hidden)]
pub mod zrle;

use rz_common::keymap::{char_to_keysym, hid_to_keysym, is_non_printing};
use rz_common::{FrameSink, NewKeyPolicy, Socket, TrustError, TrustStore};
use stream::{Stream, TlsStream};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

pub const SEC_NONE: u8 = 1;
pub const SEC_VNC: u8 = 2;
pub const SEC_ARD: u8 = 30;
pub const SEC_VENCRYPT: u8 = 19;

// VeNCrypt subtypes Remote Zen can use (the TLS* ones are anonymous TLS, which rustls doesn't do).
const VENCRYPT_X509_NONE: u32 = 260;
const VENCRYPT_X509_VNC: u32 = 261;
const VENCRYPT_X509_PLAIN: u32 = 262;

const ENC_RAW: i32 = 0;
const ENC_COPYRECT: i32 = 1;
const ENC_ZRLE: i32 = 16;
const ENC_DESKTOP_SIZE: i32 = -223;
// Apple (macOS Screen Sharing, RFB 003.889).
const ENC_MVS: i32 = 1011;
const ENC_DISPLAY_INFO2: i32 = 1105;
/// Apple's older display list. Never used, but a Mac sends DisplayInfo2 only to a
/// viewer that also offers this one (measured on macOS 15).
const ENC_DISPLAY_INFO: i32 = 1101;
const MSG_SET_DISPLAY: u8 = 0x0d;
/// The display id a Mac reports while it sends all displays side by side.
const ALL_DISPLAYS: u32 = 0xFFFF_FFFF;

/// Picture quality for Macs. Other servers always get ZRLE.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Quality {
    /// Apple's adaptive-quality picture (MVS): lossy, a small fraction of the
    /// data. What Screen Sharing calls Standard. For connections over the internet.
    #[default]
    Adaptive,
    /// Every pixel exactly (ZRLE). Best on the local network.
    Full,
}

fn encodings(apple: bool, quality: Quality) -> Vec<i32> {
    let mut e = Vec::new();
    if apple && quality == Quality::Adaptive {
        e.push(ENC_MVS);
    }
    e.extend([ENC_ZRLE, ENC_COPYRECT, ENC_RAW, ENC_DESKTOP_SIZE]);
    if apple {
        e.extend([ENC_DISPLAY_INFO, ENC_DISPLAY_INFO2]);
    }
    e
}

fn set_encodings_msg(encs: &[i32]) -> Vec<u8> {
    let mut m = vec![2u8, 0];
    m.extend_from_slice(&(encs.len() as u16).to_be_bytes());
    for e in encs {
        m.extend_from_slice(&e.to_be_bytes());
    }
    m
}

/// Apple's AutoFBUpdate (0x09): the Mac pushes changes without waiting for each
/// request, and sends its whole picture when this arrives.
fn auto_update_msg(w: u16, h: u16) -> [u8; 16] {
    let mut m = [0u8; 16];
    m[0] = 0x09;
    m[3] = 1;
    m[12..14].copy_from_slice(&w.to_be_bytes());
    m[14..16].copy_from_slice(&h.to_be_bytes());
    m
}

/// Apple's SetDisplay: send one display (by id), or all of them side by side.
fn set_display_msg(display: Option<u32>) -> [u8; 8] {
    let mut m = [0u8; 8];
    m[0] = MSG_SET_DISPLAY;
    match display {
        None => m[1] = 1,
        Some(id) => m[4..8].copy_from_slice(&id.to_be_bytes()),
    }
    m
}

/// DisplayInfo2 (pseudo-encoding 1105 and server message 0x51), without its size
/// prefix: the size being sent, the display being sent, and the displays.
struct DisplayInfo {
    width: u16,
    height: u16,
    shown: u32,
    displays: Vec<rz_common::RemoteDisplay>,
}

fn parse_display_info(d: &[u8]) -> Option<DisplayInfo> {
    if d.len() < 20 {
        return None;
    }
    let u16_at = |i: usize| u16::from_be_bytes([d[i], d[i + 1]]);
    let i16_at = |i: usize| i16::from_be_bytes([d[i], d[i + 1]]);
    let u32_at = |i: usize| u32::from_be_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]);
    let count = (u16_at(18) as usize).min((d.len() - 20) / 56);
    let displays = (0..count)
        .map(|i| {
            let a = 20 + i * 56;
            let (fb_top, fb_left, fb_bottom, fb_right) = (i16_at(a + 28), i16_at(a + 30), i16_at(a + 32), i16_at(a + 34));
            rz_common::RemoteDisplay {
                id: u32_at(a + 16),
                main: u32_at(a + 36) & 1 != 0,
                x: i16_at(a + 22) as i32,
                y: i16_at(a + 20) as i32,
                width: (fb_right - fb_left).max(0) as u32,
                height: (fb_bottom - fb_top).max(0) as u32,
                fb_x: fb_left as i32,
                fb_y: fb_top as i32,
                scale: {
                    let v = f64::from_be_bytes(d[a..a + 8].try_into().unwrap());
                    if v.is_finite() && v >= 1.0 { v } else { 1.0 }
                },
            }
        })
        .collect();
    Some(DisplayInfo { width: u16_at(6), height: u16_at(8), shown: u32_at(10), displays })
}

#[derive(Debug, thiserror::Error)]
pub enum VncError {
    #[error("connection: {0}")]
    Io(#[from] std::io::Error),
    #[error("the server refused the connection: {0}")]
    Refused(String),
    #[error("login failed: {0}")]
    AuthFailed(String),
    #[error("this server needs a login method Remote Zen doesn't support yet (offers {0:?})")]
    UnsupportedSecurity(Vec<u8>),
    #[error("protocol: {0}")]
    Protocol(String),
    #[error(transparent)]
    Trust(#[from] TrustError),
}

type Result<T> = std::result::Result<T, VncError>;

#[derive(Clone, Debug, Default)]
pub struct Credentials {
    /// Needed for macOS (Apple login). Empty for VNC-password servers.
    pub username: String,
    pub password: String,
}

/// How to check a VNC server's TLS certificate (VeNCrypt): pinned like RDP's.
pub struct TlsPin {
    /// Host name or address, for TLS and the trust-store key (`vnc:host:port`).
    pub host: String,
    pub port: u16,
    pub policy: NewKeyPolicy,
    pub store: Arc<TrustStore>,
}

/// The exact exchange in which a password was used. A saved password must
/// never be offered to a different exchange (including a different TLS subtype).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasswordMethod {
    Apple,
    Vnc,
    TlsVnc,
    TlsPlain,
}

fn check_method(expected: Option<PasswordMethod>, offered: Option<PasswordMethod>) -> Result<()> {
    if expected.is_some() && expected != offered {
        return Err(VncError::Refused(
            "The server's login method changed. Check the server before entering a new password.".into()
        ));
    }
    Ok(())
}

pub struct ServerInfo {
    pub version: String,
    pub security_types: Vec<u8>,
    pub name: String,
    pub width: u16,
    pub height: u16,
    pub security_used: u8,
    /// None for both unencrypted and TLS-protected desktops without a login.
    pub password_method: Option<PasswordMethod>,
    /// macOS Screen Sharing (RFB 003.889): Apple's extensions are used.
    pub apple: bool,
}

pub(crate) fn read_u8(r: &mut impl Read) -> std::io::Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}
pub(crate) fn read_u16(r: &mut impl Read) -> std::io::Result<u16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(u16::from_be_bytes(b))
}
pub(crate) fn read_u32(r: &mut impl Read) -> std::io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}
/// The most a single server message may make us read into memory (an 8K raw
/// rectangle is ~132 MB). A larger length is a broken or hostile server.
pub(crate) const MAX_READ: usize = 256 << 20;
/// The largest screen side accepted from a server.
pub(crate) const MAX_SIDE: usize = 16384;

pub(crate) fn read_vec(r: &mut impl Read, n: usize) -> std::io::Result<Vec<u8>> {
    if n > MAX_READ {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("the server sent a length of {n} bytes, more than {MAX_READ}")));
    }
    let mut v = vec![0u8; n];
    r.read_exact(&mut v)?;
    Ok(v)
}

/// Which login to use. A TLS login (VeNCrypt) wins whenever the server offers it and
/// we can check its certificate: VeNCrypt carries a VNC password too (X509Vnc), so
/// picking the plain VNC password instead would only give up the encryption.
fn choose_security(types: &[u8], creds: &Credentials, vencrypt: bool) -> Result<u8> {
    Ok(if vencrypt {
        SEC_VENCRYPT
    } else if !creds.username.is_empty() && types.contains(&SEC_ARD) {
        SEC_ARD
    } else if types.contains(&SEC_VNC) {
        SEC_VNC
    } else if types.contains(&SEC_NONE) {
        SEC_NONE
    } else if types.contains(&SEC_ARD) {
        return Err(VncError::AuthFailed("this Mac needs your macOS username".into()));
    } else {
        return Err(VncError::UnsupportedSecurity(types.to_vec()));
    })
}

/// VNC password challenge: DES with the password (8 bytes, each bit-reversed) as key.
pub fn vnc_auth_response(challenge: &[u8; 16], password: &str) -> [u8; 16] {
    use des::Des;
    use des::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};
    let mut key = [0u8; 8];
    for (i, b) in password.bytes().take(8).enumerate() {
        key[i] = b.reverse_bits();
    }
    let cipher = Des::new(GenericArray::from_slice(&key));
    let mut out = *challenge;
    for block in out.chunks_exact_mut(8) {
        cipher.encrypt_block(GenericArray::from_mut_slice(block));
    }
    out
}

/// The handshake: version, login, ClientInit/ServerInit, pixel format, encodings.
fn handshake(socket: Socket, creds: &Credentials, pin: Option<&TlsPin>, quality: Quality, expected: Option<PasswordMethod>) -> Result<(Stream, ServerInfo)> {
    let mut stream = Stream::Plain(socket);
    let s = &mut stream;
    let v = read_vec(s, 12)?;
    let version = String::from_utf8_lossy(&v).trim().to_string();
    if !version.starts_with("RFB 003.") {
        return Err(VncError::Protocol(format!("not a VNC server ({version:?})")));
    }
    let minor: u32 = version[8..].parse().unwrap_or(3);
    let reply: &[u8] = if minor == 889 { b"RFB 003.889\n" } else if minor >= 8 { b"RFB 003.008\n" } else { b"RFB 003.003\n" };
    s.write_all(reply)?;

    let security_types = if minor >= 7 {
        let n = read_u8(s)? as usize;
        if n == 0 {
            let len = read_u32(s)? as usize;
            return Err(VncError::Refused(String::from_utf8_lossy(&read_vec(s, len)?).into()));
        }
        read_vec(s, n)?
    } else {
        vec![read_u32(s)? as u8]
    };

    let vencrypt = pin.is_some() && security_types.contains(&SEC_VENCRYPT);
    let sec = choose_security(&security_types, creds, vencrypt)?;
    // A server whose TLS certificate is pinned has used an encrypted login before.
    // Offering none now is what someone stripping TLS from the connection looks like.
    if sec != SEC_VENCRYPT
        && let Some(p) = pin
        && p.store.is_pinned(&format!("vnc:{}:{}", p.host, p.port))
    {
        return Err(VncError::Refused(format!(
            "{}:{} used an encrypted login before and now offers only unencrypted ones. Refused: someone may be interfering with the connection. If the server's settings really changed, forget its certificate first.",
            p.host, p.port
        )));
    }
    let mut password_method = match sec {
        SEC_ARD => Some(PasswordMethod::Apple),
        SEC_VNC => Some(PasswordMethod::Vnc),
        _ => None,
    };
    if sec != SEC_VENCRYPT {
        check_method(expected, password_method)?;
    }
    if minor >= 7 {
        s.write_all(&[sec])?;
    }

    match sec {
        SEC_ARD => {
            let generator = read_u16(s)?;
            let keylen = read_u16(s)? as usize;
            let prime = read_vec(s, keylen)?;
            let server_public = read_vec(s, keylen)?;
            let resp = ard::respond(&ard::ArdChallenge { generator, prime, server_public }, &creds.username, &creds.password)
                .map_err(|e| VncError::AuthFailed(e.to_string()))?;
            s.write_all(&resp)?;
        }
        SEC_VNC => {
            let mut ch = [0u8; 16];
            s.read_exact(&mut ch)?;
            s.write_all(&vnc_auth_response(&ch, &creds.password))?;
        }
        SEC_VENCRYPT => {
            let (tls, method) = vencrypt_tls(s, creds, pin.expect("checked above"), expected)?;
            password_method = method;
            *s = tls;
        }
        _ => {}
    }
    if sec != SEC_NONE || minor >= 8 {
        let result = read_u32(s)?;
        if result != 0 {
            // Apple's 003.889 can leave the socket open after SecurityResult
            // without the reason string required by RFB 3.8.
            if minor == 889 {
                return Err(VncError::AuthFailed("The Mac declined the login. Check the account, password and Screen Sharing access.".into()));
            }
            let reason = if minor >= 8 {
                read_u32(s).ok().and_then(|n| read_vec(s, n as usize).ok()).map(|v| String::from_utf8_lossy(&v).to_string())
            } else {
                None
            };
            return Err(VncError::AuthFailed(reason.unwrap_or_else(|| "wrong username or password".into())));
        }
    }

    // ClientInit: shared. A Mac also gets "enhanced" (0x80), which turns on Apple's
    // extras (the display list) and makes the server name start with flags.
    s.write_all(&[if minor == 889 { 0x81 } else { 1 }])?;
    let width = read_u16(s)?;
    let height = read_u16(s)?;
    if width as usize > MAX_SIDE || height as usize > MAX_SIDE {
        return Err(VncError::Protocol(format!("screen size {width}x{height} is too large")));
    }
    let _pf = read_vec(s, 16)?;
    let nlen = read_u32(s)? as usize;
    let raw = read_vec(s, nlen)?;
    // Extended form: [0, 0][u32 flags][16-byte capabilities]...[0]name
    let name_bytes = if raw.len() >= 22 && raw[0] == 0 { &raw[raw.iter().rposition(|&b| b == 0).map_or(0, |i| i + 1)..] } else { &raw[..] };
    let name = String::from_utf8_lossy(name_bytes).to_string();

    // SetPixelFormat: 32bpp, depth 24, little-endian, true colour, R<<16 G<<8 B → memory B,G,R,X.
    let mut m = vec![0u8, 0, 0, 0, 32, 24, 0, 1];
    for _ in 0..3 {
        m.extend_from_slice(&255u16.to_be_bytes());
    }
    m.extend_from_slice(&[16, 8, 0, 0, 0, 0]);
    s.write_all(&m)?;

    let apple = minor == 889;
    if apple {
        // ViewerInfo: says which Apple features this viewer knows (as noVNC-ARD sends
        // it; Screen Sharing's own). Without it a Mac doesn't send its display list.
        let mut m = vec![0x21u8, 0];
        m.extend_from_slice(&62u16.to_be_bytes());
        m.extend_from_slice(&1u16.to_be_bytes()); // app class: viewer
        m.extend_from_slice(&2u32.to_be_bytes()); // app id: Screen Sharing
        for v in [6u32, 1, 0, 15, 0, 0] {
            m.extend_from_slice(&v.to_be_bytes()); // app version, OS version
        }
        let mut bitmap = [0u8; 32];
        bitmap[0] = 0xb0;
        bitmap[2] = 0x0c;
        bitmap[3] = 0x03;
        bitmap[4] = 0x90;
        bitmap[10] = 0x40;
        m.extend_from_slice(&bitmap);
        s.write_all(&m)?;
        s.write_all(&[0x0a, 0, 0, 1])?; // SetMode: control
        s.write_all(&set_display_msg(None))?;
    }
    // RZ_VNC_ENCS=7,16,...: offer these encodings instead (for probing what a server supports).
    let encs: Vec<i32> = match std::env::var("RZ_VNC_ENCS") {
        Ok(v) => v.split(',').filter_map(|e| e.trim().parse().ok()).collect(),
        Err(_) => encodings(apple, quality),
    };
    s.write_all(&set_encodings_msg(&encs))?;

    Ok((stream, ServerInfo { version, security_types, name, width, height, security_used: sec, password_method, apple }))
}

/// VeNCrypt: agree on a subtype, switch to TLS (certificate pinned), then log in
/// inside it. Returns the TLS stream; the SecurityResult follows on it.
fn vencrypt_tls(s: &mut Stream, creds: &Credentials, pin: &TlsPin, expected: Option<PasswordMethod>) -> Result<(Stream, Option<PasswordMethod>)> {
    let (major, minor) = (read_u8(s)?, read_u8(s)?);
    if (major, minor) < (0, 2) {
        return Err(VncError::Protocol(format!("VeNCrypt {major}.{minor} is too old")));
    }
    s.write_all(&[0, 2])?;
    if read_u8(s)? != 0 {
        return Err(VncError::Protocol("the server refused VeNCrypt 0.2".into()));
    }
    let n = read_u8(s)? as usize;
    let subtypes = (0..n).map(|_| read_u32(s)).collect::<std::io::Result<Vec<u32>>>()?;
    let pick = if !creds.username.is_empty() && subtypes.contains(&VENCRYPT_X509_PLAIN) {
        VENCRYPT_X509_PLAIN
    } else if subtypes.contains(&VENCRYPT_X509_VNC) {
        VENCRYPT_X509_VNC
    } else if subtypes.contains(&VENCRYPT_X509_NONE) {
        VENCRYPT_X509_NONE
    } else if subtypes.contains(&VENCRYPT_X509_PLAIN) {
        return Err(VncError::AuthFailed("this computer needs your username and password".into()));
    } else {
        return Err(VncError::Protocol(format!("this server's encrypted logins aren't supported yet (VeNCrypt {subtypes:?})")));
    };
    let method = match pick {
        VENCRYPT_X509_PLAIN => Some(PasswordMethod::TlsPlain),
        VENCRYPT_X509_VNC => Some(PasswordMethod::TlsVnc),
        _ => None,
    };
    check_method(expected, method)?;
    s.write_all(&pick.to_be_bytes())?;
    if read_u8(s)? != 1 {
        return Err(VncError::Protocol("the server refused the VeNCrypt login type".into()));
    }

    let Stream::Plain(socket) = s else { return Err(VncError::Protocol("already encrypted".into())) };
    let (cfg, slot) = rz_common::tls::pinned_tls_config(format!("vnc:{}:{}", pin.host, pin.port), pin.policy, pin.store.clone());
    let name = rz_common::tls::rustls::pki_types::ServerName::try_from(pin.host.clone())
        .map_err(|e| VncError::Protocol(format!("TLS name {}: {e}", pin.host)))?;
    let conn = rz_common::tls::rustls::ClientConnection::new(Arc::new(cfg), name).map_err(|e| VncError::Protocol(format!("TLS: {e}")))?;
    let handshake = TlsStream::handshake(conn, socket.try_clone()?);
    match slot.lock().unwrap().take() {
        Some(Err(e)) => return Err(e.into()),
        Some(Ok(_)) => {}
        None => return Err(VncError::Protocol(format!("TLS: {}", handshake.as_ref().err().map(|e| e.to_string()).unwrap_or_default()))),
    }
    let mut tls = Stream::Tls(handshake?);

    match pick {
        VENCRYPT_X509_PLAIN => {
            let (u, p) = (creds.username.as_bytes(), creds.password.as_bytes());
            let mut m = Vec::with_capacity(8 + u.len() + p.len());
            m.extend_from_slice(&(u.len() as u32).to_be_bytes());
            m.extend_from_slice(&(p.len() as u32).to_be_bytes());
            m.extend_from_slice(u);
            m.extend_from_slice(p);
            tls.write_all(&m)?;
        }
        VENCRYPT_X509_VNC => {
            let mut ch = [0u8; 16];
            tls.read_exact(&mut ch)?;
            tls.write_all(&vnc_auth_response(&ch, &creds.password))?;
        }
        _ => {}
    }
    Ok((tls, method))
}

struct Framebuffer {
    w: usize,
    h: usize,
    px: Vec<u8>,
}

impl Framebuffer {
    fn new(w: usize, h: usize) -> Self {
        Framebuffer { w, h, px: vec![0; w * h * 4] }
    }
    fn rect(&self, x: usize, y: usize, w: usize, h: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(w * h * 4);
        for r in y..y + h {
            let o = (r * self.w + x) * 4;
            out.extend_from_slice(&self.px[o..o + w * 4]);
        }
        out
    }
    fn put(&mut self, x: usize, y: usize, w: usize, h: usize, src: &[u8]) {
        for r in 0..h {
            let o = ((y + r) * self.w + x) * 4;
            self.px[o..o + w * 4].copy_from_slice(&src[r * w * 4..(r + 1) * w * 4]);
        }
    }
    /// Hands a rectangle to the sink, read in place.
    fn show(&self, sink: &dyn FrameSink, x: usize, y: usize, w: usize, h: usize) {
        if w == 0 || h == 0 || x + w > self.w || y + h > self.h {
            return;
        }
        sink.on_frame_in_place(x as u32, y as u32, w as u32, h as u32, &self.px[(y * self.w + x) * 4..], self.w * 4);
    }
    fn copy(&mut self, sx: usize, sy: usize, dx: usize, dy: usize, w: usize, h: usize) {
        let tmp = self.rect(sx, sy, w, h);
        self.put(dx, dy, w, h, &tmp);
    }
}

struct Writer {
    s: Stream,
    /// HID usage → keysym sent on key down, so the key up matches it.
    down_keys: HashMap<u16, u32>,
}

/// A connected VNC session. Dropping it disconnects.
pub struct VncSession {
    writer: Mutex<Writer>,
    pub info: ServerInfo,
    closer: Socket,
    /// The framebuffer size now (width << 16 | height), for update requests.
    size: Arc<AtomicU32>,
}

impl VncSession {
    /// Logs in and starts the reader thread. `sink.on_resize` is called before the first frame.
    /// Without a `TlsPin`, servers that only offer encrypted logins (VeNCrypt) are refused.
    pub fn connect(socket: Socket, creds: &Credentials, sink: Arc<dyn FrameSink>) -> Result<VncSession> {
        Self::connect_with(socket, creds, None, Quality::default(), sink)
    }

    pub fn connect_with(socket: Socket, creds: &Credentials, pin: Option<&TlsPin>, quality: Quality, sink: Arc<dyn FrameSink>) -> Result<VncSession> {
        Self::connect_with_method(socket, creds, pin, quality, sink, None)
    }

    /// As above, but bind a recalled credential to the method that accepted it.
    pub fn connect_with_method(
        socket: Socket, creds: &Credentials, pin: Option<&TlsPin>, quality: Quality,
        sink: Arc<dyn FrameSink>, expected: Option<PasswordMethod>,
    ) -> Result<VncSession> {
        let (stream, info) = handshake(socket, creds, pin, quality, expected)?;
        let mut reader = stream.try_clone()?;
        let closer = stream.socket()?;
        let mut writer = Writer { s: stream, down_keys: HashMap::new() };
        sink.on_resize(info.width as u32, info.height as u32);
        request_update(&mut writer.s, false, info.width, info.height)?;
        let req = writer.s.try_clone()?;
        let size = Arc::new(AtomicU32::new((info.width as u32) << 16 | info.height as u32));
        let (w, h, apple, shared) = (info.width as usize, info.height as usize, info.apple, size.clone());
        std::thread::Builder::new()
            .name("rz-vnc-reader".into())
            .spawn(move || {
                let reason = read_loop(&mut reader, req, w, h, apple, &shared, sink.as_ref()).err().map(|e| e.to_string());
                sink.on_closed(reason);
            })?;
        Ok(VncSession { writer: Mutex::new(writer), info, closer, size })
    }

    fn size(&self) -> (u16, u16) {
        let v = self.size.load(Ordering::Relaxed);
        ((v >> 16) as u16, v as u16)
    }

    /// Switches the picture quality (Macs; others always get every pixel).
    pub fn set_quality(&self, quality: Quality) -> Result<()> {
        if !self.info.apple {
            return Ok(());
        }
        let (w, h) = self.size();
        let mut wr = self.writer.lock().unwrap();
        wr.s.write_all(&set_encodings_msg(&encodings(true, quality)))?;
        request_update(&mut wr.s, false, w, h)?;
        Ok(())
    }

    /// Sends one of a Mac's displays (an id from `FrameSink::on_displays`), or all of
    /// them side by side (None). The new size and picture follow.
    pub fn set_display(&self, display: Option<u32>) -> Result<()> {
        if !self.info.apple {
            return Ok(());
        }
        self.writer.lock().unwrap().s.write_all(&set_display_msg(display))?;
        Ok(())
    }

    /// Pointer position in remote pixels and the buttons held (see `rz_common::buttons`).
    pub fn pointer(&self, x: u16, y: u16, buttons: u8) -> Result<()> {
        let mut m = vec![5u8, buttons];
        m.extend_from_slice(&x.to_be_bytes());
        m.extend_from_slice(&y.to_be_bytes());
        self.writer.lock().unwrap().s.write_all(&m)?;
        Ok(())
    }

    /// A key, as a HID usage, with the text it types on the local layout (if any).
    pub fn key(&self, hid_usage: u16, text: Option<&str>, down: bool) -> Result<()> {
        let mut w = self.writer.lock().unwrap();
        let keysym = if down {
            let typed = text.and_then(|t| {
                let mut cs = t.chars();
                match (cs.next(), cs.next()) {
                    (Some(c), None) if !c.is_control() && !is_non_printing(hid_usage) => Some(char_to_keysym(c)),
                    _ => None,
                }
            });
            let Some(k) = typed.or_else(|| hid_to_keysym(hid_usage)) else { return Ok(()) };
            w.down_keys.insert(hid_usage, k);
            k
        } else {
            match w.down_keys.remove(&hid_usage).or_else(|| hid_to_keysym(hid_usage)) {
                Some(k) => k,
                None => return Ok(()),
            }
        };
        send_keysym(&mut w.s, keysym, down)
    }

    /// Types text that has no key (paste, emoji, dictation): one keysym per character.
    pub fn type_text(&self, text: &str) -> Result<()> {
        let mut w = self.writer.lock().unwrap();
        for c in text.chars() {
            let k = if c == '\n' { 0xff0d } else { char_to_keysym(c) };
            send_keysym(&mut w.s, k, true)?;
            send_keysym(&mut w.s, k, false)?;
        }
        Ok(())
    }

    /// Puts text on the remote clipboard (Latin-1 per RFB; other characters become '?').
    pub fn set_clipboard(&self, text: &str) -> Result<()> {
        let latin1: Vec<u8> = text.chars().map(|c| if (c as u32) < 256 { c as u8 } else { b'?' }).collect();
        let mut m = vec![6u8, 0, 0, 0];
        m.extend_from_slice(&(latin1.len() as u32).to_be_bytes());
        m.extend_from_slice(&latin1);
        self.writer.lock().unwrap().s.write_all(&m)?;
        Ok(())
    }

    pub fn close(&self) {
        self.closer.shutdown();
    }
}

impl Drop for VncSession {
    fn drop(&mut self) {
        self.close();
    }
}

fn send_keysym(s: &mut Stream, keysym: u32, down: bool) -> Result<()> {
    let mut m = vec![4u8, down as u8, 0, 0];
    m.extend_from_slice(&keysym.to_be_bytes());
    s.write_all(&m)?;
    Ok(())
}

fn request_update(s: &mut Stream, incremental: bool, w: u16, h: u16) -> Result<()> {
    let mut m = vec![3u8, incremental as u8, 0, 0, 0, 0];
    m.extend_from_slice(&w.to_be_bytes());
    m.extend_from_slice(&h.to_be_bytes());
    s.write_all(&m)?;
    Ok(())
}

/// Per-second numbers on stderr when RZ_VNC_STATS is set (for tuning).
struct Stats {
    on: bool,
    since: std::time::Instant,
    updates: u32,
    rects: u32,
    bytes: u64,
    pixels: u64,
    busy: std::time::Duration,
    encs: HashMap<i32, u32>,
}
impl Stats {
    fn new() -> Self {
        Stats { on: std::env::var_os("RZ_VNC_STATS").is_some(), since: std::time::Instant::now(), updates: 0, rects: 0, bytes: 0, pixels: 0, busy: Default::default(), encs: HashMap::new() }
    }
    fn tick(&mut self) {
        if !self.on || self.since.elapsed() < std::time::Duration::from_secs(1) {
            return;
        }
        eprintln!(
            "rz-vnc: {} updates/s, {} rects, {:.2} MB wire, {:.1} Mpx, decode {:?}, encodings {:?}",
            self.updates, self.rects, self.bytes as f64 / 1e6, self.pixels as f64 / 1e6, self.busy, self.encs
        );
        *self = Stats { on: true, since: std::time::Instant::now(), updates: 0, rects: 0, bytes: 0, pixels: 0, busy: Default::default(), encs: HashMap::new() };
    }
}

/// Reads and throws away `n` bytes.
fn skip(s: &mut Stream, n: usize) -> Result<()> {
    std::io::copy(&mut s.take(n as u64), &mut std::io::sink())?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn read_loop(s: &mut Stream, mut req: Stream, w: usize, h: usize, apple: bool, size: &AtomicU32, sink: &dyn FrameSink) -> Result<()> {
    let mut stats = Stats::new();
    let mut fb = Framebuffer::new(w, h);
    let mut zrle = zrle::Decoder::new();
    let mut mvs = mvs::Decoder::new();
    let mut displays: (Vec<rz_common::RemoteDisplay>, Option<u32>) = (Vec::new(), None);
    // A DisplayInfo2 changed the size or the display: ask for the whole picture. Macs
    // also skip the first full request (they answer it with a DisplayInfo2 only), so ask once more.
    let mut want_full = apple;
    // Macs don't always answer a full request: an idle screen then stayed black (builds
    // 35-38, about two connections in three to a MacBook). They do send the whole
    // picture when AutoFBUpdate arrives, so it's sent at the start, after a size change
    // and when the Mac "tickles" -- only then. Sent again after every update (build 34)
    // the screen fell seconds behind a slow viewer; sent only then, the lag stays
    // 0.1-0.6 s with the viewer slowed 15-80 ms a rectangle (examples/vnc_lag.rs).
    let kick_env = std::env::var_os("RZ_VNC_NOKICK").is_none();
    let trace = std::env::var_os("RZ_VNC_TRACE").is_some();
    let mut buf = Vec::new();
    loop {
        let t = match read_u8(s) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        match t {
            0 => {
                read_u8(s)?;
                let n = read_u16(s)?;
                for _ in 0..n {
                    let x = read_u16(s)? as usize;
                    let y = read_u16(s)? as usize;
                    let rw = read_u16(s)? as usize;
                    let rh = read_u16(s)? as usize;
                    let enc = read_u32(s)? as i32;
                    if stats.on {
                        stats.rects += 1;
                        stats.pixels += (rw * rh) as u64;
                        *stats.encs.entry(enc).or_default() += 1;
                    }
                    if !matches!(enc, ENC_DESKTOP_SIZE | ENC_DISPLAY_INFO | ENC_DISPLAY_INFO2) && (x + rw > fb.w || y + rh > fb.h) {
                        return Err(VncError::Protocol(format!("rectangle {rw}x{rh}+{x}+{y} outside the screen")));
                    }
                    match enc {
                        ENC_RAW => {
                            buf.resize(rw * rh * 4, 0);
                            s.read_exact(&mut buf)?;
                            stats.bytes += buf.len() as u64;
                            fb.put(x, y, rw, rh, &buf);
                        }
                        ENC_COPYRECT => {
                            let sx = read_u16(s)? as usize;
                            let sy = read_u16(s)? as usize;
                            if sx + rw > fb.w || sy + rh > fb.h {
                                return Err(VncError::Protocol(format!("CopyRect source {rw}x{rh}+{sx}+{sy} outside the screen")));
                            }
                            fb.copy(sx, sy, x, y, rw, rh);
                        }
                        ENC_ZRLE => {
                            let len = read_u32(s)? as usize;
                            let data = read_vec(s, len)?;
                            stats.bytes += len as u64;
                            let t0 = std::time::Instant::now();
                            zrle.decode(&data, rw, rh, &mut buf).map_err(VncError::Protocol)?;
                            fb.put(x, y, rw, rh, &buf);
                            stats.busy += t0.elapsed();
                        }
                        ENC_DESKTOP_SIZE => {
                            // Macs also send this when nothing changed: keep the picture then.
                            if rw > MAX_SIDE || rh > MAX_SIDE {
                                return Err(VncError::Protocol(format!("screen size {rw}x{rh} is too large")));
                            }
                            if (rw, rh) != (fb.w, fb.h) {
                                fb = Framebuffer::new(rw, rh);
                                size.store((rw as u32) << 16 | rh as u32, Ordering::Relaxed);
                                sink.on_resize(rw as u32, rh as u32);
                                want_full = true;
                            }
                            continue;
                        }
                        ENC_MVS => {
                            let len = read_u32(s)? as usize;
                            let data = read_vec(s, len)?;
                            stats.bytes += len as u64;
                            let t0 = std::time::Instant::now();
                            let (fw, fh) = (fb.w, fb.h);
                            let dirty = match mvs.decode(&data, x, y, rw, rh, &mut fb.px, fw, fh) {
                                Ok(d) => d,
                                Err(e) => {
                                    // One bad rectangle: keep going (each one is self-contained).
                                    eprintln!("rz-vnc: MVS {rw}x{rh}+{x}+{y}: {e}");
                                    Some((x, y, rw, rh))
                                }
                            };
                            stats.busy += t0.elapsed();
                            if stats.on && std::env::var_os("RZ_VNC_TRACE").is_some() {
                                eprintln!("rz-vnc: MVS kind {:?} {rw}x{rh}+{x}+{y} {len} bytes -> {dirty:?}", data.first());
                            }
                            if let Some((dx, dy, dw, dh)) = dirty {
                                fb.show(sink, dx, dy, dw, dh);
                            }
                            continue;
                        }
                        ENC_DISPLAY_INFO => {
                            // [u16 w][u16 h][u16 count][u16 flags], 28 bytes a display.
                            let head = read_vec(s, 8)?;
                            skip(s, u16::from_be_bytes([head[4], head[5]]) as usize * 28)?;
                            continue;
                        }
                        ENC_DISPLAY_INFO2 => {
                            let n = read_u16(s)? as usize;
                            let data = read_vec(s, n)?;
                            want_full |= apply_display_info(parse_display_info(&data), rw, rh, &mut fb, size, &mut displays, sink);
                            continue;
                        }
                        other => return Err(VncError::Protocol(format!("unexpected encoding {other}"))),
                    }
                    fb.show(sink, x, y, rw, rh);
                }
                // The next picture is asked for only now, after this one is drawn: a
                // slow link or device then gets fewer pictures, never a growing queue.
                // (Apple's pushed updates, AutoFBUpdate 0x09, have no such brake: the
                // screen fell seconds behind and keys seemed lost; measured with
                // examples/vnc_lag.rs. Don't turn them back on.)
                let full = std::mem::take(&mut want_full);
                if apple && kick_env && full {
                    req.write_all(&auto_update_msg(fb.w as u16, fb.h as u16))?;
                    if trace {
                        eprintln!("rz-vnc: AutoFBUpdate (whole picture)");
                    }
                }
                request_update(&mut req, !full, fb.w as u16, fb.h as u16)?;
                stats.updates += 1;
                stats.tick();
            }
            1 => {
                read_u8(s)?;
                read_u16(s)?;
                let n = read_u16(s)? as usize;
                read_vec(s, n * 6)?;
            }
            2 => {} // bell
            3 => {
                read_vec(s, 3)?;
                let len = read_u32(s)? as usize;
                let text: String = read_vec(s, len)?.into_iter().map(|b| b as char).collect();
                sink.on_clipboard(text);
            }
            // Apple's messages (macOS Screen Sharing).
            0x04 | 0x07 if apple => {} // acknowledgement, no-op
            0x14 if apple => {
                // StateChange: [pad][u16 size][u16 flags][u16 status]...
                read_u8(s)?;
                let n = read_u16(s)? as usize;
                let body = read_vec(s, n)?;
                if std::env::var_os("RZ_VNC_TRACE").is_some() {
                    eprintln!("rz-vnc: StateChange {body:?}");
                }
                let status = if n >= 4 { u16::from_be_bytes([body[2], body[3]]) } else { 0 };
                if status == 4 {
                    // "Tickle": after ~3 s without a word from the viewer the Mac stops
                    // sending pictures until it hears from it again. An ordinary
                    // request answers it (requests in flight merge into one picture).
                    // Unanswered, the picture froze for good (build 35-38).
                    request_update(&mut req, true, fb.w as u16, fb.h as u16)?;
                    if kick_env {
                        req.write_all(&auto_update_msg(fb.w as u16, fb.h as u16))?;
                    }
                }
            }
            0x1f if apple => {
                // Apple's clipboard: [format][2 pad][u32 session][u32 size][u32 compressed size][zlib]
                let head = read_vec(s, 15)?;
                skip(s, u32::from_be_bytes([head[11], head[12], head[13], head[14]]) as usize)?;
            }
            0x20 if apple => {
                // Drag and drop: [u32 session][u32 extra size][extra]
                let head = read_vec(s, 8)?;
                skip(s, u32::from_be_bytes([head[4], head[5], head[6], head[7]]) as usize)?;
            }
            0x51 if apple => {
                let n = read_u16(s)? as usize;
                let data = read_vec(s, n)?;
                if apply_display_info(parse_display_info(&data), 0, 0, &mut fb, size, &mut displays, sink) {
                    request_update(&mut req, false, fb.w as u16, fb.h as u16)?;
                }
            }
            other => return Err(VncError::Protocol(format!("unknown server message {other}"))),
        }
    }
}

/// Takes in a DisplayInfo2: a new size (the rectangle's, else the payload's) and the
/// display list. True if the whole picture should be asked for again.
fn apply_display_info(
    info: Option<DisplayInfo>,
    rw: usize,
    rh: usize,
    fb: &mut Framebuffer,
    size: &AtomicU32,
    displays: &mut (Vec<rz_common::RemoteDisplay>, Option<u32>),
    sink: &dyn FrameSink,
) -> bool {
    let (mut w, mut h) = (rw, rh);
    if (w == 0 || h == 0) && let Some(i) = &info {
        (w, h) = (i.width as usize, i.height as usize);
    }
    let mut again = false;
    if w > 0 && h > 0 && w <= MAX_SIDE && h <= MAX_SIDE && (w != fb.w || h != fb.h) {
        *fb = Framebuffer::new(w, h);
        size.store((w as u32) << 16 | h as u32, Ordering::Relaxed);
        sink.on_resize(w as u32, h as u32);
        again = true;
    }
    let Some(info) = info else { return again };
    let shown = (info.shown != ALL_DISPLAYS).then_some(info.shown);
    if shown != displays.1 {
        again = true;
    }
    let list = if info.displays.is_empty() { displays.0.clone() } else { info.displays };
    if list != displays.0 || shown != displays.1 {
        *displays = (list, shown);
        sink.on_displays(displays.0.clone(), shown);
    }
    again
}

#[cfg(test)]
mod security_choice_tests {
    use super::*;

    fn creds(user: &str) -> Credentials {
        Credentials { username: user.into(), password: "pw".into() }
    }

    #[test]
    fn apple_rejection_ends_at_the_result_but_rfb38_reads_the_reason() {
        use std::os::unix::net::UnixStream;
        for (banner, expected) in [
            ("RFB 003.889\n", "Screen Sharing"),
            ("RFB 003.008\n", "server message"),
        ] {
            let (client, mut server) = UnixStream::pair().unwrap();
            // A rejected Apple login can leave the stream open without a reason.
            // A sentinel after SecurityResult makes an extra read observable without a timer.
            server.write_all(banner.as_bytes()).unwrap();
            server.write_all(&[1, SEC_NONE, 0, 0, 0, 1]).unwrap();
            server.write_all(b"\0\0\0\x0eserver message").unwrap();
            let result = handshake(Socket::Unix(client), &creds(""), None, Quality::default(), None);
            assert!(matches!(result, Err(VncError::AuthFailed(ref m)) if m.contains(expected)));
        }
    }

    #[test]
    fn saved_password_cannot_be_downgraded_or_sent_to_another_method() {
        use std::os::unix::net::UnixStream;
        let (client, mut server) = UnixStream::pair().unwrap();
        server.write_all(b"RFB 003.008\n").unwrap();
        server.write_all(&[1, SEC_VNC]).unwrap();
        server.shutdown(std::net::Shutdown::Write).unwrap();
        let result = handshake(Socket::Unix(client), &creds("mac"), None, Quality::default(), Some(PasswordMethod::Apple));
        assert!(matches!(result, Err(VncError::Refused(_))));
        let mut reply = Vec::new();
        server.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, b"RFB 003.008\n"); // Only the version, no security selection or login.
        assert!(check_method(Some(PasswordMethod::TlsPlain), Some(PasswordMethod::TlsVnc)).is_err());
        assert!(check_method(Some(PasswordMethod::TlsPlain), None).is_err());
        assert!(check_method(Some(PasswordMethod::TlsPlain), Some(PasswordMethod::TlsPlain)).is_ok());
    }

    #[test]
    fn tls_wins_whenever_offered_and_checkable() {
        // The downgrade this guards against: TLS and VNC password both offered, no username.
        assert_eq!(choose_security(&[SEC_VENCRYPT, SEC_VNC], &creds(""), true).unwrap(), SEC_VENCRYPT);
        assert_eq!(choose_security(&[SEC_VNC, SEC_VENCRYPT], &creds("me"), true).unwrap(), SEC_VENCRYPT);
        assert_eq!(choose_security(&[SEC_ARD, SEC_VENCRYPT], &creds("me"), true).unwrap(), SEC_VENCRYPT);
    }

    #[test]
    fn without_tls_the_old_order_holds() {
        assert_eq!(choose_security(&[SEC_ARD, SEC_VNC], &creds("me"), false).unwrap(), SEC_ARD);
        assert_eq!(choose_security(&[SEC_ARD, SEC_VNC], &creds(""), false).unwrap(), SEC_VNC);
        assert_eq!(choose_security(&[SEC_NONE], &creds(""), false).unwrap(), SEC_NONE);
        assert!(matches!(choose_security(&[SEC_ARD], &creds(""), false), Err(VncError::AuthFailed(_))));
        assert!(matches!(choose_security(&[99], &creds(""), false), Err(VncError::UnsupportedSecurity(_))));
    }

    #[test]
    fn huge_lengths_are_refused_before_allocating() {
        let mut r: &[u8] = &[];
        assert!(read_vec(&mut r, MAX_READ + 1).is_err());
    }

    #[test]
    fn a_pinned_server_offering_no_tls_is_refused() {
        // A local server offering only "no login"; its address has a pinned certificate.
        let server = fake_server::FakeServer::start(0, 64, 48, None).unwrap();
        let dir = std::env::temp_dir().join(format!("rz-vnc-pin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(TrustStore::open(dir.join("trust.txt")));
        store.trust(&format!("vnc:127.0.0.1:{}", server.port), "SHA256:pinned").unwrap();
        let pin = TlsPin { host: "127.0.0.1".into(), port: server.port, policy: NewKeyPolicy::AskFirst, store };
        let sock = Socket::connect_tcp(&format!("127.0.0.1:{}", server.port), std::time::Duration::from_secs(5)).unwrap();
        struct Nothing;
        impl FrameSink for Nothing {
            fn on_resize(&self, _: u32, _: u32) {}
            fn on_frame(&self, _: u32, _: u32, _: u32, _: u32, _: Vec<u8>) {}
            fn on_clipboard(&self, _: String) {}
            fn on_closed(&self, _: Option<String>) {}
        }
        match VncSession::connect_with(sock, &Credentials::default(), Some(&pin), Quality::default(), Arc::new(Nothing)) {
            Err(VncError::Refused(m)) => assert!(m.contains("encrypted login before"), "{m}"),
            Err(e) => panic!("expected a refusal, got {e}"),
            Ok(_) => panic!("expected a refusal, got a session"),
        }
    }
}
