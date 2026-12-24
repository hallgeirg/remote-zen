//! The whole client against a stand-in host in this process: the HTTP requests, the
//! WebRTC handshake over loopback UDP, video out and input back.

use rz_common::{FrameSink, SessionEnd, Socket, buttons};
use rz_tailremote::{ShowPicture, TailRemoteError, TailRemoteOptions, TailRemoteSession, VideoDecoder};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use str0m::change::SdpOffer;
use str0m::media::{MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc, RtcConfig};

const LIMIT: Duration = Duration::from_secs(20);

// ------------------------------------------------------------------ the host

/// What the host saw, in order.
#[derive(Debug, PartialEq)]
enum Seen {
    Offer(Value),
    KeyframeAsked,
    /// A data channel message and the channel's name.
    Message(String, Vec<u8>),
    Deleted(String),
}

struct Host {
    address: SocketAddr,
    seen: Receiver<Seen>,
    /// Text to send to the client on the `input` channel.
    say: Sender<&'static str>,
    /// How many of the next data channel packets get lost on their way to the host.
    lose: Arc<AtomicU32>,
}

fn host() -> Host {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (seen_tx, seen) = channel();
    let (say, said) = channel();
    let lose = Arc::new(AtomicU32::new(0));
    let lost = Arc::clone(&lose);
    std::thread::spawn(move || {
        let mut said = Some(said);
        for stream in listener.incoming() {
            let mut r = BufReader::new(stream.unwrap());
            let mut lines = Vec::new();
            loop {
                let mut l = String::new();
                r.read_line(&mut l).unwrap();
                if l.trim().is_empty() {
                    break;
                }
                lines.push(l.trim().to_string());
            }
            let header = |name: &str| lines.iter().find_map(|l| l.strip_prefix(name)).map(str::to_string);
            let mut body = vec![0; header("Content-Length: ").unwrap().parse().unwrap()];
            r.read_exact(&mut body).unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap_or_default();
            assert_eq!(header("Origin: "), Some(format!("http://{address}")), "the real host answers 403");
            let logged_in = header("Cookie: ").as_deref() == Some("tr_auth=secret");
            let (status, answer) = match lines[0].split(' ').take(2).collect::<Vec<_>>()[..] {
                ["POST", "/api/auth"] if body["token"] == "secret" => ("200 OK\r\nSet-Cookie: tr_auth=secret; HttpOnly", json!({})),
                _ if !logged_in => ("401 Unauthorized", json!({ "error": "Invalid access token." })),
                ["GET", "/api/status"] => ("200 OK", json!({ "platform": "macos", "displays": [{ "id": "screen", "pixelWidth": 101, "pixelHeight": 51, "primary": true }] })),
                ["POST", "/api/offer"] => {
                    let sdp = answer(body["sdp"].as_str().unwrap(), seen_tx.clone(), said.take().expect("one session"), Arc::clone(&lost));
                    seen_tx.send(Seen::Offer(body)).unwrap();
                    ("200 OK", json!({ "sessionID": "one", "sdp": sdp }))
                }
                ["DELETE", path] => {
                    let _ = seen_tx.send(Seen::Deleted(path.into()));
                    ("200 OK", json!({}))
                }
                ref other => panic!("unexpected request {other:?}"),
            };
            let answer = answer.to_string();
            write!(r.get_mut(), "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{answer}", answer.len()).unwrap();
        }
    });
    Host { address, seen, say, lose }
}

/// Takes the offer and streams from a thread until the client leaves.
fn answer(offer: &str, seen: Sender<Seen>, said: Receiver<&'static str>, lose: Arc<AtomicU32>) -> String {
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut rtc = RtcConfig::new().clear_codecs().enable_h264(true).build(Instant::now());
    rtc.add_local_candidate(Candidate::host(udp.local_addr().unwrap(), "udp").unwrap());
    let sdp = rtc.sdp_api().accept_offer(SdpOffer::from_sdp_string(offer).unwrap()).unwrap().to_sdp_string();
    std::thread::spawn(move || stream(rtc, &udp, &seen, &said, &lose));
    sdp
}

fn stream(mut rtc: Rtc, udp: &UdpSocket, seen: &Sender<Seen>, said: &Receiver<&'static str>, lose: &AtomicU32) {
    let local = udp.local_addr().unwrap();
    let (mut video, mut input): (Option<Mid>, _) = (None, None);
    let mut names = std::collections::HashMap::new();
    let (mut connected, mut keyframe, mut called) = (false, false, false);
    let start = Instant::now();
    let mut next_picture = start;
    while rtc.is_alive() {
        let wake = loop {
            match rtc.poll_output() {
                Err(_) => return,
                Ok(Output::Timeout(at)) => break at,
                Ok(Output::Transmit(t)) => {
                    assert!(called, "a firewall on the client's machine shuts out a host that sends first");
                    let _ = udp.send_to(&t.contents, t.destination);
                }
                Ok(Output::Event(e)) => match e {
                    Event::MediaAdded(m) if m.kind == MediaKind::Video => video = Some(m.mid),
                    Event::Connected => connected = true,
                    Event::ChannelOpen(id, name) => {
                        if name == "input" {
                            input = Some(id);
                        }
                        names.insert(id, name);
                    }
                    Event::ChannelData(d) => drop(seen.send(Seen::Message(names[&d.id].clone(), d.data))),
                    Event::KeyframeRequest(_) => {
                        keyframe = true;
                        let _ = seen.send(Seen::KeyframeAsked);
                    }
                    _ => {}
                },
            }
        };
        let now = Instant::now();
        if let (true, Some(mid)) = (connected && now >= next_picture, video) {
            next_picture = now + Duration::from_millis(20);
            // Until asked, only pictures that build on one the client never got.
            let picture = if std::mem::take(&mut keyframe) { key_picture() } else { vec![0, 0, 0, 1, 0x41, 9, 9, 9] };
            let writer = rtc.writer(mid).unwrap();
            let pt = writer.payload_params().next().unwrap().pt();
            writer.write(pt, now, MediaTime::from_micros((now - start).as_micros() as u64), picture).unwrap();
            continue;
        }
        if let Some(id) = input
            && let Ok(text) = said.try_recv()
        {
            assert!(rtc.channel(id).unwrap().write(false, text.as_bytes()).unwrap());
            continue;
        }
        let nap = wake.min(now + Duration::from_millis(5)).saturating_duration_since(now);
        udp.set_read_timeout(Some(nap.max(Duration::from_millis(1)))).unwrap();
        let mut buf = [0; 2048];
        let got = udp.recv_from(&mut buf);
        called |= got.is_ok();
        const DTLS_DATA: u8 = 23;
        if got.is_ok() && buf[0] == DTLS_DATA && lose.load(Ordering::SeqCst) > 0 {
            lose.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let now = Instant::now();
        let event = match &got {
            Ok((n, from)) => match Receive::new(Protocol::Udp, *from, local, &buf[..*n]) {
                Ok(r) => Input::Receive(now, r),
                Err(_) => continue,
            },
            Err(_) => Input::Timeout(now),
        };
        if rtc.handle_input(event).is_err() {
            return;
        }
    }
}

/// SPS, PPS and a slice too large for one packet, as an encoder writes a keyframe.
fn key_picture() -> Vec<u8> {
    let mut p = vec![0, 0, 0, 1, 0x67, 1, 2, 3, 0, 0, 0, 1, 0x68, 4, 5, 0, 0, 0, 1, 0x65];
    p.extend((0..50_000u32).map(|i| (i % 251) as u8 | 1));
    p
}

// ---------------------------------------------------------------- the client

/// Shows a 101×51 picture for every access unit, and keeps the units.
struct Decoder(Arc<Mutex<Vec<Vec<u8>>>>);

impl VideoDecoder for Decoder {
    fn decode(&mut self, data: &[u8], show: Option<&mut ShowPicture<'_>>) -> Result<(), String> {
        self.0.lock().unwrap().push(data.to_vec());
        if let Some(show) = show {
            show(101, 51, &[7; 101 * 4 * 51], 101 * 4);
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
enum Shown {
    Size(u32, u32),
    Picture(u32, u32, usize),
    End(SessionEnd),
}

struct Sink(Mutex<Sender<Shown>>);

impl Sink {
    fn tell(&self, s: Shown) {
        let _ = self.0.lock().unwrap().send(s);
    }
}

impl FrameSink for Sink {
    fn on_resize(&self, w: u32, h: u32) {
        self.tell(Shown::Size(w, h));
    }
    fn on_frame(&self, _: u32, _: u32, w: u32, h: u32, bgra: Vec<u8>) {
        self.tell(Shown::Picture(w, h, bgra.len()));
    }
    fn on_clipboard(&self, _: String) {}
    fn on_closed(&self, _: Option<String>) {}
    fn on_ended(&self, end: SessionEnd) {
        self.tell(Shown::End(end));
    }
}

struct Client {
    session: TailRemoteSession,
    decoded: Arc<Mutex<Vec<Vec<u8>>>>,
    shown: Receiver<Shown>,
}

fn client(address: SocketAddr, code: &str) -> Result<Client, TailRemoteError> {
    let opts = TailRemoteOptions { host: address.ip().to_string(), port: address.port(), access_code: code.into(), fps: 60 };
    let decoded = Arc::default();
    let (tx, shown) = channel();
    let dial = Box::new(move || Socket::connect_tcp(&address.to_string(), LIMIT));
    let session = rz_tailremote::connect(dial, &opts, Box::new(Decoder(Arc::clone(&decoded))), Arc::new(Sink(Mutex::new(tx))))?;
    Ok(Client { session, decoded, shown })
}

/// The next thing that `pick` accepts; whatever comes before it is skipped.
fn next<T, U>(from: &Receiver<T>, pick: impl Fn(T) -> Option<U>) -> U {
    let start = Instant::now();
    loop {
        let left = LIMIT.checked_sub(start.elapsed()).expect("never came");
        if let Some(u) = pick(from.recv_timeout(left).expect("never came")) {
            return u;
        }
    }
}

fn message(host: &Host, channel: &str, first: u8) -> Vec<u8> {
    next(&host.seen, |s| match s {
        Seen::Message(c, m) if c == channel && m[0] == first => Some(m),
        _ => None,
    })
}

#[test]
fn a_wrong_access_code_is_said_to_be_wrong() {
    let error = client(host().address, "guess").err().expect("let in");
    assert!(matches!(error, TailRemoteError::AuthFailed(ref m) if m == "Invalid access token."), "{error}");
}

#[test]
fn pictures_arrive_input_goes_back_and_closing_tells_the_host() {
    let host = host();
    let c = client(host.address, "secret").unwrap();
    let Seen::Offer(offer) = host.seen.recv_timeout(LIMIT).unwrap() else { panic!("no offer") };
    assert_eq!((&offer["displayID"], &offer["codec"], &offer["fps"]), (&json!("screen"), &json!("H264"), &json!(60)));

    assert!(c.session.is_mac());

    // The first pictures can't be decoded, so the client has to ask for one that can.
    assert_eq!(c.shown.recv_timeout(LIMIT).unwrap(), Shown::Size(101, 51));
    assert_eq!(c.shown.recv_timeout(LIMIT).unwrap(), Shown::Picture(101, 51, 101 * 51 * 4));
    assert_eq!(c.decoded.lock().unwrap()[0], key_picture());
    next(&host.seen, |s| (s == Seen::KeyframeAsked).then_some(()));

    c.session.pointer(100, 0, 0);
    let hover = message(&host, "mouse", 1);
    assert_eq!(hover[2..6], [0xFF, 0xFF, 0, 0]);
    // A lossy move is repeated once the pointer rests, as a newer one.
    let again = message(&host, "mouse", 1);
    assert_eq!(again[2..6], hover[2..6]);
    assert!(again[6] > hover[6]);

    c.session.pointer(100, 50, buttons::LEFT);
    assert_eq!(message(&host, "input", 2)[2..7], [0, 0xFF, 0xFF, 0xFF, 0xFF]);
    c.session.key(0x04, Some("a"), true);
    assert_eq!(message(&host, "input", 5), b"\x05\0\0\x04KeyA");
    c.session.type_text("ø");
    assert_eq!(message(&host, "input", 7), [7, 2, 0, 0xC3, 0xB8]);

    c.session.close();
    let end = next(&c.shown, |s| if let Shown::End(e) = s { Some(e) } else { None });
    assert_eq!(end, SessionEnd::Ended(None));
    next(&host.seen, |s| (s == Seen::Deleted("/api/sessions/one".into())).then_some(()));
}

#[test]
fn being_replaced_ends_the_session_with_a_reason() {
    let host = host();
    let c = client(host.address, "secret").unwrap();
    host.say.send("session-replaced").unwrap();
    let end = next(&c.shown, |s| if let Shown::End(e) = s { Some(e) } else { None });
    assert_eq!(end, SessionEnd::Ended(Some("another device took over this machine's screen".into())));
}

/// SCTP alone would send it again only after a second. Twenty packets are an outage of
/// about a third of a second.
#[test]
fn a_lost_key_press_gets_through_at_once() {
    let host = host();
    let c = client(host.address, "secret").unwrap();
    for (code, lost) in [(b'A', 0), (b'B', 1), (b'C', 2), (b'D', 20), (b'E', 1)] {
        std::thread::sleep(Duration::from_millis(100)); // until everything before it is confirmed
        host.lose.store(lost, Ordering::SeqCst);
        let pressed = Instant::now();
        c.session.key(u16::from(code - b'A' + 4), None, true);
        assert_eq!(message(&host, "input", 5)[4..], [b'K', b'e', b'y', code]);
        let took = pressed.elapsed();
        assert!(took < Duration::from_millis(900), "{lost} packets lost: {took:?}");
        assert_eq!(host.lose.load(Ordering::SeqCst), 0, "nothing was lost, so this tested nothing");
    }
}
