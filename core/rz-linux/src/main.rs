//! Remote Zen for Linux: one VNC desktop at a time, on the shared Rust core.
//!
//!   remote-zen                          open the window, type a host, Connect
//!   remote-zen --connect HOST[:PORT]    fill in the host and connect right away
//!   remote-zen --username NAME          for Macs (Apple login) and wayvnc
//!   remote-zen --version
//!
//! Smoke test (used by scripts/linux-smoke.sh against a local test screen):
//!   --smoke-screenshot FILE.png         after the first pictures, save the window as PNG and quit
//!   --smoke-timeout SECONDS             give up (exit 1) after this long, default 30
//!
//! Passwords are typed in the window only, kept in memory for the session and
//! never written anywhere.

use eframe::egui;
use rz_common::TrustStore;
use rz_linux::session::{self, ConnectError, Connection, Endpoint};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const APP_ID: &str = "remote-zen";

#[derive(Default)]
struct Args {
    connect: Option<String>,
    username: String,
    smoke_screenshot: Option<PathBuf>,
    smoke_timeout: Duration,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args { smoke_timeout: Duration::from_secs(30), ..Default::default() };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--connect" => a.connect = Some(value("--connect")?),
            "--username" => a.username = value("--username")?,
            "--smoke-screenshot" => a.smoke_screenshot = Some(PathBuf::from(value("--smoke-screenshot")?)),
            "--smoke-timeout" => {
                let s = value("--smoke-timeout")?;
                a.smoke_timeout = Duration::from_secs(s.parse().map_err(|_| format!("not a number of seconds: {s}"))?);
            }
            "--version" | "-V" => {
                println!("remote-zen {} (rz-linux, VNC)", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "--help" | "-h" => {
                println!("usage: remote-zen [--connect HOST[:PORT]] [--username NAME] [--smoke-screenshot FILE.png] [--smoke-timeout SECONDS]");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if a.smoke_screenshot.is_some() && a.connect.is_none() {
        return Err("--smoke-screenshot needs --connect".into());
    }
    Ok(a)
}

/// Opens the trust store, creating its folder readable by this user only.
fn open_trust_store() -> TrustStore {
    let path = session::default_trust_path();
    if let Some(dir) = path.parent() {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    TrustStore::open(path)
}

enum Phase {
    Idle,
    Connecting(Receiver<Result<Connection, ConnectError>>),
    /// A TLS server we have not seen: its fingerprint, waiting for the person.
    AskTrust { endpoint: String, fingerprint: String },
    Connected(Connection),
}

struct Smoke {
    path: PathBuf,
    deadline: Instant,
    requested: bool,
    /// Set by the screenshot callback: Ok(path) or Err(message).
    done: Arc<Mutex<Option<Result<String, String>>>>,
    exit: Arc<AtomicI32>,
}

struct App {
    host: String,
    username: String,
    password: String,
    phase: Phase,
    status: String,
    error: Option<String>,
    store: Arc<TrustStore>,
    texture: Option<egui::TextureHandle>,
    texture_generation: u64,
    drawn_frames: u32,
    last_pointer: Option<(u16, u16, u8)>,
    held_keys: HashSet<u16>,
    smoke: Option<Smoke>,
}

impl App {
    fn new(args: Args, exit: Arc<AtomicI32>) -> App {
        if args.smoke_screenshot.is_some() {
            exit.store(1, Ordering::SeqCst); // a smoke run passes only once its screenshot is saved
        }
        let smoke = args.smoke_screenshot.map(|path| Smoke {
            path,
            deadline: Instant::now() + args.smoke_timeout,
            requested: false,
            done: Arc::new(Mutex::new(None)),
            exit,
        });
        App {
            host: args.connect.clone().unwrap_or_default(),
            username: args.username,
            password: String::new(),
            phase: Phase::Idle,
            status: "Not connected".into(),
            error: None,
            store: Arc::new(open_trust_store()),
            texture: None,
            texture_generation: 0,
            drawn_frames: 0,
            last_pointer: None,
            held_keys: HashSet::new(),
            smoke,
        }
    }

    fn connect(&mut self, ctx: &egui::Context) {
        self.error = None;
        let endpoint = match Endpoint::parse(&self.host) {
            Ok(e) => e,
            Err(m) => {
                self.error = Some(m);
                return;
            }
        };
        let (tx, rx) = channel();
        let (store, user, pass) = (self.store.clone(), self.username.clone(), self.password.clone());
        let repaint_ctx = ctx.clone();
        let wake = ctx.clone();
        std::thread::Builder::new()
            .name("rz-connect".into())
            .spawn(move || {
                let repaint: session::Repaint = Arc::new(move || repaint_ctx.request_repaint());
                let _ = tx.send(session::connect(&endpoint, &user, &pass, store, repaint));
                wake.request_repaint();
            })
            .expect("spawn connect thread");
        self.status = format!("Connecting to {}…", self.host.trim());
        self.phase = Phase::Connecting(rx);
    }

    fn disconnect(&mut self) {
        if let Phase::Connected(c) = std::mem::replace(&mut self.phase, Phase::Idle) {
            self.release_input(&c);
            c.disconnect();
        }
        self.texture = None;
        self.drawn_frames = 0;
        self.status = "Disconnected".into();
    }

    /// Lets go of every key and button we pressed on the remote side.
    fn release_input(&mut self, c: &Connection) {
        for k in self.held_keys.drain() {
            let _ = c.session.key(k, None, false);
        }
        if let Some((x, y, b)) = self.last_pointer.take()
            && b != 0
        {
            let _ = c.session.pointer(x, y, 0);
        }
    }

    /// Moves state forward: connect results and the session ending.
    fn poll(&mut self) {
        if let Phase::Connecting(rx) = &self.phase {
            match rx.try_recv() {
                Ok(Ok(c)) => {
                    self.status = format!("Connected to {} ({}): {}", c.endpoint.socket_addr(), c.server_name(), c.security());
                    self.phase = Phase::Connected(c);
                }
                Ok(Err(ConnectError::Untrusted { endpoint, fingerprint })) => {
                    self.status = "Waiting for you to check the server's certificate".into();
                    self.phase = Phase::AskTrust { endpoint, fingerprint };
                }
                Ok(Err(e)) => {
                    self.error = Some(e.to_string());
                    self.status = "Not connected".into();
                    self.phase = Phase::Idle;
                }
                Err(_) => {}
            }
        }
        let closed = match &self.phase {
            Phase::Connected(c) => c.screen.lock().unwrap().closed.clone(),
            _ => None,
        };
        if let Some(reason) = closed {
            self.phase = Phase::Idle;
            self.texture = None;
            self.held_keys.clear();
            self.last_pointer = None;
            match reason {
                Some(r) => {
                    self.error = Some(format!("Connection ended: {r}"));
                    self.status = "Not connected".into();
                }
                None => self.status = "Disconnected (the server closed the session)".into(),
            }
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let busy = !matches!(self.phase, Phase::Idle);
            ui.add_enabled_ui(!busy, |ui| {
                ui.label("Host");
                ui.add(egui::TextEdit::singleline(&mut self.host).hint_text("host or host:port").desired_width(200.0));
                ui.label("User");
                ui.add(egui::TextEdit::singleline(&mut self.username).hint_text("Mac or wayvnc only").desired_width(120.0));
                ui.label("Password");
                ui.add(egui::TextEdit::singleline(&mut self.password).password(true).desired_width(120.0));
            });
            match self.phase {
                Phase::Idle => {
                    if ui.button("Connect").clicked() {
                        let ctx = ui.ctx().clone();
                        self.connect(&ctx);
                    }
                }
                Phase::Connecting(_) => {
                    ui.spinner();
                }
                Phase::AskTrust { .. } => {}
                Phase::Connected(_) => {
                    if ui.button("Disconnect").clicked() {
                        self.disconnect();
                    }
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label(&self.status);
            if let Some(e) = &self.error {
                ui.colored_label(egui::Color32::from_rgb(220, 70, 60), e);
            }
        });
    }

    fn trust_prompt(&mut self, ui: &mut egui::Ui) {
        let Phase::AskTrust { endpoint, fingerprint } = &self.phase else { return };
        let (endpoint, fingerprint) = (endpoint.clone(), fingerprint.clone());
        ui.add_space(20.0);
        ui.heading("First connection to this server");
        ui.label(format!("{endpoint} presented a certificate with this fingerprint:"));
        ui.monospace(&fingerprint);
        ui.label("Compare it with the server's own fingerprint before you trust it. Remote Zen remembers it and refuses the server if it ever changes.");
        ui.horizontal(|ui| {
            if ui.button("Trust and connect").clicked() {
                match session::trust(&self.store, &endpoint, &fingerprint) {
                    Ok(()) => {
                        let ctx = ui.ctx().clone();
                        self.phase = Phase::Idle;
                        self.connect(&ctx);
                    }
                    Err(e) => {
                        self.error = Some(format!("Could not save the trust store: {e}"));
                        self.phase = Phase::Idle;
                    }
                }
            }
            if ui.button("Cancel").clicked() {
                self.phase = Phase::Idle;
                self.status = "Not connected (certificate not trusted)".into();
            }
        });
    }

    fn desktop(&mut self, ui: &mut egui::Ui) {
        let Phase::Connected(c) = &self.phase else { return };
        {
            let s = c.screen.lock().unwrap();
            if s.width == 0 || s.height == 0 {
                return;
            }
            if self.texture.is_none() || s.generation != self.texture_generation {
                let image = egui::ColorImage::from_rgba_unmultiplied([s.width as usize, s.height as usize], &s.rgba);
                match &mut self.texture {
                    Some(t) => t.set(image, egui::TextureOptions::LINEAR),
                    None => self.texture = Some(ui.ctx().load_texture("remote-desktop", image, egui::TextureOptions::LINEAR)),
                }
                self.texture_generation = s.generation;
            }
        }
        let Some(tex) = &self.texture else { return };
        let size = tex.resolution_vec2();
        // Fit the whole remote screen in the space, keeping its shape.
        let avail = ui.available_size();
        let scale = (avail.x / size.x).min(avail.y / size.y).min(1.0).max(0.05);
        let shown = size * scale;
        let resp = ui.add(egui::Image::new(egui::load::SizedTexture::new(tex.id(), shown)).sense(egui::Sense::click_and_drag()));
        self.drawn_frames = self.drawn_frames.saturating_add(1);
        self.forward_input(ui, &resp, size, scale);
    }

    fn forward_input(&mut self, ui: &mut egui::Ui, resp: &egui::Response, size: egui::Vec2, scale: f32) {
        let Phase::Connected(c) = &self.phase else { return };
        let (focused, events, pointer, buttons, scroll) = ui.input(|i| {
            let mut b = 0u8;
            if i.pointer.button_down(egui::PointerButton::Primary) {
                b |= 1;
            }
            if i.pointer.button_down(egui::PointerButton::Middle) {
                b |= 2;
            }
            if i.pointer.button_down(egui::PointerButton::Secondary) {
                b |= 4;
            }
            let wheel: f32 = i
                .events
                .iter()
                .map(|e| match e {
                    egui::Event::MouseWheel { delta, .. } => delta.y,
                    _ => 0.0,
                })
                .sum();
            (i.focused, i.events.clone(), i.pointer.latest_pos(), b, wheel)
        });
        if !focused {
            let held: Vec<u16> = self.held_keys.drain().collect();
            for k in held {
                let _ = c.session.key(k, None, false);
            }
            return;
        }
        // Pointer: only over the picture (or while a button is held from a press on it).
        if let Some(p) = pointer
            && (resp.hovered() || resp.dragged())
        {
            let local = (p - resp.rect.min) / scale;
            let x = local.x.clamp(0.0, size.x - 1.0) as u16;
            let y = local.y.clamp(0.0, size.y - 1.0) as u16;
            if self.last_pointer != Some((x, y, buttons)) {
                let _ = c.session.pointer(x, y, buttons);
                self.last_pointer = Some((x, y, buttons));
            }
            if scroll != 0.0 {
                let wheel = if scroll > 0.0 { 8 } else { 16 }; // buttons 4 (up) and 5 (down)
                let _ = c.session.pointer(x, y, buttons | wheel);
                let _ = c.session.pointer(x, y, buttons);
            }
        }
        // Keys go to the remote side unless a text field here has the keyboard.
        if ui.ctx().egui_wants_keyboard_input() {
            return;
        }
        for e in events {
            match e {
                egui::Event::Text(t) => {
                    let _ = c.session.type_text(&t);
                }
                egui::Event::Key { key, pressed, modifiers, .. } => {
                    if let Some(hid) = special_hid(key) {
                        let _ = c.session.key(hid, None, pressed);
                        if pressed {
                            self.held_keys.insert(hid);
                        } else {
                            self.held_keys.remove(&hid);
                        }
                    } else if pressed
                        && (modifiers.ctrl || modifiers.alt || modifiers.mac_cmd)
                        && let Some(hid) = char_hid(key)
                    {
                        // Shortcuts (Ctrl+C...): no Text event comes for these.
                        let mods: Vec<u16> = [(modifiers.ctrl, 0xE0), (modifiers.shift, 0xE1), (modifiers.alt, 0xE2)]
                            .into_iter()
                            .filter_map(|(on, h)| on.then_some(h))
                            .collect();
                        for m in &mods {
                            let _ = c.session.key(*m, None, true);
                        }
                        let _ = c.session.key(hid, None, true);
                        let _ = c.session.key(hid, None, false);
                        for m in mods.iter().rev() {
                            let _ = c.session.key(*m, None, false);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn run_smoke(&mut self, ctx: &egui::Context) {
        let Some(sm) = &mut self.smoke else { return };
        ctx.request_repaint_after(Duration::from_millis(100));
        if let Some(result) = sm.done.lock().unwrap().take() {
            match result {
                Ok(p) => {
                    println!("SMOKE screenshot saved: {p}");
                    sm.exit.store(0, Ordering::SeqCst);
                }
                Err(e) => {
                    eprintln!("SMOKE screenshot failed: {e}");
                    sm.exit.store(1, Ordering::SeqCst);
                }
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if Instant::now() > sm.deadline {
            eprintln!("SMOKE timed out. status: {} error: {:?}", self.status, self.error);
            sm.exit.store(1, Ordering::SeqCst);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        let frames = match &self.phase {
            Phase::Connected(c) => c.screen.lock().unwrap().frames,
            _ => 0,
        };
        // A few pictures in, and drawn by us at least twice: what the person would see.
        if !sm.requested && frames >= 3 && self.drawn_frames >= 2 {
            sm.requested = true;
            println!("SMOKE status: {}", self.status);
            let (path, done) = (sm.path.clone(), sm.done.clone());
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |image| {
                *done.lock().unwrap() = Some(save_png(&path, &image).map(|_| path.display().to_string()));
            })));
        }
    }
}

fn save_png(path: &PathBuf, image: &egui::ColorImage) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let [w, h] = image.resolution();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    let bytes: Vec<u8> = image.pixels().iter().flat_map(|p| p.to_array()).collect();
    writer.write_image_data(&bytes).map_err(|e| e.to_string())
}

/// Keys that have no text: USB HID usage numbers, as `rz_common::keymap` expects.
fn special_hid(k: egui::Key) -> Option<u16> {
    use egui::Key::*;
    Some(match k {
        Enter => 0x28,
        Escape => 0x29,
        Backspace => 0x2A,
        Tab => 0x2B,
        Insert => 0x49,
        Home => 0x4A,
        PageUp => 0x4B,
        Delete => 0x4C,
        End => 0x4D,
        PageDown => 0x4E,
        ArrowRight => 0x4F,
        ArrowLeft => 0x50,
        ArrowDown => 0x51,
        ArrowUp => 0x52,
        F1 => 0x3A,
        F2 => 0x3B,
        F3 => 0x3C,
        F4 => 0x3D,
        F5 => 0x3E,
        F6 => 0x3F,
        F7 => 0x40,
        F8 => 0x41,
        F9 => 0x42,
        F10 => 0x43,
        F11 => 0x44,
        F12 => 0x45,
        _ => return None,
    })
}

/// Letter and digit keys, for shortcuts with Ctrl or Alt.
fn char_hid(k: egui::Key) -> Option<u16> {
    let name = k.name();
    let mut chars = name.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else { return None };
    match c.to_ascii_uppercase() {
        c @ 'A'..='Z' => Some(0x04 + (c as u16 - 'A' as u16)),
        '0' => Some(0x27),
        c @ '1'..='9' => Some(0x1E + (c as u16 - '1' as u16)),
        _ => None,
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll();
        if matches!(self.phase, Phase::Connecting(_)) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        egui::Panel::top("bar").show(ui, |ui| self.top_bar(ui));
        egui::CentralPanel::no_frame().show(ui, |ui| {
            match self.phase {
                Phase::AskTrust { .. } => self.trust_prompt(ui),
                Phase::Connected(_) => self.desktop(ui),
                _ => {
                    ui.centered_and_justified(|ui| ui.label("Type a host and press Connect. VNC only for now."));
                }
            }
        });
        self.run_smoke(&ctx);
    }
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("remote-zen: {e}");
            std::process::exit(2);
        }
    };
    let autoconnect = args.connect.is_some();
    let exit = Arc::new(AtomicI32::new(0));
    let exit_for_app = exit.clone();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("Remote Zen").with_app_id(APP_ID).with_inner_size([1100.0, 760.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Remote Zen",
        options,
        Box::new(move |cc| {
            let mut app = App::new(args, exit_for_app);
            if autoconnect {
                app.connect(&cc.egui_ctx);
            }
            Ok(Box::new(app))
        }),
    );
    if let Err(e) = result {
        eprintln!("remote-zen: could not open a window: {e}");
        std::process::exit(3);
    }
    std::process::exit(exit.load(Ordering::SeqCst));
}
