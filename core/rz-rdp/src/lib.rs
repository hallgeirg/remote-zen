//! Spike S2: RDP client on IronRDP with Remote Zen's certificate trust model
//! (pin on first use, silently when the path is already authenticated by Tailscale).
//! Adapted from IronRDP's blocking `screenshot` example (MIT/Apache-2.0).

use anyhow::{Context, Result, bail};
use ironrdp::connector::{self, ConnectionResult, Credentials};
use ironrdp::pdu::gcc::KeyboardType;
use ironrdp::pdu::rdp::capability_sets::MajorPlatformType;
use ironrdp::pdu::rdp::client_info::{PerformanceFlags, TimezoneInfo};
use ironrdp::session::image::DecodedImage;
use ironrdp::session::{ActiveStageBuilder, ActiveStageOutput};
use sha2::{Digest, Sha256};
use sspi::network_client::reqwest_network_client::ReqwestNetworkClient;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_rustls::rustls;

// ---------------------------------------------------------------- trust store

/// What to do with a certificate we have never seen for this host.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NewCertPolicy {
    /// The network path already proves the peer's identity (Tailscale/WireGuard):
    /// pin silently.
    PinSilently,
    /// Show the fingerprint once and ask; the answer is remembered (and, in the
    /// real app, synced to every device).
    Ask,
}

#[derive(Debug, PartialEq)]
pub enum TrustOutcome {
    Matched,
    NewlyPinned,
}

/// host -> SHA-256 of the server's leaf certificate. Plain text file, one pin per line.
pub struct TrustStore {
    path: PathBuf,
    pins: BTreeMap<String, String>,
}

impl TrustStore {
    pub fn load(path: PathBuf) -> Result<Self> {
        let mut pins = BTreeMap::new();
        if let Ok(text) = std::fs::read_to_string(&path) {
            for line in text.lines() {
                if let Some((h, fp)) = line.split_once(' ') {
                    pins.insert(h.to_string(), fp.to_string());
                }
            }
        }
        Ok(Self { path, pins })
    }
    fn save(&self) -> Result<()> {
        let body: String = self.pins.iter().map(|(h, fp)| format!("{h} {fp}\n")).collect();
        std::fs::write(&self.path, body)?;
        Ok(())
    }
}

pub fn fingerprint(der: &[u8]) -> String {
    Sha256::digest(der).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

#[derive(Debug)]
struct PinningVerifier {
    host: String,
    policy: NewCertPolicy,
    store: Arc<Mutex<TrustStore>>,
    outcome: Arc<Mutex<Option<TrustOutcome>>>,
    algs: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl std::fmt::Debug for TrustStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TrustStore({} pins)", self.pins.len())
    }
}

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

impl ServerCertVerifier for PinningVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let fp = fingerprint(end_entity);
        let mut store = self.store.lock().unwrap();
        let outcome = match store.pins.get(&self.host) {
            Some(pinned) if *pinned == fp => TrustOutcome::Matched,
            Some(pinned) => {
                return Err(rustls::Error::General(format!(
                    "certificate for {} changed!\n  pinned: {pinned}\n  now:    {fp}",
                    self.host
                )));
            }
            None => {
                if self.policy == NewCertPolicy::Ask {
                    eprintln!("First connection to {}.\n  SHA-256 {fp}", self.host);
                    eprint!("Trust this certificate from now on? [y/N] ");
                    let mut a = String::new();
                    std::io::stdin().read_line(&mut a).ok();
                    if !a.trim().eq_ignore_ascii_case("y") {
                        return Err(rustls::Error::General("certificate not trusted".into()));
                    }
                }
                store.pins.insert(self.host.clone(), fp);
                store.save().map_err(|e| rustls::Error::General(e.to_string()))?;
                TrustOutcome::NewlyPinned
            }
        };
        *self.outcome.lock().unwrap() = Some(outcome);
        Ok(ServerCertVerified::assertion())
    }

    // Signatures are still checked properly: pinning replaces the CA chain, not the
    // proof that the server holds the pinned key.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

type Outcome = Arc<Mutex<Option<TrustOutcome>>>;

/// TLS client config whose only trust anchor is the pin store.
pub fn pinned_tls_config(host_key: String, policy: NewCertPolicy, store: PathBuf) -> Result<(rustls::ClientConfig, Outcome)> {
    let outcome: Outcome = Arc::new(Mutex::new(None));
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    let verifier = PinningVerifier {
        host: host_key,
        policy,
        store: Arc::new(Mutex::new(TrustStore::load(store)?)),
        outcome: outcome.clone(),
        algs: provider.signature_verification_algorithms,
    };
    let mut cfg = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    cfg.resumption = rustls::client::Resumption::disabled(); // CredSSP forbids resumption
    Ok((cfg, outcome))
}

// ---------------------------------------------------------------- connection

pub struct Options {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub domain: Option<String>,
    pub width: u16,
    pub height: u16,
    pub policy: NewCertPolicy,
    pub trust_store: PathBuf,
}

pub struct Report {
    pub trust: TrustOutcome,
    pub connect_time: Duration,
    pub desktop: (u16, u16),
    pub pdus: usize,
    pub bytes: usize,
    pub image: DecodedImage,
}

type Upgraded = ironrdp_blocking::Framed<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>;

pub fn connect_and_capture(o: Options, capture_for: Duration) -> Result<Report> {
    let t0 = Instant::now();
    let addr = (o.host.as_str(), o.port).to_socket_addrs()?.next().context("address not found")?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(10)).context("TCP connect")?;
    tcp.set_read_timeout(Some(Duration::from_secs(3)))?;
    let client_addr = tcp.local_addr()?;

    let mut framed = ironrdp_blocking::Framed::new(tcp);
    let mut connector = connector::ClientConnector::new(config(&o), client_addr);
    let should_upgrade = ironrdp_blocking::connect_begin(&mut framed, &mut connector).context("begin connection")?;
    let tcp = framed.into_inner_no_leftover();

    let (tls_cfg, outcome) = pinned_tls_config(format!("{}:{}", o.host, o.port), o.policy, o.trust_store.clone())?;
    let sn = ServerName::try_from(o.host.clone())?;
    let mut tls = rustls::StreamOwned::new(rustls::ClientConnection::new(Arc::new(tls_cfg), sn)?, tcp);
    tls.flush().context("TLS handshake")?;
    let cert = tls.conn.peer_certificates().and_then(|c| c.first()).context("no peer certificate")?;
    let server_public_key = server_public_key(cert)?;

    let upgraded = ironrdp_blocking::mark_as_upgraded(should_upgrade, &mut connector);
    let mut framed: Upgraded = ironrdp_blocking::Framed::new(tls);
    let res = ironrdp_blocking::connect_finalize(
        upgraded,
        connector,
        &mut framed,
        &mut ReqwestNetworkClient,
        o.host.clone().into(),
        server_public_key,
        None,
    )
    .context("finalize connection (CredSSP/NLA)")?;
    let connect_time = t0.elapsed();
    let trust = outcome.lock().unwrap().take().context("certificate was never checked")?;

    let desktop = (res.desktop_size.width, res.desktop_size.height);
    let mut image = DecodedImage::new(ironrdp::graphics::image_processing::PixelFormat::RgbA32, desktop.0, desktop.1);
    let (pdus, bytes) = active_stage(res, &mut framed, &mut image, capture_for)?;
    Ok(Report { trust, connect_time, desktop, pdus, bytes, image })
}

fn active_stage(
    res: ConnectionResult,
    framed: &mut Upgraded,
    image: &mut DecodedImage,
    capture_for: Duration,
) -> Result<(usize, usize)> {
    let mut stage = ActiveStageBuilder {
        static_channels: res.static_channels,
        user_channel_id: res.user_channel_id,
        io_channel_id: res.io_channel_id,
        message_channel_id: res.message_channel_id,
        share_id: res.share_id,
        compression_type: res.compression_type,
        enable_server_pointer: res.enable_server_pointer,
        pointer_software_rendering: res.pointer_software_rendering,
    }
    .build();
    let end = Instant::now() + capture_for;
    let (mut pdus, mut bytes) = (0, 0);
    while Instant::now() < end {
        let (action, payload) = match framed.read_pdu() {
            Ok(x) => x,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => break,
            Err(e) => return Err(anyhow::Error::new(e).context("read PDU")),
        };
        pdus += 1;
        bytes += payload.len();
        for out in stage.process(image, action, &payload)? {
            match out {
                ActiveStageOutput::ResponseFrame(f) => framed.write_all(&f)?,
                ActiveStageOutput::Terminate(reason) => bail!("server ended the session: {reason:?}"),
                _ => {}
            }
        }
    }
    Ok((pdus, bytes))
}

fn server_public_key(cert: &[u8]) -> Result<Vec<u8>> {
    use x509_cert::der::Decode as _;
    let cert = x509_cert::Certificate::from_der(cert)?;
    Ok(cert
        .tbs_certificate
        .subject_public_key_info
        .subject_public_key
        .as_bytes()
        .context("public key BIT STRING not aligned")?
        .to_owned())
}

fn config(o: &Options) -> connector::Config {
    connector::Config {
        credentials: Credentials::UsernamePassword { username: o.username.clone(), password: o.password.clone() },
        domain: o.domain.clone(),
        enable_tls: false,
        enable_credssp: true,
        keyboard_type: KeyboardType::IbmEnhanced,
        keyboard_subtype: 0,
        keyboard_layout: 0,
        keyboard_functional_keys_count: 12,
        ime_file_name: String::new(),
        dig_product_id: String::new(),
        desktop_size: connector::DesktopSize { width: o.width, height: o.height },
        bitmap: None,
        client_build: 0,
        client_name: "remote-zen".to_owned(),
        client_dir: "C:\\Windows\\System32\\mstscax.dll".to_owned(),
        #[cfg(target_os = "macos")]
        platform: MajorPlatformType::MACINTOSH,
        #[cfg(target_os = "ios")]
        platform: MajorPlatformType::IOS,
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        platform: MajorPlatformType::UNIX,
        enable_server_pointer: false,
        request_data: None,
        autologon: false,
        enable_audio_playback: false,
        compression_type: None,
        pointer_software_rendering: true,
        multitransport_flags: None,
        performance_flags: PerformanceFlags::default(),
        desktop_scale_factor: 0,
        hardware_id: None,
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        alternate_shell: String::new(),
        work_dir: String::new(),
    }
}
