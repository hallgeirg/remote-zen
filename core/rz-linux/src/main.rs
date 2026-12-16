//! Remote Zen for Linux: one VNC desktop at a time, on the shared Rust core.
//!
//!   remote-zen                          pick a Tailscale device or type a VNC host
//!   remote-zen --connect HOST[:PORT]    fill in the host and connect right away
//!   remote-zen --username NAME          for Macs (Apple login) and wayvnc
//!   remote-zen --version
//!
//! Smoke test (used by scripts/linux-smoke.sh against a local test screen):
//!   --smoke-screenshot FILE.png         after the first pictures, save the window as PNG and quit
//!   --smoke-timeout SECONDS             give up (exit 1) after this long, default 30
//!
//! After a successful interactive login, the desktop keyring can remember
//! one account per machine and port. CLI autoconnect never uses saved logins.

mod credentials;
mod devices;
mod tailscale;
mod viewport;
mod wayland_pinch;

use eframe::egui;
use rz_common::TrustStore;
use rz_linux::session::{self, ConnectError, Connection, Endpoint};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, Ordering};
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
                println!("remote-zen {} (Mobilzoom 1.1, Tailscale + VNC + zoom + keyring)", env!("CARGO_PKG_VERSION"));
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
    Connecting(session::Pending),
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
    devices: devices::Sidebar,
    host: String,
    login: credentials::Form,
    lookup_at: Instant,
    phase: Phase,
    status: String,
    error: Option<String>,
    store: Arc<TrustStore>,
    texture: Option<egui::TextureHandle>,
    texture_generation: u64,
    viewport: viewport::Viewport,
    touchpad: Option<wayland_pinch::Touchpad>,
    pinch: wayland_pinch::Gesture,
    zoom_step: f32,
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
            devices: devices::Sidebar::default(),
            host: args.connect.clone().unwrap_or_default(),
            login: credentials::Form::new(args.username, args.connect.as_deref().and_then(|s| Endpoint::parse(s).ok()).as_ref(), args.connect.is_none() && smoke.is_none()),
            lookup_at: Instant::now(),
            phase: Phase::Idle,
            status: "Not connected".into(),
            error: None,
            store: Arc::new(open_trust_store()),
            texture: None,
            texture_generation: 0,
            viewport: viewport::Viewport::default(),
            touchpad: None,
            pinch: wayland_pinch::Gesture::default(),
            zoom_step: 1.0,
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
        let repaint_ctx = ctx.clone();
        let repaint: session::Repaint = Arc::new(move || repaint_ctx.request_repaint());
        let peer_ip = self.devices.selected(&self.host).and_then(|d| d.ip.parse().ok());
        let (creds, expected) = self.login.credentials();
        match session::Pending::start_login(endpoint, peer_ip, creds, expected, self.store.clone(), repaint) {
            Ok(pending) => {
                self.status = format!("Connecting to {}…", self.host.trim());
                self.phase = Phase::Connecting(pending);
            }
            Err(e) => self.error = Some(e.to_string()),
        }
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
        self.login.poll();
        if let Phase::Connecting(pending) = &self.phase
            && let Some(result) = pending.poll(Instant::now())
        {
            match result {
                Ok(c) => {
                    self.viewport = viewport::Viewport::default();
                    self.pinch = wayland_pinch::Gesture::default();
                    self.zoom_step = 1.0;
                    self.last_pointer = None;
                    self.login.connected(c.session.info.password_method);
                    self.status = format!("Connected to {} ({}): {}", c.endpoint.socket_addr(), c.server_name(), c.security());
                    self.phase = Phase::Connected(c);
                }
                Err(ConnectError::Untrusted { endpoint, fingerprint }) => {
                    self.status = "Waiting for you to check the server's certificate".into();
                    self.phase = Phase::AskTrust { endpoint, fingerprint };
                }
                Err(e) => {
                    self.error = Some(e.to_string());
                    self.status = "Not connected".into();
                    self.phase = Phase::Idle;
                }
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

    fn home(&mut self, ui: &mut egui::Ui) {
        let style = ui.style_mut();
        style.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(15.0));
        style.text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(14.0));
        if style.visuals.dark_mode {
            style.visuals.override_text_color = Some(egui::Color32::from_rgb(204, 213, 224));
            style.visuals.weak_text_color = Some(egui::Color32::from_rgb(151, 163, 179));
            style.visuals.panel_fill = egui::Color32::from_rgb(28, 33, 41);
            style.visuals.window_fill = egui::Color32::from_rgb(20, 24, 31);
        }
        if let Some(host) = self.devices.show(ui, &self.host)
            && self.host != host
        {
            self.host = host;
            self.lookup_at = Instant::now();
            self.error = None;
        }

        let compact = ui.available_height() < 520.0;
        let margin = if compact { 12 } else { 24 };
        egui::CentralPanel::default()
            .frame(egui::Frame::new().inner_margin(margin).fill(ui.visuals().window_fill()))
            .show(ui, |ui| {
                let top = ((ui.available_height() - 460.0) / 2.0).max(0.0);
                egui::ScrollArea::vertical().id_salt("login").show(ui, |ui| {
                    ui.add_space(top);
                    ui.vertical_centered(|ui| {
                        ui.set_max_width(ui.available_width().min(436.0));
                        ui.vertical(|ui| self.connection_form(ui, compact));
                    });
                });
            });
    }

    fn connection_form(&mut self, ui: &mut egui::Ui, compact: bool) {
        use egui::{Atom, Button, Color32, RichText, TextEdit};
        ui.spacing_mut().item_spacing.y = if compact { 4.0 } else { 8.0 };
        ui.label(RichText::new("Mobilzoom").size(15.0).strong().color(ui.visuals().hyperlink_color));
        ui.label(RichText::new("Connect to a desktop").size(26.0).strong());
        if let Some(device) = self.devices.selected(&self.host) {
            ui.label(format!("{}  ·  {}  ·  {}", device.name, device.os, device.ip));
            if !device.online {
                ui.colored_label(ui.visuals().warn_fg_color, "This device is offline in Tailscale.");
            }
        } else {
            ui.label("Choose a Tailscale computer or enter a VNC address.");
        }
        ui.add_space(if compact { 2.0 } else { 10.0 });
        ui.label(RichText::new("Host").strong());
        let host = ui.add(TextEdit::singleline(&mut self.host).desired_width(f32::INFINITY)
            .margin(9.0).hint_text("Hostname or IP, optionally with a port"));
        if host.changed() {
            self.lookup_at = Instant::now() + Duration::from_millis(350);
            self.error = None;
        }
        let device = self.devices.selected(&self.host);
        let scope = Endpoint::parse(&self.host).ok().map(|ep| {
            credentials::Scope::new(&ep, device.map(|d| d.id.as_str()))
        });
        let wait = self.lookup_at.saturating_duration_since(Instant::now());
        let ready = !host.has_focus() || wait.is_zero();
        if !ready { ui.ctx().request_repaint_after(wait); }
        self.login.select(scope, ready);
        let mac = device.is_some_and(|d| d.os.eq_ignore_ascii_case("macos"));
        ui.label(RichText::new("Username").strong());
        let user = ui.add(TextEdit::singleline(&mut self.login.username).desired_width(f32::INFINITY)
            .margin(9.0).hint_text(if mac { "Mac account name" } else { "For macOS or wayvnc" }));
        if user.changed() { self.login.edited(); }
        ui.label(RichText::new("Password").strong());
        // Keep the recalled password out of the editor, clipboard and undo history.
        let hint = if self.login.using_saved() { "Saved in keyring · Type to replace" } else { "Desktop password" };
        let pass = ui.add(TextEdit::singleline(&mut *self.login.password).id_salt("desktop-password").desired_width(f32::INFINITY)
            .margin(9.0).password(true).hint_text(hint));
        if pass.changed() { self.login.edited(); }
        // Don't let Undo restore another machine's login after a switch.
        for id in [user.id, pass.id] {
            if let Some(mut state) = TextEdit::load_state(ui.ctx(), id) {
                state.clear_undoer();
                TextEdit::store_state(ui.ctx(), id, state);
            }
        }
        if user.changed() || pass.changed() { self.error = None; }
        ui.horizontal_wrapped(|ui| {
            if ui.checkbox(&mut self.login.remember, "Remember login")
                .on_hover_text("Save successful logins in this computer’s keyring. Enrolled desktops also sync with your other computers.").changed()
            {
                self.login.toggle();
            }
            if let Some(message) = self.login.progress() {
                ui.weak(message);
            } else if self.login.has_entry && ui.link(if self.login.sync_status.enrolled { "Forget here" } else { "Forget" })
                .on_hover_text("Remove the local login and pause sync here until a new login is saved.").clicked() {
                self.login.forget();
                self.error = None;
            }
        });
        if let Some(label) = self.login.sync_status.label {
            ui.weak(label);
            let mut chosen = None;
            let can_choose = self.login.can_choose();
            ui.horizontal_wrapped(|ui| {
                for choice in &self.login.sync_status.choices {
                    if ui.add_enabled(can_choose, egui::Button::new(format!("Use {}", choice.source)))
                        .on_hover_text("Use the login from this computer across the group").clicked() {
                        chosen = Some(choice.token.clone());
                    }
                }
            });
            if let Some(token) = chosen { self.login.choose(token); }
        }
        if let Some(warning) = self.login.warning {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(ui.visuals().warn_fg_color, warning);
                if ui.link("Check keyring").clicked() { self.login.retry(); }
            });
        }
        ui.label(if mac {
            "Use the Mac account allowed in Screen Sharing."
        } else {
            "Use the remote computer’s VNC credentials here."
        });
        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        ui.add_space(6.0);
        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
        if enter && host.lost_focus() { user.request_focus(); }
        if enter && user.lost_focus() { pass.request_focus(); }
        let submit = enter && pass.lost_focus();
        let label = RichText::new("Connect").size(16.0).strong().color(Color32::WHITE);
        let connect = Button::new((Atom::grow(), label, Atom::grow()))
            .min_size(egui::vec2(ui.available_width(), 40.0)).corner_radius(8)
            .fill(Color32::from_rgb(36, 100, 202));
        let ready = !self.host.trim().is_empty() && (self.login.progress().is_none() || !self.login.password.is_empty());
        if ui.add_enabled(ready, connect).clicked() || (ready && submit) {
            self.connect(ui.ctx());
        }
    }

    fn connecting(&mut self, ui: &mut egui::Ui) {
        ui.add_space((ui.available_height() / 2.0 - 60.0).max(0.0));
        ui.vertical_centered(|ui| {
            ui.spacing_mut().item_spacing.y = 14.0;
            ui.spinner();
            ui.heading(&self.status);
            if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                self.disconnect();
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
        ui.label("Compare it with the server's own fingerprint before you trust it. Mobilzoom remembers it and refuses the server if it ever changes.");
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
        let bounds = ui.available_rect_before_wrap();
        if !bounds.is_positive() { return; }
        let before = self.viewport.image(bounds, size);
        let resp = ui.allocate_rect(bounds.intersect(before), egui::Sense::click_and_drag());
        let (zoom, touch, pointer, wheel) = ui.input(|i| {
            (i.zoom_delta(), i.multi_touch(), i.pointer.hover_pos(), i.smooth_scroll_delta)
        });
        let middle = bounds.center();
        let step = std::mem::replace(&mut self.zoom_step, 1.0);
        let mut local = self.viewport.editing;
        let native = self.touchpad.as_mut().is_some_and(|pad| {
            self.pinch.apply(pad.take(), &mut self.viewport, bounds, size, pointer)
        });
        if native {
            local = true;
        } else if step != 1.0 {
            self.viewport.adjust(bounds, size, step, middle, middle);
            local = true;
        } else if let Some(t) = touch.filter(|t| bounds.contains(t.center_pos)) {
            self.viewport.adjust(bounds, size, t.zoom_delta, t.center_pos - t.translation_delta, t.center_pos);
            local = true;
        } else if zoom != 1.0 && let Some(p) = pointer.filter(|p| bounds.contains(*p)) {
            self.viewport.adjust(bounds, size, zoom, p, p);
            local = true;
        } else if self.viewport.editing {
            let delta = if resp.dragged() { resp.drag_delta() }
                else if resp.hovered() { wheel } else { egui::Vec2::ZERO };
            self.viewport.adjust(bounds, size, 1.0, middle, middle + delta);
        }
        let image = self.viewport.image(bounds, size);
        let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
        ui.painter().with_clip_rect(bounds.intersect(ui.clip_rect()))
            .image(tex.id(), image, uv, egui::Color32::WHITE);
        self.drawn_frames = self.drawn_frames.saturating_add(1);
        if local {
            if resp.hovered() || resp.dragged() {
                ui.ctx().set_cursor_icon(if resp.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
            }
            // Never leave a remote drag or modifier pressed when local gestures take over.
            if let Some((x, y, b)) = self.last_pointer.take() && b != 0 {
                let _ = c.session.pointer(x, y, 0);
            }
            for k in self.held_keys.drain() {
                let _ = c.session.key(k, None, false);
            }
        } else {
            self.forward_input(ui, &resp, size, image);
        }
    }

    fn forward_input(&mut self, ui: &mut egui::Ui, resp: &egui::Response, size: egui::Vec2, image: egui::Rect) {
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
            let (x, y) = viewport::pixel(p, image, size);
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
        if let Some(pad) = &mut self.touchpad {
            pad.poll(&ctx, matches!(self.phase, Phase::Connected(_)));
        }
        match self.phase {
            Phase::Idle => self.home(ui),
            Phase::Connecting(_) => {
                ctx.request_repaint_after(Duration::from_millis(100));
                egui::CentralPanel::default().show(ui, |ui| self.connecting(ui));
            }
            Phase::AskTrust { .. } => {
                egui::CentralPanel::default().show(ui, |ui| self.trust_prompt(ui));
            }
            Phase::Connected(_) => {
                egui::Panel::top("bar").show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("Disconnect").clicked() { self.disconnect(); }
                        ui.separator();
                        let edit = self.viewport.editing;
                        if ui.selectable_label(edit, if edit { "Done" } else { "Zoom" })
                            .on_hover_text("Pinch or Ctrl+scroll to zoom. In Zoom mode, drag to pan.").clicked() {
                            self.viewport.editing = !edit;
                        }
                        for (label, step, enabled) in [("−", 0.5, self.viewport.zoom > 1.0), ("+", 2.0, self.viewport.zoom < 8.0)] {
                            if ui.add_enabled(enabled, egui::Button::new(label).min_size(egui::vec2(26.0, 22.0))).clicked() {
                                self.zoom_step = step;
                                self.viewport.editing = true;
                            }
                        }
                        ui.monospace(format!("{:.1}×", self.viewport.zoom));
                        if ui.button("Fit").on_hover_text("Show the whole desktop and resume control").clicked() {
                            self.viewport = viewport::Viewport::default();
                        }
                        ui.separator();
                        if let Some(warning) = self.login.warning {
                            ui.colored_label(ui.visuals().warn_fg_color, warning);
                        } else if let Some(message) = self.login.progress() {
                            ui.label(message);
                        }
                        let hint = if self.viewport.editing { "Drag to pan · Done to resume control" } else { &self.status };
                        ui.add(egui::Label::new(hint).truncate()).on_hover_text(&self.status);
                    });
                });
                egui::CentralPanel::default().show(ui, |ui| self.desktop(ui));
            }
        }
        if self.login.progress().is_some() {
            ctx.request_repaint_after(Duration::from_millis(75));
        }
        self.run_smoke(&ctx);
    }
}

fn main() {
    if std::env::args().skip(1).eq(["--init-desktop-sync"]) {
        if !credentials::sync::enroll() {
            eprintln!("Could not enroll this computer. Check the keyring and app directory.");
            std::process::exit(1);
        }
        println!("Desktop sync identity ready.");
        return;
    }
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
        viewport: egui::ViewportBuilder::default().with_title("Mobilzoom").with_app_id(APP_ID).with_inner_size([1100.0, 760.0]).with_min_inner_size([620.0, 444.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Mobilzoom",
        options,
        Box::new(move |cc| {
            let mut app = App::new(args, exit_for_app);
            app.touchpad = wayland_pinch::Touchpad::new(cc);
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
