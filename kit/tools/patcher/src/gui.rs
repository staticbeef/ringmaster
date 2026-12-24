//! The window: fill in, patching, done. One fixed-size window, drawn with egui.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

use eframe::egui::{
    self, vec2, Align, Color32, CornerRadius, FontFamily, FontId, Frame, Layout, Margin, Pos2, Rect, RichText, Sense,
    Stroke, TextEdit, Ui,
};

use crate::apk::{self, Step};
use crate::{code, sign};

const BG: Color32 = Color32::from_rgb(0x14, 0x11, 0x0f);
const BAR: Color32 = Color32::from_rgb(0x19, 0x15, 0x12);
const PANEL: Color32 = Color32::from_rgb(0x22, 0x1c, 0x18);
const FIELD: Color32 = Color32::from_rgb(0x1c, 0x17, 0x14);
const RAISED: Color32 = Color32::from_rgb(0x2a, 0x23, 0x1e);
const LINE: Color32 = Color32::from_rgb(0x3a, 0x32, 0x2c);
const TEXT: Color32 = Color32::from_rgb(0xf2, 0xeb, 0xe0);
const MUTED: Color32 = Color32::from_rgb(0xb3, 0xa7, 0x97);
const FAINT: Color32 = Color32::from_rgb(0x6b, 0x61, 0x57);
const GOLD: Color32 = Color32::from_rgb(0xe2, 0xb0, 0x4a);
const CRIMSON: Color32 = Color32::from_rgb(0xc8, 0x32, 0x4a);
const GREEN: Color32 = Color32::from_rgb(0x8f, 0xd0, 0xa0);
const RED: Color32 = Color32::from_rgb(0xff, 0x8a, 0x8a);
const INK: Color32 = Color32::from_rgb(0x1a, 0x14, 0x10);
const SIDE: i8 = 28;
const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(PartialEq)]
enum Screen {
    Form,
    Working,
    Done,
}

enum Msg {
    Server(String),
    Progress(Step, u64, u64),
    Finished(Result<(), String>),
}

struct Shots {
    dir: PathBuf,
    stage: usize,
    frames: u32,
}

struct App {
    screen: Screen,
    apk: String,
    checked: String,
    info: Option<Result<apk::Info, String>>,
    host: String,
    http: String,
    https: String,
    pin: String,
    out: String,
    code_open: bool,
    code: String,
    code_note: Option<Result<(), String>>,
    error: Option<String>,
    rx: Option<Receiver<Msg>>,
    cancel: Arc<AtomicBool>,
    step: Step,
    part: (u64, u64),
    server: String,
    shots: Option<Shots>,
}

pub fn run(shots: Option<PathBuf>) -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Ringmaster patcher")
            .with_inner_size([760.0, 800.0])
            .with_min_inner_size([760.0, 640.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "Ringmaster patcher",
        options,
        Box::new(move |cc| {
            look(&cc.egui_ctx);
            Ok(Box::new(App {
                screen: Screen::Form,
                apk: String::new(),
                checked: String::new(),
                info: None,
                host: String::new(),
                http: "8080".into(),
                https: "8443".into(),
                pin: String::new(),
                out: String::new(),
                code_open: false,
                code: String::new(),
                code_note: None,
                error: None,
                rx: None,
                cancel: Arc::new(AtomicBool::new(false)),
                step: Step::Read,
                part: (0, 1),
                server: String::new(),
                shots: shots.map(|dir| Shots { dir, stage: 0, frames: 0 }),
            }))
        }),
    )
    .map_err(|e| format!("cannot open a window: {e}"))
}

fn look(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = BG;
    v.extreme_bg_color = FIELD;
    v.override_text_color = Some(TEXT);
    v.selection.bg_fill = Color32::from_rgb(0x6b, 0x52, 0x1c);
    v.selection.stroke = Stroke::new(1.0_f32, GOLD);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(0x2e, 0x28, 0x23));
    for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.noninteractive] {
        w.corner_radius = CornerRadius::same(8);
    }
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, LINE);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, FAINT);
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        s.spacing.item_spacing = vec2(10.0, 8.0);
        s.spacing.button_padding = vec2(18.0, 0.0);
        use egui::TextStyle::*;
        s.text_styles = [
            (Heading, FontId::new(24.0, FontFamily::Proportional)),
            (Body, FontId::new(14.0, FontFamily::Proportional)),
            (Button, FontId::new(14.0, FontFamily::Proportional)),
            (Small, FontId::new(12.5, FontFamily::Proportional)),
            (Monospace, FontId::new(13.0, FontFamily::Monospace)),
        ]
        .into();
    });
}

fn caps(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(12.0).color(GOLD).extra_letter_spacing(1.0).strong());
}

fn small(ui: &mut Ui, text: impl Into<String>, color: Color32) {
    ui.label(RichText::new(text).size(12.5).color(color));
}

fn field(ui: &mut Ui, text: &mut String, width: f32, mono: bool) -> egui::Response {
    let font = if mono { FontId::monospace(14.0) } else { FontId::proportional(14.0) };
    ui.add(TextEdit::singleline(text).desired_width(width).font(font).margin(Margin::symmetric(12, 12)))
}

fn plain_button(ui: &mut Ui, text: &str) -> egui::Response {
    ui.add(egui::Button::new(RichText::new(text).color(TEXT)).fill(RAISED).stroke(Stroke::new(1.0_f32, LINE)).corner_radius(8).min_size(vec2(0.0, 44.0)))
}

fn main_button(ui: &mut Ui, text: &str) -> egui::Response {
    ui.add(egui::Button::new(RichText::new(text).color(INK).size(16.0).strong()).fill(GOLD).corner_radius(8).min_size(vec2(0.0, 48.0)))
}

fn megabytes(bytes: u64) -> u64 {
    (bytes + (1 << 19)) >> 20
}

/// A tick, a ring or an empty circle in front of a step.
fn mark(ui: &mut Ui, state: i8) {
    let (rect, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
    let (c, p) = (rect.center(), ui.painter());
    match state {
        1.. => {
            let s = Stroke::new(2.2_f32, GREEN);
            p.line_segment([c + vec2(-5.5, 0.5), c + vec2(-1.5, 4.5)], s);
            p.line_segment([c + vec2(-1.5, 4.5), c + vec2(5.5, -4.5)], s);
        }
        0 => {
            p.circle_stroke(c, 6.0, Stroke::new(2.2_f32, GOLD));
            p.circle_filled(c, 2.5, GOLD);
        }
        _ => {
            p.circle_stroke(c, 6.0, Stroke::new(1.5_f32, FAINT));
        }
    }
}

fn reveal(path: &Path) {
    let dir = path.parent().unwrap_or(Path::new("."));
    let _ = if cfg!(windows) {
        std::process::Command::new("explorer").arg(format!("/select,{}", path.display())).spawn()
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg("-R").arg(path).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(dir).spawn()
    };
}

impl App {
    fn set_apk(&mut self, path: &Path) {
        self.apk = path.display().to_string();
        if self.out.trim().is_empty() {
            let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or("game".into());
            self.out = path.with_file_name(format!("{stem}-local.apk")).display().to_string();
        }
    }

    fn start(&mut self, ctx: &egui::Context) {
        self.error = None;
        let checked = (|| {
            if self.apk.trim().is_empty() {
                return Err("pick the game file first".to_string());
            }
            if let Some(Err(e)) = &self.info {
                return Err(e.clone());
            }
            if self.host.trim().is_empty() {
                return Err("the server address is missing".into());
            }
            let http = code::port(&self.http, "plain port")?;
            let https = code::port(&self.https, "TLS port")?;
            let pin = code::pin(&self.pin)?;
            if self.out.trim().is_empty() {
                return Err("choose where to save the patched game".into());
            }
            Ok((http, https, pin))
        })();
        let (http, https, pin) = match checked {
            Ok(v) => v,
            Err(e) => {
                self.error = Some(e);
                return;
            }
        };
        let (tx, rx) = channel();
        self.rx = Some(rx);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.step = Step::Read;
        self.part = (0, 1);
        self.server = self.host.trim().to_string();
        self.screen = Screen::Working;
        let (src, out, host) = (PathBuf::from(self.apk.trim()), PathBuf::from(self.out.trim()), self.server.clone());
        let (cancel, ctx) = (self.cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            let send = |m: Msg| {
                let _ = tx.send(m);
                ctx.request_repaint();
            };
            let result = (|| {
                let addr = code::address(&host)?;
                send(Msg::Server(addr.clone()));
                let (key, _) = sign::SignKey::load_or_make(&sign::default_dir())?;
                let settings = apk::Settings { addr, http, https, pin };
                apk::patch(&src, &out, &settings, &key, &|s, a, b| send(Msg::Progress(s, a, b)), &cancel)
            })();
            send(Msg::Finished(result));
        });
    }

    fn poll(&mut self) {
        let Some(rx) = &self.rx else { return };
        let mut finished = None;
        for m in rx.try_iter() {
            match m {
                Msg::Server(a) => self.server = a,
                Msg::Progress(s, a, b) => (self.step, self.part) = (s, (a, b.max(1))),
                Msg::Finished(r) => finished = Some(r),
            }
        }
        if let Some(r) = finished {
            self.rx = None;
            match r {
                Ok(()) => self.screen = Screen::Done,
                Err(e) => {
                    self.screen = Screen::Form;
                    self.error = (e != "cancelled").then_some(e);
                }
            }
        }
    }

    fn header(&self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("head").frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(SIDE, 18))).show(ctx, |ui| {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::hover());
                let at = |x: f32, y: f32| Pos2::new(r.left() + x, r.top() + y);
                let p = ui.painter();
                p.add(egui::Shape::convex_polygon(vec![at(3.0, 26.0), at(15.0, 4.0), at(27.0, 26.0)], CRIMSON, Stroke::NONE));
                p.add(egui::Shape::convex_polygon(vec![at(11.0, 26.0), at(15.0, 4.0), at(19.0, 26.0)], GOLD, Stroke::NONE));
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(RichText::new("RINGMASTER").size(20.0).color(GOLD).extra_letter_spacing(3.0).strong());
                    ui.label(RichText::new("Game patcher").size(12.0).color(MUTED));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(VERSION).monospace().size(12.0).color(MUTED));
                });
            });
        });
    }

    fn footer(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("foot").frame(Frame::new().fill(BAR).inner_margin(Margin::symmetric(SIDE, 18))).show(ctx, |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| match self.screen {
                Screen::Form => {
                    if main_button(ui, "Patch game").clicked() {
                        self.start(ctx);
                    }
                    ui.add_space(6.0);
                    ui.with_layout(Layout::left_to_right(Align::Center).with_main_wrap(true), |ui| match &self.error {
                        Some(e) => small(ui, format!("Not patched: {e}."), RED),
                        None => small(ui, "Your original file is not changed. The patched game connects to this one server and nothing else.", MUTED),
                    });
                }
                Screen::Working => {
                    if plain_button(ui, "Cancel").clicked() {
                        self.cancel.store(true, Ordering::Relaxed);
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        small(ui, "Nothing is sent anywhere. All of this happens on this computer.", MUTED);
                    });
                }
                Screen::Done => {
                    if main_button(ui, "Close").clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if plain_button(ui, "Patch for another server").clicked() {
                        self.screen = Screen::Form;
                    }
                }
            });
        });
    }

    fn form(&mut self, ui: &mut Ui) {
        let full = ui.available_width();
        Frame::new().fill(PANEL).stroke(Stroke::new(1.0_f32, Color32::from_rgb(0x6b, 0x5a, 0x3a))).corner_radius(10).inner_margin(Margin::symmetric(16, 14)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.label(RichText::new("Got a server code from the host?").strong());
                    small(ui, "One paste fills in the address, the ports and the key.", MUTED);
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = if self.code_open { "Hide" } else { "Paste code" };
                    let b = egui::Button::new(RichText::new(label).color(GOLD).strong()).fill(Color32::TRANSPARENT).stroke(Stroke::new(1.0_f32, GOLD)).corner_radius(8).min_size(vec2(0.0, 44.0));
                    if ui.add(b).clicked() {
                        self.code_open = !self.code_open;
                    }
                });
            });
            if self.code_open {
                ui.add_space(4.0);
                let r = ui.add(TextEdit::singleline(&mut self.code).hint_text("RM1-...").desired_width(f32::INFINITY).font(FontId::monospace(13.0)).margin(Margin::symmetric(12, 12)));
                if r.changed() {
                    self.code_note = (!self.code.trim().is_empty()).then(|| {
                        code::decode(&self.code).map(|f| {
                            (self.host, self.http, self.https, self.pin) = (f.host, f.http, f.https, f.pin);
                        })
                    });
                }
                match &self.code_note {
                    Some(Ok(())) => small(ui, "Filled in from the code.", GREEN),
                    Some(Err(e)) => small(ui, e.clone(), RED),
                    None => {}
                }
            }
        });
        ui.add_space(10.0);

        caps(ui, "1   GAME FILE");
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if plain_button(ui, "Browse").clicked() {
                    if let Some(p) = rfd::FileDialog::new().add_filter("Android package", &["apk"]).pick_file() {
                        self.set_apk(&p);
                    }
                }
                field(ui, &mut self.apk, ui.available_width(), false);
            });
        });
        if self.apk != self.checked {
            self.checked = self.apk.clone();
            self.info = (!self.apk.trim().is_empty()).then(|| apk::inspect(Path::new(self.apk.trim())));
        }
        match &self.info {
            Some(Ok(i)) => small(ui, format!("{} MB, {} files inside, not patched yet. Good to go.", megabytes(i.size), i.files), GREEN),
            Some(Err(e)) => small(ui, format!("This file cannot be used: {e}."), RED),
            None => small(ui, "Pick the game's APK file, or drop it on this window.", MUTED),
        }
        ui.add_space(10.0);

        caps(ui, "2   SERVER");
        ui.horizontal(|ui| {
            let port_w = 150.0;
            let host_w = full - 2.0 * (port_w + 24.0) - 2.0 * ui.spacing().item_spacing.x - 24.0;
            for (label, text, w) in [("Address or name", &mut self.host, host_w), ("Plain port", &mut self.http, port_w), ("TLS port", &mut self.https, port_w)] {
                ui.allocate_ui_with_layout(vec2(w + 24.0, 70.0), Layout::top_down(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    small(ui, label, MUTED);
                    field(ui, text, w, true);
                });
            }
        });
        ui.add_space(10.0);

        ui.horizontal(|ui| {
            caps(ui, "3   SERVER KEY");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let n = code::pin_len(&self.pin);
                small(ui, format!("{n} of 540 characters"), if n == 540 { GREEN } else if n == 0 { MUTED } else { GOLD });
            });
        });
        egui::ScrollArea::vertical().id_salt("pin").max_height(104.0).show(ui, |ui| {
            ui.add(TextEdit::multiline(&mut self.pin).desired_rows(3).desired_width(f32::INFINITY).font(FontId::monospace(12.0)).margin(Margin::symmetric(12, 10)));
        });
        ui.horizontal(|ui| {
            if plain_button(ui, "Open key file").clicked() {
                if let Some(p) = rfd::FileDialog::new().add_filter("Text", &["txt"]).pick_file() {
                    match std::fs::read_to_string(&p) {
                        Ok(t) => self.pin = t.trim().to_string(),
                        Err(e) => self.error = Some(format!("cannot read the key file: {e}")),
                    }
                }
            }
            small(ui, "The host sends you this text. It is a public key, safe to share.", MUTED);
        });
        ui.add_space(10.0);

        caps(ui, "4   SAVE AS");
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if plain_button(ui, "Change").clicked() {
                    let name = Path::new(self.out.trim()).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or("game-local.apk".into());
                    if let Some(p) = rfd::FileDialog::new().add_filter("Android package", &["apk"]).set_file_name(name).save_file() {
                        self.out = p.display().to_string();
                    }
                }
                field(ui, &mut self.out, ui.available_width(), false);
            });
        });
    }

    fn working(&mut self, ui: &mut Ui) {
        ui.add_space(6.0);
        ui.heading(RichText::new("Patching the game").strong());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.label(RichText::new("For the server at ").color(MUTED));
            ui.label(RichText::new(&self.server).monospace());
            ui.label(RichText::new(". This takes a few seconds.").color(MUTED));
        });
        ui.add_space(14.0);

        let order = [Step::Read, Step::Helper, Step::Hosts, Step::Write, Step::Sign];
        let now = order.iter().position(|s| *s == self.step).unwrap_or(0);
        let part = self.part.0 as f32 / self.part.1 as f32;
        let fraction = match self.step {
            Step::Read => 0.03,
            Step::Helper => 0.06,
            Step::Hosts => 0.1,
            Step::Write => 0.2 + 0.6 * part,
            Step::Sign => 0.85 + 0.15 * part,
        };
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 10.0), Sense::hover());
        ui.painter().rect_filled(bar, 5.0, RAISED);
        let filled = Rect::from_min_size(bar.min, vec2(bar.width() * fraction, bar.height()));
        let mut mesh = egui::Mesh::default();
        let end = Color32::from_rgb(
            (GOLD.r() as f32 + (CRIMSON.r() as f32 - GOLD.r() as f32) * fraction) as u8,
            (GOLD.g() as f32 + (CRIMSON.g() as f32 - GOLD.g() as f32) * fraction) as u8,
            (GOLD.b() as f32 + (CRIMSON.b() as f32 - GOLD.b() as f32) * fraction) as u8,
        );
        for (p, c) in [(filled.left_top(), GOLD), (filled.right_top(), end), (filled.right_bottom(), end), (filled.left_bottom(), GOLD)] {
            mesh.colored_vertex(p, c);
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        ui.painter().add(mesh);
        ui.horizontal(|ui| {
            small(ui, format!("Step {} of 5", now + 1), MUTED);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(format!("{}%", (fraction * 100.0) as u32)).monospace().size(12.5).color(MUTED));
            });
        });
        ui.add_space(14.0);

        let names = [
            ("Read the game file", "Reading the game file"),
            ("Put in the helper with your server's address and key", "Putting in the helper with your server's address and key"),
            ("Rewrote the account host list", "Rewriting the account host list"),
            ("Wrote the new file", "Writing the new file"),
            ("Signed it", "Signing it"),
        ];
        for (i, (done, doing)) in names.iter().enumerate() {
            let state = (now as i8 - i as i8).signum();
            let row = |ui: &mut Ui| {
                ui.horizontal(|ui| {
                    mark(ui, state);
                    ui.add_space(2.0);
                    let text = match state {
                        1 => RichText::new(*done),
                        0 => RichText::new(*doing).color(GOLD).strong(),
                        _ => RichText::new(*doing).color(MUTED),
                    };
                    ui.label(text);
                    if state == 0 && self.step == Step::Write {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let t = format!("{} of {} MB", megabytes(self.part.0), megabytes(self.part.1));
                            ui.label(RichText::new(t).monospace().size(12.5).color(MUTED));
                        });
                    }
                });
            };
            if state == 0 {
                Frame::new().fill(PANEL).corner_radius(8).inner_margin(Margin::symmetric(12, 10)).outer_margin(Margin::symmetric(-12, 0)).show(ui, row);
            } else {
                row(ui);
            }
            ui.add_space(6.0);
        }
    }

    fn done(&mut self, ui: &mut Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
            let (c, p) = (r.center(), ui.painter());
            p.circle_stroke(c, 18.0, Stroke::new(2.5_f32, GREEN));
            let s = Stroke::new(3.0_f32, GREEN);
            p.line_segment([c + vec2(-8.0, 1.0), c + vec2(-2.0, 7.0)], s);
            p.line_segment([c + vec2(-2.0, 7.0), c + vec2(9.0, -6.0)], s);
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.heading(RichText::new("The patched game is ready").strong());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.label(RichText::new("It connects to ").color(MUTED));
                    ui.label(RichText::new(&self.server).monospace());
                    ui.label(RichText::new(format!(", ports {} and {}.", self.http.trim(), self.https.trim())).color(MUTED));
                });
            });
        });
        ui.add_space(14.0);

        let out = PathBuf::from(self.out.trim());
        Frame::new().fill(FIELD).stroke(Stroke::new(1.0_f32, LINE)).corner_radius(10).inner_margin(Margin::symmetric(16, 14)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if plain_button(ui, "Show in folder").clicked() {
                        reveal(&out);
                    }
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        ui.add(egui::Label::new(RichText::new(out.display().to_string()).monospace()).truncate());
                        let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
                        small(ui, format!("{} MB", megabytes(size)), MUTED);
                    });
                });
            });
        });
        ui.add_space(14.0);

        caps(ui, "ON THE PHONE");
        ui.add_space(2.0);
        for (n, text) in [
            ("1", "Uninstall the original game if it is installed. The two cannot sit side by side."),
            ("2", "Copy the file to the phone and install it."),
            ("3", "Make sure the server is running, then start the game. The first start downloads about 1.4 GB from the server."),
        ] {
            ui.horizontal_top(|ui| {
                ui.label(RichText::new(n).monospace().color(GOLD));
                ui.add_space(4.0);
                ui.add(egui::Label::new(text).wrap());
            });
            ui.add_space(4.0);
        }
        ui.add_space(10.0);
        Frame::new().fill(PANEL).corner_radius(8).inner_margin(Margin::symmetric(14, 12)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new("This file only works with this server. If its address or key changes, patch again. Updates of an installed game must be patched on this computer, which holds the key that signed it.").size(12.5).color(Color32::from_rgb(0xd9, 0xcf, 0xc0))).wrap());
        });
    }

    /// Picture mode: shows each screen with example values and saves a picture of it.
    fn shoot(&mut self, ctx: &egui::Context) {
        let Some(sh) = &mut self.shots else { return };
        let image = ctx.input(|i| i.events.iter().find_map(|e| match e {
            egui::Event::Screenshot { image, .. } => Some(image.clone()),
            _ => None,
        }));
        if let Some(img) = image {
            let file = sh.dir.join(format!("screen-{}.png", sh.stage + 1));
            let _ = std::fs::create_dir_all(&sh.dir);
            if let Some(buf) = image::RgbaImage::from_raw(img.size[0] as u32, img.size[1] as u32, img.as_raw().to_vec()) {
                let _ = buf.save(file);
            }
            sh.stage += 1;
            sh.frames = 0;
            match sh.stage {
                1 => {
                    self.apk = "Downloads\\NUCarnival.apk".into();
                    self.checked = self.apk.clone();
                    self.info = Some(Ok(apk::Info { size: 215 << 20, files: 381 }));
                    self.out = "Downloads\\NUCarnival-local.apk".into();
                    self.host = "192.168.1.50".into();
                    self.pin = "3082010A0282010100C4A17E9B52D08F36E1A47C0935BD6218F7E4A9037C5D12B86E0FA3".repeat(8)[..540].to_string();
                }
                2 => {
                    self.screen = Screen::Working;
                    self.server = self.host.clone();
                    self.step = Step::Write;
                    self.part = (127 << 20, 205 << 20);
                }
                3 => self.screen = Screen::Done,
                _ => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            }
        } else {
            sh.frames += 1;
            if sh.frames == 5 {
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
            }
        }
        ctx.request_repaint();
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();
        if self.screen == Screen::Form {
            if let Some(p) = ctx.input(|i| i.raw.dropped_files.first().and_then(|f| f.path.clone())) {
                self.set_apk(&p);
            }
        }
        self.header(ctx);
        self.footer(ctx);
        egui::CentralPanel::default().frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(SIDE, 18))).show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| match self.screen {
                Screen::Form => self.form(ui),
                Screen::Working => self.working(ui),
                Screen::Done => self.done(ui),
            });
        });
        self.shoot(ctx);
    }
}
