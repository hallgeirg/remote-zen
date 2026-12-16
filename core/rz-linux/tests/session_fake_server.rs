//! The Linux app's session layer against the core's local test screen
//! (`rz_vnc::fake_server`, 127.0.0.1 only, a port picked by the system).
//! Pixel values: frame 0 of a 300x200 test screen, as `fake_server::paint` draws it.

use rz_common::TrustStore;
use rz_linux::session::{self, ConnectError, Endpoint};
use rz_vnc::fake_server::{Event, FakeServer};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

fn temp_store(tag: &str) -> Arc<TrustStore> {
    let dir = std::env::temp_dir().join(format!("rz-linux-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Arc::new(TrustStore::open(dir.join("trust.txt")))
}

fn endpoint(server: &FakeServer) -> Endpoint {
    Endpoint::parse(&format!("127.0.0.1:{}", server.port)).unwrap()
}

fn repaint_counter() -> (session::Repaint, Arc<AtomicUsize>) {
    let n = Arc::new(AtomicUsize::new(0));
    let m = n.clone();
    (Arc::new(move || { m.fetch_add(1, Ordering::SeqCst); }), n)
}

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ok() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn rgba_at(rgba: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
    let i = (y * width + x) * 4;
    [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
}

#[test]
fn connects_without_password_and_shows_the_test_screen() {
    let server = FakeServer::start(0, 300, 200, None).unwrap();
    let (repaint, repaints) = repaint_counter();
    let c = session::connect(&endpoint(&server), "", "", temp_store("plain"), repaint).unwrap();
    assert_eq!((c.session.info.width, c.session.info.height), (300, 200));
    assert_eq!(c.server_name(), "Remote Zen test screen");
    assert_eq!(c.session.info.password_method, None);
    assert!(c.security().contains("not encrypted"), "{}", c.security());
    wait_for("first frame", || c.screen.lock().unwrap().frames >= 1);
    let s = c.screen.lock().unwrap();
    assert_eq!((s.width, s.height), (300, 200));
    // Frame 0, converted from the server's BGRX to RGBA: (B,G,R) (80,40,20) -> (20,40,80).
    // Only frame 0 is fixed (the box moves), so look before more frames can land... the
    // bands and the checker never move, so check those, plus the alpha.
    assert_eq!(rgba_at(&s.rgba, 300, 0, 0), [20, 40, 80, 255]);
    assert_eq!(rgba_at(&s.rgba, 300, 200, 100), [30, 30, 30, 255]);
    let colours: std::collections::HashSet<[u8; 4]> = s.rgba.chunks_exact(4).map(|p| [p[0], p[1], p[2], p[3]]).collect();
    assert!(colours.len() >= 6, "too few colours for the test screen: {}", colours.len());
    assert!(s.rgba.chunks_exact(4).all(|p| p[3] == 255), "every pixel opaque");
    drop(s);
    assert!(repaints.load(Ordering::SeqCst) >= 2, "the UI was asked to repaint");
    c.disconnect();
}

#[test]
fn wrong_password_is_a_login_error_and_right_one_connects() {
    let server = FakeServer::start(0, 300, 200, Some("s3cret".into())).unwrap();
    let (repaint, _) = repaint_counter();
    let err = session::connect(&endpoint(&server), "", "nope", temp_store("pw-wrong"), repaint.clone()).err().expect("must fail");
    match &err {
        ConnectError::Login(m) => assert!(m.contains("wrong password"), "{m}"),
        other => panic!("expected a login error, got {other:?}"),
    }
    assert!(err.to_string().starts_with("Login failed"));
    let c = session::connect(&endpoint(&server), "", "s3cret", temp_store("pw-right"), repaint).unwrap();
    assert_eq!(c.session.info.password_method, Some(rz_vnc::PasswordMethod::Vnc));
    assert!(c.security().starts_with("VNC password"), "{}", c.security());
    wait_for("first frame", || c.screen.lock().unwrap().frames >= 1);
    c.disconnect();
}

#[test]
fn pointer_and_keys_reach_the_server() {
    let server = FakeServer::start(0, 300, 200, None).unwrap();
    let (repaint, _) = repaint_counter();
    let c = session::connect(&endpoint(&server), "", "", temp_store("input"), repaint).unwrap();
    wait_for("first frame", || c.screen.lock().unwrap().frames >= 1);
    c.session.pointer(10, 20, 1).unwrap();
    c.session.key(0x04, Some("a"), true).unwrap();
    c.session.key(0x04, None, false).unwrap();
    c.session.key(0x28, None, true).unwrap();
    c.session.key(0x28, None, false).unwrap();
    wait_for("5 events", || server.events.lock().unwrap().len() >= 5);
    let ev = server.events.lock().unwrap().clone();
    assert_eq!(
        &ev[..5],
        &[
            Event::Pointer { x: 10, y: 20, buttons: 1 },
            Event::Key { keysym: 0x61, down: true },
            Event::Key { keysym: 0x61, down: false },
            Event::Key { keysym: 0xff0d, down: true },
            Event::Key { keysym: 0xff0d, down: false },
        ]
    );
    // The test screen draws its marker where the pointer is: the round trip shows up in the picture.
    wait_for("marker at the pointer", || {
        let s = c.screen.lock().unwrap();
        rgba_at(&s.rgba, 300, 10, 20) == [255, 255, 255, 255]
    });
    c.disconnect();
}

#[test]
fn disconnect_ends_the_session_once() {
    let server = FakeServer::start(0, 300, 200, None).unwrap();
    let (repaint, _) = repaint_counter();
    let c = session::connect(&endpoint(&server), "", "", temp_store("close"), repaint).unwrap();
    wait_for("first frame", || c.screen.lock().unwrap().frames >= 1);
    c.disconnect();
    wait_for("closed", || c.screen.lock().unwrap().closed.is_some());
    let reason = c.screen.lock().unwrap().closed.clone().unwrap();
    // A clean close is None; a close in the middle of a picture reads as a connection error.
    assert!(reason.as_deref().is_none_or(|r| r.starts_with("connection")), "{reason:?}");
}

#[test]
fn nothing_listening_is_a_plain_error() {
    // Bind and drop: the port is free again, so the connect is refused locally.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let (repaint, _) = repaint_counter();
    let err = session::connect(&Endpoint::parse(&format!("127.0.0.1:{port}")).unwrap(), "", "", temp_store("refused"), repaint).err().unwrap();
    assert!(matches!(err, ConnectError::Other(ref m) if m.starts_with("Could not reach")), "{err:?}");
}

#[test]
fn trust_store_asks_first_and_refuses_a_changed_certificate() {
    use rz_common::{NewKeyPolicy, TrustError, TrustOutcome};
    let store = temp_store("trust");
    let key = Endpoint::parse("Pi.Local:5900").unwrap().trust_key();
    assert_eq!(key, "vnc:pi.local:5900");
    match store.check(&key, "AA", NewKeyPolicy::AskFirst) {
        Err(TrustError::Unknown { fingerprint, .. }) => assert_eq!(fingerprint, "AA"),
        other => panic!("AskFirst must ask: {other:?}"),
    }
    session::trust(&store, &key, "AA").unwrap();
    assert_eq!(store.check(&key, "AA", NewKeyPolicy::AskFirst).unwrap(), TrustOutcome::Matched);
    let e: ConnectError = rz_vnc::VncError::from(store.check(&key, "BB", NewKeyPolicy::AskFirst).unwrap_err()).into();
    assert!(matches!(e, ConnectError::Changed { ref pinned, ref presented, .. } if pinned == "AA" && presented == "BB"), "{e:?}");
}

#[test]
fn cancelling_and_timing_out_close_a_stalled_handshake() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    for timeout in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let target = Endpoint::parse(&listener.local_addr().unwrap().to_string()).unwrap();
        let pending = session::Pending::start(target, String::new(), String::new(), temp_store("cancel"), Arc::new(|| {})).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        peer.write_all(b"RFB 003.008\n").unwrap();
        let mut reply = [0; 12];
        peer.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"RFB 003.008\n");
        assert!(pending.poll(Instant::now()).is_none());
        if timeout {
            let result = pending.poll(Instant::now() + Duration::from_secs(21));
            assert!(matches!(result, Some(Err(ConnectError::Other(m))) if m.contains("20 seconds")));
        }
        drop(pending);
        assert_eq!(peer.read(&mut reply).unwrap(), 0);
    }
}
