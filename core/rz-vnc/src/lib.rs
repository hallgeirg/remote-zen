//! Minimal RFB (VNC) client used for spike S1. Not production code:
//! Raw encoding only, blocking I/O, 32-bit BGRX pixels (Metal's BGRA8Unorm layout).

pub mod ard;

use anyhow::{Context, Result, bail};
use std::io::{Read, Write};
use std::net::TcpStream;

pub const SEC_NONE: u8 = 1;
pub const SEC_VNC: u8 = 2;
pub const SEC_ARD: u8 = 30;

pub struct Credentials {
    pub username: String,
    pub password: String,
}

pub struct Handshake {
    pub server_version: String,
    pub security_types: Vec<u8>,
}

pub struct Session {
    s: TcpStream,
    pub width: u16,
    pub height: u16,
    pub name: String,
    /// Framebuffer, 4 bytes per pixel: B, G, R, X.
    pub fb: Vec<u8>,
}

pub enum Event {
    Update { rects: usize, bytes: usize },
    Bell,
    Clipboard(String),
    Other,
}

fn u8_(s: &mut TcpStream) -> Result<u8> {
    let mut b = [0u8; 1];
    s.read_exact(&mut b)?;
    Ok(b[0])
}
fn u16_(s: &mut TcpStream) -> Result<u16> {
    let mut b = [0u8; 2];
    s.read_exact(&mut b)?;
    Ok(u16::from_be_bytes(b))
}
fn u32_(s: &mut TcpStream) -> Result<u32> {
    let mut b = [0u8; 4];
    s.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}
fn bytes(s: &mut TcpStream, n: usize) -> Result<Vec<u8>> {
    let mut v = vec![0u8; n];
    s.read_exact(&mut v)?;
    Ok(v)
}

/// Opens the connection and reads the server's version and security types.
pub fn open(addr: &str) -> Result<(TcpStream, Handshake)> {
    let mut s = TcpStream::connect(addr).with_context(|| format!("connect {addr}"))?;
    s.set_nodelay(true)?;
    let v = bytes(&mut s, 12)?;
    let server_version = String::from_utf8_lossy(&v).trim().to_string();
    // Apple servers announce 3.889; echo that back, otherwise speak 3.8.
    let reply: &[u8] = if server_version == "RFB 003.889" { b"RFB 003.889\n" } else { b"RFB 003.008\n" };
    s.write_all(reply)?;
    let n = u8_(&mut s)? as usize;
    if n == 0 {
        let len = u32_(&mut s)? as usize;
        bail!("server refused: {}", String::from_utf8_lossy(&bytes(&mut s, len)?));
    }
    let security_types = bytes(&mut s, n)?;
    Ok((s, Handshake { server_version, security_types }))
}

/// Authenticates with the chosen security type and runs ClientInit/ServerInit.
pub fn login(mut s: TcpStream, hs: &Handshake, creds: &Credentials) -> Result<Session> {
    let sec = if hs.security_types.contains(&SEC_ARD) {
        SEC_ARD
    } else if hs.security_types.contains(&SEC_NONE) {
        SEC_NONE
    } else {
        bail!("no supported security type in {:?}", hs.security_types)
    };
    s.write_all(&[sec])?;

    if sec == SEC_ARD {
        let generator = u16_(&mut s)?;
        let keylen = u16_(&mut s)? as usize;
        let prime = bytes(&mut s, keylen)?;
        let server_public = bytes(&mut s, keylen)?;
        let resp = ard::respond(
            &ard::ArdChallenge { generator, prime, server_public },
            &creds.username,
            &creds.password,
        )?;
        s.write_all(&resp)?;
    }

    let result = u32_(&mut s).context("reading SecurityResult")?;
    if result != 0 {
        let reason = (|| -> Result<String> {
            let len = u32_(&mut s)? as usize;
            Ok(String::from_utf8_lossy(&bytes(&mut s, len)?).to_string())
        })()
        .unwrap_or_else(|_| "no reason given".into());
        bail!("authentication failed (code {result}): {reason}");
    }

    s.write_all(&[1])?; // ClientInit, shared = true
    let width = u16_(&mut s)?;
    let height = u16_(&mut s)?;
    let _server_pf = bytes(&mut s, 16)?;
    let nlen = u32_(&mut s)? as usize;
    let name = String::from_utf8_lossy(&bytes(&mut s, nlen)?).to_string();

    // SetPixelFormat: 32bpp, depth 24, little-endian, true colour, R<<16 G<<8 B<<0
    // => memory order B,G,R,X.
    let mut m = vec![0u8, 0, 0, 0];
    m.extend_from_slice(&[32, 24, 0, 1]);
    m.extend_from_slice(&255u16.to_be_bytes());
    m.extend_from_slice(&255u16.to_be_bytes());
    m.extend_from_slice(&255u16.to_be_bytes());
    m.extend_from_slice(&[16, 8, 0, 0, 0, 0]);
    s.write_all(&m)?;

    // SetEncodings: Raw only.
    let encs: [i32; 1] = [0];
    let mut m = vec![2u8, 0];
    m.extend_from_slice(&(encs.len() as u16).to_be_bytes());
    for e in encs {
        m.extend_from_slice(&e.to_be_bytes());
    }
    s.write_all(&m)?;

    let fb = vec![0u8; width as usize * height as usize * 4];
    Ok(Session { s, width, height, name, fb })
}

impl Session {
    pub fn request_update(&mut self, incremental: bool) -> Result<()> {
        let mut m = vec![3u8, incremental as u8];
        for v in [0, 0, self.width, self.height] {
            m.extend_from_slice(&v.to_be_bytes());
        }
        self.s.write_all(&m)?;
        Ok(())
    }

    pub fn next_event(&mut self) -> Result<Event> {
        let t = u8_(&mut self.s)?;
        match t {
            0 => {
                u8_(&mut self.s)?;
                let n = u16_(&mut self.s)? as usize;
                let mut total = 0;
                for _ in 0..n {
                    let x = u16_(&mut self.s)? as usize;
                    let y = u16_(&mut self.s)? as usize;
                    let w = u16_(&mut self.s)? as usize;
                    let h = u16_(&mut self.s)? as usize;
                    let enc = u32_(&mut self.s)? as i32;
                    if enc != 0 {
                        bail!("unexpected encoding {enc} in rect");
                    }
                    let stride = self.width as usize * 4;
                    let mut row = vec![0u8; w * 4];
                    for r in 0..h {
                        self.s.read_exact(&mut row)?;
                        let off = (y + r) * stride + x * 4;
                        self.fb[off..off + w * 4].copy_from_slice(&row);
                    }
                    total += w * h * 4;
                }
                Ok(Event::Update { rects: n, bytes: total })
            }
            1 => {
                u8_(&mut self.s)?;
                u16_(&mut self.s)?;
                let n = u16_(&mut self.s)? as usize;
                bytes(&mut self.s, n * 6)?;
                Ok(Event::Other)
            }
            2 => Ok(Event::Bell),
            3 => {
                bytes(&mut self.s, 3)?;
                let len = u32_(&mut self.s)? as usize;
                let txt = bytes(&mut self.s, len)?;
                Ok(Event::Clipboard(String::from_utf8_lossy(&txt).to_string()))
            }
            other => bail!("unknown server message type {other}"),
        }
    }

    /// Writes the framebuffer as an RGB PNG.
    pub fn save_png(&self, path: &str) -> Result<()> {
        let f = std::io::BufWriter::new(std::fs::File::create(path)?);
        let mut enc = png::Encoder::new(f, self.width as u32, self.height as u32);
        enc.set_color(png::ColorType::Rgb);
        let mut w = enc.write_header()?;
        let rgb: Vec<u8> = self.fb.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
        w.write_image_data(&rgb)?;
        Ok(())
    }
}
