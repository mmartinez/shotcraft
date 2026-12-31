//! First steps, one at a time: the permission macOS asks for, the keys that take screenshots, and the one shortcut to
//! remember. The daemon opens this on the first start, whenever macOS does not let ShotCraft record the screen, and
//! when the user opens ShotCraft although it is running.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use egui::{
    Align, Align2, Button, Color32, FontId, Frame, Galley, Key, Layout, Margin, Pos2, Rect, RichText, Role, Sense, Stroke, StrokeKind, TextureHandle, Ui, Vec2,
    ViewportCommand, WidgetInfo, pos2, vec2,
};
use egui_phosphor::regular as icon;

use shotcraft_engine::config::{Hotkeys, Settings, State, run_dir};
use shotcraft_engine::{capture, share};

use crate::mac_keys::{self, Blocked, MacUse};
use crate::permission_card::PermissionCard;
use crate::settings_view::{StartAtLogin, boxed, info, key_label, medium, on_wayland, wayland_banner};
use crate::{platform, theme};

const SIZE: Vec2 = vec2(460.0, 420.0);

const WHERE_IS_IT: &str = if cfg!(target_os = "macos") {
    "ShotCraft's icon is in the menu bar. If you can't see it, the notch or an app that hides icons may be covering it."
} else if cfg!(windows) {
    "ShotCraft's icon is in the corner of the taskbar, perhaps behind the arrow that shows hidden icons."
} else {
    "ShotCraft's icon is in the system tray, if your desktop has one."
};

/// The first thing that is still to do, so the window goes on in the right place after macOS has restarted ShotCraft.
enum Page {
    Permission,
    ChooseKeys,
    FreeKeys(Blocked),
    Ready,
}

struct Welcome {
    settings: Settings,
    settings_modified: Option<SystemTime>,
    allowed: Arc<AtomicBool>,
    /// The user has been through the first start, so ShotCraft had the permission and the keys are chosen.
    welcomed: bool,
    /// The user has gone to the privacy settings from here.
    been_there: bool,
    /// The user does not want to turn off keys that macOS took back right now.
    not_now: bool,
    login: StartAtLogin,
    try_it: Rc<Cell<bool>>,
    icon: Option<TextureHandle>,
    /// What the window is while the list of the permission is open.
    card: Option<PermissionCard>,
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

/// Whether the tray process has the keys of Capture Area, and which keys these are.
fn capture_area_keys() -> PathBuf {
    run_dir().join("capture-area")
}

/// For the tray process, whenever it has tried to register the shortcuts.
pub fn tell(keys: &str, registered: bool) {
    if let Err(e) = std::fs::write(capture_area_keys(), format!("{registered} {keys}")) {
        eprintln!("could not tell the welcome window about the shortcuts: {e}");
    }
}

/// Whether the tray process has registered these keys for Capture Area. `None` while it has not tried yet.
pub fn registered(keys: &str) -> Option<bool> {
    // One that started before an update to this version tells nothing.
    let Ok(told) = std::fs::read_to_string(capture_area_keys()) else { return Some(true) };
    let (registered, of) = told.split_once(' ')?;
    (of == keys).then_some(registered == "true")
}

/// Exists once the window has asked for the permission, until the user closes it.
fn unfinished() -> PathBuf {
    run_dir().join("permission")
}

/// Whether ShotCraft ended before the user had closed that window. macOS restarts it once the permission is turned on,
/// and the window has to go on then. Says so once.
pub fn goes_on() -> bool {
    std::fs::remove_file(unfinished()).is_ok()
}

pub fn run() -> anyhow::Result<()> {
    std::fs::create_dir_all(run_dir())?;
    std::fs::write(current_window(), std::process::id().to_string())?;
    let builder = egui::ViewportBuilder::default().with_title("ShotCraft").with_inner_size(SIZE).with_resizable(false);
    let try_it = Rc::new(Cell::new(false));
    let allowed = Arc::new(AtomicBool::new(capture::screen_access()));
    let replaced = Arc::new(AtomicBool::new(false));
    let (app_try_it, app_allowed, app_replaced) = (try_it.clone(), allowed.clone(), replaced.clone());
    let login = StartAtLogin::ask();
    theme::run("shotcraft-welcome", builder, move |ctx| {
        watch(ctx.clone(), app_allowed.clone(), app_replaced);
        Welcome {
            settings: Settings::load(),
            settings_modified: Settings::modified(),
            allowed: app_allowed,
            welcomed: State::load().welcomed,
            been_there: false,
            not_now: false,
            login: StartAtLogin::new(login),
            try_it: app_try_it,
            icon: theme::app_icon(128).map(|(rgba, size)| {
                let size = size as usize;
                ctx.load_texture("app-icon", egui::ColorImage::from_rgba_unmultiplied([size, size], &rgba), egui::TextureOptions::LINEAR)
            }),
            card: None,
        }
    })?;
    if replaced.load(Ordering::Relaxed) {
        return Ok(());
    }
    // Only once the user has closed it: macOS restarts the app when the permission is turned on, and the window
    // should come back then to say that it worked.
    let _ = std::fs::remove_file(unfinished());
    // Without the permission, the first start is not over.
    if allowed.load(Ordering::Relaxed) {
        State::update(|s| s.welcomed = true);
    }
    if try_it.get() {
        // Give the compositor a moment to remove this window, or it ends up in the capture.
        std::thread::sleep(Duration::from_millis(250));
        share::spawn(["capture-area"]);
    }
    Ok(())
}

/// Follow what happens outside the window, once a second: the permission turned on or off, shortcuts changed in
/// Settings (`ui` reloads them), and a newer window or ShotCraft quitting, which both close this one.
fn watch(ctx: egui::Context, allowed: Arc<AtomicBool>, replaced: Arc<AtomicBool>) {
    let me = std::process::id().to_string();
    let mut asked = false;
    std::thread::spawn(move || {
        while std::fs::read_to_string(current_window()).is_ok_and(|id| id == me) {
            if cfg!(target_os = "macos") {
                let access = share::screen_access();
                if !access && !std::mem::replace(&mut asked, true) {
                    let _ = std::fs::write(unfinished(), "");
                }
                allowed.store(access, Ordering::Relaxed);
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

/// What the user has to do in another app, as numbered steps.
fn instructions(ui: &mut Ui, steps: &[&str]) {
    boxed(ui, |ui| {
        ui.add_space(5.0);
        for (i, step) in steps.iter().enumerate() {
            ui.add_space(8.0);
            ui.horizontal_top(|ui| {
                let (circle, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                let visuals = ui.visuals();
                ui.painter().circle_filled(circle.center(), 11.0, visuals.widgets.inactive.bg_fill);
                ui.painter().text(circle.center(), Align2::CENTER_CENTER, i + 1, medium(12.5), visuals.text_color());
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.add_space((22.0 - ui.text_style_height(&egui::TextStyle::Body)) / 2.0);
                    ui.add(egui::Label::new(*step).wrap());
                });
            });
            ui.add_space(8.0);
        }
        ui.add_space(5.0);
    });
}

/// The last line of a page: where the user is or can go on the left, the buttons on the right.
fn footer(ui: &mut Ui, left: impl FnOnce(&mut Ui), buttons: impl FnOnce(&mut Ui)) {
    ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
        ui.horizontal(|ui| {
            left(ui);
            ui.with_layout(Layout::right_to_left(Align::Center), buttons);
        });
    });
}

fn step(ui: &mut Ui, number: usize, counted: bool) {
    if counted {
        ui.label(RichText::new(format!("Step {number} of 2")).color(ui.visuals().weak_text_color()));
    }
}

/// What screen readers say for keys, which are only painted.
fn spoken(binding: &str) -> String {
    binding.split('+').map(key_label).collect::<Vec<_>>().join(" ")
}

/// The symbol and the name of a key as printed on the keyboard.
fn printed(part: &str) -> (Option<&'static str>, &str) {
    match part {
        "Shift" if cfg!(target_os = "macos") => (Some(icon::ARROW_FAT_UP), "shift"),
        "Control" if cfg!(target_os = "macos") => (Some(icon::CONTROL), "control"),
        "Alt" if cfg!(target_os = "macos") => (Some(icon::OPTION), "option"),
        "Super" if cfg!(target_os = "macos") => (Some(icon::COMMAND), "command"),
        _ => (None, key_label(part)),
    }
}

/// Keys drawn like those of the keyboard. Small ones have a symbol or a name, large ones both.
struct KeyCaps {
    height: f32,
    /// Symbol, name and width.
    keys: Vec<(Option<&'static str>, Arc<Galley>, f32)>,
    text: Color32,
}

impl KeyCaps {
    fn new(ui: &Ui, height: f32, binding: &str) -> Self {
        let text = if ui.visuals().dark_mode { Color32::from_gray(235) } else { Color32::from_gray(45) };
        let keys = binding.split('+').map(|part| {
            let (symbol, name) = printed(part);
            let font = if symbol.is_some() { FontId::proportional(height * 0.24) } else { medium(height * 0.42) };
            let name = ui.painter().layout_no_wrap(name.to_owned(), font, text);
            let width = match symbol {
                Some(_) if height > 40.0 => height * 1.55,
                Some(_) => height,
                None => height.max(name.size().x + height * 0.5),
            };
            (symbol, name, width)
        });
        Self { height, keys: keys.collect(), text }
    }

    fn gap(&self) -> f32 {
        self.height * 0.14
    }

    fn width(&self) -> f32 {
        self.keys.iter().map(|key| key.2 + self.gap()).sum::<f32>() - self.gap()
    }

    /// Paints the keys from the middle of their left edge on. Returns where they end.
    fn paint(&self, ui: &Ui, left: Pos2) -> f32 {
        let (fill, edge) = if ui.visuals().dark_mode { (62, 88) } else { (255, 200) };
        let (fill, edge) = (Color32::from_gray(fill), Color32::from_gray(edge));
        let (radius, inset) = (self.height * 0.19, self.height * 0.17);
        let painter = ui.painter();
        let mut x = left.x;
        for (symbol, name, width) in &self.keys {
            let key = Rect::from_min_size(pos2(x, left.y - self.height / 2.0), vec2(*width, self.height));
            painter.rect_filled(key.translate(vec2(0.0, 1.5)), radius, edge);
            painter.rect(key, radius, fill, Stroke::new(1.0, edge), StrokeKind::Inside);
            match symbol {
                Some(symbol) if self.height > 40.0 => {
                    painter.text(key.right_top() + vec2(-inset, inset), Align2::RIGHT_TOP, symbol, FontId::proportional(self.height * 0.32), self.text);
                    painter.galley(key.left_bottom() + vec2(inset, -inset - name.size().y), name.clone(), self.text);
                }
                Some(symbol) => {
                    painter.text(key.center(), Align2::CENTER_CENTER, symbol, FontId::proportional(self.height * 0.54), self.text);
                }
                None => painter.galley(key.center() - name.size() / 2.0, name.clone(), self.text),
            }
            x = key.right() + self.gap();
        }
        x - self.gap()
    }
}

/// One of the two sets of keys, with what it does and what it takes. Whether the user has clicked it.
fn choice(ui: &mut Ui, size: Vec2, bindings: [&str; 3], name: &str, effect: &str, (glyph, effort): (&str, &str)) -> bool {
    const PAD: f32 = 16.0;
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let label = || format!("{name}, {}, 4 and 5. {effect} {effort}.", spoken(bindings[0]));
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), label()));
    let visuals = ui.visuals();
    let fill = if response.is_pointer_button_down_on() { visuals.widgets.inactive.weak_bg_fill } else { theme::box_fill(visuals) };
    let marked = response.hovered() || response.has_focus();
    let stroke = if marked { Stroke::new(1.5, theme::ACCENT) } else { visuals.widgets.noninteractive.bg_stroke };
    let painter = ui.painter();
    painter.rect(rect, 10, fill, stroke, StrokeKind::Inside);

    let inner = rect.shrink(PAD);
    let mut x = inner.left();
    // The keys that go with 3, 4 and 5 are the same for all three.
    let (with, _) = bindings[0].rsplit_once('+').unwrap_or_default();
    for (i, keys) in std::iter::once(with).chain(bindings.map(|binding| binding.rsplit_once('+').map_or(binding, |(_, key)| key))).enumerate() {
        x = KeyCaps::new(ui, 27.0, keys).paint(ui, pos2(x, inner.top() + 13.5)) + if i == 0 { 9.0 } else { 4.0 };
    }
    let (strong, text, weak) = (visuals.strong_text_color(), visuals.text_color(), visuals.weak_text_color());
    let name = painter.layout_no_wrap(name.to_owned(), medium(14.0), strong);
    let effect = painter.layout(effect.to_owned(), FontId::proportional(12.5), text, inner.width());
    let at = inner.left_top() + vec2(0.0, 43.0);
    painter.galley(at + vec2(0.0, name.size().y + 4.0), effect, text);
    painter.galley(at, name, strong);
    let glyph = painter.text(inner.left_bottom() + vec2(0.0, 2.0), Align2::LEFT_BOTTOM, glyph, FontId::proportional(14.0), weak);
    painter.text(pos2(glyph.right() + 5.0, glyph.center().y), Align2::LEFT_CENTER, effort, FontId::proportional(12.0), weak);
    response.clicked()
}

/// One of the keys, and whether macOS still answers it.
fn key_state(ui: &mut Ui, binding: &str, what: &str, used: MacUse) {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
    let weak = ui.visuals().weak_text_color();
    let (glyph, color, state) = match used {
        MacUse::Nothing => (icon::CHECK_CIRCLE, theme::ACCENT, "Off"),
        MacUse::Screenshots => (icon::CIRCLE, weak, "Still on"),
        MacUse::Other => (icon::CIRCLE, weak, "Other shortcut"),
    };
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{}, {what}: {state}", spoken(binding))));
    let end = KeyCaps::new(ui, 24.0, binding).paint(ui, rect.left_center());
    let (painter, font, text) = (ui.painter(), FontId::proportional(14.0), ui.visuals().text_color());
    painter.text(pos2(end + 12.0, rect.center().y), Align2::LEFT_CENTER, what, font.clone(), text);
    let glyph = painter.text(rect.right_center(), Align2::RIGHT_CENTER, glyph, FontId::proportional(18.0), color);
    painter.text(pos2(glyph.left() - 8.0, rect.center().y), Align2::RIGHT_CENTER, state, font, text);
}

/// The one shortcut to remember, and what to do with it.
fn shortcut(ui: &mut Ui, binding: &str, text: &str) {
    const HEIGHT: f32 = 50.0;
    boxed(ui, |ui| {
        ui.vertical_centered(|ui| {
            ui.add_space(22.0);
            if binding.is_empty() {
                ui.add_space(HEIGHT / 2.0);
                ui.label("Capture Area has no shortcut");
                ui.add_space(HEIGHT / 2.0);
            } else {
                let mut keys = KeyCaps::new(ui, HEIGHT, binding);
                if keys.width() > ui.available_width() {
                    keys = KeyCaps::new(ui, HEIGHT * ui.available_width() / keys.width(), binding);
                }
                let (rect, response) = ui.allocate_exact_size(vec2(keys.width(), HEIGHT), Sense::hover());
                response.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("Capture Area shortcut: {}", spoken(binding))));
                keys.paint(ui, rect.left_center());
                ui.add_space(12.0);
                ui.label(text);
            }
            ui.add_space(20.0);
        });
    });
}

impl Welcome {
    fn page(&self) -> Page {
        if !self.allowed.load(Ordering::Relaxed) {
            return Page::Permission;
        }
        match mac_keys::blocked(&self.settings.hotkeys) {
            Some(blocked) if blocked.waiting || !self.not_now => Page::FreeKeys(blocked),
            _ if self.keys_open() => Page::ChooseKeys,
            _ => Page::Ready,
        }
    }

    /// Whether the user still has to choose the keys. Whoever has changed a shortcut in Settings already has.
    fn keys_open(&self) -> bool {
        cfg!(target_os = "macos") && !self.welcomed && self.settings.hotkeys == Hotkeys::default()
    }

    fn header(&self, ui: &mut Ui, title: &str, text: &str) {
        ui.horizontal(|ui| {
            if let Some(icon) = &self.icon {
                ui.add(egui::Image::new(icon).fit_to_exact_size(vec2(56.0, 56.0)));
                ui.add_space(6.0);
            }
            ui.vertical(|ui| {
                ui.add_space(6.0);
                ui.label(RichText::new(title).font(medium(20.0)).color(ui.visuals().strong_text_color()));
                ui.label(text);
            });
        });
        ui.add_space(20.0);
    }

    fn permission(&mut self, ui: &mut Ui) {
        const RESTART: &str = "Let macOS restart ShotCraft. Then you're back here.";
        if self.welcomed {
            self.header(ui, "Allow screen recording again", "macOS forgets it when ShotCraft is updated.");
            let remove = "Open System Settings, select ShotCraft in the list and click the minus button.";
            instructions(ui, &[remove, "Click the button here again and turn on ShotCraft.", RESTART]);
        } else {
            self.header(ui, "Allow screen recording", "macOS asks for this before any screenshot.");
            instructions(ui, &["Open System Settings with the button below.", "Turn on ShotCraft in the list.", RESTART]);
            if self.been_there {
                info(ui, "Is ShotCraft already on? Select it, click the minus button, then click the button here again.");
            }
        }
        let counted = self.keys_open();
        footer(
            ui,
            |ui| step(ui, 1, counted),
            |ui| {
                if ui.add(primary("Open System Settings")).clicked() {
                    self.been_there = true;
                    self.card = PermissionCard::open(ui.ctx(), self.welcomed, self.icon.clone());
                    if self.card.is_none() {
                        // Puts ShotCraft into the list.
                        capture::request_screen_access();
                    }
                    if !platform::open_screen_recording_settings() {
                        share::warn("Could not open the privacy settings", "Open them yourself and turn on Screen Recording for ShotCraft.");
                    }
                }
            },
        );
    }

    fn choose_keys(&mut self, ui: &mut Ui) {
        const GAP: f32 = 12.0;
        self.header(ui, "Choose your screenshot keys", "Click one. You can change it later in Settings.");
        let size = vec2((ui.available_width() - GAP) / 2.0, 168.0);
        let keys = &self.settings.hotkeys;
        let (mut mac, mut separate) = (false, false);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            let bindings = mac_keys::KEYS.map(|key| key.binding);
            mac = choice(ui, size, bindings, "The Mac's own keys", "ShotCraft takes over from Apple's screenshot tool.", (icon::GEAR, "Needs System Settings"));
            let bindings = [&keys.capture_fullscreen, &keys.capture_area, &keys.all_in_one].map(String::as_str);
            separate = choice(ui, size, bindings, "Separate keys", "Apple's screenshot tool keeps its own.", (icon::CHECK, "Nothing to set up"));
        });
        ui.add_space(4.0);
        info(ui, "3 captures the whole screen, 4 an area, and 5 shows all modes.");
        footer(ui, |ui| step(ui, 2, true), |_| ());
        if mac {
            mac_keys::want(ui.ctx());
        } else if separate {
            self.keep_separate_keys();
        }
    }

    /// The keys ShotCraft comes with stay, and no window asks again.
    fn keep_separate_keys(&mut self) {
        mac_keys::forget();
        self.welcomed = true;
        State::update(|s| s.welcomed = true);
    }

    fn free_keys(&mut self, ui: &mut Ui, blocked: &Blocked) {
        let now = if blocked.waiting { "ShotCraft takes them over as soon as they are off." } else { "macOS and ShotCraft both use them right now." };
        self.header(ui, "Turn off Apple's screenshot keys", now);
        ui.label(if blocked.by_screenshots() { "In Keyboard Shortcuts, click Screenshots and turn off these:" } else { mac_keys::TURN_OFF_OTHER });
        ui.add_space(4.0);
        boxed(ui, |ui| {
            for (i, (key, used)) in blocked.keys.iter().enumerate() {
                if i > 0 {
                    ui.add(egui::Separator::default().spacing(0.0));
                }
                key_state(ui, key.binding, key.what, *used);
            }
        });
        if blocked.waiting {
            info(ui, "You can close this window. ShotCraft keeps waiting for a day.");
        }
        let counted = self.keys_open();
        footer(
            ui,
            |ui| step(ui, 2, counted),
            |ui| {
                if ui.add(primary("Open System Settings")).clicked() {
                    mac_keys::open_settings();
                }
                if blocked.waiting {
                    if ui.button("Use Separate Keys").clicked() {
                        self.keep_separate_keys();
                    }
                } else {
                    // Not the id of the other button, which could take this place during a click.
                    ui.skip_ahead_auto_ids(1);
                    self.not_now |= ui.button("Not Now").clicked();
                }
            },
        );
    }

    fn ready(&mut self, ui: &mut Ui) {
        if on_wayland() {
            self.header(ui, "ShotCraft is ready", "It runs in the background.");
            wayland_banner(ui);
        } else {
            let keys = &self.settings.hotkeys.capture_area;
            let registered = registered(keys);
            let (title, now) = match registered {
                None => ("Almost ready", "ShotCraft is setting up your shortcuts."),
                Some(false) => ("ShotCraft is ready", "It runs in the background."),
                Some(true) => ("ShotCraft is ready", "It waits in the background for your shortcuts."),
            };
            self.header(ui, title, now);
            let hint = match registered {
                _ if mac_keys::blocked(&self.settings.hotkeys).is_some_and(|blocked| blocked.has(keys)) => "macOS still uses these keys itself",
                None => "One moment",
                Some(false) => "These keys are not available. Choose others in Settings.",
                Some(true) => "Press these keys, then drag across an area",
            };
            shortcut(ui, keys, hint);
        }
        self.login.show(ui);
        info(ui, WHERE_IS_IT);
        footer(
            ui,
            |ui| {
                if ui.link("All shortcuts").clicked() {
                    share::spawn(["open-settings", "--tab", "shortcuts"]);
                }
            },
            |ui| {
                let take = ui.add(primary("Take a Screenshot")).clicked();
                if take {
                    self.try_it.set(true);
                }
                if ui.button("Done").clicked() || take {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                }
            },
        );
    }
}

impl eframe::App for Welcome {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.card.as_mut().is_some_and(|card| card.follow(ctx, self.allowed.load(Ordering::Relaxed))) {
            self.card = None;
        }
    }

    fn ui(&mut self, root: &mut egui::Ui, frame: &mut eframe::Frame) {
        if self.card.as_mut().is_some_and(|card| card.show(root, frame)) {
            return;
        }
        let ctx = &root.ctx().clone();
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        mac_keys::poll();
        let modified = Settings::modified();
        if modified != self.settings_modified {
            self.settings = Settings::load();
            self.settings_modified = modified;
        }
        self.login.poll(ctx);
        let page = self.page();
        let frame = Frame::central_panel(&ctx.global_style()).inner_margin(Margin::same(24));
        egui::CentralPanel::default().frame(frame).show(root, |ui| {
            // Another page can take this one's place during a click. With ids of its own, it does not get that click.
            ui.push_id(std::mem::discriminant(&page), |ui| match page {
                Page::Permission => self.permission(ui),
                Page::ChooseKeys => self.choose_keys(ui),
                Page::FreeKeys(blocked) => self.free_keys(ui, &blocked),
                Page::Ready => self.ready(ui),
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    use crate::platform::stand_in;
    use crate::test_window::Window;

    const READY: &str = "ShotCraft is ready";

    /// The window as it opens now, on a system that lets ShotCraft record the screen.
    fn opened() -> Welcome {
        Welcome {
            settings: Settings::load(),
            settings_modified: Settings::modified(),
            allowed: Arc::new(AtomicBool::new(true)),
            welcomed: State::load().welcomed,
            been_there: false,
            not_now: false,
            login: StartAtLogin::new(std::thread::spawn(|| None)),
            try_it: Rc::default(),
            icon: None,
            card: None,
        }
    }

    fn window(test: &str, before: impl FnOnce()) -> Option<Window<Welcome>> {
        Window::open(module_path!(), test, SIZE, || {
            before();
            opened()
        })
    }

    fn save(change: impl FnOnce(&mut Settings)) {
        Settings::update(change).unwrap();
    }

    #[cfg(target_os = "macos")]
    fn count(window: &mut Window<Welcome>, text: &str) -> usize {
        window.frame(&[]).iter().filter(|(shown, _)| shown == text).count()
    }

    #[cfg(target_os = "macos")]
    fn use_the_mac_keys(settings: &mut Settings) {
        let keys = &mut settings.hotkeys;
        for (key, binding) in [(&mut keys.capture_fullscreen, "3"), (&mut keys.capture_area, "4"), (&mut keys.all_in_one, "5")] {
            *key = format!("Shift+Super+Digit{binding}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_first_start_shows_a_shortcut_only_once_the_keys_are_chosen_and_work() {
        let Some(mut window) = window("the_first_start_shows_a_shortcut_only_once_the_keys_are_chosen_and_work", || ()) else { return };
        window.app.allowed.store(false, Ordering::Relaxed);
        assert!(window.shows("Allow screen recording") && !window.shows("Choose your screenshot keys"));
        window.app.allowed.store(true, Ordering::Relaxed);
        assert!(window.shows("Choose your screenshot keys") && !window.shows(READY));

        window.click("The Mac's own keys");
        assert_eq!(count(&mut window, "Still on"), 3);
        assert!(Settings::load() == Settings::default(), "macOS still has the keys");
        window.click("Open System Settings");
        assert_eq!(stand_in::OPENED.get(), 1);
        stand_in::TURNED_OFF.set(&[28, 184]);
        assert_eq!((count(&mut window, "Off"), count(&mut window, "Still on")), (2, 1));

        tell(&Settings::default().hotkeys.capture_area, true);
        stand_in::TURNED_OFF.set(&stand_in::ALL);
        window.frame(&[]);
        assert!(window.shows("Almost ready") && !window.shows(READY), "the tray process still has the old keys");
        tell("Shift+Super+Digit4", true);
        assert!(window.shows(READY) && window.shows("shift") && window.shows("command") && window.shows("4"));
        let mut expected = Settings::default();
        use_the_mac_keys(&mut expected);
        assert!(Settings::load() == expected);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn keys_that_macos_does_not_use_work_at_once() {
        let off = || stand_in::TURNED_OFF.set(&stand_in::ALL);
        let Some(mut window) = window("keys_that_macos_does_not_use_work_at_once", off) else { return };
        window.click("The Mac's own keys");
        window.frame(&[]);
        assert!(window.shows(READY) && window.shows("command"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn separate_keys_are_a_choice_for_good() {
        let Some(mut window) = window("separate_keys_are_a_choice_for_good", || ()) else { return };
        window.click("The Mac's own keys");
        window.click("Use Separate Keys");
        assert!(window.shows(READY) && window.shows("control") && window.shows("option"));
        stand_in::TURNED_OFF.set(&stand_in::ALL); // for another reason
        window.frame(&[]);
        assert!(window.shows("control") && Settings::load() == Settings::default());
        window.app = opened();
        assert!(window.shows(READY), "a window that opens later does not ask again");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn after_an_update_only_the_permission_is_missing() {
        let Some(mut window) = window("after_an_update_only_the_permission_is_missing", || State::update(|s| s.welcomed = true)) else { return };
        window.app.allowed.store(false, Ordering::Relaxed);
        assert!(window.shows("Allow screen recording again"));
        let up = window.mouse_down("Open System Settings");
        window.app.allowed.store(true, Ordering::Relaxed);
        assert!(window.shows(READY));
        window.frame(&[up]);
        assert!(!window.app.try_it.get(), "a click on one page must not reach the button in the same place on the next");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_key_that_macos_took_back_is_named_but_can_wait() {
        let Some(mut window) = window("a_key_that_macos_took_back_is_named_but_can_wait", || {
            save(use_the_mac_keys);
            stand_in::TURNED_OFF.set(&[28, 184]);
        }) else {
            return;
        };
        assert_eq!((count(&mut window, "Off"), count(&mut window, "Still on")), (2, 1));
        window.click("Not Now");
        assert!(window.shows(READY) && window.shows("macOS still uses these keys itself"));
        stand_in::TURNED_OFF.set(&[28, 30]);
        assert!(window.shows("Press these keys, then drag across an area"), "only another key is taken now");
        window.app = opened();
        assert!(!window.shows(READY), "the next window says it again");
        stand_in::TURNED_OFF.set(&stand_in::ALL);
        assert!(window.shows(READY));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn whoever_has_changed_a_shortcut_is_not_asked_for_keys() {
        let change = || save(|s| s.hotkeys.capture_window = "Shift+Super+Digit4".into());
        let Some(mut window) = window("whoever_has_changed_a_shortcut_is_not_asked_for_keys", change) else { return };
        window.click("Not Now"); // macOS has these keys as well
        assert!(window.shows(READY) && window.shows("option"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn screen_readers_hear_which_keys_a_choice_is_about() {
        let Some(mut window) = window("screen_readers_hear_which_keys_a_choice_is_about", || ()) else { return };
        let said = window.spoken();
        assert!(said.iter().any(|name| name.starts_with("The Mac's own keys, Shift Cmd 3, 4 and 5.")), "{said:?}");
        assert!(said.iter().any(|name| name.starts_with("Separate keys, Ctrl Option 3, 4 and 5.")), "{said:?}");
        window.click("The Mac's own keys");
        let said = window.spoken();
        assert!(said.iter().any(|name| name == "Shift Cmd 4, Area: Still on"), "{said:?}");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn other_systems_need_no_setup() {
        let Some(mut window) = window("other_systems_need_no_setup", || ()) else { return };
        assert!(window.shows(READY) && window.shows("Alt") && window.shows("Shift") && window.shows("4"));
    }

    #[test]
    fn a_shortcut_counts_only_once_the_tray_process_has_it() {
        const PRESS: &str = "Press these keys, then drag across an area";
        const UNAVAILABLE: &str = "These keys are not available. Choose others in Settings.";
        const WAITS: &str = "It waits in the background for your shortcuts.";
        let Some(mut window) = window("a_shortcut_counts_only_once_the_tray_process_has_it", || State::update(|s| s.welcomed = true)) else { return };
        assert!(window.shows(READY) && window.shows(PRESS), "an older tray process tells nothing");
        tell("", false);
        assert!(window.shows("Almost ready") && !window.shows(PRESS), "the tray process is just starting");
        tell(&Settings::default().hotkeys.capture_area, true);
        assert!(window.shows(READY) && window.shows(PRESS));

        save(|s| s.hotkeys.capture_area = "F9".into());
        assert!(window.shows("Almost ready") && window.shows("F9"));
        assert!(!window.shows(READY) && !window.shows(PRESS) && !window.shows(UNAVAILABLE));
        tell("F9", false);
        let at = window.frame(&[]).into_iter().find_map(|(text, at)| (text == UNAVAILABLE).then_some(at)).unwrap();
        assert!(at.left() > 24.0 && at.right() < 436.0 && at.height() < 20.0, "it does not fit into one line: {at}");
        assert!(!window.shows(PRESS) && !window.shows(WAITS), "perhaps no shortcut works");
        tell("F9", true);
        assert!(window.shows(READY) && window.shows(PRESS) && window.shows(WAITS));
    }

    #[test]
    fn the_users_own_shortcut_shows_whatever_it_is() {
        let long = || save(|s| s.hotkeys.capture_area = "Control+Alt+Shift+Super+BracketLeft".into());
        let Some(mut window) = window("the_users_own_shortcut_shows_whatever_it_is", long) else { return };
        let texts = window.frame(&[]);
        assert!(texts.iter().any(|(text, _)| text == READY) && texts.iter().any(|(text, _)| text == "BracketLeft"));
        for (text, at) in texts {
            // Letters may reach a fraction of a pixel out of their line.
            assert!(at.left() > 23.0 && at.right() < 437.0, "{text} does not fit: {at}");
        }
        let said = window.spoken();
        assert!(said.iter().any(|text| text.starts_with("Capture Area shortcut: Ctrl ") && text.ends_with(" BracketLeft")), "{said:?}");
        save(|s| s.hotkeys.capture_area.clear());
        window.app = opened();
        assert!(window.shows("Capture Area has no shortcut"));
        window.click("Take a Screenshot");
        window.frame(&[]);
        assert!(window.app.try_it.get(), "another frame before the window closes must not call it off");
    }
}
