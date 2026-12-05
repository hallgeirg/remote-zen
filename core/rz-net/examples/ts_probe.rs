//! Spike S3: join the tailnet from inside the app (no VPN), list machines,
//! and check which of them answer on SSH (22), RDP (3389) and VNC (5900).
//!
//! cargo run --release --example ts_probe [-- <host:port to read a banner from>]
//! First run prints a sign-in link; the node stays signed in afterwards
//! (state in ~/Library/Application Support/RemoteZen-spike/tailscale).
//! It is created as an ephemeral node: it disappears from the admin console when it goes offline.

use anyhow::{Context, Result};
use rz_net::Node;
use std::io::Read;
use std::os::fd::IntoRawFd;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn main() -> Result<()> {
    let home = std::env::var("HOME")?;
    let dir = format!("{home}/Library/Application Support/RemoteZen-spike/tailscale");
    std::fs::create_dir_all(&dir)?;
    let log = std::fs::File::create(format!("{dir}/tailscale.log"))?;
    println!("state + log: {dir}");

    let node = Node::new(&dir, "remote-zen-spike", true, Some(log.into_raw_fd()))?;
    let t0 = Instant::now();
    node.start()?;

    let mut shown_url = false;
    loop {
        let st = node.status()?;
        let state = st["BackendState"].as_str().unwrap_or("");
        let url = st["AuthURL"].as_str().unwrap_or("");
        if state == "Running" {
            break;
        }
        if !url.is_empty() && !shown_url {
            println!("\nSign in to add this device to your tailnet:\n  {url}\n");
            shown_url = true;
        }
        if t0.elapsed() > Duration::from_secs(600) {
            anyhow::bail!("not signed in after 10 minutes (state: {state})");
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let st = node.status()?;
    println!(
        "on the tailnet in {:.1?} as {} {:?}",
        t0.elapsed(),
        st["Self"]["DNSName"].as_str().unwrap_or("?").trim_end_matches('.'),
        st["TailscaleIPs"]
    );

    let peers = node.peers()?;
    println!("\n{} machines:", peers.len());
    let (tx, rx) = mpsc::channel();
    let node = std::sync::Arc::new(node);
    for p in peers.iter().filter(|p| p.online) {
        for port in [22u16, 3389, 5900] {
            let (tx, node, addr, name) = (tx.clone(), node.clone(), format!("{}:{port}", p.ips[0]), p.name.clone());
            std::thread::spawn(move || {
                let t = Instant::now();
                let ok = node.dial(&addr).is_ok();
                let _ = tx.send((name, port, ok, t.elapsed()));
            });
        }
    }
    drop(tx);
    let mut open: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    while let Ok((name, port, ok, took)) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        if ok {
            let label = match port { 22 => "Terminal (SSH)", 3389 => "Desktop (RDP)", _ => "Desktop (VNC)" };
            open.entry(name).or_default().push(format!("{label} {took:.0?}"));
        }
    }
    for p in &peers {
        let services = open.get(&p.name).map(|v| v.join(", ")).unwrap_or_else(|| "-".into());
        println!(
            "  {} {:<24} {:<8} {:<40} {}",
            if p.online { "●" } else { "○" },
            p.name,
            p.os,
            p.dns,
            if p.online { services } else { "offline".into() }
        );
    }

    if let Some(addr) = std::env::args().nth(1) {
        let mut s = node.dial(&addr).with_context(|| format!("dial {addr}"))?;
        s.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut buf = [0u8; 64];
        let n = s.read(&mut buf)?;
        println!("\nbanner from {addr}: {:?}", String::from_utf8_lossy(&buf[..n]).trim());
    }
    Ok(())
}
