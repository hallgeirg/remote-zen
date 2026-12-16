//! Optional single-companion relay. Bind only the paired hub's Tailscale IPv4.
use rz_sync::{
    Error, Result,
    phone::{self, Relay},
};
use std::{
    net::{IpAddr, TcpListener},
    path::PathBuf,
    time::Duration,
};

fn main() -> Result<()> {
    let home = PathBuf::from(std::env::var_os("HOME").ok_or(Error::Invalid)?);
    let dir = home.join(".local/state/remote-zen/mobile-relay");
    if std::env::args().skip(1).eq(["--init"]) {
        return phone::init_relay(&dir);
    }
    if std::env::args().len() != 1 {
        return Err(Error::Invalid);
    }
    let root = home.join(".local/share/remote-zen/sync-v1");
    let relay = Relay::open(&root, &dir)?;
    let listener = TcpListener::bind(relay.address)?;
    loop {
        let (mut io, peer) = listener.accept()?;
        let IpAddr::V4(ip) = peer.ip() else { continue };
        if ip != relay.phone_ip {
            continue;
        }
        let timeout = Some(Duration::from_secs(8));
        if io.set_read_timeout(timeout).is_err() || io.set_write_timeout(timeout).is_err() {
            continue;
        }
        let _ = io.set_nodelay(true);
        // One paired caller. Never log requests, responses or account information.
        let result = relay.exchange(&mut io, ip);
        let _ = phone::record(&dir, result.as_ref().ok());
    }
}
