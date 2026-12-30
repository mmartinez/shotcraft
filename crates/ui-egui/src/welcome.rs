//! First steps: the permission macOS asks for, the main shortcuts, where the icon is and starting at login.
//! The daemon opens this on the first start and whenever macOS does not let ShotCraft record the screen.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use egui::{Align, Button, Color32, Frame, Key, Layout, Margin, RichText, TextureHandle, Ui, ViewportCommand, vec2};

use shotcraft_engine::config::{Settings, State, run_dir};
use shotcraft_engine::{capture, share};

use crate::settings_view::{StartAtLogin, done, group, info, medium, on_wayland, shortcut_keys, wayland_banner};
use crate::{mac_keys, platform, theme};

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
    settings_modified: Option<SystemTime>,
    allowed: Arc<AtomicBool>,
    login: StartAtLogin,
    try_it: Rc<Cell<bool>>,
    icon: Option<TextureHandle>,
}

/// Names the process that shows the window. A newer window writes itself in and `close` removes the file; a
/// window that no longer finds itself in there closes.
fn current_window() -> PathBuf {
    run_dir().join("welcome")
}

/// Close the window, whichever process shows it.
pub fn close() {
    let _ = std::fs::remove_file(current_window());
}

pub fn run() -> anyhow::Result<()> {
    std::fs::create_dir_all(run_dir())?;
    std::fs::write(current_window(), std::process::id().to_string())?;
    let height = if cfg!(target_os = "macos") { 667.0 } else { 474.0 } + if on_wayland() { 84.0 } else { 0.0 };
    let builder = egui::ViewportBuilder::default().with_title("Welcome to ShotCraft").with_inner_size(vec2(460.0, height)).with_resizable(false);
    let try_it = Rc::new(Cell::new(false));
    let replaced = Arc::new(AtomicBool::new(false));
    let closed = Arc::new(AtomicBool::new(false));
    let (app_try_it, app_replaced, app_closed) = (try_it.clone(), replaced.clone(), closed.clone());
    let login = StartAtLogin::ask();
    theme::run("shotcraft-welcome", builder, move |ctx| {
        let allowed = Arc::new(AtomicBool::new(capture::screen_access()));
        if !allowed.load(Ordering::Relaxed) {
            capture::request_screen_access();
        }
        watch(ctx.clone(), allowed.clone(), app_replaced, app_closed);
        Welcome {
            settings: Settings::load(),
            settings_modified: Settings::modified(),
            allowed,
            login: StartAtLogin::new(login),
            try_it: app_try_it,
            icon: theme::app_icon(128).map(|(rgba, size)| {
                let size = size as usize;
                ctx.load_texture("app-icon", egui::ColorImage::from_rgba_unmultiplied([size, size], &rgba), egui::TextureOptions::LINEAR)
            }),
        }
    })?;
    if replaced.load(Ordering::Relaxed) {
        return Ok(());
    }
    // The process can outlive the window by minutes (`mac_keys::finish`).
    closed.store(true, Ordering::Relaxed);
    // Only once the user has closed it: macOS restarts the app when the permission is turned on, and the window
    // should come back then to say that it worked.
    State::update(|s| s.welcomed = true);
    if try_it.get() {
        // Give the compositor a moment to remove this window, or it ends up in the capture.
        std::thread::sleep(Duration::from_millis(250));
        share::spawn(["capture-area"]);
    }
    mac_keys::finish();
    Ok(())
}

/// Follow what happens outside the window, once a second: the permission turned on or off, shortcuts changed in
/// Settings (`ui` reloads them), and a newer window or ShotCraft quitting, which both close this one. Stops once
/// the window is `closed`.
fn watch(ctx: egui::Context, allowed: Arc<AtomicBool>, replaced: Arc<AtomicBool>, closed: Arc<AtomicBool>) {
    let me = std::process::id().to_string();
    std::thread::spawn(move || {
        while std::fs::read_to_string(current_window()).is_ok_and(|id| id == me) {
            if closed.load(Ordering::Relaxed) {
                return;
            }
            if cfg!(target_os = "macos") {
                allowed.store(share::screen_access(), Ordering::Relaxed);
            }
            ctx.request_repaint();
            std::thread::sleep(Duration::from_secs(1));
        }
        replaced.store(true, Ordering::Relaxed);
        ctx.send_viewport_cmd(ViewportCommand::Close);
    });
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
                    done(ui, "Allowed");
                } else if ui.add(primary("Open Privacy Settings")).clicked() {
                    capture::request_screen_access();
                    if !platform::open_screen_recording_settings() {
                        share::warn("Could not open the privacy settings", "Open them yourself and turn on Screen Recording for ShotCraft.");
                    }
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
        let mut to_do = None;
        group(ui, "Shortcuts", |rows| {
            let all = self.settings.hotkeys.entries_mut();
            for (cmd, help) in SHORTCUTS {
                let Some((label, _, keys)) = all.iter().find(|entry| entry.1 == cmd && !entry.2.is_empty()) else { continue };
                rows.row(label, Some(help), |ui| {
                    if shortcut_keys(ui, keys, label).on_hover_text("Change it in Settings").clicked() {
                        share::spawn(["open-settings", "--tab", "shortcuts"]);
                    }
                });
            }
            if cfg!(target_os = "macos") {
                to_do = mac_keys::row(rows, &self.settings.hotkeys);
            }
        });
        wayland_banner(ui);
        info(ui, to_do.unwrap_or(WHERE_IS_IT));
    }
}

impl eframe::App for Welcome {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &root.ctx().clone();
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        let modified = Settings::modified();
        if modified != self.settings_modified {
            self.settings = Settings::load();
            self.settings_modified = modified;
        }
        // `watch` repaints every second, so there is always a next try.
        mac_keys::poll(&mut self.settings.hotkeys);
        self.login.poll(ctx);
        let allowed = self.allowed.load(Ordering::Relaxed);
        let frame = Frame::central_panel(&ctx.global_style()).inner_margin(Margin::same(24));
        egui::CentralPanel::default().frame(frame).show(root, |ui| {
            self.header(ui);
            if cfg!(target_os = "macos") {
                self.permission(ui, allowed);
            }
            self.shortcuts(ui);
            self.login.show(ui);
            ui.with_layout(Layout::right_to_left(Align::Max), |ui| {
                if ui.add_enabled(allowed, primary("Take a screenshot")).clicked() {
                    self.try_it.set(true);
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            });
        });
    }
}
