//! A connected session: one thread that owns the WebRTC state, moves packets
//! between it and the socket, hands pictures to the decoder and sends input.

use crate::http::Http;
use crate::video::{self, Frame};
use crate::wire::{Input, Message};
use crate::{Command, VideoDecoder};
use rz_common::{FrameSink, SessionEnd};
use std::collections::VecDeque;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::time::{Duration, Instant};
use str0m::channel::ChannelId;
use str0m::media::{KeyframeRequestKind, MediaData, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Event, IceConnectionState, Output, Rtc};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// Everything that must arrive, in order.
pub(crate) const INPUT: &str = "input";
/// Pointer moves, where a late one is worse than a lost one.
pub(crate) const MOUSE: &str = "mouse";

/// How long to wait for a keyframe before asking again.
const KEYFRAME_RETRY: Duration = Duration::from_millis(500);
/// A move may be lost, so the pointer's resting place is sent again this long after.
const REST: Duration = Duration::from_millis(60);
const REST_REPEATS: u8 = 2;
/// SCTP sends a lost packet again after a second at the earliest, or at once when the
/// host has confirmed three later ones. After a single key press there are no later
/// ones, so while the host hasn't confirmed the input we send some that say nothing.
const NUDGE_AFTER: Duration = Duration::from_millis(40);
const NUDGE_EVERY: Duration = Duration::from_millis(15);
const NUDGES: u8 = 64;
/// Hosts skip a message that starts with a byte they don't know.
const NUDGE: &[u8] = &[0];
/// Moves waiting to be sent, in bytes, before newer ones replace them instead.
const MOUSE_BACKLOG: usize = 256;

pub(crate) struct Setup {
    pub rtc: Rtc,
    pub video: Mid,
    pub udp: std::net::UdpSocket,
    /// The screen's size in pixels, until the first picture tells.
    pub size: (u32, u32),
    pub decoder: Box<dyn VideoDecoder>,
    pub sink: Arc<dyn FrameSink>,
    pub http: Http,
    /// Where to tell the host that the session is over.
    pub end_path: Option<String>,
}

/// Whether the media path came up, or why not.
type Ready = Result<(), String>;

/// Starts the session's threads. The receiver gets one message, when the media path
/// is up or has failed.
pub(crate) fn start(setup: Setup) -> io::Result<(UnboundedSender<Command>, Receiver<Ready>)> {
    let (commands, queue) = unbounded_channel();
    let (ready_tx, ready) = sync_channel(1);
    let decoder_commands = commands.clone();
    std::thread::Builder::new().name("rz-tr-session".into()).spawn(move || run(setup, decoder_commands, queue, ready_tx))?;
    Ok((commands, ready))
}

fn run(setup: Setup, commands: UnboundedSender<Command>, queue: UnboundedReceiver<Command>, ready: SyncSender<Ready>) {
    let Setup { rtc, video, udp, size, decoder, sink, http, end_path } = setup;
    let failed = ready.clone();
    let ended = (|| -> io::Result<(bool, Option<String>)> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let (frames, decoder_thread) = video::start(decoder, sink.clone(), commands)?;
        let ended = runtime.block_on(async {
            let local = udp.local_addr()?;
            let mut input = Input::default();
            input.set_size(size.0, size.1);
            let mut s = Session {
                rtc,
                udp: tokio::net::UdpSocket::from_std(udp)?,
                local,
                video,
                frames,
                keyframe: Keyframe::Wanted { ask_at: Instant::now() + 2 * KEYFRAME_RETRY },
                input,
                input_channel: None,
                mouse_channel: None,
                unsent: VecDeque::new(),
                hover: None,
                rest: None,
                nudge: None,
                ready: Some(ready),
            };
            let reason = s.run(queue).await;
            Ok((s.ready.is_none(), reason))
        });
        // The session dropped its end of the queue: the decoder finishes and stops,
        // so no picture comes after the end is announced.
        let _ = decoder_thread.join();
        ended
    })();
    match ended.unwrap_or_else(|e| (false, Some(e.to_string()))) {
        (true, reason) => sink.on_ended(SessionEnd::Ended(reason)),
        // `connect` is still waiting and reports it, or has given up already.
        (false, reason) => drop(failed.try_send(Err(reason.unwrap_or_default()))),
    }
    if let Some(path) = end_path {
        let _ = http.request("DELETE", &path, None); // it notices by itself, only later
    }
}

enum Keyframe {
    /// Pictures decode; go on.
    Have,
    /// Nothing decodes until one arrives; ask for it at this time.
    Wanted { ask_at: Instant },
}

struct Session {
    rtc: Rtc,
    udp: tokio::net::UdpSocket,
    local: SocketAddr,
    video: Mid,
    frames: SyncSender<Frame>,
    keyframe: Keyframe,
    input: Input,
    input_channel: Option<ChannelId>,
    mouse_channel: Option<ChannelId>,
    /// Input that must arrive, not yet handed to the channel.
    unsent: VecDeque<Vec<u8>>,
    /// The newest pointer move not yet sent.
    hover: Option<Vec<u8>>,
    /// When to repeat the pointer's position, and how many times more.
    rest: Option<(Instant, u8)>,
    /// When to nudge the host if input is still unconfirmed, and how many times more.
    nudge: Option<(Instant, u8)>,
    /// Taken when the media path is up.
    ready: Option<SyncSender<Ready>>,
}

/// Why the loop stopped: the text for the person, or `None` when they ended it.
struct End(Option<String>);

impl End {
    fn because(reason: impl ToString) -> End {
        End(Some(reason.to_string()))
    }
}

impl Session {
    async fn run(&mut self, mut commands: UnboundedReceiver<Command>) -> Option<String> {
        let End(reason) = loop {
            if let Err(end) = self.step(&mut commands).await {
                break end;
            }
        };
        // Tell the host over the wire too; whatever is left is only goodbyes.
        if self.rtc.close().is_ok() {
            while let Ok(Output::Transmit(t)) = self.rtc.poll_output() {
                let _ = self.udp.try_send_to(&t.contents, t.destination);
            }
        }
        reason
    }

    /// Waits for one thing to happen and handles it.
    async fn step(&mut self, commands: &mut UnboundedReceiver<Command>) -> Result<(), End> {
        self.send_input()?;
        let wake = self.advance()?;
        let own = [self.ask_keyframe_at(), self.rest.map(|(at, _)| at), self.nudge.map(|(at, _)| at)];
        let wake = own.into_iter().flatten().fold(wake, Instant::min);
        let mut packet = [0u8; 2048];
        tokio::select! {
            r = self.udp.recv_from(&mut packet) => {
                let mut next = r;
                // A picture is many packets: take what has arrived before sleeping again.
                for _ in 0..256 {
                    match next {
                        Ok((n, from)) => self.on_packet(&packet[..n], from)?,
                        // An ICMP answer to something we sent; not the end of the path.
                        Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::ConnectionReset) => {}
                        Err(e) => return Err(End::because(format!("network: {e}"))),
                    }
                    next = match self.udp.try_recv_from(&mut packet) {
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        r => r,
                    };
                }
            }
            c = commands.recv() => self.on_command(c.unwrap_or(Command::Close))?,
            _ = tokio::time::sleep_until(wake.into()) => {
                let now = Instant::now();
                self.rtc.handle_input(str0m::Input::Timeout(now)).map_err(End::because)?;
                self.advance()?;
                if self.ask_keyframe_at().is_some_and(|at| at <= now) {
                    self.ask_keyframe()?;
                }
                if let Some((at, left)) = self.rest && at <= now {
                    self.rest = (left > 1).then(|| (now + REST, left - 1));
                    let again = self.input.moved();
                    self.queue(vec![again], false);
                }
                if let Some((at, left)) = self.nudge && at <= now {
                    self.nudge = (left > 1).then(|| (now + NUDGE_EVERY, left - 1));
                    self.nudge_host()?;
                }
            }
        }
        Ok(())
    }

    /// Sends and handles everything the WebRTC state has to say, and returns when it
    /// next wants to be woken. Must follow every change to that state.
    fn advance(&mut self) -> Result<Instant, End> {
        loop {
            match self.rtc.poll_output().map_err(End::because)? {
                Output::Timeout(at) => return Ok(at),
                // A full socket buffer is packet loss, which the protocols above handle.
                Output::Transmit(t) => drop(self.udp.try_send_to(&t.contents, t.destination)),
                Output::Event(e) => self.on_event(e)?,
            }
        }
    }

    fn on_packet(&mut self, packet: &[u8], from: SocketAddr) -> Result<(), End> {
        let Ok(receive) = Receive::new(Protocol::Udp, from, self.local, packet) else {
            return Ok(()); // not WebRTC
        };
        let input = str0m::Input::Receive(Instant::now(), receive);
        if self.rtc.accepts(&input) {
            self.rtc.handle_input(input).map_err(End::because)?;
            self.advance()?;
        }
        Ok(())
    }

    fn on_event(&mut self, event: Event) -> Result<(), End> {
        match event {
            Event::Connected => {
                if let Some(ready) = self.ready.take() {
                    let _ = ready.try_send(Ok(()));
                }
            }
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => return Err(End::because("the connection was lost")),
            Event::Closed => return Err(End::because("the host ended the session")),
            Event::MediaData(d) if d.mid == self.video => self.on_picture(d),
            Event::ChannelOpen(id, label) => match label.as_str() {
                INPUT => self.input_channel = Some(id),
                MOUSE => self.mouse_channel = Some(id),
                _ => {}
            },
            Event::ChannelClose(id) if Some(id) == self.input_channel => return Err(End::because("the host ended the session")),
            Event::ChannelData(d) if !d.binary => match d.data.as_slice() {
                b"session-replaced" => return Err(End::because("another device took over this machine's screen")),
                b"direction-switched" => return Err(End::because("the host started controlling another machine")),
                b"display-configuration-changed" => return Err(End::because("the host's screens changed; connect again")),
                _ => {}
            },
            _ => {}
        }
        Ok(())
    }

    fn on_picture(&mut self, d: MediaData) {
        if !d.contiguous {
            video::note("pictures lost on the way");
            self.want_keyframe();
        }
        if matches!(self.keyframe, Keyframe::Wanted { .. }) {
            if !d.is_keyframe() {
                return;
            }
            self.keyframe = Keyframe::Have;
        }
        match self.frames.try_send(Frame { data: d.data, received: d.network_time }) {
            // The decoder stopped only if it crashed; the session is of no use then,
            // but the keyframe requests make that visible and the person can close it.
            Ok(()) => {}
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => self.want_keyframe(),
        }
    }

    fn want_keyframe(&mut self) {
        if matches!(self.keyframe, Keyframe::Have) {
            self.keyframe = Keyframe::Wanted { ask_at: Instant::now() };
        }
    }

    fn ask_keyframe_at(&self) -> Option<Instant> {
        match self.keyframe {
            Keyframe::Wanted { ask_at } if self.rtc.is_connected() => Some(ask_at),
            _ => None,
        }
    }

    fn ask_keyframe(&mut self) -> Result<(), End> {
        self.keyframe = Keyframe::Wanted { ask_at: Instant::now() + KEYFRAME_RETRY };
        video::note("asking for a keyframe");
        if let Some(mut w) = self.rtc.writer(self.video) {
            // Fails before the first packet: there is no stream yet to ask about.
            let _ = w.request_keyframe(None, KeyframeRequestKind::Pli);
        }
        self.advance().map(drop)
    }

    fn on_command(&mut self, c: Command) -> Result<(), End> {
        match c {
            Command::Pointer { x, y, buttons } => {
                let messages = self.input.pointer(x, y, buttons);
                self.queue(messages, true);
            }
            Command::Key { usage, text, down } => {
                let messages = self.input.key(usage, text.as_deref(), down);
                self.queue(messages, false);
            }
            Command::Text(text) => {
                let messages = self.input.text(&text);
                self.queue(messages, false);
            }
            Command::Size(w, h) => self.input.set_size(w, h),
            Command::Lost => self.want_keyframe(),
            Command::Close => return Err(End(None)),
        }
        Ok(())
    }

    /// `pointer`: the messages come from the pointer moving, not from a repeat or a key.
    fn queue(&mut self, messages: Vec<Message>, pointer: bool) {
        for m in messages {
            match m {
                Message::Hover(m) => {
                    self.hover = Some(m);
                    if pointer {
                        self.rest = Some((Instant::now() + REST, REST_REPEATS));
                    }
                }
                Message::Reliable(m) => {
                    if pointer {
                        // It carries the pointer's position itself, and a newer one.
                        (self.hover, self.rest) = (None, None);
                    }
                    self.unsent.push_back(m);
                }
            }
        }
    }

    fn send_input(&mut self) -> Result<(), End> {
        while let (Some(id), Some(m)) = (self.input_channel, self.unsent.front()) {
            let Some(mut channel) = self.rtc.channel(id) else { break };
            if !channel.write(true, m).map_err(End::because)? {
                break; // full; the rest goes when the host has taken some
            }
            self.unsent.pop_front();
            self.nudge = Some((Instant::now() + NUDGE_AFTER, NUDGES));
            self.advance()?;
        }
        if let (Some(id), Some(m)) = (self.mouse_channel, &self.hover)
            && let Some(mut channel) = self.rtc.channel(id)
            && channel.buffered_amount() < MOUSE_BACKLOG
            && channel.write(true, m).map_err(End::because)?
        {
            self.hover = None;
            self.advance()?;
        }
        Ok(())
    }

    /// Sends a packet that says nothing if the host hasn't confirmed all input yet.
    fn nudge_host(&mut self) -> Result<(), End> {
        let (Some(input), Some(mouse)) = (self.input_channel, self.mouse_channel) else { return Ok(()) };
        // The amount counts what is sent but not confirmed, too.
        if self.rtc.channel(input).is_none_or(|mut c| c.buffered_amount() == 0) {
            self.nudge = None;
        } else if let Some(mut channel) = self.rtc.channel(mouse) {
            channel.write(true, NUDGE).map_err(End::because)?;
            self.advance()?;
        }
        Ok(())
    }
}
