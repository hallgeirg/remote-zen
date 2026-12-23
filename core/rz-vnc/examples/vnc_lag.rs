//! Measures the lag behind the mouse: moves the remote pointer back and forth and
//! times how long until the picture around the new position changes.
//!
//! RZ_PASSWORD=… cargo run --release --example vnc_lag -- <host:port> <username> [--full] [--slow MS] [--moves N] [--gap MS]
//! `--slow MS` makes the receiver take MS ms per rectangle (a slow device or link).
//! `--gap MS` waits MS ms between presses (600): over Wi-Fi a long wait lets the radio
//! doze off, so give two things you compare the same one.

use rz_common::{FrameSink, Socket};
use rz_vnc::{Credentials, VncSession};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Sink {
    fb: Mutex<(u32, u32, Vec<u8>)>,
    slow: Duration,
}
impl FrameSink for Sink {
    fn on_resize(&self, w: u32, h: u32) {
        *self.fb.lock().unwrap() = (w, h, vec![0; (w * h * 4) as usize]);
    }
    fn on_frame(&self, x: u32, y: u32, w: u32, h: u32, px: Vec<u8>) {
        std::thread::sleep(self.slow);
        let mut g = self.fb.lock().unwrap();
        let sw = g.0;
        for r in 0..h {
            let o = (((y + r) * sw + x) * 4) as usize;
            g.2[o..o + (w * 4) as usize].copy_from_slice(&px[(r * w * 4) as usize..((r + 1) * w * 4) as usize]);
        }
    }
    fn on_clipboard(&self, _: String) {}
    fn on_closed(&self, r: Option<String>) {
        eprintln!("closed: {r:?}");
    }
}

fn region(s: &Sink, (x, y, w, h): (u32, u32, u32, u32)) -> Vec<u8> {
    let g = s.fb.lock().unwrap();
    let mut out = Vec::new();
    for r in y..y + h {
        let o = ((r * g.0 + x) * 4) as usize;
        out.extend_from_slice(&g.2[o..o + (w * 4) as usize]);
    }
    out
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let val = |n: &str| args.iter().position(|a| a == n).and_then(|i| args.get(i + 1)).and_then(|v| v.parse::<u64>().ok());
    let slow = Duration::from_millis(val("--slow").unwrap_or(0));
    let moves = val("--moves").unwrap_or(10);
    let gap = Duration::from_millis(val("--gap").unwrap_or(600));
    let sink = Arc::new(Sink { fb: Mutex::new((0, 0, Vec::new())), slow });
    let sock = Socket::connect_tcp(&args[1], Duration::from_secs(10))?;
    let quality = if args.iter().any(|a| a == "--full") { rz_vnc::Quality::Full } else { rz_vnc::Quality::Adaptive };
    let creds = Credentials { username: args[2].clone(), password: std::env::var("RZ_PASSWORD")? };
    let s = VncSession::connect_with(sock, &creds, None, quality, sink.clone())?;
    std::thread::sleep(Duration::from_secs(std::env::var("LAG_WAIT").ok().and_then(|v| v.parse().ok()).unwrap_or(3)));
    let nums = |n: &str| -> Option<Vec<u32>> {
        let i = args.iter().position(|a| a == n)?;
        Some(args.get(i + 1)?.split(',').filter_map(|v| v.parse().ok()).collect())
    };
    let click = nums("--click").unwrap_or(vec![500, 400]);
    let r = nums("--region").unwrap_or(vec![220, 200, 580, 370]);
    let r = (r[0], r[1], r[2], r[3]);
    if std::env::var_os("LAG_NOPREP").is_none() {
        s.pointer(click[0] as u16, click[1] as u16, 0)?;
        std::thread::sleep(Duration::from_millis(100));
        s.pointer(click[0] as u16, click[1] as u16, 1)?;
        std::thread::sleep(Duration::from_millis(100));
        s.pointer(click[0] as u16, click[1] as u16, 0)?;
        std::thread::sleep(Duration::from_millis(800));
        s.key(0x29, None, true)?;
        s.key(0x29, None, false)?;
        std::thread::sleep(Duration::from_millis(1500));
    }
    let mut lags = Vec::new();
    for i in 0..moves {
        let key = if std::env::var_os("LAG_DIGITS").is_some() { (0x1e, Some("1")) } else if i % 2 == 0 { (0x1b, Some("x")) } else { (0x2a, None) };
        let before = region(&sink, r);
        let t0 = Instant::now();
        if std::env::var_os("LAG_SPOTLIGHT").is_some() {
            // Command-Space: Spotlight opens, then closes.
            s.key(0xe3, None, true)?;
            s.key(0x2c, Some(" "), true)?;
            s.key(0x2c, Some(" "), false)?;
            s.key(0xe3, None, false)?;
        } else {
            s.key(key.0, key.1, true)?;
            s.key(key.0, key.1, false)?;
        }
        let lag = loop {
            if region(&sink, r) != before {
                break Some(t0.elapsed());
            }
            if t0.elapsed() > Duration::from_secs(8) {
                break None;
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        println!("key {i}: {:?}", lag.map(|d| d.as_millis()));
        if let Some(l) = lag {
            lags.push(l.as_millis());
        }
        std::thread::sleep(gap);
    }
    lags.sort();
    println!("median {:?} ms, worst {:?} ms", lags.get(lags.len() / 2), lags.last());
    Ok(())
}
