//! The core's local VNC test screen, for trying the Linux app without a real machine.
//! Listens on 127.0.0.1 only, on a port the system picks, prints it, and quits after
//! the given number of seconds (default 60). Not part of the app.
//!
//!   cargo run --release --example test_screen -- 120
//!   remote-zen --connect 127.0.0.1:<port>

fn main() {
    let secs: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(60);
    let server = rz_vnc::fake_server::FakeServer::start(0, 1024, 640, None).expect("start test screen");
    println!("PORT {}", server.port);
    use std::io::Write;
    std::io::stdout().flush().ok();
    std::thread::sleep(std::time::Duration::from_secs(secs));
}
