//! A small VNC server for tests and UI work without a real machine: an animated
//! picture sent with ZRLE and CopyRect, a marker where the pointer is, and a
//! record of every key, pointer and clipboard event the client sends.

use crate::{read_u8, read_u16, read_u32, read_vec, vnc_auth_response};
use flate2::{Compress, Compression, FlushCompress};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Key { keysym: u32, down: bool },
    Pointer { x: u16, y: u16, buttons: u8 },
    Clipboard(String),
}

pub struct FakeServer {
    pub port: u16,
    pub events: Arc<Mutex<Vec<Event>>>,
}

impl FakeServer {
    /// Listens on 127.0.0.1 (port 0 = any). With `password`, asks for VNC-password login.
    pub fn start(port: u16, width: u16, height: u16, password: Option<String>) -> std::io::Result<FakeServer> {
        let l = TcpListener::bind(("127.0.0.1", port))?;
        let port = l.local_addr()?.port();
        let events = Arc::new(Mutex::new(Vec::new()));
        let ev = events.clone();
        std::thread::spawn(move || {
            for conn in l.incoming().flatten() {
                let (ev, pw) = (ev.clone(), password.clone());
                std::thread::spawn(move || {
                    let _ = serve(conn, width, height, pw.as_deref(), ev);
                });
            }
        });
        Ok(FakeServer { port, events })
    }
}

/// Animated scene; BGRX.
fn pixel(x: usize, y: usize, frame: usize, w: usize, h: usize, ptr: (usize, usize)) -> [u8; 4] {
    if x.abs_diff(ptr.0) < 6 && y.abs_diff(ptr.1) < 6 {
        return [255, 255, 255, 255];
    }
    let bx = (frame * 4) % w.max(1);
    if x >= bx && x < bx + 80 && y + 40 >= h / 2 && y < h / 2 + 40 {
        return [40, 160, 250, 255]; // orange box (B,G,R)
    }
    // Banded background so ZRLE uses solid, palette and RLE tiles.
    let band = (y / 32) % 4;
    match band {
        0 => [80, 40, 20, 255],
        1 => [(x * 255 / w.max(1)) as u8, 80, 40, 255],
        2 => if (x / 8 + y / 8) % 2 == 0 { [200, 200, 200, 255] } else { [60, 60, 60, 255] },
        _ => [30, 30, 30, 255],
    }
}

fn serve(mut s: TcpStream, w: u16, h: u16, password: Option<&str>, events: Arc<Mutex<Vec<Event>>>) -> std::io::Result<()> {
    s.set_nodelay(true)?;
    s.write_all(b"RFB 003.008\n")?;
    read_vec(&mut s, 12)?;
    match password {
        Some(pw) => {
            s.write_all(&[1, 2])?;
            read_u8(&mut s)?;
            let ch: [u8; 16] = std::array::from_fn(|i| (i as u8).wrapping_mul(37).wrapping_add(11));
            s.write_all(&ch)?;
            let mut resp = [0u8; 16];
            s.read_exact(&mut resp)?;
            if resp != vnc_auth_response(&ch, pw) {
                let msg = b"wrong password";
                s.write_all(&1u32.to_be_bytes())?;
                s.write_all(&(msg.len() as u32).to_be_bytes())?;
                s.write_all(msg)?;
                return Ok(());
            }
        }
        None => {
            s.write_all(&[1, 1])?;
            read_u8(&mut s)?;
        }
    }
    s.write_all(&0u32.to_be_bytes())?;
    read_u8(&mut s)?; // ClientInit
    let name = b"Remote Zen test screen";
    let mut init = Vec::new();
    init.extend_from_slice(&w.to_be_bytes());
    init.extend_from_slice(&h.to_be_bytes());
    init.extend_from_slice(&[32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]);
    init.extend_from_slice(&(name.len() as u32).to_be_bytes());
    init.extend_from_slice(name);
    s.write_all(&init)?;

    let (w, h) = (w as usize, h as usize);
    let mut z = Compress::new(Compression::fast(), true);
    let mut frame = 0usize;
    let mut ptr = (w / 2, h / 4);
    loop {
        match read_u8(&mut s)? {
            0 => {
                read_vec(&mut s, 19)?;
            }
            2 => {
                read_u8(&mut s)?;
                let n = read_u16(&mut s)? as usize;
                read_vec(&mut s, n * 4)?;
            }
            3 => {
                let incremental = read_u8(&mut s)? != 0;
                read_vec(&mut s, 8)?;
                if incremental {
                    std::thread::sleep(Duration::from_millis(16));
                    frame += 1;
                }
                let full: Vec<u8> = (0..h).flat_map(|y| (0..w).flat_map(move |x| pixel(x, y, frame, w, h, ptr))).collect();
                let mut msg = vec![0u8, 0];
                if incremental && w > 64 && h > 64 {
                    // CopyRect: the top-left 32x32 corner onto itself (exercises the path; picture unchanged).
                    msg.extend_from_slice(&2u16.to_be_bytes());
                    for v in [0u16, 0, 32, 32] {
                        msg.extend_from_slice(&v.to_be_bytes());
                    }
                    msg.extend_from_slice(&1i32.to_be_bytes());
                    msg.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    msg.extend_from_slice(&1u16.to_be_bytes());
                }
                for v in [0u16, 0, w as u16, h as u16] {
                    msg.extend_from_slice(&v.to_be_bytes());
                }
                msg.extend_from_slice(&16i32.to_be_bytes());
                let data = zrle_encode(&mut z, &full, w, h);
                msg.extend_from_slice(&(data.len() as u32).to_be_bytes());
                msg.extend_from_slice(&data);
                s.write_all(&msg)?;
            }
            4 => {
                let down = read_u8(&mut s)? != 0;
                read_u16(&mut s)?;
                let keysym = read_u32(&mut s)?;
                events.lock().unwrap().push(Event::Key { keysym, down });
            }
            5 => {
                let buttons = read_u8(&mut s)?;
                let x = read_u16(&mut s)?;
                let y = read_u16(&mut s)?;
                ptr = (x as usize, y as usize);
                events.lock().unwrap().push(Event::Pointer { x, y, buttons });
            }
            6 => {
                read_vec(&mut s, 3)?;
                let n = read_u32(&mut s)? as usize;
                let text: String = read_vec(&mut s, n)?.into_iter().map(|b| b as char).collect();
                events.lock().unwrap().push(Event::Clipboard(text.clone()));
                let reply: Vec<u8> = format!("echo: {text}").chars().map(|c| c as u8).collect();
                let mut m = vec![3u8, 0, 0, 0];
                m.extend_from_slice(&(reply.len() as u32).to_be_bytes());
                m.extend_from_slice(&reply);
                s.write_all(&m)?;
            }
            other => {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, format!("client message {other}")));
            }
        }
    }
}

/// ZRLE encoder covering every tile type the decoder handles.
pub fn zrle_encode(z: &mut Compress, px: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut raw = Vec::new();
    for ty in (0..h).step_by(64) {
        for tx in (0..w).step_by(64) {
            let (tw, th) = (64.min(w - tx), 64.min(h - ty));
            let tile: Vec<[u8; 3]> = (0..th)
                .flat_map(|y| (0..tw).map(move |x| (x, y)))
                .map(|(x, y)| {
                    let o = ((ty + y) * w + tx + x) * 4;
                    [px[o], px[o + 1], px[o + 2]]
                })
                .collect();
            encode_tile(&mut raw, &tile, tw);
        }
    }
    let mut out = Vec::with_capacity(raw.len() / 2 + 64);
    let mut buf = vec![0u8; raw.len() + 1024];
    let (bi, bo) = (z.total_in(), z.total_out());
    z.compress(&raw, &mut buf, FlushCompress::Sync).expect("zlib");
    assert_eq!((z.total_in() - bi) as usize, raw.len(), "compress buffer too small");
    out.extend_from_slice(&buf[..(z.total_out() - bo) as usize]);
    out
}

fn encode_tile(out: &mut Vec<u8>, t: &[[u8; 3]], tw: usize) {
    let mut pal: Vec<[u8; 3]> = Vec::new();
    for p in t {
        if !pal.contains(p) {
            pal.push(*p);
            if pal.len() > 127 {
                break;
            }
        }
    }
    let run_len = |out: &mut Vec<u8>, mut n: usize| {
        n -= 1;
        while n >= 255 {
            out.push(255);
            n -= 255;
        }
        out.push(n as u8);
    };
    let runs: Vec<([u8; 3], usize)> = t.iter().fold(Vec::new(), |mut v, p| {
        match v.last_mut() {
            Some((q, n)) if q == p => *n += 1,
            _ => v.push((*p, 1)),
        }
        v
    });
    if pal.len() == 1 {
        out.push(1);
        out.extend_from_slice(&pal[0]);
    } else if pal.len() <= 16 && runs.len() * 2 > t.len() / 2 {
        // Packed palette.
        out.push(pal.len() as u8);
        for p in &pal {
            out.extend_from_slice(p);
        }
        let bits = match pal.len() {
            2 => 1,
            3 | 4 => 2,
            _ => 4,
        };
        for row in t.chunks(tw) {
            let (mut byte, mut used) = (0u8, 0);
            for p in row {
                let i = pal.iter().position(|q| q == p).unwrap() as u8;
                byte |= i << (8 - used - bits);
                used += bits;
                if used == 8 {
                    out.push(byte);
                    byte = 0;
                    used = 0;
                }
            }
            if used > 0 {
                out.push(byte);
            }
        }
    } else if pal.len() <= 127 {
        // Palette RLE.
        out.push(128 + pal.len() as u8);
        for p in &pal {
            out.extend_from_slice(p);
        }
        for (p, n) in runs {
            let i = pal.iter().position(|q| *q == p).unwrap() as u8;
            if n == 1 {
                out.push(i);
            } else {
                out.push(i | 128);
                run_len(out, n);
            }
        }
    } else if runs.len() < t.len() / 2 {
        // Plain RLE.
        out.push(128);
        for (p, n) in runs {
            out.extend_from_slice(&p);
            run_len(out, n);
        }
    } else {
        out.push(0);
        for p in t {
            out.extend_from_slice(p);
        }
    }
}
