//! Settings window: a sidebar of pages, each a stack of grouped rows with the label on the left and its control on
//! the right. Changes are saved immediately; the tray daemon reloads shortcuts on change.

use std::str::FromStr;
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use egui::{
    Align2, Color32, ComboBox, DragValue, FontFamily, FontId, Frame, Key, Margin, Modifiers, Response, RichText, Role, Sense, Stroke, StrokeKind, TextEdit,
    TextureHandle, Ui, WidgetInfo, vec2,
};
use egui_phosphor::regular as icon;
use global_hotkey::hotkey::HotKey;

use shotcraft_engine::config::{self, ExportFormat, QuickAccessSide, Settings, WindowCaptureStyle};
use shotcraft_engine::doc::fonts;
use shotcraft_engine::{autostart, share};

use crate::{mac_keys, theme};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    General,
    Shortcuts,
    QuickAccess,
    Screenshots,
    Cloud,
    Advanced,
    About,
}

/// Page, the name `open-settings --tab` takes, sidebar icon and title.
const TABS: [(Tab, &str, &str, &str); 7] = [
    (Tab::General, "general", icon::GEAR, "General"),
    (Tab::Shortcuts, "shortcuts", icon::KEYBOARD, "Shortcuts"),
    (Tab::QuickAccess, "quickaccess", icon::IMAGE_SQUARE, "Quick Access"),
    (Tab::Screenshots, "screenshots", icon::CAMERA, "Capture"),
    (Tab::Cloud, "cloud", icon::CLOUD_ARROW_UP, "Upload"),
    (Tab::Advanced, "advanced", icon::SLIDERS_HORIZONTAL, "Advanced"),
    (Tab::About, "about", icon::INFO, "About"),
];

const WINDOW_STYLES: [(WindowCaptureStyle, &str); 3] =
    [(WindowCaptureStyle::Shadow, "Transparent with shadow"), (WindowCaptureStyle::Background, "On a background"), (WindowCaptureStyle::Plain, "Window only")];

/// Settings rows: minimum height, vertical padding, and the gap between a label and its help line.
const ROW_MIN: f32 = 40.0;
const ROW_PAD: f32 = 9.0;
const HELP_GAP: f32 = 2.0;

struct SettingsApp {
    settings: Settings,
    saved: Settings,
    modified: Option<SystemTime>,
    tab: Tab,
    recording: Option<usize>,
    /// Why the last key combination was rejected while recording a shortcut.
    shortcut_error: Option<String>,
    login: StartAtLogin,
    /// The last save failure; cleared by the next successful save.
    error: Option<String>,
    headers_text: String,
    /// Numbers for the text fields of the upload page: URL and headers, file field, link in response. A new number
    /// makes a new field, which cannot undo to its old text.
    upload_fields: [u32; 3],
    icon: Option<TextureHandle>,
}

pub fn run(tab: Option<String>) -> anyhow::Result<()> {
    let tab = tab.and_then(|t| TABS.iter().find(|x| x.1 == t.to_ascii_lowercase()).map(|x| x.0)).unwrap_or(Tab::General);
    // The Shortcuts page has one more group on macOS.
    let height = if cfg!(target_os = "macos") { 632.0 } else { 560.0 };
    let builder = egui::ViewportBuilder::default().with_title("ShotCraft Settings").with_inner_size(vec2(780.0, height)).with_resizable(false);
    let modified = Settings::modified();
    let settings = Settings::load();
    let login = StartAtLogin::ask();
    theme::run("shotcraft-settings", builder, move |ctx| SettingsApp {
        headers_text: settings.upload.headers.join("\n"),
        upload_fields: [0; 3],
        saved: settings.clone(),
        settings,
        modified,
        tab,
        recording: None,
        shortcut_error: None,
        login: StartAtLogin::new(login),
        error: None,
        icon: theme::app_icon(128).map(|(rgba, size)| {
            let size = size as usize;
            ctx.load_texture("app-icon", egui::ColorImage::from_rgba_unmultiplied([size, size], &rgba), egui::TextureOptions::LINEAR)
        }),
    })
}

/// global-hotkey name for an egui key (`KeyA`, `Digit1`, `F5`, …).
fn key_code(key: Key) -> Option<String> {
    let name = key.name();
    if name.len() == 1 && name.chars().all(|c| c.is_ascii_uppercase()) {
        return Some(format!("Key{name}"));
    }
    if name.len() == 1 && name.chars().all(|c| c.is_ascii_digit()) {
        return Some(format!("Digit{name}"));
    }
    if name.starts_with('F') && name[1..].parse::<u8>().is_ok() {
        return Some(name.to_owned());
    }
    let code = match key {
        Key::Space => "Space",
        Key::Enter => "Enter",
        Key::Tab => "Tab",
        Key::ArrowUp => "ArrowUp",
        Key::ArrowDown => "ArrowDown",
        Key::ArrowLeft => "ArrowLeft",
        Key::ArrowRight => "ArrowRight",
        Key::Minus => "Minus",
        Key::Equals => "Equal",
        Key::Comma => "Comma",
        Key::Period => "Period",
        Key::Slash => "Slash",
        Key::Backslash => "Backslash",
        Key::Semicolon => "Semicolon",
        Key::Quote => "Quote",
        Key::Backtick => "Backquote",
        Key::OpenBracket => "BracketLeft",
        Key::CloseBracket => "BracketRight",
        Key::Insert => "Insert",
        Key::Delete => "Delete",
        Key::Home => "Home",
        Key::End => "End",
        Key::PageUp => "PageUp",
        Key::PageDown => "PageDown",
        _ => return None,
    };
    Some(code.to_owned())
}

fn binding(mods: Modifiers, key: Key) -> Option<String> {
    let code = key_code(key)?;
    let mut parts = Vec::new();
    if mods.ctrl {
        parts.push("Control");
    }
    if mods.alt {
        parts.push("Alt");
    }
    if mods.shift {
        parts.push("Shift");
    }
    if mods.mac_cmd {
        parts.push("Super");
    }
    // A global shortcut without modifiers would swallow normal typing (F-keys excepted).
    if parts.is_empty() && !code.starts_with('F') {
        return None;
    }
    parts.push(&code);
    Some(parts.join("+"))
}

/// What a key in a stored shortcut is called on this platform (`Control` → `Ctrl`, `KeyA` → `A`).
fn key_label(part: &str) -> &str {
    match part {
        "Control" => "Ctrl",
        "Alt" if cfg!(target_os = "macos") => "Option",
        "Super" if cfg!(target_os = "macos") => "Cmd",
        "Super" if cfg!(windows) => "Win",
        _ => ["Key", "Digit", "Arrow"].iter().find_map(|prefix| part.strip_prefix(prefix)).unwrap_or(part),
    }
}

pub(crate) fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(fonts::MEDIUM_FAMILY.into()))
}

fn help_font() -> FontId {
    FontId::proportional(12.0)
}

/// A titled box of rows, like the grouped lists of the platform settings apps.
pub(crate) fn group(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Rows<'_>)) {
    ui.add_space(18.0);
    if !title.is_empty() {
        ui.label(RichText::new(title).font(medium(13.0)).color(ui.visuals().weak_text_color()));
        ui.add_space(6.0);
    }
    let fill = if ui.visuals().dark_mode { Color32::from_gray(36) } else { Color32::from_gray(252) };
    Frame::new().fill(fill).stroke(ui.visuals().widgets.noninteractive.bg_stroke).corner_radius(10).inner_margin(Margin::symmetric(14, 0)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        add(&mut Rows { ui, first: true });
    });
}

/// Small print in the normal text colour, for instructions.
pub(crate) fn info(ui: &mut Ui, text: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(text).font(help_font()));
}

/// Small print under a group.
fn note(ui: &mut Ui, text: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(text).font(help_font()).color(ui.visuals().weak_text_color()));
}

/// A tinted message box across the page (save errors, platform limits).
fn banner(ui: &mut Ui, glyph: &str, color: Color32, text: &str) {
    ui.add_space(14.0);
    Frame::new()
        .fill(color.gamma_multiply(0.14))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.5)))
        .corner_radius(8)
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.label(RichText::new(glyph).size(16.0).color(color));
                ui.add(egui::Label::new(text).wrap());
            });
        });
}

pub(crate) fn on_wayland() -> bool {
    cfg!(target_os = "linux") && std::env::var("XDG_SESSION_TYPE").is_ok_and(|t| t.eq_ignore_ascii_case("wayland"))
}

/// On Wayland, say that the shortcuts do not work there.
pub(crate) fn wayland_banner(ui: &mut Ui) {
    if on_wayland() {
        banner(
            ui,
            icon::INFO,
            theme::ACCENT,
            "These shortcuts need an X11 session. On Wayland, bind your desktop's own shortcuts to commands such as shotcraft capture-area.",
        );
    }
}

/// A row's control once there is nothing left to do.
pub(crate) fn done(ui: &mut Ui, text: &str) {
    ui.label(text);
    ui.label(RichText::new(icon::CHECK_CIRCLE).size(18.0).color(theme::ACCENT));
}

/// The switch that starts ShotCraft at login, in a group of its own.
pub(crate) struct StartAtLogin {
    /// `None` where the system cannot do it.
    on: Option<bool>,
    /// The user has been in another window, perhaps to change this in the system's settings.
    left: bool,
}

impl StartAtLogin {
    /// Asks the system, on a thread so that the window can open meanwhile: macOS takes about 60 ms to answer.
    pub(crate) fn ask() -> JoinHandle<Option<bool>> {
        std::thread::spawn(autostart::is_on)
    }

    pub(crate) fn new(asked: JoinHandle<Option<bool>>) -> Self {
        Self { on: asked.join().unwrap_or_default(), left: false }
    }

    /// Asks again when the user comes back to the window. For every frame, also while another page shows.
    pub(crate) fn poll(&mut self, ctx: &egui::Context) {
        let (focused, lost) = ctx.input(|i| (i.focused, i.events.contains(&egui::Event::WindowFocused(false))));
        self.left |= lost;
        if focused && std::mem::take(&mut self.left) {
            self.on = autostart::is_on();
        }
    }

    pub(crate) fn show(&mut self, ui: &mut Ui) {
        let Some(mut on) = self.on else { return };
        let mut changed = false;
        group(ui, "", |rows| changed = rows.switch("Start at login", Some("Your shortcuts work as soon as you log in"), &mut on).changed());
        if !changed {
            return;
        }
        let result = autostart::set(on);
        self.on = autostart::is_on();
        if self.on != Some(on) {
            // macOS reports no error when the user has turned ShotCraft off in its own settings.
            let why = result.err().map_or("Turn on ShotCraft under login items in your system's settings.".to_owned(), |e| e.to_string());
            share::warn("Could not change Start at login", &why);
        }
    }
}

/// The rows of one group, separated by hairlines.
pub(crate) struct Rows<'a> {
    ui: &'a mut Ui,
    first: bool,
}

impl Rows<'_> {
    fn divider(&mut self) {
        if !self.first {
            self.ui.add(egui::Separator::default().spacing(0.0));
        }
        self.first = false;
    }

    /// Label and optional help line on the left, `control` on the right. The control side lays out right to left,
    /// so its first widget ends up rightmost.
    pub(crate) fn row<R>(&mut self, label: &str, help: Option<&str>, control: impl FnOnce(&mut Ui) -> R) -> R {
        self.divider();
        let ui = &mut *self.ui;
        let label_height = ui.text_style_height(&egui::TextStyle::Body);
        let help_height = if help.is_some() { HELP_GAP + ui.ctx().fonts_mut(|f| f.row_height(&help_font())) } else { 0.0 };
        let height = (label_height + help_height + 2.0 * ROW_PAD).max(ROW_MIN);
        let weak = ui.visuals().weak_text_color();
        let (_, inner) = egui::Sides::new().height(height).shrink_left().truncate().show(
            ui,
            |ui| {
                ui.vertical(|ui| {
                    // The row's full height, so short controls don't shrink it. Sides centres single widgets, but a
                    // label with a help line has to be centred by hand.
                    ui.set_min_height(height);
                    ui.add_space((height - label_height - help_height) / 2.0);
                    ui.spacing_mut().item_spacing.y = HELP_GAP;
                    ui.label(label);
                    if let Some(help) = help {
                        ui.label(RichText::new(help).font(help_font()).color(weak));
                    }
                });
            },
            control,
        );
        inner
    }

    fn switch(&mut self, label: &str, help: Option<&str>, on: &mut bool) -> Response {
        self.row(label, help, |ui| switch(ui, on, label))
    }

    /// Label and help above a control that takes the full width.
    fn block(&mut self, label: &str, help: &str, control: impl FnOnce(&mut Ui)) {
        self.divider();
        let ui = &mut *self.ui;
        ui.add_space(ROW_PAD);
        ui.label(label);
        ui.add_space(HELP_GAP);
        ui.label(RichText::new(help).font(help_font()).color(ui.visuals().weak_text_color()));
        ui.add_space(8.0);
        control(ui);
        ui.add_space(ROW_PAD + 2.0);
    }
}

/// On/off switch; `label` names it for screen readers.
fn switch(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let (rect, mut response) = ui.allocate_exact_size(vec2(38.0, 22.0), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| WidgetInfo::selected(Role::CheckBox, ui.is_enabled(), *on, label));
    if ui.is_rect_visible(rect) {
        let t = ui.ctx().animate_bool_responsive(response.id, *on);
        let off = ui.visuals().text_color().gamma_multiply(if response.hovered() { 0.4 } else { 0.28 });
        let radius = rect.height() / 2.0;
        let painter = ui.painter();
        painter.rect_filled(rect, radius, off.lerp_to_gamma(theme::ACCENT, t));
        let x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), t);
        painter.circle_filled(egui::pos2(x, rect.center().y), radius - 3.0, Color32::from_gray(250));
        if response.has_focus() {
            painter.rect_stroke(rect.expand(2.0), radius + 2.0, Stroke::new(1.5, theme::ACCENT), StrokeKind::Outside);
        }
    }
    response
}

/// Two or three exclusive options in one strip. Rows lay controls out right to left, hence the reversed order.
fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) {
    // Painted behind the buttons afterwards: a Frame here would stretch to the row's full height. The leading space
    // keeps the painted edge in line with the other controls.
    ui.add_space(2.0);
    let background = ui.painter().add(egui::Shape::Noop);
    let strip = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for &(option, label) in options.iter().rev() {
            ui.selectable_value(value, option, label);
        }
    });
    let fill = ui.visuals().widgets.inactive.bg_fill;
    ui.painter().set(background, egui::epaint::RectShape::filled(strip.response.rect.expand(2.0), 8, fill));
}

fn copy_button(ui: &mut Ui, text: &str, what: &str) {
    if ui.button(icon::COPY).on_hover_text(format!("Copy {what}")).clicked() {
        ui.ctx().copy_text(text.to_owned());
    }
}

/// A stored shortcut drawn as key caps that can be clicked.
pub(crate) fn shortcut_keys(ui: &mut Ui, binding: &str, name: &str) -> Response {
    const PAD: f32 = 7.0;
    const GAP: f32 = 4.0;
    const CAP_HEIGHT: f32 = 21.0;
    let font = FontId::proportional(12.5);
    let text = ui.visuals().text_color();
    let keys: Vec<&str> = binding.split('+').map(key_label).collect();
    let galleys: Vec<_> = keys.iter().map(|k| ui.painter().layout_no_wrap((*k).to_owned(), font.clone(), text)).collect();
    let width = galleys.iter().map(|g| g.size().x + 2.0 * PAD).sum::<f32>() + GAP * galleys.len().saturating_sub(1) as f32 + 8.0;
    let (rect, response) = ui.allocate_exact_size(vec2(width, 28.0), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), format!("{name} shortcut: {}", keys.join(" "))));
    let visuals = ui.visuals();
    let painter = ui.painter();
    if response.hovered() {
        painter.rect_filled(rect, 7, visuals.widgets.hovered.weak_bg_fill);
    }
    if response.has_focus() {
        painter.rect_stroke(rect, 7, Stroke::new(1.5, theme::ACCENT), StrokeKind::Inside);
    }
    let mut x = rect.left() + 4.0;
    for galley in galleys {
        let cap = egui::Rect::from_min_size(egui::pos2(x, rect.center().y - CAP_HEIGHT / 2.0), vec2(galley.size().x + 2.0 * PAD, CAP_HEIGHT));
        painter.rect(cap, 5, visuals.widgets.inactive.bg_fill, visuals.widgets.noninteractive.bg_stroke, StrokeKind::Inside);
        painter.galley(cap.center() - galley.size() / 2.0, galley, text);
        x = cap.right() + GAP;
    }
    response
}

/// Sidebar entry: icon and title, left-aligned, tinted when selected.
fn nav_item(ui: &mut Ui, glyph: &str, label: &str, selected: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Button, ui.is_enabled(), selected, label));
    let visuals = ui.visuals();
    let fill = if selected {
        theme::ACCENT.gamma_multiply(if visuals.dark_mode { 0.3 } else { 0.15 })
    } else if response.hovered() {
        visuals.widgets.hovered.weak_bg_fill
    } else {
        Color32::TRANSPARENT
    };
    let text = if selected { visuals.strong_text_color() } else { visuals.text_color() };
    let painter = ui.painter();
    painter.rect_filled(rect, 7, fill);
    if response.has_focus() {
        painter.rect_stroke(rect, 7, Stroke::new(1.5, theme::ACCENT), StrokeKind::Inside);
    }
    painter.text(rect.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER, glyph, FontId::proportional(16.0), if selected { theme::ACCENT } else { text });
    painter.text(rect.left_center() + vec2(38.0, 0.0), Align2::LEFT_CENTER, label, if selected { medium(13.5) } else { FontId::proportional(13.5) }, text);
    response
}

impl SettingsApp {
    /// Takes over what `mac_keys::poll`, the tray daemon or another window has saved since the last look at the file.
    /// A change that could not be saved here still waits, unless someone else has changed the same setting since.
    fn follow(&mut self, modified: Option<SystemTime>, load: impl FnOnce() -> Settings) {
        if modified == self.modified {
            return;
        }
        self.modified = modified;
        let disk = load();
        let settings = config::merge_changes(self.settings.clone(), &self.saved, &disk).unwrap_or_else(|_| disk.clone());
        self.show(settings);
        self.saved = disk;
        if self.settings == self.saved {
            self.error = None;
        }
    }

    fn show(&mut self, settings: Settings) {
        let (new, old) = (&settings.upload, &self.settings.upload);
        // A token belongs to its URL: neither half a header nor undo may bring the old one to a new URL.
        let endpoint = new.url != old.url || new.headers != old.headers;
        if endpoint {
            self.headers_text = new.headers.join("\n");
        }
        let changed = [endpoint, new.file_field != old.file_field, new.response_path != old.response_path];
        for (field, changed) in self.upload_fields.iter_mut().zip(changed) {
            *field += u32::from(changed);
        }
        self.settings = settings;
    }

    fn general(&mut self, ui: &mut Ui) {
        self.login.show(ui);
        let s = &mut self.settings;
        group(ui, "After capture", |rows| {
            rows.switch("Show Quick Access", Some("A floating preview to copy, save, annotate, pin or drag the capture"), &mut s.show_quick_access);
            rows.switch("Copy to clipboard", None, &mut s.copy_after_capture);
            rows.switch("Save to folder", None, &mut s.save_after_capture);
        });
        group(ui, "Saving", |rows| {
            let dir = s.save_dir.display().to_string();
            rows.row("Folder", Some(&dir), |ui| {
                if ui.button("Change…").clicked()
                    && let Some(dir) = rfd::FileDialog::new().set_directory(&s.save_dir).pick_folder()
                {
                    s.save_dir = dir;
                }
            });
            rows.row("Format", None, |ui| segmented(ui, &mut s.export_format, &ExportFormat::ALL.map(|f| (f, f.label()))));
            if s.export_format == ExportFormat::Jpeg {
                rows.row("JPEG quality", None, |ui| {
                    ui.add(DragValue::new(&mut s.jpeg_quality).range(40..=100));
                    ui.add(egui::Slider::new(&mut s.jpeg_quality, 40..=100).show_value(false));
                });
            }
        });
    }

    fn shortcuts(&mut self, ui: &mut Ui) {
        wayland_banner(ui);
        if let Some(row) = self.recording {
            let captured = ui.ctx().input(|i| {
                i.events.iter().find_map(|e| match e {
                    egui::Event::Key { key, pressed: true, modifiers, .. } => Some((*key, *modifiers)),
                    _ => None,
                })
            });
            if let Some((key, mods)) = captured {
                match key {
                    Key::Escape => self.recording = None,
                    Key::Backspace => {
                        *self.settings.hotkeys.entries_mut()[row].2 = String::new();
                        self.recording = None;
                    }
                    _ => {
                        if let Some(b) = binding(mods, key) {
                            *self.settings.hotkeys.entries_mut()[row].2 = b;
                            self.recording = None;
                            self.shortcut_error = None;
                        } else {
                            self.shortcut_error = Some("Use at least one modifier: Ctrl, Alt, Shift or Super.".into());
                        }
                    }
                }
            }
        }
        if cfg!(target_os = "macos") {
            let mut to_do = None;
            group(ui, "", |rows| to_do = mac_keys::row(rows, &self.settings.hotkeys));
            if let Some(to_do) = to_do {
                info(ui, to_do);
            }
        }
        let recording = self.recording;
        let mut clicked = None;
        let mut errors = Vec::new();
        group(ui, "", |rows| {
            for (row, (label, _, key)) in self.settings.hotkeys.entries_mut().into_iter().enumerate() {
                if !key.is_empty() && HotKey::from_str(key).is_err() {
                    errors.push(format!("{label}: not a valid shortcut."));
                }
                rows.row(label, None, |ui| {
                    // A fixed slot for the clear button keeps every row's keys aligned.
                    if key.is_empty() || recording == Some(row) {
                        ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
                    } else if ui.add_sized([24.0, 24.0], egui::Button::new(icon::X).frame(false)).on_hover_text("Remove shortcut").clicked() {
                        key.clear();
                    }
                    let response = if recording == Some(row) {
                        ui.add(
                            egui::Button::new(RichText::new("Press a shortcut…").color(theme::ACCENT))
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::new(1.0, theme::ACCENT)),
                        )
                    } else if key.is_empty() {
                        ui.button("Record shortcut")
                    } else {
                        shortcut_keys(ui, key, label).on_hover_text("Click to change")
                    };
                    if response.clicked() {
                        clicked = Some(row);
                    }
                });
            }
        });
        if let Some(row) = clicked {
            // Clicking the row being recorded cancels; any other row starts recording.
            self.recording = if recording == Some(row) { None } else { Some(row) };
            self.shortcut_error = None;
        }
        note(ui, "Click a shortcut, then press the new key combination. Backspace removes it; Esc cancels.");
        for e in errors.iter().chain(self.shortcut_error.iter()) {
            ui.add_space(4.0);
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
    }

    fn quick_access(&mut self, ui: &mut Ui) {
        let s = &mut self.settings;
        if !s.show_quick_access {
            banner(ui, icon::INFO, theme::ACCENT, "Quick Access is off. Turn on Show Quick Access in General to use it after each capture.");
        }
        group(ui, "", |rows| {
            rows.row("Position", None, |ui| {
                segmented(ui, &mut s.quick_access_side, &[(QuickAccessSide::Left, "Bottom left"), (QuickAccessSide::Right, "Bottom right")])
            });
            rows.switch("Close after an action", Some("After copying, saving or dragging the capture"), &mut s.close_quick_access_after_action);
            let mut auto = s.quick_access_auto_close > 0;
            if rows.switch("Close automatically", Some("When the overlay is left alone"), &mut auto).changed() {
                s.quick_access_auto_close = if auto { 10 } else { 0 };
            }
            if auto {
                rows.row("Close after", None, |ui| ui.add(DragValue::new(&mut s.quick_access_auto_close).range(1..=600).suffix(" s")));
            }
        });
    }

    fn capture(&mut self, ui: &mut Ui) {
        let s = &mut self.settings;
        group(ui, "Selection", |rows| {
            rows.switch("Crosshair", Some("Guide lines that follow the pointer"), &mut s.show_crosshair);
            rows.switch("Magnifier", Some("A zoomed view for pixel-exact edges"), &mut s.show_magnifier);
        });
        group(ui, "Window capture", |rows| {
            rows.row("Style", None, |ui| {
                let current = WINDOW_STYLES.iter().find(|(style, _)| *style == s.window_style).map_or("", |(_, label)| label);
                ComboBox::from_id_salt("window-style").selected_text(current).width(210.0).show_ui(ui, |ui| {
                    for (style, label) in WINDOW_STYLES {
                        ui.selectable_value(&mut s.window_style, style, label);
                    }
                });
            });
        });
        group(ui, "Self-timer", |rows| {
            rows.row("Countdown", None, |ui| ui.add(DragValue::new(&mut s.timer_seconds).range(1..=60).suffix(" s")));
        });
        group(ui, "Text recognition", |rows| {
            rows.switch("Keep line breaks", Some("Copy recognized text with its original line breaks"), &mut s.ocr_keep_linebreaks);
        });
    }

    fn upload(&mut self, ui: &mut Ui) {
        let u = &mut self.settings.upload;
        let headers_text = &mut self.headers_text;
        let [endpoint, file_field, response_path] = self.upload_fields;
        group(ui, "Endpoint", |rows| {
            rows.row("URL", Some("https, or http to this computer only"), |ui| {
                ui.add(TextEdit::singleline(&mut u.url).id_salt(("url", endpoint)).hint_text("https://example.com/upload").desired_width(280.0))
            });
            rows.row("File field", Some("Form field that carries the image"), |ui| {
                ui.add(TextEdit::singleline(&mut u.file_field).id_salt(("file-field", file_field)).desired_width(140.0))
            });
            rows.row("Link in response", Some("JSON path such as data.link; empty uses the whole response"), |ui| {
                ui.add(TextEdit::singleline(&mut u.response_path).id_salt(("link", response_path)).hint_text("data.link").desired_width(140.0))
            });
            rows.block("Headers", "One per line, such as Authorization: Bearer followed by your token", |ui| {
                let field = TextEdit::multiline(headers_text).id_salt(("headers", endpoint)).hint_text("Authorization: Bearer …");
                if ui.add(field.desired_rows(3).desired_width(f32::INFINITY)).changed() {
                    u.headers = headers_text.lines().map(str::trim).filter(|l| l.contains(':')).map(str::to_owned).collect();
                }
            });
        });
        note(ui, "Uploads send the capture as a multipart/form-data POST and copy the link from the response.");
    }

    fn advanced(&mut self, ui: &mut Ui) {
        let s = &mut self.settings;
        let history = config::history_dir().display().to_string();
        let models = config::models_dir().display().to_string();
        group(ui, "History", |rows| {
            rows.row("Keep captures for", None, |ui| ui.add(DragValue::new(&mut s.history_days).range(1..=365).suffix(" days")));
            rows.row("Folder", Some(&history), |ui| copy_button(ui, &history, "path"));
        });
        group(ui, "Text recognition", |rows| {
            rows.row("Model folder", Some(&models), |ui| copy_button(ui, &models, "path"));
        });
        note(ui, "The text recognition models (about 12 MB) download into the model folder the first time you use it.");
    }

    fn about(&mut self, ui: &mut Ui) {
        ui.add_space(18.0);
        ui.horizontal(|ui| {
            if let Some(icon) = &self.icon {
                ui.add(egui::Image::new((icon.id(), vec2(64.0, 64.0))));
            }
            ui.vertical(|ui| {
                ui.add_space(6.0);
                ui.label(RichText::new("ShotCraft").font(medium(18.0)).color(ui.visuals().strong_text_color()));
                ui.label(RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION"))).color(ui.visuals().weak_text_color()));
                ui.label("Capture, annotate, redact and share screenshots.");
            });
        });
        group(ui, "", |rows| {
            rows.row("Command line", Some("Every capture mode is also a command"), |ui| ui.label(RichText::new("shotcraft --help").monospace()));
            rows.row("Source code", Some(env!("CARGO_PKG_REPOSITORY")), |ui| copy_button(ui, env!("CARGO_PKG_REPOSITORY"), "link"));
            rows.row("License", None, |ui| ui.label(env!("CARGO_PKG_LICENSE")));
        });
    }
}

impl eframe::App for SettingsApp {
    fn ui(&mut self, root: &mut Ui, _frame: &mut eframe::Frame) {
        root.ctx().request_repaint_after(Duration::from_secs(1)); // to follow what happens outside the window
        mac_keys::poll();
        self.follow(Settings::modified(), Settings::load);
        self.login.poll(root.ctx());
        let sidebar = Frame::side_top_panel(root.style()).inner_margin(Margin::symmetric(10, 14));
        egui::Panel::left("tabs").exact_size(188.0).resizable(false).frame(sidebar).show(root, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for (tab, _, glyph, label) in TABS {
                if nav_item(ui, glyph, label, self.tab == tab).clicked() {
                    self.tab = tab;
                    self.recording = None;
                    self.shortcut_error = None;
                }
            }
        });
        let page = Frame::central_panel(root.style()).inner_margin(Margin { left: 28, right: 16, top: 18, bottom: 0 });
        egui::CentralPanel::default().frame(page).show(root, |ui| {
            let title = TABS.iter().find(|t| t.0 == self.tab).map_or("", |t| t.3);
            ui.label(RichText::new(title).font(medium(22.0)).color(ui.visuals().strong_text_color()));
            if let Some(error) = &self.error {
                banner(ui, icon::WARNING, theme::WARNING, error);
            }
            egui::ScrollArea::vertical().id_salt(title).auto_shrink(false).show(ui, |ui| {
                // Room for the scroll bar, so it never covers a control.
                Frame::new().inner_margin(Margin { right: 12, ..Margin::ZERO }).show(ui, |ui| {
                    match self.tab {
                        Tab::General => self.general(ui),
                        Tab::Shortcuts => self.shortcuts(ui),
                        Tab::QuickAccess => self.quick_access(ui),
                        Tab::Screenshots => self.capture(ui),
                        Tab::Cloud => self.upload(ui),
                        Tab::Advanced => self.advanced(ui),
                        Tab::About => self.about(ui),
                    }
                    ui.add_space(24.0);
                });
            });
        });
        if self.settings != self.saved {
            if self.settings.hotkeys != self.saved.hotkeys {
                mac_keys::forget();
            }
            // Only what changed here goes to disk, over the newest settings, so an editor's palette or preset edits survive.
            match self.settings.save_changes(&self.saved) {
                Ok(merged) => {
                    self.show(merged.clone());
                    self.saved = merged;
                    self.error = None;
                }
                Err(e) => self.error = Some(format!("Could not save settings: {e:#}")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use shotcraft_engine::config::UploadSettings;

    use super::*;

    #[test]
    fn recorded_bindings_parse_as_global_hotkeys() {
        let mods = Modifiers { alt: true, shift: true, ..Default::default() };
        for key in [Key::A, Key::Num4, Key::F5, Key::ArrowUp, Key::Minus] {
            let b = binding(mods, key).unwrap();
            assert!(HotKey::from_str(&b).is_ok(), "{b}");
        }
        assert!(binding(Modifiers::NONE, Key::A).is_none(), "bare letters are rejected");
        assert!(binding(Modifiers::NONE, Key::F9).is_some(), "bare F-keys are allowed");
    }

    fn app(settings: &Settings) -> SettingsApp {
        SettingsApp {
            headers_text: settings.upload.headers.join("\n"),
            upload_fields: [0; 3],
            saved: settings.clone(),
            settings: settings.clone(),
            modified: None,
            tab: Tab::Cloud,
            recording: None,
            shortcut_error: None,
            login: StartAtLogin { on: None, left: false },
            error: None,
            icon: None,
        }
    }

    /// Another window saves `settings`, at a time of its own.
    fn saved_elsewhere(app: &mut SettingsApp, settings: &Settings) {
        let last = app.modified.unwrap_or(SystemTime::UNIX_EPOCH);
        app.follow(Some(last + Duration::from_secs(1)), || settings.clone());
    }

    #[test]
    fn what_could_not_be_saved_waits_but_gives_way_to_newer_settings() {
        let mut disk = Settings::default();
        let mut app = app(&disk);
        // The save of these failed.
        app.settings.upload.url = "https://draft.example/upload".into();
        app.settings.hotkeys.capture_text = "F13".into();
        app.settings.timer_seconds = 7;

        disk.hotkeys.capture_area = "F14".into();
        saved_elsewhere(&mut app, &disk);
        assert_eq!(app.settings.hotkeys.capture_area, "F14", "a new shortcut shows");
        assert_eq!(app.settings.upload.url, "https://draft.example/upload", "nobody else has changed the upload settings");

        disk.upload.url = "https://newer.example/upload".into();
        disk.timer_seconds = 9;
        saved_elsewhere(&mut app, &disk);
        assert_eq!(app.settings.upload, disk.upload);
        assert_eq!(app.settings.timer_seconds, 9);
        assert_eq!(app.settings.hotkeys.capture_text, "F13", "still waits");
        assert_eq!(app.saved, disk, "so the next try writes only what still waits");
    }

    /// Opens the upload page without a window and puts the cursor into one of its text fields, counted from the top.
    fn cursor_in(app: &mut SettingsApp, field: usize) -> egui::Context {
        let ctx = egui::Context::default();
        theme::setup(&ctx);
        for _ in 0..=field {
            press(&ctx, app, Key::Tab, Modifiers::NONE);
        }
        ctx
    }

    fn send(ctx: &egui::Context, app: &mut SettingsApp, event: egui::Event) {
        // Later every time, so that the text fields remember every state.
        let time = Some(ctx.input(|i| i.time) + 2.0);
        let input = egui::RawInput { time, events: vec![event], ..Default::default() };
        ctx.run_ui(input, |ui| app.upload(ui)).textures_delta.clear();
    }

    fn press(ctx: &egui::Context, app: &mut SettingsApp, key: Key, modifiers: Modifiers) {
        send(ctx, app, egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers });
    }

    #[test]
    fn undo_never_brings_back_what_another_window_has_replaced() {
        type Replace = fn(&mut UploadSettings);
        let cases: [(usize, Replace); 5] = [
            (0, |u| u.url = "https://new.example".into()),
            (1, |u| u.file_field = "new".into()),
            (2, |u| u.response_path = "new".into()),
            (3, |u| u.headers = vec!["Token: new".into()]),
            (3, |u| u.url = "https://new.example".into()), // which the old token must never reach
        ];
        for (field, replace) in cases {
            let old = UploadSettings { url: "https://old.example".into(), headers: vec!["Token: old".into()], ..Default::default() };
            let mut app = app(&Settings { upload: old.clone(), ..Default::default() });
            let ctx = cursor_in(&mut app, field);
            send(&ctx, &mut app, egui::Event::Text("er".into()));
            assert_ne!(app.settings.upload, old, "typing into field {field}");
            press(&ctx, &mut app, Key::Z, Modifiers::COMMAND);
            assert_eq!(app.settings.upload, old, "undo in field {field}");
            send(&ctx, &mut app, egui::Event::Text("er".into()));
            app.saved = app.settings.clone();

            let mut settings = app.saved.clone();
            replace(&mut settings.upload);
            saved_elsewhere(&mut app, &settings);
            press(&ctx, &mut app, Key::Z, Modifiers::COMMAND);
            assert_eq!(app.settings.upload, settings.upload, "undo in field {field} after another window");
        }
    }

    #[test]
    fn half_a_header_stays_until_the_url_or_a_token_changes_elsewhere() {
        let mut settings = Settings::default();
        settings.upload.headers = vec!["Token: old".into()];
        let mut app = app(&settings);
        let ctx = cursor_in(&mut app, 3);
        send(&ctx, &mut app, egui::Event::Text("\nX-He".into()));
        settings.upload.file_field = "photo".into();
        saved_elsewhere(&mut app, &settings);
        send(&ctx, &mut app, egui::Event::Text("ader".into()));
        assert_eq!(app.headers_text, "Token: old\nX-Header", "the cursor stays, too");
        settings.upload.url = "https://new.example".into();
        saved_elsewhere(&mut app, &settings);
        assert_eq!(app.headers_text, "Token: old", "it can hold the token for the old URL");
    }

    #[test]
    fn default_hotkeys_parse() {
        for (cmd, key) in Settings::default().hotkeys.entries() {
            if !key.is_empty() {
                assert!(HotKey::from_str(&key).is_ok(), "{cmd}: {key}");
            }
        }
    }
}
