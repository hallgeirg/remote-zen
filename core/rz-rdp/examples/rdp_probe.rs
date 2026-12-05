//! Spike S2: connect to GNOME Remote Desktop (Fedora) over RDP, pin its certificate,
//! capture the screen for a few seconds and save it.
//!
//! cargo run --release --example rdp_probe -- <host> <username> [--port 3389] [--tailnet] [--seconds 5]
//!   --tailnet  host is reached over Tailscale: pin a new certificate without asking.
//! Password: prompted, or RZ_PASSWORD. Pins: ./rz-pins.txt (override with RZ_PINS).
//! Run it twice: the second run must connect with no prompt at all.

use anyhow::{Context, Result};
use rz_rdp::{NewCertPolicy, Options, connect_and_capture};
use std::time::Duration;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().position(|a| a == name);
    let value = |name: &str| flag(name).and_then(|i| args.get(i + 1)).cloned();
    let positional: Vec<&String> = args
        .iter()
        .enumerate()
        .filter(|(i, a)| !a.starts_with("--") && !(*i > 0 && matches!(args[i - 1].as_str(), "--port" | "--seconds")))
        .map(|(_, a)| a)
        .collect();
    let host = positional.first().context("usage: rdp_probe <host> <username> [--port N] [--tailnet] [--seconds N]")?.to_string();
    let username = positional.get(1).context("username required")?.to_string();
    let password = std::env::var("RZ_PASSWORD").or_else(|_| rpassword::prompt_password(format!("password for {username}@{host}: ")))?;

    let o = Options {
        host: host.clone(),
        port: value("--port").map(|p| p.parse()).transpose()?.unwrap_or(3389),
        username,
        password,
        domain: None,
        width: 1920,
        height: 1080,
        policy: if flag("--tailnet").is_some() { NewCertPolicy::PinSilently } else { NewCertPolicy::Ask },
        trust_store: std::env::var("RZ_PINS").unwrap_or_else(|_| "rz-pins.txt".into()).into(),
    };
    let secs = value("--seconds").map(|s| s.parse()).transpose()?.unwrap_or(5);
    let r = connect_and_capture(o, Duration::from_secs(secs))?;
    println!("certificate: {:?}", r.trust);
    println!("connected (TLS + NLA) in {:?}; desktop {}x{}", r.connect_time, r.desktop.0, r.desktop.1);
    println!("{} PDUs, {:.1} MB received in up to {secs}s", r.pdus, r.bytes as f64 / 1e6);
    let img: image::RgbaImage =
        image::ImageBuffer::from_raw(u32::from(r.image.width()), u32::from(r.image.height()), r.image.data().to_vec())
            .context("bad image")?;
    img.save("s2-frame.png")?;
    println!("saved s2-frame.png");
    Ok(())
}
