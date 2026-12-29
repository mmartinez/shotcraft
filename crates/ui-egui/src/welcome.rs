//! First steps: the permission macOS asks for, the main shortcuts and where the icon is.
//! The daemon opens this on the first start and whenever macOS does not let ShotCraft record the screen.

use std::cell::Cell;
use std::fs::File;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use egui::{Align, Button, Color32, Frame, Key, Layout, Margin, RichText, TextureHandle, Ui, ViewportCommand, vec2};
use egui_phosphor::regular as icon;

use shotcraft_engine::config::{Settings, State};
use shotcraft_engine::{capture, share};

use crate::settings_view::{group, medium, on_wayland, shortcut_keys, wayland_banner};
use crate::{platform, theme};

/// The shortcuts worth knowing on the first day, and what they do; Settings lists them all.
const SHORTCUTS: [(&str, &str); 3] =
    [("capture-area", "Drag across what you want to capture"), ("all-in-one", "All capture modes in one bar"), ("open-history", "Find your earlier captures")];

const WHERE_IS_IT: &str = if cfg!(target_os = "macos") {
    "ShotCraft's icon is in the menu bar. If you can't see it, the notch or an app that hides icons may be covering it. The shortcuts work either way."
} else if cfg!(windows) {
    "ShotCraft's icon is in the corner of the taskbar, perhaps behind the arrow that shows hidden icons. The shortcuts work either way."
} else {
    "ShotCraft's icon is in the system tray, if your desktop has one."
};

struct Welcome {
    settings: Settings,
    allowed: Arc<AtomicBool>,
    try_it: Rc<Cell<bool>>,
    icon: Option<TextureHandle>,
    _slot: File,
}

pub fn run() -> anyhow::Result<()> {
    let (slot, lock) = theme::claim_slot("welcome")?;
    if slot > 0 {
        if !capture::screen_access() {
            share::warn("ShotCraft can't record the screen yet", "Turn it on in System Settings, then try again.");
        }
        return Ok(());
    }
    let height = if cfg!(target_os = "macos") { 544.0 } else { 384.0 } + if on_wayland() { 84.0 } else { 0.0 };
    let builder = egui::ViewportBuilder::default().with_title("Welcome to ShotCraft").with_inner_size(vec2(460.0, height)).with_resizable(false);
    let try_it = Rc::new(Cell::new(false));
    let app_try_it = try_it.clone();
    theme::run("shotcraft-welcome", builder, move |ctx| Welcome {
        settings: Settings::load(),
        allowed: watch_access(ctx),
        try_it: app_try_it,
        icon: theme::app_icon(128).map(|(rgba, size)| {
            let size = size as usize;
            ctx.load_texture("app-icon", egui::ColorImage::from_rgba_unmultiplied([size, size], &rgba), egui::TextureOptions::LINEAR)
        }),
        _slot: lock,
    })?;
    // Only once the user has closed it: macOS restarts the app when the permission is turned on, and the window
    // should come back then to say that it worked.
    State::update(|s| s.welcomed = true);
    if try_it.get() {
        // Give the compositor a moment to remove this window, or it ends up in the capture.
        std::thread::sleep(Duration::from_millis(250));
        share::spawn(["capture-area"]);
    }
    Ok(())
}

/// Whether ShotCraft may record the screen, kept up to date until the answer is yes.
fn watch_access(ctx: &egui::Context) -> Arc<AtomicBool> {
    let allowed = Arc::new(AtomicBool::new(capture::screen_access()));
    if !allowed.load(Ordering::Relaxed) {
        let (allowed, ctx) = (allowed.clone(), ctx.clone());
        std::thread::spawn(move || {
            while !share::screen_access() {
                std::thread::sleep(Duration::from_secs(1));
            }
            allowed.store(true, Ordering::Relaxed);
            ctx.request_repaint();
        });
    }
    allowed
}

/// Small print in the normal text colour, because these are instructions.
fn info(ui: &mut Ui, text: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(text).size(12.0));
}

fn primary(text: &str) -> Button<'_> {
    Button::new(RichText::new(text).color(Color32::WHITE)).fill(theme::ACCENT)
}

impl Welcome {
    fn header(&self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if let Some(icon) = &self.icon {
                ui.add(egui::Image::new(icon).fit_to_exact_size(vec2(56.0, 56.0)));
                ui.add_space(6.0);
            }
            ui.vertical(|ui| {
                ui.add_space(6.0);
                ui.label(RichText::new("Welcome to ShotCraft").font(medium(20.0)).color(ui.visuals().strong_text_color()));
                ui.label("It runs in the background and waits for your shortcuts.");
            });
        });
    }

    fn permission(&self, ui: &mut Ui, allowed: bool) {
        group(ui, "Permission", |rows| {
            rows.row("Screen recording", Some("Without it, windows are missing"), |ui| {
                if allowed {
                    ui.label("Allowed");
                    ui.label(RichText::new(icon::CHECK_CIRCLE).size(18.0).color(theme::ACCENT));
                } else if ui.add(primary("Open System Settings")).clicked() {
                    capture::request_screen_access();
                    platform::open_screen_recording_settings();
                }
            });
        });
        info(
            ui,
            if allowed {
                "ShotCraft can take screenshots now."
            } else {
                "Turn on ShotCraft there. If it is already on, remove it with the minus button and click here again."
            },
        );
    }

    fn shortcuts(&mut self, ui: &mut Ui) {
        let all = self.settings.hotkeys.entries_mut();
        group(ui, "Shortcuts", |rows| {
            for (cmd, help) in SHORTCUTS {
                let Some((label, _, keys)) = all.iter().find(|entry| entry.1 == cmd && !entry.2.is_empty()) else { continue };
                rows.row(label, Some(help), |ui| {
                    if shortcut_keys(ui, keys, label).on_hover_text("Change it in Settings").clicked() {
                        share::spawn(["open-settings", "--tab", "shortcuts"]);
                    }
                });
            }
        });
        wayland_banner(ui);
        info(ui, WHERE_IS_IT);
    }
}

impl eframe::App for Welcome {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &root.ctx().clone();
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        let allowed = self.allowed.load(Ordering::Relaxed);
        let frame = Frame::central_panel(&ctx.global_style()).inner_margin(Margin::same(24));
        egui::CentralPanel::default().frame(frame).show(root, |ui| {
            self.header(ui);
            if cfg!(target_os = "macos") {
                self.permission(ui, allowed);
            }
            self.shortcuts(ui);
            ui.with_layout(Layout::right_to_left(Align::Max), |ui| {
                if ui.add_enabled(allowed, primary("Take a screenshot")).clicked() {
                    self.try_it.set(true);
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            });
        });
    }
}
