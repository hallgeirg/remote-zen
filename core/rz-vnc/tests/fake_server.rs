//! Full client ↔ test-server round trip: login (none and VNC password), ZRLE +
//! CopyRect frames, pointer, keys, clipboard both ways.

use rz_common::{FrameSink, Socket};
use rz_vnc::fake_server::{Event, FakeServer, zrle_encode};
use rz_vnc::{Credentials, VncError, VncSession};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Got {
    size: (u32, u32),
    frames: usize,
    full: Option<Vec<u8>>,
    clipboard: Vec<String>,
}
struct Sink(Mutex<Got>);
impl FrameSink for Sink {
    fn on_resize(&self, w: u32, h: u32) {
        self.0.lock().unwrap().size = (w, h);
    }
    fn on_frame(&self, _x: u32, _y: u32, w: u32, h: u32, px: Vec<u8>) {
        let mut g = self.0.lock().unwrap();
        g.frames += 1;
        if (w, h) == g.size && g.full.is_none() {
            g.full = Some(px);
        }
    }
    fn on_clipboard(&self, t: String) {
        self.0.lock().unwrap().clipboard.push(t);
    }
    fn on_closed(&self, _: Option<String>) {}
}

fn wait(mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !f() {
        assert!(Instant::now() < end, "timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn sock(port: u16) -> Socket {
    Socket::connect_tcp(&format!("127.0.0.1:{port}"), Duration::from_secs(2)).unwrap()
}

#[test]
fn frames_and_input_round_trip() {
    let srv = FakeServer::start(0, 300, 200, None).unwrap(); // not a multiple of 64: partial tiles
    let sink = Arc::new(Sink(Mutex::new(Got::default())));
    let s = VncSession::connect(sock(srv.port), &Credentials::default(), sink.clone()).unwrap();
    assert_eq!((s.info.width, s.info.height), (300, 200));
    wait(|| sink.0.lock().unwrap().frames >= 6); // first frame + incremental ones (ZRLE + CopyRect)

    // The decoded first frame equals what the server drew: re-encode-free check
    // against the server's own pixel function via a known pixel: the dark top band.
    let g = sink.0.lock().unwrap();
    let full = g.full.as_ref().unwrap();
    assert_eq!(&full[0..4], &[80, 40, 20, 255]);
    drop(g);

    s.pointer(10, 20, rz_common::buttons::LEFT).unwrap();
    s.key(0x04, Some("å"), true).unwrap(); // the "a" key typing å on a Norwegian layout
    s.key(0x04, None, false).unwrap(); // up must repeat the same keysym
    s.key(0x28, Some("\r"), true).unwrap(); // Enter: non-printing → Return keysym
    s.set_clipboard("hello").unwrap();
    wait(|| srv.events.lock().unwrap().len() >= 4);
    wait(|| !sink.0.lock().unwrap().clipboard.is_empty());
    let ev = srv.events.lock().unwrap().clone();
    assert_eq!(ev[0], Event::Pointer { x: 10, y: 20, buttons: 1 });
    assert_eq!(ev[1], Event::Key { keysym: 0xe5, down: true });
    assert_eq!(ev[2], Event::Key { keysym: 0xe5, down: false });
    assert_eq!(ev[3], Event::Key { keysym: 0xff0d, down: true });
    assert!(ev.contains(&Event::Clipboard("hello".into())));
    assert_eq!(sink.0.lock().unwrap().clipboard[0], "echo: hello");
}

#[test]
fn vnc_password_login() {
    let srv = FakeServer::start(0, 64, 64, Some("s3cret".into())).unwrap();
    let sink = Arc::new(Sink(Mutex::new(Got::default())));
    let bad = Credentials { username: String::new(), password: "nope".into() };
    match VncSession::connect(sock(srv.port), &bad, sink.clone()) {
        Err(VncError::AuthFailed(m)) => assert!(m.contains("wrong password"), "{m}"),
        Err(e) => panic!("expected AuthFailed, got {e}"),
        Ok(_) => panic!("wrong password was accepted"),
    }
    let good = Credentials { username: String::new(), password: "s3cret".into() };
    let s = VncSession::connect(sock(srv.port), &good, sink.clone()).unwrap();
    assert_eq!(s.info.security_used, rz_vnc::SEC_VNC);
    wait(|| sink.0.lock().unwrap().full.is_some());
}

/// Encoder → decoder for every tile type, on random-ish content, through one
/// shared zlib stream as on a real connection.
#[test]
fn zrle_tile_types_round_trip() {
    use flate2::{Compress, Compression};
    let (w, h) = (130, 70);
    let pictures: Vec<Vec<u8>> = vec![
        [7u8, 7, 7, 255].repeat(w * h),                                                                  // solid
        (0..w * h).flat_map(|i| if i % 3 == 0 { [1, 2, 3, 255] } else { [9, 8, 7, 255] }).collect(), // 2 colours
        (0..w * h).flat_map(|i| { let c = ((i / 7) % 40) as u8; [c, c, c, 255] }).collect(),    // palette RLE
        (0..w * h).flat_map(|i| { let c = (i % 251) as u8; [c, c.wrapping_mul(3), 5, 255] }).collect(), // raw
        (0..w * h).flat_map(|i| { let c = ((i / 5) % 200) as u8; [c, 255 - c, c / 2, 255] }).collect(), // plain RLE
    ];
    let mut z = Compress::new(Compression::default(), true);
    let mut d = rz_vnc::zrle::Decoder::new();
    for (n, pic) in pictures.iter().enumerate() {
        let data = zrle_encode(&mut z, pic, w, h);
        let mut out = Vec::new();
        d.decode(&data, w, h, &mut out).unwrap();
        assert!(out == *pic, "picture {n} differs after decoding");
    }
}
