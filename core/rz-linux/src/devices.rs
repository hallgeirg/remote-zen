use crate::tailscale::{self, Device, Network};
use eframe::egui::{self, Color32, RichText, Ui};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

const REFRESH: Duration = Duration::from_secs(20);
fn online_color(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode {
        Color32::from_rgb(93, 214, 158)
    } else {
        Color32::from_rgb(13, 115, 73)
    }
}

type Update = (Network, Option<&'static str>);

#[derive(Default)]
pub struct Sidebar {
    network: Option<Network>,
    pending: Option<Receiver<Update>>,
    next: Option<Instant>,
    signing_in: bool,
    problem: Option<&'static str>,
    query: String,
    all: bool,
}

impl Sidebar {
    fn refresh(&mut self, ctx: &egui::Context, sign_in: bool) {
        if self.pending.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        self.pending = Some(rx);
        self.signing_in = sign_in;
        if sign_in {
            self.problem = None;
        }
        std::thread::spawn(move || {
            let problem = if sign_in {
                tailscale::bring_up().err()
            } else {
                None
            };
            let _ = tx.send((tailscale::status(), problem));
            ctx.request_repaint();
        });
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.pending {
            let (network, problem) = match rx.try_recv() {
                Ok(update) => update,
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(300));
                    return;
                }
                Err(TryRecvError::Disconnected) => (
                    Network::Unavailable("Could not read Tailscale. Try refreshing."),
                    None,
                ),
            };
            if self.signing_in || matches!(network, Network::Running { .. }) {
                self.problem = problem;
            }
            self.network = Some(network);
            self.pending = None;
            self.signing_in = false;
            self.next = Some(Instant::now() + REFRESH);
        }
        if let Some(t) = self.next.filter(|t| *t > Instant::now()) {
            ctx.request_repaint_after(t.saturating_duration_since(Instant::now()));
        } else {
            self.refresh(ctx, false);
        }
    }

    pub fn selected(&self, host: &str) -> Option<&Device> {
        let Some(Network::Running { devices, .. }) = &self.network else {
            return None;
        };
        let endpoint = rz_linux::session::Endpoint::parse(host).ok()?;
        devices.iter().find(|d| d.address == endpoint.host || d.ip == endpoint.host)
    }

    pub fn show(&mut self, ui: &mut Ui, host: &str) -> Option<String> {
        self.poll(ui.ctx());
        let mut choice = None;
        let width = (ui.available_width() * 0.34).clamp(276.0, 380.0);
        egui::Panel::left("network").resizable(false).exact_size(width)
            .frame(egui::Frame::new().inner_margin(18).fill(ui.visuals().panel_fill))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 7.0;
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Tailscale").size(22.0).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.pending.is_some() {
                            ui.spinner();
                        } else if ui.button("Refresh").clicked() {
                            self.refresh(ui.ctx(), false);
                        }
                    });
                });
                match &self.network {
                    None => { ui.label("Reading the local Tailscale status…"); }
                    Some(Network::Running { local, online, devices }) => {
                        ui.horizontal(|ui| {
                            ui.colored_label(if *online { online_color(ui) } else { ui.visuals().warn_fg_color },
                                if *online { "Connected" } else { "Offline" });
                            ui.add(egui::Label::new(format!("on {local}")).truncate());
                        });
                        ui.add_space(6.0);
                        choice = device_list(ui, devices, &mut self.query, &mut self.all, host);
                    }
                    Some(Network::Unavailable(message)) => { ui.label(*message); }
                    Some(Network::NeedsLogin | Network::Stopped) => {
                        let login = matches!(self.network, Some(Network::NeedsLogin));
                        ui.label(if login { "Sign in to see the devices on your network." } else { "Tailscale is stopped on this computer." });
                        if self.signing_in {
                            ui.label("Complete sign-in in your browser if prompted. Waiting for Tailscale…");
                        } else if ui.add_enabled(self.pending.is_none(), egui::Button::new(if login { "Sign in to Tailscale" } else { "Start Tailscale" })).clicked() {
                            self.refresh(ui.ctx(), true);
                        }
                    }
                }
                if let Some(message) = self.problem {
                    ui.colored_label(ui.visuals().warn_fg_color, message);
                }
            });
        choice
    }
}

fn device_list(
    ui: &mut Ui,
    devices: &[Device],
    query: &mut String,
    all: &mut bool,
    host: &str,
) -> Option<String> {
    ui.horizontal(|ui| {
        let width = ui.available_width() - if query.is_empty() { 0.0 } else { 54.0 };
        ui.add_sized(
            [width, 34.0],
            egui::TextEdit::singleline(query)
                .hint_text("Search by name, IP or OS")
                .margin(8.0),
        );
        if !query.is_empty() && ui.button("Clear").clicked() {
            query.clear();
        }
    });
    ui.horizontal(|ui| {
        ui.selectable_value(all, false, "My computers");
        ui.selectable_value(all, true, format!("All devices ({})", devices.len()));
    });
    let search = query.trim().to_lowercase();
    let mut choice = None;
    egui::ScrollArea::vertical()
        .id_salt("machines")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let mut any = false;
            for online in [true, false] {
                let rows: Vec<_> = devices
                    .iter()
                    .filter(|d| {
                        d.online == online
                            && (*all || d.computer)
                            && (search.is_empty() || d.matches(&search))
                    })
                    .collect();
                if rows.is_empty() {
                    continue;
                }
                any = true;
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "{}  ·  {}",
                        if online { "Online" } else { "Offline" },
                        rows.len()
                    ))
                    .strong(),
                );
                for d in rows {
                    let color = if d.online {
                        online_color(ui)
                    } else {
                        ui.visuals().weak_text_color()
                    };
                    let item = egui::Button::selectable(
                        host == d.address,
                        RichText::new(&d.name).size(15.0),
                    )
                    .right_text(RichText::new(&d.os).color(color).size(13.0))
                    .truncate()
                    .corner_radius(6);
                    if ui
                        .add_sized([ui.available_width(), 32.0], item)
                        .on_hover_text(format!("{}\n{}", d.address, d.ip))
                        .clicked()
                    {
                        choice = Some(d.address.clone());
                    }
                }
            }
            if !any {
                ui.label(if !*all {
                    "No matching computers. Try All devices."
                } else if devices.is_empty() {
                    "No other devices visible to Tailscale."
                } else {
                    "No matches. Try a different search."
                });
            }
        });
    choice
}
