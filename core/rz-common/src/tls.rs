//! TLS whose only trust anchor is the pin store (self-signed certificates, as
//! RDP and VNC servers use): the first certificate is pinned, a changed one refused.

use crate::{NewKeyPolicy, TrustError, TrustOutcome, TrustStore, fingerprint};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use std::sync::{Arc, Mutex};

pub use rustls;

/// What the certificate check decided, read after the handshake.
pub type TrustSlot = Arc<Mutex<Option<Result<TrustOutcome, TrustError>>>>;

#[derive(Debug)]
struct PinningVerifier {
    endpoint: String,
    policy: NewKeyPolicy,
    store: Arc<TrustStore>,
    slot: TrustSlot,
    algs: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinningVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let r = self.store.check(&self.endpoint, &fingerprint(end_entity), self.policy);
        let ok = r.is_ok();
        let msg = r.as_ref().err().map(|e| e.to_string());
        *self.slot.lock().unwrap() = Some(r);
        if ok { Ok(ServerCertVerified::assertion()) } else { Err(rustls::Error::General(msg.unwrap_or_default())) }
    }
    // Pinning replaces the CA chain, not the proof that the server holds the key.
    fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.algs)
    }
    fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.algs)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

/// TLS client config whose only trust anchor is the pin store. `endpoint` is the
/// trust-store key (e.g. `rdp:host:port`).
pub fn pinned_tls_config(endpoint: String, policy: NewKeyPolicy, store: Arc<TrustStore>) -> (rustls::ClientConfig, TrustSlot) {
    let slot: TrustSlot = Arc::new(Mutex::new(None));
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    let verifier = PinningVerifier { endpoint, policy, store, slot: slot.clone(), algs: provider.signature_verification_algorithms };
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .expect("default TLS versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    (cfg, slot)
}
