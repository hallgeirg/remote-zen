//! Connect to GNOME Remote Desktop (Fedora) over RDP, pin its certificate,
//! capture the screen for a few seconds and save it as s2-frame.png.
//!
//! cargo run --release --example rdp_probe -- <host> <username> [--port 3389] [--tailnet] [--seconds 5]
//!   --tailnet  host is reached over Tailscale: pin a new certificate without asking.
//! Password: prompted, or RZ_PASSWORD. Pins: ./rz-pins.txt (override with RZ_PINS).
//! Run it twice: the second run must connect with no prompt at all.

use anyhow::Context;
use rz_common::{FrameSink, NewKeyPolicy, Socket, TrustError, TrustStore};
use rz_rdp::{RdpError, RdpOptions, connect};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Pic {
    size: (u32, u32),
    px: Vec<u8>,
    rects: usize,
    closed: Option<Option<String>>,
}
struct Sink(Mutex<Pic>);
static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
impl FrameSink for Sink {
    fn on_resize(&self, w: u32, h: u32) {
        eprintln!("[{:>6} ms] resize {w}x{h}", T0.get().map_or(0, |t| t.elapsed().as_millis()));
        let mut p = self.0.lock().unwrap();
        p.size = (w, h);
        p.px = vec![0; (w * h * 4) as usize];
    }
    fn on_frame(&self, x: u32, y: u32, w: u32, h: u32, bgra: Vec<u8>) {
        let mut p = self.0.lock().unwrap();
        let sw = p.size.0;
        for r in 0..h {
            let o = (((y + r) * sw + x) * 4) as usize;
            if o + (w * 4) as usize <= p.px.len() {
                p.px[o..o + (w * 4) as usize].copy_from_slice(&bgra[(r * w * 4) as usize..((r + 1) * w * 4) as usize]);
            }
        }
        p.rects += 1;
        if std::env::var_os("RZ_VERBOSE").is_some() {
            eprintln!("[{:>6} ms] frame {x},{y} {w}x{h}", T0.get().map_or(0, |t| t.elapsed().as_millis()));
        }
    }
    fn on_clipboard(&self, t: String) {
        eprintln!("remote clipboard: {t:?}");
    }
    fn on_closed(&self, r: Option<String>) {
        self.0.lock().unwrap().closed = Some(r);
    }
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |n: &str| args.iter().position(|a| a == n);
    let value = |n: &str| flag(n).and_then(|i| args.get(i + 1)).cloned();
    let pos: Vec<&String> = args.iter().enumerate()
        .filter(|(i, a)| !a.starts_with("--") && !(*i > 0 && matches!(args[i - 1].as_str(), "--port" | "--seconds" | "--clip" | "--drag" | "--to" | "--dblclick" | "--step" | "--keys")))
        .map(|(_, a)| a).collect();
    let host = pos.first().context("usage: rdp_probe <host> <username> [--port N] [--tailnet] [--seconds N]")?.to_string();
    let username = pos.get(1).context("username required")?.to_string();
    let password = std::env::var("RZ_PASSWORD").or_else(|_| rpassword::prompt_password(format!("password for {username}@{host}: ")))?;
    let port: u16 = value("--port").map(|p| p.parse()).transpose()?.unwrap_or(3389);
    let secs: u64 = value("--seconds").map(|s| s.parse()).transpose()?.unwrap_or(5);
    let store = Arc::new(TrustStore::open(std::env::var("RZ_PINS").unwrap_or_else(|_| "rz-pins.txt".into()).into()));
    let policy = if flag("--tailnet").is_some() { NewKeyPolicy::PinSilently } else { NewKeyPolicy::AskFirst };

    let sink = Arc::new(Sink(Mutex::new(Pic::default())));
    if let Ok(filter) = std::env::var("RZ_LOG") {
        // e.g. RZ_LOG=ironrdp_egfx=debug: IronRDP's own log, on stderr.
        tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).init();
    }
    let t0 = Instant::now();
    let _ = T0.set(t0);
    let opts = |policy| RdpOptions { host: host.clone(), port, username: username.clone(), password: password.clone(), domain: None, width: 1920, height: 1080, policy };
    let sock = || Socket::connect_tcp(&format!("{host}:{port}"), Duration::from_secs(10));
    let s = match connect(sock()?, opts(policy), store.clone(), sink.clone()) {
        Err(RdpError::Trust(TrustError::Unknown { endpoint, fingerprint })) => {
            eprint!("First connection to {endpoint}.\n  SHA-256 {fingerprint}\nTrust this certificate from now on? [y/N] ");
            let mut a = String::new();
            std::io::stdin().read_line(&mut a)?;
            anyhow::ensure!(a.trim().eq_ignore_ascii_case("y"), "certificate not trusted");
            store.trust(&endpoint, &fingerprint)?;
            connect(sock()?, opts(policy), store.clone(), sink.clone())?
        }
        r => r?,
    };
    println!("certificate: {:?}", s.trust);
    println!("connected (TLS + NLA) in {:?}; desktop {}x{}", t0.elapsed(), s.desktop.0, s.desktop.1);
    if let Some(at) = value("--step") {
        // Press at x,y, hold, jump 200 px right in one event, hold, jump back, release.
        let (x, y) = at.split_once(',').context("--step x,y")?;
        let (x, y): (u16, u16) = (x.parse()?, y.parse()?);
        let ms = |n| std::thread::sleep(Duration::from_millis(n));
        let now = || T0.get().map_or(0, |t| t.elapsed().as_millis());
        s.pointer(x, y, 0);
        ms(300);
        s.pointer(x, y, 1);
        for i in 0..20 {
            s.pointer(x + i, y, 1); // start the window grab
            ms(16);
        }
        ms(1500);
        for (from, to, what) in [(x + 20, x + 220, "right"), (x + 220, x + 20, "back")] {
            eprintln!("[{:>6} ms] step {what}", now());
            for i in 1..=10u16 {
                let p = if to > from { from + (to - from) * i / 10 } else { from - (from - to) * i / 10 };
                s.pointer(p, y, 1);
                ms(5);
            }
            eprintln!("[{:>6} ms] step {what} done", now());
            ms(2000);
        }
        s.pointer(x, y, 0);
        ms(500);
    } else if let Some(t) = value("--clip") {
        // In the focused text window: select all and copy (the remote text is printed
        // when it arrives), then offer `t` to the remote clipboard, paste it over the
        // text and save. Use only on a test window of your own.
        let ctrl = |k: u16| {
            s.key(0xE0, None, true);
            s.key(k, None, true);
            s.key(k, None, false);
            s.key(0xE0, None, false);
            std::thread::sleep(Duration::from_millis(400));
        };
        std::thread::sleep(Duration::from_secs(3));
        ctrl(0x04); // A
        ctrl(0x06); // C
        std::thread::sleep(Duration::from_secs(2));
        s.set_clipboard(t);
        // No pause: the paste right after the copy must get the new text.
        ctrl(0x04); // A
        ctrl(0x19); // V
        ctrl(0x16); // S
        std::thread::sleep(Duration::from_secs(secs));
    } else if let Some(seq) = value("--keys") {
        // e.g. "E3 600 E3": hex tokens are keys (HID usages, "E0+50" is a chord), decimal tokens wait (ms).
        std::thread::sleep(Duration::from_secs(2));
        for tok in seq.split_whitespace() {
            if tok.starts_with("0x") || tok.contains('+') || tok.chars().any(|c| c.is_ascii_alphabetic()) {
                let hex = tok.trim_start_matches("0x");
                let keys: Vec<u16> = hex.split('+').map(|k| u16::from_str_radix(k.trim_start_matches("0x"), 16)).collect::<Result<_, _>>()?;
                for k in &keys { s.key(*k, None, true); }
                for k in keys.iter().rev() { s.key(*k, None, false); }
            } else {
                std::thread::sleep(Duration::from_millis(tok.parse()?));
            }
        }
        std::thread::sleep(Duration::from_secs(secs));
    } else if flag("--ctrl-w").is_some() {
        // Close the focused tab or window.
        s.key(0xE0, None, true);
        s.key(0x1A, None, true);
        s.key(0x1A, None, false);
        s.key(0xE0, None, false);
        std::thread::sleep(Duration::from_secs(secs));
    } else if let Some(at) = value("--dblclick") {
        let (x, y) = at.split_once(',').context("--dblclick x,y")?;
        let (x, y): (u16, u16) = (x.parse()?, y.parse()?);
        s.pointer(x, y, 0);
        std::thread::sleep(Duration::from_millis(100));
        for _ in 0..2 {
            s.pointer(x, y, 1);
            std::thread::sleep(Duration::from_millis(60));
            s.pointer(x, y, 0);
            std::thread::sleep(Duration::from_millis(60));
        }
        std::thread::sleep(Duration::from_secs(secs));
    } else if let Some(at) = value("--drag") {
        // Drag (a window's title bar) at x,y left and right, as a person would, and put it back.
        let (x, y) = at.split_once(',').context("--drag x,y")?;
        let (x, y): (f64, u16) = (x.parse()?, y.parse()?);
        let start = Instant::now();
        s.pointer(x as u16, y, 0);
        std::thread::sleep(Duration::from_millis(100));
        s.pointer(x as u16, y, 1);
        std::thread::sleep(Duration::from_millis(100));
        // --to x2: move it there in a straight line instead (to put a window back).
        let to: Option<(f64, f64)> = match value("--to") {
            Some(v) => Some(match v.split_once(',') {
                Some((a, b)) => (a.parse()?, b.parse()?),
                None => (v.parse()?, y as f64),
            }),
            None => None,
        };
        while start.elapsed() < Duration::from_secs(secs) {
            let t = start.elapsed().as_secs_f64();
            let (px, py) = match to {
                Some((x2, y2)) => {
                    let k = (t / secs as f64).min(1.0);
                    (x + (x2 - x) * k, y as f64 + (y2 - y as f64) * k)
                }
                None => (x + 300.0 * (t * 1.5).sin(), y as f64),
            };
            s.pointer(px as u16, py as u16, 1);
            std::thread::sleep(Duration::from_millis(16));
        }
        let (x, y) = to.map_or((x, y), |(a, b)| (a, b as u16));
        s.pointer(x as u16, y, 1);
        // Hold still: pictures that still arrive now were queued behind the motion (the lag).
        eprintln!("[{:>6} ms] pointer stopped", T0.get().map_or(0, |t| t.elapsed().as_millis()));
        std::thread::sleep(Duration::from_millis(3000));
        s.pointer(x as u16, y, 0);
        std::thread::sleep(Duration::from_millis(500));
    } else if flag("--wiggle").is_some() {
        // Move the pointer in a slow circle, as a person would, so the screen changes.
        let end = Instant::now() + Duration::from_secs(secs);
        let mut a = 0f64;
        while Instant::now() < end {
            let (cx, cy) = (s.desktop.0 as f64 / 2.0, s.desktop.1 as f64 / 2.0);
            s.pointer((cx + 600.0 * a.cos()) as u16, (cy + 350.0 * a.sin()) as u16, 0);
            a += 0.05;
            std::thread::sleep(Duration::from_millis(16));
        }
    } else {
        std::thread::sleep(Duration::from_secs(secs));
    }
    let p = sink.0.lock().unwrap();
    println!("{} rectangles in {secs}s; picture {}x{}", p.rects, p.size.0, p.size.1);
    if let Some(r) = &p.closed {
        println!("session ended: {r:?}");
    }
    let rgba: Vec<u8> = p.px.as_chunks::<4>().0.iter().flat_map(|c| [c[2], c[1], c[0], 255]).collect();
    let img: image::RgbaImage = image::ImageBuffer::from_raw(p.size.0, p.size.1, rgba).context("bad image")?;
    img.save("s2-frame.png")?;
    println!("saved s2-frame.png{}", if p.rects == 0 { " (no pictures arrived: it will be black)" } else { "" });
    Ok(())
}
