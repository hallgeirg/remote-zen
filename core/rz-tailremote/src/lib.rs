//! A client for TailRemote hosts (https://github.com/LewisOrton/tailremote): the
//! remote screen as H.264 over WebRTC, input back over data channels.
//!
//! The code is our own. The protocol was learned by reading TailRemote's source
//! (AGPL-3.0) and running its host; none of its code is copied. str0m does ICE, DTLS,
//! SRTP and SCTP. See docs/TAILREMOTE.md.
//!
//! The media goes straight over UDP, so the host must be reachable with ordinary
//! sockets: the Tailscale app, not the embedded node (its C API has streams only).

mod http;
mod session;
mod video;
mod wire;

use http::Http;
use rz_common::{FrameSink, Socket};
use serde_json::{Value, json};
use std::io;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};
use str0m::change::SdpAnswer;
use str0m::channel::{ChannelConfig, Reliability};
use str0m::format::CodecConfig;
use str0m::media::{Direction, MediaKind};
use str0m::{Candidate, Rtc, RtcConfig};
use tokio::sync::mpsc::UnboundedSender;

/// The port of `tailremote up` (HTTPS through Tailscale Serve).
pub const SERVE_PORT: u16 = 7443;

/// How long the media path may take to come up before giving up.
const MEDIA_TIMEOUT: Duration = Duration::from_secs(12);

/// Opens a connection to the host's web port.
pub type Dial = Box<dyn Fn() -> io::Result<Socket> + Send>;

pub struct TailRemoteOptions {
    /// The machine's name. One ending in `.ts.net` means Tailscale Serve: HTTPS
    /// with a public certificate, and the tailnet decides who gets in. Any other
    /// name or address means the host's direct mode: plain HTTP and an access code.
    pub host: String,
    pub port: u16,
    pub access_code: String,
    /// 30, 60, 90 or 120.
    pub fps: u32,
}

#[derive(Debug, thiserror::Error)]
pub enum TailRemoteError {
    #[error("the host didn't accept the access code: {0}")]
    AuthFailed(String),
    #[error("the host refused: {reason} (HTTP {status})")]
    Refused { status: u16, reason: String },
    #[error("network: {0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Other(String),
}

/// Decodes H.264. Called from one background thread, every picture in order.
pub trait VideoDecoder: Send {
    /// Decodes one Annex B access unit. The picture goes to `show` (width, height,
    /// BGRA, bytes per row) unless there is none yet; `None` when a newer picture is
    /// already waiting and this one only has to be decoded.
    fn decode(&mut self, access_unit: &[u8], show: Option<&mut ShowPicture<'_>>) -> Result<(), String>;
}

pub type ShowPicture<'a> = dyn FnMut(u32, u32, &[u8], usize) + 'a;

pub(crate) enum Command {
    Pointer { x: u16, y: u16, buttons: u8 },
    Key { usage: u16, text: Option<String>, down: bool },
    Text(String),
    /// The decoder saw a new picture size.
    Size(u32, u32),
    /// The decoder can't go on without a new keyframe.
    Lost,
    Close,
}

/// A running session. Dropping it ends it.
pub struct TailRemoteSession {
    commands: UnboundedSender<Command>,
    mac: bool,
}

impl TailRemoteSession {
    /// The pointer at a pixel of the remote picture, with `rz_common::buttons` held.
    pub fn pointer(&self, x: u16, y: u16, buttons: u8) {
        self.send(Command::Pointer { x, y, buttons });
    }

    /// A key by its USB HID usage; `text` is typed when the key has none.
    pub fn key(&self, usage: u16, text: Option<&str>, down: bool) {
        self.send(Command::Key { usage, text: text.map(String::from), down });
    }

    pub fn type_text(&self, text: &str) {
        self.send(Command::Text(text.into()));
    }

    /// The host runs macOS.
    pub fn is_mac(&self) -> bool {
        self.mac
    }

    pub fn close(&self) {
        self.send(Command::Close);
    }

    fn send(&self, c: Command) {
        let _ = self.commands.send(c); // the session has ended: nothing to tell
    }
}

impl Drop for TailRemoteSession {
    fn drop(&mut self) {
        self.close();
    }
}

/// Connects and returns once the media path is up. Blocks; pictures and the end of
/// the session go to `sink` from background threads.
pub fn connect(
    dial: Dial,
    opts: &TailRemoteOptions,
    decoder: Box<dyn VideoDecoder>,
    sink: Arc<dyn FrameSink>,
) -> Result<TailRemoteSession, TailRemoteError> {
    let serve = opts.host.ends_with(".ts.net");
    let mut http = Http::new(dial, &opts.host, opts.port, serve)?;
    if !serve {
        http.log_in(&opts.access_code)?;
    }
    let status = http.request("GET", "/api/status", None)?;
    let display = Display::primary(&status)?;

    let udp = media_socket(&http, opts)?;
    let mut rtc = rtc();
    let mut changes = rtc.sdp_api();
    let video = changes.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
    changes.add_channel(session::INPUT.into());
    changes.add_channel_with_config(ChannelConfig {
        label: session::MOUSE.into(),
        ordered: false,
        reliability: Reliability::MaxRetransmits { retransmits: 0 },
        ..Default::default()
    });
    let (offer, pending) = changes.apply().ok_or_else(|| other("no session offer"))?;
    // Added after the offer is written, so that it doesn't say where we are and we always
    // send first. A firewall on this machine takes the host for a stranger otherwise, and
    // shuts it out: macOS does with an app it hasn't been told to let in.
    rtc.add_local_candidate(Candidate::host(udp.local_addr()?, "udp").map_err(other)?);

    let answer = http.request(
        "POST",
        "/api/offer",
        Some(&json!({
            "sdp": offer.to_sdp_string(),
            "displayID": display.id,
            "fps": opts.fps,
            "audio": false,
            "showCursor": true,
            "codec": "H264",
            "clientId": uuid::Uuid::new_v4().simple().to_string(),
        })),
    )?;
    let sdp = answer["sdp"].as_str().ok_or_else(|| other("the host sent no session answer"))?;
    rtc.sdp_api().accept_answer(pending, SdpAnswer::from_sdp_string(sdp).map_err(other)?).map_err(other)?;

    let end_path = answer["sessionID"].as_str().map(|id| format!("/api/sessions/{id}"));
    let (commands, ready) = session::start(session::Setup { rtc, video, udp, size: display.size, decoder, sink, http, end_path })?;
    let session = TailRemoteSession { commands, mac: status["platform"] == "macos" };
    match ready.recv_timeout(MEDIA_TIMEOUT) {
        Ok(Ok(())) => Ok(session),
        Ok(Err(reason)) => Err(other(format!("no picture from the host: {reason}"))),
        Err(_) => Err(other("the host answered, but its picture can't get through (is UDP blocked between the two?)")),
    }
}

fn other(e: impl ToString) -> TailRemoteError {
    TailRemoteError::Other(e.to_string())
}

struct Display {
    id: Value,
    size: (u32, u32),
}

impl Display {
    fn primary(status: &Value) -> Result<Display, TailRemoteError> {
        let all = status["displays"].as_array().map(Vec::as_slice).unwrap_or_default();
        let d = all.iter().find(|d| d["primary"] == true).or(all.first()).ok_or_else(|| other("the host has no screen to show"))?;
        let pixels = |key: &str| d[key].as_u64().and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
        Ok(Display { id: d["id"].clone(), size: (pixels("pixelWidth"), pixels("pixelHeight")) })
    }
}

/// H.264 only, in the profiles every host encoder has, up to level 5.2 (4K at 60).
fn rtc() -> Rtc {
    let mut config = RtcConfig::new().clear_codecs();
    let codecs: &mut CodecConfig = config.codec_config();
    for (pt, profile_level_id) in [(96u8, 0x64_00_34), (98, 0x4D_00_34), (100, 0x42_E0_34)] {
        codecs.add_h264(pt.into(), Some((pt + 1).into()), true, profile_level_id);
    }
    config.build(Instant::now())
}

/// A UDP socket on the address that reaches the host, which offers IPv4 only.
fn media_socket(http: &Http, opts: &TailRemoteOptions) -> Result<UdpSocket, TailRemoteError> {
    let (local, peer) = http.route().ok_or_else(|| other("no connection to the host"))?;
    let local = match local.ip() {
        IpAddr::V4(ip) => IpAddr::V4(ip),
        IpAddr::V6(_) => {
            let v4 = (opts.host.as_str(), peer.port()).to_socket_addrs()?.find(SocketAddr::is_ipv4);
            let probe = UdpSocket::bind("0.0.0.0:0")?;
            probe.connect(v4.ok_or_else(|| other("the host has no IPv4 address, which TailRemote needs"))?)?;
            probe.local_addr()?.ip()
        }
    };
    let udp = UdpSocket::bind((local, 0))?;
    // A keyframe arrives as one burst of hundreds of packets. Best effort: the
    // system may grant less.
    let _ = socket2::SockRef::from(&udp).set_recv_buffer_size(4 << 20);
    udp.set_nonblocking(true)?;
    Ok(udp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_primary_display_or_else_the_first() {
        let d = |status: Value| Display::primary(&status).map(|d| (d.id, d.size));
        let two = json!({ "displays": [
            { "id": 1, "pixelWidth": 800, "pixelHeight": 600, "primary": false },
            { "id": 7, "pixelWidth": 3840, "pixelHeight": 2160, "primary": true },
        ]});
        assert_eq!(d(two).unwrap(), (json!(7), (3840, 2160)));
        assert_eq!(d(json!({ "displays": [{ "id": "a" }] })).unwrap(), (json!("a"), (0, 0)));
        assert!(d(json!({ "displays": [] })).is_err());
        assert!(d(json!({})).is_err());
    }
}
