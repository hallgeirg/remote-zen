//! Desktop control over RDP (target: GNOME Remote Desktop on Fedora), on IronRDP.
//!
//! - TLS certificates are checked against the shared trust store: pinned silently
//!   when the path is Tailscale, otherwise shown once for the person to accept.
//! - NLA (CredSSP/NTLM) login.
//! - Pictures arrive through the graphics pipeline (RDPGFX: RFX Progressive,
//!   ClearCodec, planar…) or the classic fast-path bitmaps; both end up as BGRA
//!   rectangles in a `FrameSink`.
//! - Mouse, keyboard (scancodes from HID usages, Unicode for the rest), resize.

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod vt;

use ironrdp_blocking::Framed;
use ironrdp_connector::sspi::NetworkRequest;
use ironrdp_connector::sspi::network_client::NetworkClient;
use ironrdp_connector::{ClientConnector, ConnectionOutcome, ConnectionResult, Credentials, DesktopSize, ServerName};
use ironrdp_displaycontrol::client::DisplayControlClient;
use ironrdp_dvc::DrdynvcClient;
use ironrdp_egfx::client::{GraphicsPipelineClient, GraphicsPipelineHandler};
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_input::{Database, MouseButton, MousePosition, Operation, Scancode, WheelRotations};
use ironrdp_pdu::gcc::KeyboardType;
use ironrdp_pdu::rdp::capability_sets::MajorPlatformType;
use ironrdp_pdu::rdp::client_info::{PerformanceFlags, TimezoneInfo};
use ironrdp_session::image::DecodedImage;
use ironrdp_session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput};
use rz_common::keymap::hid_to_scancode;
use rz_common::{FrameSink, NewKeyPolicy, Socket, TrustError, TrustOutcome, TrustStore, buttons, fingerprint};
use std::io::Write as _;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_rustls::rustls;

// ---------------------------------------------------------------- errors

#[derive(Debug, thiserror::Error)]
pub enum RdpError {
    #[error(transparent)]
    Trust(#[from] TrustError),
    #[error("login failed: {0}")]
    AuthFailed(String),
    #[error("connection: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

// ---------------------------------------------------------------- TLS pinning

type TrustSlot = Arc<Mutex<Option<Result<TrustOutcome, TrustError>>>>;

#[derive(Debug)]
struct PinningVerifier {
    endpoint: String,
    policy: NewKeyPolicy,
    store: Arc<TrustStore>,
    slot: TrustSlot,
    algs: rustls::crypto::WebPkiSupportedAlgorithms,
}

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName as TlsName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

impl ServerCertVerifier for PinningVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &TlsName<'_>,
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
/// trust-store key (`rdp:host:port`).
pub fn pinned_tls_config(endpoint: String, policy: NewKeyPolicy, store: Arc<TrustStore>) -> (rustls::ClientConfig, TrustSlot) {
    let slot: TrustSlot = Arc::new(Mutex::new(None));
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    let verifier = PinningVerifier { endpoint, policy, store, slot: slot.clone(), algs: provider.signature_verification_algorithms };
    let mut cfg = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .expect("default TLS versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    cfg.resumption = rustls::client::Resumption::disabled(); // CredSSP forbids resumption
    (cfg, slot)
}

// ---------------------------------------------------------------- session

pub struct RdpOptions {
    /// Name used for TLS and NLA (the host name the person typed or the MagicDNS name).
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub domain: Option<String>,
    pub width: u16,
    pub height: u16,
    pub policy: NewKeyPolicy,
}

enum Input {
    Pointer(u16, u16, u8),
    Key(u16, Option<String>, bool),
    Text(String),
    Resize(u32, u32),
    Close,
}

pub struct RdpSession {
    tx: Mutex<mpsc::Sender<Input>>,
    pub trust: TrustOutcome,
    pub desktop: (u16, u16),
}

impl RdpSession {
    pub fn pointer(&self, x: u16, y: u16, buttons: u8) {
        let _ = self.tx.lock().unwrap().send(Input::Pointer(x, y, buttons));
    }
    pub fn key(&self, hid_usage: u16, text: Option<String>, down: bool) {
        let _ = self.tx.lock().unwrap().send(Input::Key(hid_usage, text, down));
    }
    pub fn type_text(&self, text: String) {
        let _ = self.tx.lock().unwrap().send(Input::Text(text));
    }
    /// Ask the server to change the desktop size (needs its display-control channel).
    pub fn resize(&self, w: u32, h: u32) {
        let _ = self.tx.lock().unwrap().send(Input::Resize(w, h));
    }
    pub fn close(&self) {
        let _ = self.tx.lock().unwrap().send(Input::Close);
    }
}

impl Drop for RdpSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// Kerberos would need to reach a KDC; GNOME Remote Desktop uses NTLM, so refuse.
struct NoNetwork;
impl NetworkClient for NoNetwork {
    fn send(&self, _: &NetworkRequest) -> ironrdp_connector::sspi::Result<Vec<u8>> {
        Err(ironrdp_connector::sspi::Error::new(
            ironrdp_connector::sspi::ErrorKind::UnsupportedFunction,
            "Kerberos is not supported",
        ))
    }
}

/// Graphics-pipeline settings. On Apple devices pictures come as H.264 4:2:0
/// (AVC420), decoded by VideoToolbox in hardware: far less data and decoding time
/// than RemoteFX. AVC444 (RZ_AVC444=1) is sharper for coloured text but needs two
/// hardware decodes per picture (~10 ms each), which halves the frame rate at 4K.
/// Elsewhere (or with RZ_NO_H264=1) there is no H.264 decoder, and IronRDP then
/// drops every capability set that allows H.264, which leaves only V8: GNOME's
/// updates on that path partly never reach the picture (black areas). Offering
/// the V10 sets with H.264 switched off makes GNOME use RemoteFX instead, which
/// IronRDP decodes in full.
struct GfxCaps {
    avc: bool,
}
impl GraphicsPipelineHandler for GfxCaps {
    fn capabilities(&self) -> Vec<ironrdp_egfx::pdu::CapabilitySet> {
        if self.avc {
            use ironrdp_egfx::pdu::{
                CapabilitiesV81Flags as V81, CapabilitiesV10Flags as V10, CapabilitiesV104Flags as V104, CapabilitiesV107Flags as V107,
                CapabilitySet as C,
            };
            if std::env::var_os("RZ_AVC444").is_none() {
                // H.264 4:2:0 only: one hardware decode per picture instead of AVC444's two.
                return vec![C::V8_1 { flags: V81::SMALL_CACHE | V81::AVC420_ENABLED }];
            }
            return vec![
                C::V10_7 { flags: V107::SMALL_CACHE },
                C::V10_6 { flags: V104::SMALL_CACHE },
                C::V10_5 { flags: V104::SMALL_CACHE },
                C::V10_4 { flags: V104::SMALL_CACHE },
                C::V10_2 { flags: V10::SMALL_CACHE },
                C::V8_1 { flags: V81::SMALL_CACHE | V81::AVC420_ENABLED },
            ];
        }
        use ironrdp_egfx::pdu::{
            CapabilitiesV8Flags as V8, CapabilitiesV10Flags as V10, CapabilitiesV103Flags as V103, CapabilitiesV104Flags as V104,
            CapabilitiesV107Flags as V107, CapabilitySet as C,
        };
        vec![
            C::V10_7 { flags: V107::SMALL_CACHE | V107::AVC_DISABLED },
            C::V10_6 { flags: V104::SMALL_CACHE | V104::AVC_DISABLED },
            C::V10_5 { flags: V104::SMALL_CACHE | V104::AVC_DISABLED },
            C::V10_4 { flags: V104::SMALL_CACHE | V104::AVC_DISABLED },
            C::V10_3 { flags: V103::AVC_DISABLED },
            C::V10_2 { flags: V10::SMALL_CACHE | V10::AVC_DISABLED },
            C::V10 { flags: V10::SMALL_CACHE | V10::AVC_DISABLED },
            C::V8 { flags: V8::SMALL_CACHE },
        ]
    }
}

fn h264_pipeline() -> GraphicsPipelineClient {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    if std::env::var_os("RZ_NO_H264").is_none() {
        return GraphicsPipelineClient::new(Box::new(GfxCaps { avc: true }), Some(Box::new(vt::VtDecoder::new())));
    }
    GraphicsPipelineClient::new(Box::new(GfxCaps { avc: false }), None)
}

type Tls = rustls::StreamOwned<rustls::ClientConnection, Socket>;

/// Connects and logs in. Pictures then arrive through `sink` from a background thread.
pub fn connect(socket: Socket, o: RdpOptions, store: Arc<TrustStore>, sink: Arc<dyn FrameSink>) -> Result<RdpSession, RdpError> {
    socket.set_read_timeout(Some(Duration::from_secs(20)))?;
    let client_addr = match &socket {
        Socket::Tcp(t) => t.local_addr()?,
        Socket::Unix(_) => "0.0.0.0:0".parse().unwrap(),
    };
    let mut framed = Framed::new(socket);
    let drdynvc = DrdynvcClient::new()
        .with_dynamic_channel(DisplayControlClient::new(|_| Ok(Vec::new())))
        .with_dynamic_channel(h264_pipeline());
    let mut connector = ClientConnector::new(config(&o), client_addr).with_static_channel(drdynvc);
    let should_upgrade = ironrdp_blocking::connect_begin(&mut framed, &mut connector).map_err(|e| RdpError::Other(format!("connection: {e}")))?;
    let socket = framed.into_inner_no_leftover();

    let (tls_cfg, slot) = pinned_tls_config(format!("rdp:{}:{}", o.host, o.port), o.policy, store);
    let name = TlsName::try_from(o.host.clone()).map_err(|e| RdpError::Other(e.to_string()))?;
    let mut tls: Tls = rustls::StreamOwned::new(rustls::ClientConnection::new(Arc::new(tls_cfg), name).map_err(|e| RdpError::Other(e.to_string()))?, socket);
    let handshake = tls.flush();
    let trust = match slot.lock().unwrap().take() {
        Some(Ok(t)) => t,
        Some(Err(e)) => return Err(e.into()),
        None => return Err(RdpError::Other(format!("TLS: {}", handshake.err().map(|e| e.to_string()).unwrap_or_default()))),
    };
    handshake?;
    let cert = tls.conn.peer_certificates().and_then(|c| c.first()).ok_or_else(|| RdpError::Other("no server certificate".into()))?;
    let server_public_key = server_public_key(cert)?;

    let upgraded = ironrdp_blocking::mark_as_upgraded(should_upgrade, &mut connector);
    let mut framed = Framed::new(tls);
    let outcome = ironrdp_blocking::connect_finalize(upgraded, connector, &mut framed, &mut NoNetwork, ServerName::new(o.host.clone()), server_public_key, None)
        .map_err(|e| login_error(&e))?;
    let res = match outcome {
        ConnectionOutcome::Connected(r) => r,
        ConnectionOutcome::Redirected(_) => return Err(RdpError::Other("the server redirected to another machine (not supported yet)".into())),
    };

    let desktop = (res.desktop_size.width, res.desktop_size.height);
    framed.get_inner_mut().0.sock.set_read_timeout(Some(Duration::from_millis(15)))?;
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new().name("rz-rdp-session".into()).spawn(move || {
        let reason = run(res, framed, rx, sink.as_ref()).err().map(explain);
        sink.on_closed(reason);
    })?;
    Ok(RdpSession { tx: Mutex::new(tx), trust, desktop })
}

/// IronRDP's message names only the stage ("[CredSSP] CredSSP"); the reason is in
/// the error's sources. A refused user name or password becomes `AuthFailed` (the
/// app asks again); anything else keeps the whole chain so it can be read.
fn login_error(e: &ironrdp_connector::ConnectorError) -> RdpError {
    use ironrdp_connector::sspi::{self, ErrorKind};
    let mut chain = vec![e.to_string()];
    let mut sspi_err: Option<&sspi::Error> = None;
    let mut src = std::error::Error::source(e);
    while let Some(s) = src {
        chain.push(s.to_string());
        sspi_err = sspi_err.or_else(|| s.downcast_ref::<sspi::Error>());
        src = s.source();
    }
    let detail = chain.join(": ");
    let Some(se) = sspi_err else { return RdpError::Other(format!("login: {detail}")) };
    let refused = matches!(se.error_type, ErrorKind::LogonDenied | ErrorKind::NoCredentials)
        || se.nstatus.is_some_and(|n| matches!(n.0, 0xc000_006d | 0xc000_006a | 0xc000_0064 | 0xc000_0072 | 0xc000_0234));
    if refused {
        RdpError::AuthFailed(
            "wrong user name or password. On Fedora/GNOME this is the Remote Desktop user name and password \
             set in Settings → System → Remote Desktop, not your Linux account password"
                .into(),
        )
    } else {
        RdpError::Other(format!("login (CredSSP): {detail}"))
    }
}

fn run(res: ConnectionResult, mut framed: Framed<Tls>, rx: mpsc::Receiver<Input>, sink: &dyn FrameSink) -> Result<(), String> {
    let (w, h) = (res.desktop_size.width, res.desktop_size.height);
    let mut image = DecodedImage::new(PixelFormat::BgrA32, w, h);
    let factory = res.activation_factory.clone();
    sink.on_resize(w as u32, h as u32);
    // The size the app was last told. IronRDP's session layer composites the
    // graphics pipeline into `image` and resizes it on ResetGraphics (GNOME on a
    // 4K screen: 3840x2160 right after login), so check before every update.
    let mut shown = (w, h);
    let mut prof = Profile::new();
    let mut stage: ActiveStage = ActiveStageBuilder {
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
    let mut input = Database::new();
    let mut prev_buttons = 0u8;

    loop {
        // 1. Input from the app.
        loop {
            let ops: Vec<Operation> = match rx.try_recv() {
                Ok(Input::Pointer(x, y, b)) => {
                    let ops = pointer_ops(x, y, b, prev_buttons);
                    prev_buttons = b;
                    ops
                }
                Ok(Input::Key(hid, text, down)) => key_ops(hid, text, down),
                Ok(Input::Text(t)) => t.chars().flat_map(|c| [Operation::UnicodeKeyPressed(c), Operation::UnicodeKeyReleased(c)]).collect(),
                Ok(Input::Resize(nw, nh)) => {
                    if let Some(frame) = stage.encode_resize(nw, nh, None, None) {
                        let frame = frame.map_err(|e| e.to_string())?;
                        framed.write_all(&frame).map_err(|e| e.to_string())?;
                    }
                    continue;
                }
                Ok(Input::Close) | Err(mpsc::TryRecvError::Disconnected) => {
                    if let Ok(outs) = stage.graceful_shutdown() {
                        for o in outs {
                            if let ActiveStageOutput::ResponseFrame(f) = o {
                                let _ = framed.write_all(&f);
                            }
                        }
                    }
                    return Ok(());
                }
                Err(mpsc::TryRecvError::Empty) => break,
            };
            let events = input.apply(ops);
            if !events.is_empty() {
                let outs = stage.process_fastpath_input(&mut image, &events).map_err(|e| e.to_string())?;
                match handle(outs, &mut framed, &image, &mut shown, sink)? {
                    Flow::Go => {}
                    Flow::Reactivate => reactivate(&factory, &mut framed, &mut stage, &mut image, &mut shown, sink)?,
                }
            }
        }

        // 2. Whatever the server sent (waits at most the socket's 15 ms read timeout).
        let (action, payload) = match framed.read_pdu() {
            Ok(x) => x,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
            Err(e) => return Err(format!("connection lost: {e}")),
        };
        let t = std::time::Instant::now();
        let outs = stage.process(&mut image, action, &payload, None).map_err(|e| e.to_string())?;
        let decoded = t.elapsed();
        let px: usize = outs.iter().map(|o| if let ActiveStageOutput::GraphicsUpdate(r) = o { (r.right - r.left + 1) as usize * (r.bottom - r.top + 1) as usize } else { 0 }).sum();
        let t = std::time::Instant::now();
        let flow = handle(outs, &mut framed, &image, &mut shown, sink)?;
        prof.add(payload.len(), decoded, t.elapsed(), px);
        match flow {
            Flow::Go => {}
            Flow::Reactivate => reactivate(&factory, &mut framed, &mut stage, &mut image, &mut shown, sink)?,
        }
    }
}

/// GNOME refuses to share a locked screen ("Session creation inhibited" in its log)
/// and ends the connection as ERRINFO_RPC_INITIATED_DISCONNECT, whose text blames
/// "an administrative tool". Say what is actually going on.
fn explain(msg: String) -> String {
    if msg.contains("initiated by an administrative tool") {
        "the computer refused to share its screen. GNOME does this while the screen is locked: unlock it \
         (at the computer, or over SSH with: loginctl unlock-session) and connect again"
            .into()
    } else {
        msg
    }
}

/// RZ_PROFILE=1: every 2 s, where the time went (stderr).
struct Profile {
    on: bool,
    since: std::time::Instant,
    bytes: usize,
    pdus: usize,
    decode: Duration,
    deliver: Duration,
    pixels: usize,
}
impl Profile {
    fn new() -> Self {
        Profile { on: std::env::var_os("RZ_PROFILE").is_some(), since: std::time::Instant::now(), bytes: 0, pdus: 0, decode: Duration::ZERO, deliver: Duration::ZERO, pixels: 0 }
    }
    fn add(&mut self, bytes: usize, decode: Duration, deliver: Duration, pixels: usize) {
        if !self.on {
            return;
        }
        self.bytes += bytes;
        self.pdus += 1;
        self.decode += decode;
        self.deliver += deliver;
        self.pixels += pixels;
        let dt = self.since.elapsed();
        if dt >= Duration::from_secs(2) {
            let s = dt.as_secs_f64();
            eprintln!(
                "profile: {:.1} Mbit/s in, {:.0} pdus/s, decode {:.0}% , deliver {:.0}%, {:.1} Mpx/s updated",
                self.bytes as f64 * 8.0 / s / 1e6,
                self.pdus as f64 / s,
                self.decode.as_secs_f64() / s * 100.0,
                self.deliver.as_secs_f64() / s * 100.0,
                self.pixels as f64 / s / 1e6
            );
            *self = Profile::new();
        }
    }
}

enum Flow {
    Go,
    /// The server sent Deactivate All: run the reactivation sequence, then go on.
    Reactivate,
}

/// The Deactivation-Reactivation Sequence ([MS-RDPBCGR] 1.3.1.3). GNOME sends
/// Deactivate All right after login (when the login screen hands over to the
/// user's session) and on some resizes; the connection stays up throughout.
fn reactivate(
    factory: &ironrdp_connector::connection_activation::ConnectionActivationFactory,
    framed: &mut Framed<Tls>,
    stage: &mut ActiveStage,
    image: &mut DecodedImage,
    shown: &mut (u16, u16),
    sink: &dyn FrameSink,
) -> Result<(), String> {
    use ironrdp_connector::Sequence as _;
    use ironrdp_connector::connection_activation::ConnectionActivationState;
    let mut seq = factory.create();
    let sock = |f: &mut Framed<Tls>, t| f.get_inner_mut().0.sock.set_read_timeout(Some(Duration::from_millis(t)));
    sock(framed, 20_000).map_err(|e| e.to_string())?;
    let mut buf = ironrdp_core::WriteBuf::new();
    let finished = loop {
        if let ConnectionActivationState::Finalized { .. } = seq.connection_activation_state() {
            break seq.connection_activation_state();
        }
        buf.clear();
        let written = match seq.next_pdu_hint() {
            Some(hint) => {
                let pdu = framed.read_by_hint(hint).map_err(|e| format!("reactivation: {e}"))?;
                seq.step(&pdu, framed.last_read_at(), &mut buf)
            }
            None => seq.step_no_input(&mut buf),
        }
        .map_err(|e| format!("reactivation: {e}"))?;
        if let Some(n) = written.size() {
            framed.write_all(&buf[..n]).map_err(|e| format!("reactivation: {e}"))?;
        }
    };
    sock(framed, 15).map_err(|e| e.to_string())?;
    let ConnectionActivationState::Finalized {
        desktop_size, share_id, static_channel_chunk_size, enable_server_pointer, pointer_software_rendering, ..
    } = finished
    else {
        unreachable!()
    };
    if !stage.reactivate(
        seq.io_channel_id(),
        seq.user_channel_id(),
        share_id,
        enable_server_pointer,
        pointer_software_rendering,
        static_channel_chunk_size,
    ) {
        return Err("reactivation: the server sent an invalid channel chunk size".into());
    }
    if (desktop_size.width, desktop_size.height) != (image.width(), image.height()) {
        *image = DecodedImage::new(PixelFormat::BgrA32, desktop_size.width, desktop_size.height);
        sink.on_resize(desktop_size.width as u32, desktop_size.height as u32);
        *shown = (desktop_size.width, desktop_size.height);
    }
    Ok(())
}

fn handle(
    outs: Vec<ActiveStageOutput>,
    framed: &mut Framed<Tls>,
    image: &DecodedImage,
    shown: &mut (u16, u16),
    sink: &dyn FrameSink,
) -> Result<Flow, String> {
    for o in outs {
        match o {
            ActiveStageOutput::ResponseFrame(f) => framed.write_all(&f).map_err(|e| e.to_string())?,
            ActiveStageOutput::GraphicsUpdate(r) => {
                if (image.width(), image.height()) != *shown {
                    *shown = (image.width(), image.height());
                    sink.on_resize(shown.0 as u32, shown.1 as u32);
                }
                let (x, y) = (r.left as usize, r.top as usize);
                let (w, h) = ((r.right - r.left + 1) as usize, (r.bottom - r.top + 1) as usize);
                let stride = image.stride();
                let data = image.data();
                let mut px = Vec::with_capacity(w * h * 4);
                for row in y..y + h {
                    let o = row * stride + x * 4;
                    px.extend_from_slice(&data[o..o + w * 4]);
                }
                sink.on_frame(x as u32, y as u32, w as u32, h as u32, px);
            }
            ActiveStageOutput::Terminate(reason) => {
                return Err(format!("the server ended the session: {}", reason.description()));
            }
            ActiveStageOutput::DeactivateAll => return Ok(Flow::Reactivate),
            _ => {}
        }
    }
    Ok(Flow::Go)
}

fn pointer_ops(x: u16, y: u16, b: u8, prev: u8) -> Vec<Operation> {
    let mut ops = vec![Operation::MouseMove(MousePosition { x, y })];
    for (bit, btn) in [(buttons::LEFT, MouseButton::Left), (buttons::MIDDLE, MouseButton::Middle), (buttons::RIGHT, MouseButton::Right)] {
        match (prev & bit != 0, b & bit != 0) {
            (false, true) => ops.push(Operation::MouseButtonPressed(btn)),
            (true, false) => ops.push(Operation::MouseButtonReleased(btn)),
            _ => {}
        }
    }
    for (bit, vertical, units) in [(buttons::WHEEL_UP, true, 120), (buttons::WHEEL_DOWN, true, -120), (buttons::WHEEL_LEFT, false, -120), (buttons::WHEEL_RIGHT, false, 120)] {
        if b & bit != 0 && prev & bit == 0 {
            ops.push(Operation::WheelRotations(WheelRotations { is_vertical: vertical, rotation_units: units }));
        }
    }
    ops
}

fn key_ops(hid: u16, text: Option<String>, down: bool) -> Vec<Operation> {
    if let Some((code, ext)) = hid_to_scancode(hid) {
        let sc = Scancode::from_u8(ext, code);
        return vec![if down { Operation::KeyPressed(sc) } else { Operation::KeyReleased(sc) }];
    }
    match text.and_then(|t| t.chars().next()) {
        Some(c) if down => vec![Operation::UnicodeKeyPressed(c)],
        Some(c) => vec![Operation::UnicodeKeyReleased(c)],
        None => vec![],
    }
}

fn server_public_key(cert: &[u8]) -> Result<Vec<u8>, RdpError> {
    use x509_cert::der::Decode as _;
    let cert = x509_cert::Certificate::from_der(cert).map_err(|e| RdpError::Other(format!("certificate: {e}")))?;
    cert.tbs_certificate
        .subject_public_key_info
        .subject_public_key
        .as_bytes()
        .map(|b| b.to_owned())
        .ok_or_else(|| RdpError::Other("certificate public key not byte-aligned".into()))
}

fn config(o: &RdpOptions) -> ironrdp_connector::Config {
    ironrdp_connector::Config {
        desktop_size: DesktopSize { width: o.width, height: o.height },
        monitor_layout: None,
        desktop_scale_factor: 0,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        enable_tls: false,
        enable_credssp: true,
        enable_standard_rdp_security: false,
        credentials: Credentials::UsernamePassword { username: o.username.clone(), password: o.password.clone() },
        domain: o.domain.clone(),
        client_build: 0,
        client_name: "remote-zen".to_owned(),
        keyboard_type: KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_functional_keys_count: 12,
        keyboard_layout: 0,
        connection_type: ironrdp_pdu::gcc::ConnectionType::Lan,
        ime_file_name: String::new(),
        bitmap: None,
        dig_product_id: String::new(),
        client_dir: "C:\\Windows\\System32\\mstscax.dll".to_owned(),
        alternate_shell: String::new(),
        work_dir: String::new(),
        remote_application_mode: false,
        rail_support_level: ironrdp_pdu::rdp::capability_sets::RailSupportLevel::empty(),
        #[cfg(target_os = "macos")]
        platform: MajorPlatformType::MACINTOSH,
        #[cfg(target_os = "ios")]
        platform: MajorPlatformType::IOS,
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        platform: MajorPlatformType::UNIX,
        hardware_id: None,
        request_data: None,
        autologon: false,
        enable_audio_playback: false,
        enable_audio_capture: false,
        performance_flags: PerformanceFlags::default(),
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        compression_type: None,
        enable_server_pointer: false,
        pointer_software_rendering: true,
        multitransport_flags: None,
        support_dyn_vc_gfx_protocol: true,
    }
}
