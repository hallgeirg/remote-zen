//! The decoder's thread: every picture is decoded (later ones build on it), but
//! only the newest is shown when several are waiting.

use crate::{Command, VideoDecoder};
use rz_common::FrameSink;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

/// How many pictures may wait. A decoder this far behind won't catch up by itself.
const QUEUE: usize = 30;

/// Show a picture at least this often, even when the decoder never catches up.
const SHOW_AT_LEAST: Duration = Duration::from_millis(100);

pub(crate) struct Frame {
    pub data: Arc<[u8]>,
    /// When its first packet arrived.
    pub received: Instant,
}

pub(crate) fn start(
    decoder: Box<dyn VideoDecoder>,
    sink: Arc<dyn FrameSink>,
    session: UnboundedSender<Command>,
) -> std::io::Result<(SyncSender<Frame>, JoinHandle<()>)> {
    let (tx, rx) = sync_channel(QUEUE);
    let thread = std::thread::Builder::new().name("rz-tr-video".into()).spawn(move || run(decoder, &*sink, &session, &rx))?;
    Ok((tx, thread))
}

fn run(mut decoder: Box<dyn VideoDecoder>, sink: &dyn FrameSink, session: &UnboundedSender<Command>, frames: &Receiver<Frame>) {
    let mut size = (0, 0);
    let mut shown = Instant::now();
    let mut stats = Stats::new();
    let mut next = frames.recv().ok();
    while let Some(frame) = next.take() {
        next = frames.try_recv().ok();
        let start = Instant::now();
        let wanted = next.is_none() || start.duration_since(shown) >= SHOW_AT_LEAST;
        let mut waited = None;
        let mut show = |w: u32, h: u32, bgra: &[u8], stride: usize| {
            if size != (w, h) {
                size = (w, h);
                sink.on_resize(w, h);
                let _ = session.send(Command::Size(w, h));
            }
            sink.on_frame_in_place(0, 0, w, h, bgra, stride);
            shown = Instant::now();
            waited = Some(frame.received.elapsed());
        };
        let result = decoder.decode(&frame.data, if wanted { Some(&mut show) } else { None });
        stats.add(frame.data.len(), start.elapsed(), waited);
        if let Err(e) = result {
            note(&format!("decoder: {e}"));
            let _ = session.send(Command::Lost);
        }
        if next.is_none() {
            next = frames.recv().ok();
        }
    }
}

fn stats_wanted() -> bool {
    static WANTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WANTED.get_or_init(|| std::env::var_os("RZ_TR_STATS").is_some())
}

/// Something out of the ordinary, for `RZ_TR_STATS=1`.
pub(crate) fn note(what: &str) {
    if stats_wanted() {
        eprintln!("tr: {what}");
    }
}

/// `RZ_TR_STATS=1`: once a second, what the decoder did.
struct Stats {
    since: Instant,
    frames: u32,
    shown: u32,
    bytes: usize,
    decode: Duration,
    wait: Duration,
}

impl Stats {
    fn new() -> Stats {
        Stats { since: Instant::now(), frames: 0, shown: 0, bytes: 0, decode: Duration::ZERO, wait: Duration::ZERO }
    }

    fn add(&mut self, bytes: usize, decode: Duration, shown_after: Option<Duration>) {
        self.frames += 1;
        self.bytes += bytes;
        self.decode += decode;
        if let Some(d) = shown_after {
            self.shown += 1;
            self.wait += d;
        }
        let period = self.since.elapsed();
        if stats_wanted() && period >= Duration::from_secs(1) {
            let ms = |d: Duration, n: u32| d.as_secs_f64() * 1e3 / f64::from(n.max(1));
            eprintln!(
                "tr: {:.0} fps ({} shown) {:.1} Mbit/s decode+show {:.1} ms, first packet to shown {:.1} ms",
                f64::from(self.frames) / period.as_secs_f64(),
                self.shown,
                self.bytes as f64 * 8e-6 / period.as_secs_f64(),
                ms(self.decode, self.frames),
                ms(self.wait, self.shown),
            );
            *self = Stats::new();
        }
    }
}
