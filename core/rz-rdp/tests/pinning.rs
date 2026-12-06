//! The trust model without a real RDP server: a local TLS server with a
//! self-signed certificate, like the one GNOME Remote Desktop generates.

use rz_common::{NewKeyPolicy as NewCertPolicy, TrustError, TrustOutcome, TrustStore};
use rz_rdp::pinned_tls_config;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use tokio_rustls::rustls;

struct ServerCert {
    cert: CertificateDer<'static>,
    key: Vec<u8>,
}

fn new_cert() -> ServerCert {
    let k = rcgen::generate_simple_self_signed(vec!["fedora".into()]).unwrap();
    ServerCert { cert: k.cert.der().clone(), key: k.key_pair.serialize_der() }
}

/// Starts a one-shot TLS server presenting `c`; returns its port.
fn serve(c: &ServerCert) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![c.cert.clone()], PrivateKeyDer::try_from(c.key.clone()).unwrap())
        .unwrap();
    std::thread::spawn(move || {
        let (tcp, _) = l.accept().unwrap();
        let mut s = rustls::StreamOwned::new(rustls::ServerConnection::new(Arc::new(cfg)).unwrap(), tcp);
        let _ = s.read(&mut [0u8; 1]);
    });
    port
}

fn handshake(port: u16, policy: NewCertPolicy, pins: &std::path::Path) -> Result<TrustOutcome, String> {
    let store = Arc::new(TrustStore::open(pins.to_path_buf()));
    let (cfg, slot) = pinned_tls_config("rdp:fedora:3389".into(), policy, store);
    let tcp = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    let sn = rustls::pki_types::ServerName::try_from("fedora").unwrap();
    let mut s = rustls::StreamOwned::new(rustls::ClientConnection::new(Arc::new(cfg), sn).unwrap(), tcp);
    let _ = s.write_all(b"x").and_then(|_| s.flush());
    match slot.lock().unwrap().take().expect("verifier ran") {
        Ok(t) => Ok(t),
        Err(e @ TrustError::Changed { .. }) => Err(format!("changed: {e}")),
        Err(e) => Err(e.to_string()),
    }
}

#[test]
fn pins_silently_over_tailnet_then_matches_then_rejects_a_changed_cert() {
    let pins = std::env::temp_dir().join(format!("rz-pins-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&pins);
    let grd = new_cert();

    // 1st connection over the tailnet: no prompt, certificate pinned.
    assert_eq!(handshake(serve(&grd), NewCertPolicy::PinSilently, &pins), Ok(TrustOutcome::NewlyPinned));

    // 2nd connection, same certificate, even under the "ask" policy: matched, no prompt.
    assert_eq!(handshake(serve(&grd), NewCertPolicy::AskFirst, &pins), Ok(TrustOutcome::Matched));

    // 3rd connection, the server now presents a different certificate: hard failure.
    let err = handshake(serve(&new_cert()), NewCertPolicy::PinSilently, &pins).unwrap_err();
    assert!(err.contains("changed"), "{err}");

    let _ = std::fs::remove_file(&pins);
}
