//! Desktop control over VNC (RFB 3.8, plus Apple's 3.889 variant).
//!
//! Logins: Apple (type 30, macOS account), VNC password (type 2), none (type 1),
//! VeNCrypt (type 19: TLS with a pinned certificate, then username and password,
//! as wayvnc on Raspberry Pi OS asks for).
//! Encodings: ZRLE, CopyRect, Raw, DesktopSize. Pixels are BGRX (Metal's
//! BGRA8Unorm layout). A reader thread decodes updates into the framebuffer
//! and reports changed rectangles to a `FrameSink`; input is written from the
//! caller's thread.

pub mod ard;
pub mod fake_server;
mod stream;
#[doc(hidden)]
pub mod zrle;

use rz_common::keymap::{char_to_keysym, hid_to_keysym, is_non_printing};
use rz_common::{FrameSink, NewKeyPolicy, Socket, TrustError, TrustStore};
use stream::{Stream, TlsStream};
use std::collections::HashMap;
use std::io::{Read, Write};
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

pub struct ServerInfo {
    pub version: String,
    pub security_types: Vec<u8>,
    pub name: String,
    pub width: u16,
    pub height: u16,
    pub security_used: u8,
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
pub(crate) fn read_vec(r: &mut impl Read, n: usize) -> std::io::Result<Vec<u8>> {
    let mut v = vec![0u8; n];
    r.read_exact(&mut v)?;
    Ok(v)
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
fn handshake(socket: Socket, creds: &Credentials, pin: Option<&TlsPin>) -> Result<(Stream, ServerInfo)> {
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
    let sec = if !creds.username.is_empty() && security_types.contains(&SEC_ARD) {
        SEC_ARD
    } else if vencrypt && (!creds.username.is_empty() || !security_types.contains(&SEC_VNC)) {
        SEC_VENCRYPT
    } else if security_types.contains(&SEC_VNC) {
        SEC_VNC
    } else if security_types.contains(&SEC_NONE) {
        SEC_NONE
    } else if security_types.contains(&SEC_ARD) {
        return Err(VncError::AuthFailed("this Mac needs your macOS username".into()));
    } else if vencrypt {
        return Err(VncError::AuthFailed("this computer needs your username and password".into()));
    } else {
        return Err(VncError::UnsupportedSecurity(security_types));
    };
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
            let tls = vencrypt_tls(s, creds, pin.expect("checked above"))?;
            *s = tls;
        }
        _ => {}
    }
    if sec != SEC_NONE || minor >= 8 {
        let result = read_u32(s)?;
        if result != 0 {
            let reason = if minor >= 8 {
                read_u32(s).ok().and_then(|n| read_vec(s, n as usize).ok()).map(|v| String::from_utf8_lossy(&v).to_string())
            } else {
                None
            };
            return Err(VncError::AuthFailed(reason.unwrap_or_else(|| "wrong username or password".into())));
        }
    }

    s.write_all(&[1])?; // ClientInit: shared
    let width = read_u16(s)?;
    let height = read_u16(s)?;
    let _pf = read_vec(s, 16)?;
    let nlen = read_u32(s)? as usize;
    let name = String::from_utf8_lossy(&read_vec(s, nlen)?).to_string();

    // SetPixelFormat: 32bpp, depth 24, little-endian, true colour, R<<16 G<<8 B → memory B,G,R,X.
    let mut m = vec![0u8, 0, 0, 0, 32, 24, 0, 1];
    for _ in 0..3 {
        m.extend_from_slice(&255u16.to_be_bytes());
    }
    m.extend_from_slice(&[16, 8, 0, 0, 0, 0]);
    s.write_all(&m)?;

    let encs = [ENC_ZRLE, ENC_COPYRECT, ENC_RAW, ENC_DESKTOP_SIZE];
    let mut m = vec![2u8, 0];
    m.extend_from_slice(&(encs.len() as u16).to_be_bytes());
    for e in encs {
        m.extend_from_slice(&e.to_be_bytes());
    }
    s.write_all(&m)?;

    Ok((stream, ServerInfo { version, security_types, name, width, height, security_used: sec }))
}

/// VeNCrypt: agree on a subtype, switch to TLS (certificate pinned), then log in
/// inside it. Returns the TLS stream; the SecurityResult follows on it.
fn vencrypt_tls(s: &mut Stream, creds: &Credentials, pin: &TlsPin) -> Result<Stream> {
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
    Ok(tls)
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
}

impl VncSession {
    /// Logs in and starts the reader thread. `sink.on_resize` is called before the first frame.
    /// Without a `TlsPin`, servers that only offer encrypted logins (VeNCrypt) are refused.
    pub fn connect(socket: Socket, creds: &Credentials, sink: Arc<dyn FrameSink>) -> Result<VncSession> {
        Self::connect_with(socket, creds, None, sink)
    }

    pub fn connect_with(socket: Socket, creds: &Credentials, pin: Option<&TlsPin>, sink: Arc<dyn FrameSink>) -> Result<VncSession> {
        let (stream, info) = handshake(socket, creds, pin)?;
        let mut reader = stream.try_clone()?;
        let closer = stream.socket()?;
        let mut writer = Writer { s: stream, down_keys: HashMap::new() };
        sink.on_resize(info.width as u32, info.height as u32);
        request_update(&mut writer.s, false, info.width, info.height)?;
        let req = writer.s.try_clone()?;
        let (w, h) = (info.width as usize, info.height as usize);
        std::thread::Builder::new()
            .name("rz-vnc-reader".into())
            .spawn(move || {
                let reason = read_loop(&mut reader, req, w, h, sink.as_ref()).err().map(|e| e.to_string());
                sink.on_closed(reason);
            })?;
        Ok(VncSession { writer: Mutex::new(writer), info, closer })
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

fn read_loop(s: &mut Stream, mut req: Stream, w: usize, h: usize, sink: &dyn FrameSink) -> Result<()> {
    let mut fb = Framebuffer::new(w, h);
    let mut zrle = zrle::Decoder::new();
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
                    if enc != ENC_DESKTOP_SIZE && (x + rw > fb.w || y + rh > fb.h) {
                        return Err(VncError::Protocol(format!("rectangle {rw}x{rh}+{x}+{y} outside the screen")));
                    }
                    match enc {
                        ENC_RAW => {
                            buf.resize(rw * rh * 4, 0);
                            s.read_exact(&mut buf)?;
                            fb.put(x, y, rw, rh, &buf);
                        }
                        ENC_COPYRECT => {
                            let sx = read_u16(s)? as usize;
                            let sy = read_u16(s)? as usize;
                            fb.copy(sx, sy, x, y, rw, rh);
                        }
                        ENC_ZRLE => {
                            let len = read_u32(s)? as usize;
                            let data = read_vec(s, len)?;
                            zrle.decode(&data, rw, rh, &mut buf).map_err(VncError::Protocol)?;
                            fb.put(x, y, rw, rh, &buf);
                        }
                        ENC_DESKTOP_SIZE => {
                            fb = Framebuffer::new(rw, rh);
                            sink.on_resize(rw as u32, rh as u32);
                            continue;
                        }
                        other => return Err(VncError::Protocol(format!("unexpected encoding {other}"))),
                    }
                    if rw > 0 && rh > 0 {
                        sink.on_frame(x as u32, y as u32, rw as u32, rh as u32, fb.rect(x, y, rw, rh));
                    }
                }
                request_update(&mut req, true, fb.w as u16, fb.h as u16)?;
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
            other => return Err(VncError::Protocol(format!("unknown server message {other}"))),
        }
    }
}
