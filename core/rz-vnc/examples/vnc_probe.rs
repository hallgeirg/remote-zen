//! Spike S1: log in to a Mac's Screen Sharing with a macOS account (ARD auth),
//! grab one full frame to a PNG, then count incremental updates for a few seconds.
//!
//! cargo run --release --example vnc_probe -- <host:port> <username> [seconds]
//! The password is read from the terminal (or RZ_PASSWORD if set).

use anyhow::Result;
use rz_vnc::{Credentials, Event, login, open};
use std::time::{Duration, Instant};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let addr = args.get(1).map(String::as_str).unwrap_or("127.0.0.1:5900");
    let (s, hs) = open(addr)?;
    println!("server: {}  security types: {:?}", hs.server_version, hs.security_types);

    let Some(username) = args.get(2).cloned() else {
        println!("(no username given: stopping after the handshake)");
        return Ok(());
    };
    let password = match std::env::var("RZ_PASSWORD") {
        Ok(p) => p,
        Err(_) => rpassword::prompt_password(format!("password for {username}: "))?,
    };
    let seconds: u64 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(5);

    let t0 = Instant::now();
    let mut sess = login(s, &hs, &Credentials { username, password })?;
    println!("logged in in {:?}: \"{}\" {}x{}", t0.elapsed(), sess.name, sess.width, sess.height);

    let t1 = Instant::now();
    sess.request_update(false)?;
    loop {
        if let Event::Update { bytes, .. } = sess.next_event()? {
            println!("first full frame: {} MB in {:?}", bytes / 1_000_000, t1.elapsed());
            break;
        }
    }
    sess.save_png("s1-frame.png")?;
    println!("saved s1-frame.png");

    let (mut updates, mut total) = (0usize, 0usize);
    let end = Instant::now() + Duration::from_secs(seconds);
    sess.request_update(true)?;
    while Instant::now() < end {
        match sess.next_event()? {
            Event::Update { bytes, .. } => {
                updates += 1;
                total += bytes;
                sess.request_update(true)?;
            }
            Event::Clipboard(t) => println!("clipboard: {} chars", t.len()),
            _ => {}
        }
    }
    println!(
        "{seconds}s incremental: {updates} updates ({:.1}/s), {:.1} MB/s raw",
        updates as f64 / seconds as f64,
        total as f64 / seconds as f64 / 1e6
    );
    Ok(())
}
