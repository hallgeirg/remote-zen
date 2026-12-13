//! Log in to a VNC server (a Mac with your macOS account, or a VNC-password
//! server), save the first full frame to a PNG and count updates for a few seconds.
//!
//! cargo run --release --example vnc_probe -- <host:port> [username] [seconds]
//! The password is read from the terminal (or RZ_PASSWORD if set).
//! `--clip TEXT` sets the server's clipboard; `--no-png` skips the frame file.
//! `--fake` instead of a host starts the built-in test server.

use rz_common::{FrameSink, Socket};
use rz_vnc::{Credentials, VncSession, fake_server::FakeServer};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Stats {
    size: (u32, u32),
    fb: Vec<u8>,
    updates: usize,
    bytes: usize,
    first: Option<Duration>,
    closed: Option<Option<String>>,
}
struct Sink(Mutex<Stats>, Instant);
impl FrameSink for Sink {
    fn on_resize(&self, w: u32, h: u32) {
        let mut s = self.0.lock().unwrap();
        println!("[{:?}] size {w}x{h}", self.1.elapsed());
        s.size = (w, h);
        s.fb = vec![0; (w * h * 4) as usize];
    }
    fn on_frame(&self, x: u32, y: u32, w: u32, h: u32, px: Vec<u8>) {
        let mut s = self.0.lock().unwrap();
        let sw = s.size.0;
        for r in 0..h {
            let o = (((y + r) * sw + x) * 4) as usize;
            s.fb[o..o + (w * 4) as usize].copy_from_slice(&px[(r * w * 4) as usize..((r + 1) * w * 4) as usize]);
        }
        s.updates += 1;
        s.bytes += px.len();
        if s.first.is_none() && w == sw && h == s.size.1 {
            s.first = Some(self.1.elapsed());
        }
    }
    fn on_clipboard(&self, t: String) {
        println!("clipboard from server: {t:?}");
    }
    fn on_closed(&self, r: Option<String>) {
        self.0.lock().unwrap().closed = Some(r);
    }
    fn on_displays(&self, d: Vec<rz_common::RemoteDisplay>, shown: Option<u32>) {
        println!("displays: {d:?}, showing {shown:?}");
    }
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let mut addr = args.get(1).cloned().unwrap_or("127.0.0.1:5900".into());
    let username = args.get(2).filter(|a| a.parse::<u64>().is_err() && !a.starts_with("--")).cloned().unwrap_or_default();
    let seconds: u64 = args.iter().skip(2).find_map(|a| a.parse().ok()).unwrap_or(5);
    let png = !args.iter().any(|a| a == "--no-png");
    let _fake;
    let password = if addr == "--fake" {
        _fake = FakeServer::start(0, 1280, 800, None)?;
        addr = format!("127.0.0.1:{}", _fake.port);
        String::new()
    } else {
        std::env::var("RZ_PASSWORD").or_else(|_| rpassword::prompt_password(format!("password for {addr}: ")))?
    };

    let t0 = Instant::now();
    let sink = Arc::new(Sink(Mutex::new(Stats::default()), t0));
    let sock = Socket::connect_tcp(&addr, Duration::from_secs(10))?;
    // VeNCrypt certificates: pinned silently into a scratch file (RZ_PINS, default ./rz-pins.txt).
    let store = Arc::new(rz_common::TrustStore::open(std::env::var("RZ_PINS").unwrap_or_else(|_| "rz-pins.txt".into()).into()));
    let (host, port) = addr.rsplit_once(':').map(|(h, p)| (h.to_string(), p.parse().unwrap_or(5900))).unwrap_or((addr.clone(), 5900));
    let pin = rz_vnc::TlsPin { host, port, policy: rz_common::NewKeyPolicy::PinSilently, store };
    // --full: every pixel (ZRLE) instead of Apple's adaptive picture on a Mac.
    let quality = if args.iter().any(|a| a == "--full") { rz_vnc::Quality::Full } else { rz_vnc::Quality::Adaptive };
    let s = VncSession::connect_with(sock, &Credentials { username, password }, Some(&pin), quality, sink.clone())?;
    println!(
        "{}: \"{}\" {}x{}, login type {} (offered {:?}), connected in {:?}",
        s.info.version, s.info.name, s.info.width, s.info.height, s.info.security_used, s.info.security_types, t0.elapsed()
    );
    // --clip "text": put text on the server's clipboard right after connecting.
    if let Some(i) = args.iter().position(|a| a == "--clip") {
        let text = args.get(i + 1).cloned().unwrap_or_default();
        std::thread::sleep(Duration::from_millis(500));
        s.set_clipboard(&text)?;
        println!("sent clipboard {text:?}");
    }
    // --display ID: after 3 s show only that display (a Mac's), then all again.
    if let Some(id) = args.iter().position(|a| a == "--display").and_then(|i| args.get(i + 1)).and_then(|v| v.parse().ok()) {
        std::thread::sleep(Duration::from_millis(std::env::var("PROBE_SWITCH_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(3000)));
        println!("[{:?}] showing display {id}", t0.elapsed());
        s.set_display(Some(id))?;
        std::thread::sleep(Duration::from_secs(seconds));
        let (w, h, upd) = { let st = sink.0.lock().unwrap(); (st.size.0, st.size.1, st.updates) };
        if std::env::var_os("PROBE_SAVE_ONE").is_some() {
            let st = sink.0.lock().unwrap();
            let lit = st.fb.chunks(4).filter(|p| p[0] as u32 + p[1] as u32 + p[2] as u32 > 30).count();
            println!("lit pixels on display {id}: {lit} of {}", st.fb.len() / 4);
        }
        println!("[{:?}] now {w}x{h}, {upd} rectangles so far", t0.elapsed());
        s.set_display(None)?;
    }
    std::thread::sleep(Duration::from_secs(seconds));
    let st = sink.0.lock().unwrap();
    println!(
        "first full frame after {:?}; {} rectangles in {seconds}s, {:.1} MB of pixels",
        st.first, st.updates, st.bytes as f64 / 1e6
    );
    if let Some(r) = &st.closed {
        println!("closed: {r:?}");
    }
    if !png {
        return Ok(());
    }
    let f = std::io::BufWriter::new(std::fs::File::create("s1-frame.png")?);
    let mut enc = png::Encoder::new(f, st.size.0, st.size.1);
    enc.set_color(png::ColorType::Rgb);
    let rgb: Vec<u8> = st.fb.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
    enc.write_header()?.write_image_data(&rgb)?;
    println!("saved s1-frame.png");
    Ok(())
}
