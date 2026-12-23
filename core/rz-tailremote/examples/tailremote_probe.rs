//! Connects to a TailRemote host, reports what arrives and saves the last picture.
//!
//! RZ_ACCESS_CODE=... cargo run --release -p rz-tailremote --example tailremote_probe -- \
//!     <host> [--port P] [--fps 60] [--seconds 5] [--png FILE] [--type TEXT] \
//!     [--lag N] [--region X,Y,W,H]
//!
//! `--lag N` presses a key N times and times each press until its pixels are here;
//! have a terminal or an empty text field focused on the host. `--region` looks for
//! them in that part of the screen only, for when something else is moving.

use anyhow::{Context, Result, anyhow, bail};
use rz_common::{FrameSink, SessionEnd, Socket};
use rz_tailremote::{SERVE_PORT, ShowPicture, TailRemoteOptions, VideoDecoder};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod decoder {
    use super::*;

    pub struct Decoder(rz_rdp::VtDecoder);

    impl Decoder {
        pub fn new() -> Result<Decoder> {
            Ok(Decoder(rz_rdp::VtDecoder::new_bgra()))
        }
    }

    impl VideoDecoder for Decoder {
        fn decode(&mut self, data: &[u8], show: Option<&mut ShowPicture<'_>>) -> Result<(), String> {
            self.0.decode_bgra(data, show.map(|s| s as _)).map_err(|e| e.to_string())
        }
    }
}

/// An `ffmpeg` process: H.264 in, one PAM image out per picture. Its pipes add a few
/// milliseconds a real client doesn't have.
#[cfg(not(any(target_os = "macos", target_os = "ios")))]
mod decoder {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::mpsc::{Receiver, channel};

    struct Picture {
        size: (usize, usize),
        bgra: Vec<u8>,
    }

    pub struct Decoder {
        process: Child,
        input: ChildStdin,
        pictures: Receiver<Picture>,
    }

    impl Decoder {
        pub fn new() -> Result<Decoder> {
            let args = "-v error -flags low_delay -probesize 32 -analyzeduration 0 -threads 1 -f h264 -i pipe:0 \
                        -fps_mode passthrough -c:v pam -pix_fmt rgba -f image2pipe -flush_packets 1 pipe:1";
            let mut process = Command::new("ffmpeg")
                .args(args.split_whitespace())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .context("this needs ffmpeg installed")?;
            let input = process.stdin.take().context("ffmpeg input")?;
            let mut output = BufReader::with_capacity(1 << 20, process.stdout.take().context("ffmpeg output")?);
            let (tx, pictures) = channel();
            std::thread::spawn(move || while read_pam(&mut output).is_some_and(|p| tx.send(p).is_ok()) {});
            Ok(Decoder { process, input, pictures })
        }
    }

    impl VideoDecoder for Decoder {
        fn decode(&mut self, data: &[u8], show: Option<&mut ShowPicture<'_>>) -> Result<(), String> {
            // ffmpeg takes a picture as complete when the next one starts, so say at
            // once that it does: an access unit delimiter.
            let sent = self.input.write_all(data).and_then(|()| self.input.write_all(&[0, 0, 0, 1, 9, 0xF0]));
            sent.and_then(|()| self.input.flush()).map_err(|e| format!("ffmpeg: {e}"))?;
            // While it starts up it takes a few pictures before giving the first back.
            let Ok(mut newest) = self.pictures.recv_timeout(Duration::from_millis(300)) else { return Ok(()) };
            while let Ok(p) = self.pictures.try_recv() {
                newest = p;
            }
            if let Some(show) = show {
                show(newest.size.0 as u32, newest.size.1 as u32, &newest.bgra, newest.size.0 * 4);
            }
            Ok(())
        }
    }

    impl Drop for Decoder {
        fn drop(&mut self) {
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }

    fn read_pam(r: &mut impl BufRead) -> Option<Picture> {
        let mut size = (0, 0);
        loop {
            let mut line = String::new();
            r.read_line(&mut line).ok().filter(|&n| n > 0)?;
            match line.trim_end().split_once(' ') {
                Some(("WIDTH", n)) => size.0 = n.parse().ok()?,
                Some(("HEIGHT", n)) => size.1 = n.parse().ok()?,
                None if line == "ENDHDR\n" => break,
                _ => {}
            }
        }
        let mut bgra = vec![0; size.0 * size.1 * 4];
        r.read_exact(&mut bgra).ok()?;
        bgra.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
        Some(Picture { size, bgra })
    }
}

#[derive(Default)]
struct Screen {
    size: (u32, u32),
    bgra: Vec<u8>,
    pictures: u32,
    /// Where to look for changes: x, y, width, height.
    region: Option<[usize; 4]>,
    /// When a picture last differed clearly from the one before it.
    changed: Option<Instant>,
    end: Option<SessionEnd>,
}

#[derive(Default)]
struct Sink {
    screen: Mutex<Screen>,
    news: Condvar,
}

impl FrameSink for Sink {
    fn on_resize(&self, w: u32, h: u32) {
        println!("screen {w}x{h}");
        let mut s = self.screen.lock().unwrap();
        s.size = (w, h);
        s.bgra = vec![0; (w * h * 4) as usize];
    }
    fn on_frame(&self, _: u32, _: u32, _: u32, _: u32, bgra: Vec<u8>) {
        let mut s = self.screen.lock().unwrap();
        // Compression alone moves pixels a little; a typed letter moves some a lot.
        let width = s.size.0 as usize;
        let [x, y, w, h] = s.region.unwrap_or([0, 0, width, s.size.1 as usize]);
        let rows = s.bgra.chunks_exact(width * 4).zip(bgra.chunks_exact(width * 4)).skip(y).take(h);
        let pixels = rows.flat_map(|(a, b)| a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0).skip(x).take(w));
        let moved = pixels.filter(|(a, b)| a[1].abs_diff(b[1]) > 60).count();
        if moved > 15 {
            s.changed = Some(Instant::now());
        }
        s.bgra = bgra;
        s.pictures += 1;
        self.news.notify_all();
    }
    fn on_clipboard(&self, _: String) {}
    fn on_closed(&self, _: Option<String>) {}
    fn on_ended(&self, end: SessionEnd) {
        self.screen.lock().unwrap().end = Some(end);
        self.news.notify_all();
    }
}

impl Sink {
    /// Waits until `done`, at most `limit`; false if it never was.
    fn wait(&self, limit: Duration, done: impl Fn(&Screen) -> bool) -> bool {
        let s = self.screen.lock().unwrap();
        !self.news.wait_timeout_while(s, limit, |s| !done(s) && s.end.is_none()).unwrap().1.timed_out()
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let host = args.next().context("usage: tailremote_probe <host> [--port P] [--fps N] [--seconds N] [--png FILE] [--type TEXT] [--lag N] [--region X,Y,W,H]")?;
    let (mut port, mut fps, mut seconds, mut png, mut text, mut lag, mut region) = (SERVE_PORT, 60, 5, None, None, 0u32, None);
    while let Some(flag) = args.next() {
        let value = args.next().with_context(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--port" => port = value.parse()?,
            "--fps" => fps = value.parse()?,
            "--seconds" => seconds = value.parse()?,
            "--png" => png = Some(value),
            "--type" => text = Some(value),
            "--lag" => lag = value.parse()?,
            "--region" => {
                let numbers = value.split(',').map(str::parse).collect::<Result<Vec<usize>, _>>()?;
                region = Some(numbers.try_into().map_err(|_| anyhow!("--region needs X,Y,W,H"))?);
            }
            _ => bail!("unknown option {flag}"),
        }
    }
    let address = format!("{host}:{port}");
    let opts = TailRemoteOptions { host, port, access_code: std::env::var("RZ_ACCESS_CODE").unwrap_or_default(), fps };
    let sink = Arc::new(Sink { screen: Mutex::new(Screen { region, ..Screen::default() }), ..Sink::default() });
    let started = Instant::now();
    let dial = Box::new(move || Socket::connect_tcp(&address, Duration::from_secs(10)));
    let session = rz_tailremote::connect(dial, &opts, Box::new(decoder::Decoder::new()?), sink.clone())?;
    println!("connected in {:?}", started.elapsed());
    if !sink.wait(Duration::from_secs(10), |s| s.pictures > 0) {
        bail!("no picture in 10 seconds");
    }
    println!("first picture after {:?}", started.elapsed());

    if let Some(text) = text {
        session.type_text(&text);
    }
    if lag > 0 {
        std::thread::sleep(Duration::from_secs(1));
        let mut times = Vec::new();
        for i in 0..lag {
            // An "x", then Backspace, so the line never grows.
            let (usage, text) = if i % 2 == 0 { (0x1B, Some("x")) } else { (0x2A, None) };
            sink.screen.lock().unwrap().changed = None;
            let pressed = Instant::now();
            session.key(usage, text, true);
            session.key(usage, None, false);
            sink.wait(Duration::from_secs(2), |s| s.changed.is_some());
            match sink.screen.lock().unwrap().changed {
                Some(at) => times.push(at - pressed),
                None => println!("press {i}: nothing changed"),
            }
            std::thread::sleep(Duration::from_millis(150 + u64::from(i) * 7 % 40)); // off the frame clock
        }
        times.sort();
        let at = |share: usize| times.get(times.len() * share / 100).copied().unwrap_or_default();
        let slow = times.iter().filter(|t| **t > Duration::from_millis(500)).count();
        println!(
            "key to pixels: {} of {lag}, median {:?}, 90 % within {:?}, worst {:?}, {slow} over 500 ms",
            times.len(), at(50), at(90), times.last()
        );
    }
    let before = sink.screen.lock().unwrap().pictures;
    let since = Instant::now();
    sink.wait(Duration::from_secs(seconds), |_| false);
    let s = sink.screen.lock().unwrap();
    println!("{:.1} pictures/s", f64::from(s.pictures - before) / since.elapsed().as_secs_f64());
    if let Some(file) = png {
        let rgba = s.bgra.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], 255]).collect();
        image::RgbaImage::from_raw(s.size.0, s.size.1, rgba).ok_or_else(|| anyhow!("picture size"))?.save(&file)?;
        println!("saved {file}");
    }
    if let Some(end) = &s.end {
        bail!("ended early: {end:?}");
    }
    drop(s);
    session.close();
    sink.wait(Duration::from_secs(5), |s| s.end.is_some());
    println!("ended: {:?}", sink.screen.lock().unwrap().end);
    Ok(())
}
