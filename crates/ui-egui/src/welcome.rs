//! First steps, one at a time: the permission macOS asks for, the keys that take screenshots, and the first screenshot.
//! The daemon opens this on the first start, whenever macOS does not let ShotCraft record the screen, and when the user
//! opens ShotCraft although it is running.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::mem::Discriminant;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use egui::emath::{TSTransform, easing};
use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align, Align2, Button, Color32, ColorImage, FontFamily, FontId, Frame, Galley, Key, Layout, Margin, Pos2, Rect, RichText, Role, Sense, Stroke, StrokeKind,
    TextureHandle, Ui, UiBuilder, Vec2, ViewportCommand, WidgetInfo, pos2, vec2,
};
use egui_phosphor::regular as icon;

use shotcraft_engine::config::{Hotkeys, Settings, State, run_dir};
use shotcraft_engine::doc::fonts;
use shotcraft_engine::{capture, history, share};

use crate::agents_view::{AgentList, State as AgentState, Together};
use crate::mac_keys::{self, Blocked, MacUse};
use crate::permission_card::PermissionCard;
use crate::settings_view::{self, StartAtLogin, boxed, group, key_label, medium, on_wayland, wayland_banner};
use crate::{platform, theme};

const SIZE: Vec2 = vec2(560.0, 600.0);
const MARGIN: Margin = Margin { left: 40, right: 40, top: 34, bottom: 28 };
/// How long a card takes to come in, compared with egui's own animations.
const COMING_IN: f32 = 3.0;
/// What a page needs. On a display too small for the window, it scrolls.
const PAGE_HEIGHT: f32 = 530.0;
const BUTTONS: f32 = 36.0;

const WHERE_IS_IT: &str = if cfg!(target_os = "macos") {
    "ShotCraft's icon is in the menu bar. The notch or another app may hide it."
} else if cfg!(windows) {
    "ShotCraft's icon is in the corner of the taskbar, perhaps behind the arrow that shows hidden icons."
} else {
    "ShotCraft's icon is in the system tray, if your desktop has one."
};

/// The first thing that is still to do, so the window goes on in the right place after macOS has restarted ShotCraft.
enum Page {
    Screen,
    ChooseKeys,
    FreeKeys(Blocked),
    Ready,
    Worked,
}

struct Welcome {
    settings: Settings,
    settings_modified: Option<SystemTime>,
    allowed: Arc<AtomicBool>,
    /// This is the first start, also in a window that comes back.
    first: bool,
    /// The user has been through the first start, so ShotCraft had the permission and the keys are chosen.
    welcomed: bool,
    /// The user has gone on from the first page.
    continued: bool,
    /// The user has gone to the privacy settings from here.
    been_there: bool,
    /// The list may still have the entry from before an update. It looks turned on but no longer counts.
    outdated: bool,
    /// The user does not want to turn off keys that macOS took back right now.
    not_now: bool,
    /// Where the Mac's own tool saves screenshots, on the first start.
    folder: Option<PathBuf>,
    login: StartAtLogin,
    agents: Rc<RefCell<AgentList>>,
    /// The first page has said that the agents are connected.
    told: bool,
    try_it: Rc<Cell<bool>>,
    /// The first screenshot, once there is one.
    shot: Arc<Mutex<Option<ColorImage>>>,
    pictures: HashMap<&'static str, TextureHandle>,
    /// The page that shows, and since when.
    shown: Option<(Discriminant<Page>, f64)>,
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

/// What the tray process has made of the shortcuts, one in each line.
fn shortcuts() -> PathBuf {
    run_dir().join("shortcuts")
}

fn shortcut(cmd: &str, keys: &str, registered: bool) -> String {
    format!("{cmd} {keys} {registered}")
}

/// For the tray process, whenever it has tried to register the shortcuts: the command and the keys of each, and
/// whether it has them.
pub fn tell<'a>(all: impl IntoIterator<Item = (&'a str, &'a str, bool)>) {
    let lines: Vec<_> = all.into_iter().map(|(cmd, keys, registered)| shortcut(cmd, keys, registered)).collect();
    if let Err(e) = std::fs::write(shortcuts(), lines.join("\n")) {
        eprintln!("could not tell the welcome window about the shortcuts: {e}");
    }
}

/// Whether the tray process has registered these keys for the command. `None` while it has not tried yet.
pub fn registered(cmd: &str, keys: &str) -> Option<bool> {
    // One that started before an update to this version tells nothing.
    let Ok(told) = std::fs::read_to_string(shortcuts()) else { return Some(true) };
    [true, false].into_iter().find(|&registered| told.lines().any(|line| line == shortcut(cmd, keys, registered)))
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
    let first = !State::load().welcomed;
    let folder = platform::screenshot_folder().filter(|_| first);
    if let Some(folder) = &folder
        && Settings::modified().is_none()
        // Whoever has told the Mac where to save screenshots expects them there.
        && let Err(e) = Settings::update(|s| s.save_dir.clone_from(folder))
    {
        eprintln!("could not take over the folder for screenshots: {e}");
    }
    let agents = Rc::default();
    let closed = windows(first, folder, &agents);
    agents.borrow_mut().finish();
    closed
}

/// The window, and on the first start also the one that comes back after a screenshot.
fn windows(first: bool, folder: Option<PathBuf>, agents: &Rc<RefCell<AgentList>>) -> anyhow::Result<()> {
    let (mut again, mut shot) = (false, None);
    while show(first, again, folder.clone(), shot, agents.clone())? {
        platform::let_window_go();
        let known = captures();
        let process = share::run(["capture-area"]);
        // The first time, the window comes back and says that it worked.
        if !first || !is_current() {
            break;
        }
        (again, shot) = (true, process.and_then(|process| new_capture(&known, |entry| entry.is_from(process))));
    }
    Ok(())
}

/// Whether no newer window has taken this one's place, and ShotCraft has not quit.
fn is_current() -> bool {
    std::fs::read_to_string(current_window()).is_ok_and(|id| id == std::process::id().to_string())
}

/// Show the window until it closes, `again` after a screenshot that the user took from it. Whether they want to take
/// one now.
fn show(first: bool, again: bool, folder: Option<PathBuf>, shot: Option<ColorImage>, agents: Rc<RefCell<AgentList>>) -> anyhow::Result<bool> {
    let mut builder = egui::ViewportBuilder::default().with_title("ShotCraft").with_inner_size(SIZE).with_resizable(false);
    if cfg!(target_os = "macos") {
        // The page reaches up to the top edge, behind the window's three buttons.
        builder = builder.with_fullsize_content_view(true).with_titlebar_shown(false).with_title_shown(false);
    }
    let try_it = Rc::new(Cell::new(false));
    let allowed = Arc::new(AtomicBool::new(capture::screen_access()));
    let replaced = Arc::new(AtomicBool::new(false));
    let expected = first && shot.is_none();
    let shot = Arc::new(Mutex::new(shot));
    let (app_try_it, app_allowed, app_replaced) = (try_it.clone(), allowed.clone(), replaced.clone());
    let login = StartAtLogin::ask();
    theme::run("shotcraft-welcome", builder, move |ctx| {
        watch(ctx.clone(), &app_allowed, app_replaced, expected.then(|| shot.clone()));
        Welcome {
            settings: Settings::load(),
            settings_modified: Settings::modified(),
            allowed: app_allowed,
            first,
            welcomed: State::load().welcomed,
            outdated: State::load().welcomed,
            continued: false,
            been_there: false,
            not_now: again,
            folder,
            login: StartAtLogin::new(login),
            agents,
            told: false,
            try_it: app_try_it,
            shot,
            pictures: HashMap::new(),
            shown: None,
            card: None,
        }
    })?;
    if replaced.load(Ordering::Relaxed) {
        return Ok(false);
    }
    // Only once the user has closed it: macOS restarts the app when the permission is turned on, and the window
    // should come back then to say that it worked.
    let _ = std::fs::remove_file(unfinished());
    // Without the permission, the first start is not over.
    if allowed.load(Ordering::Relaxed) {
        State::update(|s| s.welcomed = true);
    }
    Ok(try_it.get())
}

fn captures() -> HashSet<String> {
    history::list().into_iter().map(|entry| entry.id).collect()
}

/// A capture that is not among the `known` ones.
fn new_capture(known: &HashSet<String>, wanted: impl Fn(&history::Entry) -> bool) -> Option<ColorImage> {
    history::list().iter().filter(|entry| !known.contains(&entry.id) && wanted(entry)).find_map(|entry| small(&entry.id))
}

/// A capture, small enough for the window.
fn small(id: &str) -> Option<ColorImage> {
    let image = history::load_image(id).ok()?;
    // Twice its size in the window, for sharp screens.
    let scale = (2.0 * SHOT / vec2(image.width() as f32, image.height() as f32)).min_elem().min(1.0);
    let size = [image.width(), image.height()].map(|side| ((side as f32 * scale).round() as u32).max(1));
    let image = image::imageops::thumbnail(&image, size[0], size[1]);
    Some(ColorImage::from_rgba_unmultiplied(size.map(|side| side as usize), image.as_raw()))
}

/// Follow what happens outside the window, once a second: the permission turned on or off, shortcuts changed in
/// Settings (`ui` reloads them), the first screenshot if `shot` waits for it, and a newer window or ShotCraft quitting,
/// which both close this one. Ends with the window, which holds `allowed`.
fn watch(ctx: egui::Context, allowed: &Arc<AtomicBool>, replaced: Arc<AtomicBool>, shot: Option<Arc<Mutex<Option<ColorImage>>>>) {
    let allowed = Arc::downgrade(allowed);
    let mut shot = shot.map(|shot| (shot, captures()));
    let mut asked = false;
    std::thread::spawn(move || {
        while is_current() {
            let Some(allowed) = allowed.upgrade() else { return };
            if cfg!(target_os = "macos") {
                let access = share::screen_access() == Some(true);
                if !access && !std::mem::replace(&mut asked, true) {
                    let _ = std::fs::write(unfinished(), "");
                }
                allowed.store(access, Ordering::Relaxed);
            }
            if let Some((first, known)) = &shot
                && let Some(picture) = new_capture(known, |_| true)
            {
                *first.lock().unwrap_or_else(PoisonError::into_inner) = Some(picture);
                shot = None;
            }
            ctx.request_repaint();
            std::thread::sleep(Duration::from_secs(1));
        }
        replaced.store(true, Ordering::Relaxed);
        ctx.send_viewport_cmd(ViewportCommand::Close);
    });
}

fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(fonts::ANNOTATION_FAMILY.into()))
}

/// What a page is about, in the middle below its picture.
fn heading(ui: &mut Ui, title: &str, text: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(8.0);
        ui.label(RichText::new(title).font(bold(25.0)).color(ui.visuals().strong_text_color()));
        ui.add_space(1.0);
        ui.label(RichText::new(text).size(15.0).color(ui.visuals().weak_text_color()));
    });
}

/// A button with round ends. The main one of a page has the accent colour.
fn pill(ui: &mut Ui, text: &str, main: bool) -> egui::Response {
    let height = ui.available_height().min(BUTTONS);
    small_pill(ui, text, main, height)
}

fn small_pill(ui: &mut Ui, text: &str, main: bool, height: f32) -> egui::Response {
    ui.spacing_mut().button_padding.x = height / 2.0;
    let text = RichText::new(text).font(medium(14.0));
    let button = if main { Button::new(text.color(Color32::WHITE)).fill(theme::ACCENT) } else { Button::new(text) };
    ui.add(button.corner_radius(height / 2.0).min_size(vec2(0.0, height)))
}

fn back(ui: &mut Ui) -> bool {
    let button = Button::new(RichText::new(icon::ARROW_LEFT).size(16.0)).corner_radius(BUTTONS / 2.0).min_size(Vec2::splat(BUTTONS));
    let response = ui.add(button);
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Back"));
    response.clicked()
}

/// The buttons of a page, side by side in the middle of its lower edge.
fn buttons(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let id = ui.scope_id().with("buttons");
    let known = ui.data(|data| data.get_temp::<f32>(id));
    let page = ui.max_rect();
    let left = page.center().x - known.unwrap_or_default() / 2.0;
    let row = Rect::from_min_max(pos2(left, page.bottom() - BUTTONS), page.max);
    let row = ui.scope_builder(UiBuilder::new().max_rect(row).layout(Layout::left_to_right(Align::Center)), add);
    let width = row.response.rect.width();
    if known != Some(width) {
        ui.data_mut(|data| data.insert_temp(id, width));
        ui.ctx().request_discard("the buttons know their width now");
    }
}

/// Two cards side by side in one box, each with what `add` puts into it. The second one comes in from the right while
/// `second` goes from 0 to 1, and the first makes room for it.
fn cards(ui: &mut Ui, second: f32, mut add: impl FnMut(&mut Ui, usize)) {
    ui.add_space(18.0);
    let (all, _) = ui.allocate_exact_size(vec2(ui.available_width(), 228.0), Sense::hover());
    let line = ui.visuals().widgets.noninteractive.bg_stroke;
    ui.painter().rect(all, 14, theme::box_fill(ui.visuals()), line, StrokeKind::Inside);
    let border = egui::lerp(all.right()..=all.center().x, second);
    for (i, left, right, opacity) in [(0, all.left(), border, 1.0), (1, border, border + all.width() / 2.0, second)] {
        if opacity == 0.0 {
            continue;
        }
        let card = Rect::from_x_y_ranges(left..=right, all.y_range());
        let inside = UiBuilder::new().id_salt(i).max_rect(card.shrink2(vec2(20.0, 20.0))).layout(Layout::top_down(Align::Center));
        ui.scope_builder(inside, |ui| {
            ui.shrink_clip_rect(all);
            ui.multiply_opacity(opacity);
            if i > 0 {
                ui.painter().vline(left, all.shrink(1.0).y_range(), line);
            }
            ui.spacing_mut().item_spacing.y = 0.0;
            add(ui, i);
        });
    }
}

/// What a card is about, below its picture: a name, a word on how much it matters, and a sentence.
fn about(ui: &mut Ui, name: &str, badge: &str, text: &str) {
    let visuals = ui.visuals().clone();
    ui.add_space(10.0);
    ui.label(RichText::new(name).font(medium(15.0)).color(visuals.strong_text_color()));
    ui.add_space(6.0);
    let badge = ui.painter().layout_no_wrap(badge.to_owned(), FontId::proportional(11.5), visuals.text_color());
    let (around, response) = ui.allocate_exact_size(badge.size() + vec2(18.0, 5.0), Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, badge.text()));
    ui.painter().rect_filled(around, around.height() / 2.0, visuals.widgets.inactive.bg_fill);
    ui.painter().galley(around.center() - badge.size() / 2.0, badge, visuals.text_color());
    ui.add_space(8.0);
    ui.label(RichText::new(text).size(13.0).color(visuals.weak_text_color()));
}

/// The lower end of a card: a button, or that nothing is left to do.
fn card_button<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let end = ui.max_rect();
    let end = Rect::from_min_max(pos2(end.left(), end.bottom() - 31.0), end.max);
    ui.scope_builder(UiBuilder::new().max_rect(end).layout(Layout::top_down(Align::Center)), add).inner
}

/// Something is done, in green.
fn done(ui: &mut Ui, text: &str) {
    ui.add_space(6.0);
    let format = |font_id| TextFormat { font_id, color: theme::success(ui.visuals()), valign: Align::Center, ..Default::default() };
    let mut line = LayoutJob::single_section(icon::CHECK_CIRCLE.to_owned(), format(FontId::proportional(17.0)));
    line.append(text, 6.0, format(medium(14.0)));
    ui.label(line).widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
}

/// A green mark on the corner of a picture. It pops up a little after the picture, `t` running from 0 to 1.
fn check_mark(ui: &Ui, at: Pos2, t: f32) {
    let size = easing::back_out(((t - 0.35) / 0.65).clamp(0.0, 1.0));
    let painter = ui.painter();
    painter.circle_filled(at, 19.0 * size, ui.visuals().panel_fill);
    painter.circle_filled(at, 15.5 * size, Color32::from_rgb(47, 180, 87));
    let line = [vec2(-6.5, 0.5), vec2(-1.8, 5.2), vec2(6.8, -4.8)].map(|p| at + p * size).to_vec();
    painter.add(egui::Shape::line(line, Stroke::new(3.2 * size, Color32::WHITE)));
}

/// What screen readers say for keys, which are only painted.
fn spoken(binding: &str) -> String {
    binding.split('+').map(key_label).collect::<Vec<_>>().join(" ")
}

/// The symbol of a key that goes with others, on a Mac.
fn symbol(part: &str) -> Option<&'static str> {
    match part {
        "Shift" if cfg!(target_os = "macos") => Some(icon::ARROW_FAT_UP),
        "Control" if cfg!(target_os = "macos") => Some(icon::CONTROL),
        "Alt" if cfg!(target_os = "macos") => Some(icon::OPTION),
        "Super" if cfg!(target_os = "macos") => Some(icon::COMMAND),
        _ => None,
    }
}

/// Keys drawn like those of the keyboard.
struct KeyCaps {
    height: f32,
    /// What is printed on them, and their widths.
    keys: Vec<(Arc<Galley>, f32)>,
}

impl KeyCaps {
    fn new(ui: &Ui, height: f32, binding: &str) -> Self {
        let text = if ui.visuals().dark_mode { Color32::from_gray(235) } else { Color32::from_gray(45) };
        let keys = binding.split('+').map(|part| match symbol(part) {
            Some(symbol) => (ui.painter().layout_no_wrap(symbol.to_owned(), FontId::proportional(height * 0.54), text), height),
            None => {
                let name = ui.painter().layout_no_wrap(key_label(part).to_owned(), medium(height * 0.46), text);
                let width = height.max(name.size().x + height * 0.5);
                (name, width)
            }
        });
        Self { height, keys: keys.collect() }
    }

    fn gap(&self) -> f32 {
        self.height * 0.14
    }

    fn width(&self) -> f32 {
        self.keys.iter().map(|(_, width)| width + self.gap()).sum::<f32>() - self.gap()
    }

    /// Paints the keys from the middle of their left edge on. Returns where they end.
    fn paint(&self, ui: &Ui, left: Pos2) -> f32 {
        let (fill, edge) = if ui.visuals().dark_mode { (62, 88) } else { (255, 200) };
        let (fill, edge) = (Color32::from_gray(fill), Color32::from_gray(edge));
        let radius = self.height * 0.19;
        let painter = ui.painter();
        let mut x = left.x;
        for (printed, width) in &self.keys {
            let key = Rect::from_min_size(pos2(x, left.y - self.height / 2.0), vec2(*width, self.height));
            painter.rect_filled(key.translate(vec2(0.0, 1.5)), radius, edge);
            painter.rect(key, radius, fill, Stroke::new(1.0, edge), StrokeKind::Inside);
            painter.galley(key.center() - printed.size() / 2.0, printed.clone(), edge);
            x = key.right() + self.gap();
        }
        x - self.gap()
    }
}

/// A set of three shortcuts, as the picture of a card.
fn key_set(ui: &mut Ui, bindings: [&str; 3]) {
    // The keys that go with 3, 4 and 5 are the same for all three.
    let (with, _) = bindings[0].rsplit_once('+').unwrap_or_default();
    let digits = bindings.map(|binding| binding.rsplit_once('+').map_or(binding, |(_, key)| key));
    let caps: Vec<_> = std::iter::once(with).chain(digits).filter(|keys| !keys.is_empty()).map(|keys| KeyCaps::new(ui, 27.0, keys)).collect();
    let gap = |i: usize| if i == 0 { 9.0 } else { 4.0 };
    let width = caps.iter().enumerate().map(|(i, keys)| keys.width() + gap(i)).sum::<f32>() - gap(caps.len());
    let (rect, response) = ui.allocate_exact_size(vec2(width, 44.0), Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{}, 4 and 5", spoken(bindings[0]))));
    let mut x = rect.left();
    for (i, keys) in caps.iter().enumerate() {
        x = keys.paint(ui, pos2(x, rect.center().y)) + gap(i);
    }
}

/// What comes of pressing the keys of a shortcut.
#[derive(Clone, Copy, PartialEq)]
enum Keys {
    NotSet,
    /// The tray process has not tried to register them yet.
    Pending,
    Work,
    /// By macOS, or by another app.
    Taken(&'static str),
}

impl Keys {
    fn of(cmd: &str, binding: &str, blocked: Option<&Blocked>) -> Self {
        match registered(cmd, binding) {
            _ if binding.is_empty() => Self::NotSet,
            None => Self::Pending,
            Some(false) => Self::Taken("Not available"),
            Some(true) if blocked.is_some_and(|blocked| blocked.has(binding)) => Self::Taken("Used by macOS"),
            Some(true) => Self::Work,
        }
    }
}

/// The keys of one shortcut at the right end of a row.
fn row_keys(ui: &mut Ui, name: &str, binding: &str, keys: Keys) {
    if keys == Keys::NotSet {
        ui.label(RichText::new("No shortcut").color(ui.visuals().weak_text_color()));
        return;
    }
    let caps = KeyCaps::new(ui, 26.0, binding);
    let (rect, response) = ui.allocate_exact_size(vec2(caps.width(), 28.0), Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{name} shortcut: {}", spoken(binding))));
    caps.paint(ui, rect.left_center());
    if let Keys::Taken(why) = keys {
        ui.label(RichText::new(why).size(12.5));
    }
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

/// How much room the first screenshot gets.
const SHOT: Vec2 = vec2(420.0, 236.0);

impl Welcome {
    fn page(&self) -> Page {
        let first_page = cfg!(target_os = "macos") && !self.welcomed && !self.continued;
        if first_page || !self.allowed.load(Ordering::Relaxed) {
            return Page::Screen;
        }
        match mac_keys::blocked(&self.settings.hotkeys) {
            Some(blocked) if blocked.waiting || !self.not_now => Page::FreeKeys(blocked),
            _ if self.keys_open() => Page::ChooseKeys,
            _ if self.shot.lock().unwrap_or_else(PoisonError::into_inner).is_some() || self.pictures.contains_key("shot") => Page::Worked,
            _ => Page::Ready,
        }
    }

    /// Whether the user still has to choose the keys. Whoever has changed a shortcut in Settings already has.
    fn keys_open(&self) -> bool {
        cfg!(target_os = "macos") && !self.welcomed && self.settings.hotkeys == Hotkeys::default()
    }

    fn picture(&mut self, ui: &Ui, name: &'static str, png: &[u8], rect: Rect) {
        if !self.pictures.contains_key(name)
            && let Some(texture) = theme::picture(ui.ctx(), name, png)
        {
            self.pictures.insert(name, texture);
        }
        if let Some(texture) = self.pictures.get(name) {
            egui::Image::new(texture).paint_at(ui, rect);
        }
    }

    /// The large tile at the top of a page. Returns where it is.
    fn tile(&mut self, ui: &mut Ui, name: &'static str, png: &[u8], t: f32) -> Rect {
        let (room, _) = ui.allocate_exact_size(vec2(ui.available_width(), 128.0), Sense::hover());
        let tile = Rect::from_center_size(room.center(), Vec2::splat(104.0 * egui::lerp(0.9..=1.0, t)));
        let shadow = egui::Shadow { offset: [0, 8], blur: 18, spread: 0, color: Color32::from_rgba_unmultiplied(30, 34, 110, 90) };
        ui.painter().add(shadow.as_shape(tile.shrink(4.0), 26));
        self.picture(ui, name, png, tile);
        tile
    }

    fn logo(&mut self, ui: &mut Ui, t: f32) -> Rect {
        self.tile(ui, "app-icon", theme::APP_ICON, t)
    }

    fn keyboard(&mut self, ui: &mut Ui, t: f32) {
        self.tile(ui, "keys", include_bytes!("../../../assets/welcome/keys.png"), t);
    }

    /// The first page: what ShotCraft needs from the system.
    fn screen(&mut self, ui: &mut Ui, t: f32) {
        self.logo(ui, t);
        let allowed = self.allowed.load(Ordering::Relaxed);
        let text = match (allowed, self.welcomed) {
            (true, _) => "ShotCraft can take screenshots now.",
            (_, true) => "macOS forgets this permission when ShotCraft is updated.",
            _ => "macOS asks for this once, before the first screenshot.",
        };
        let what = match (allowed || !self.been_there, &self.card) {
            (true, _) => "Lets ShotCraft take pictures of windows and areas.",
            (_, Some(_)) => "System Settings opens now. Put ShotCraft into the list there.",
            _ if self.outdated => {
                "Turn on ShotCraft in the list. macOS then restarts it. Is it on already? Select it, click the minus button, then click Allow again."
            }
            _ => "Click Allow and turn on ShotCraft in the list. macOS then restarts it.",
        };
        heading(ui, "Allow ShotCraft to take screenshots", text);
        let agents = if self.first { self.agents.borrow_mut().together(ui.ctx()) } else { None };
        self.told |= agents.as_ref().is_some_and(|agents| agents.state == AgentState::Connected);
        let time = ui.style().animation_time * COMING_IN;
        let second = ui.ctx().animate_bool_with_time(ui.scope_id().with("agents"), agents.is_some(), time);
        cards(ui, easing::cubic_out(second), |ui, card| {
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(44.0), Sense::hover());
            if card == 1 {
                let Some(agents) = &agents else { return };
                self.picture(ui, "agents", include_bytes!("../../../assets/welcome/agents.png"), rect);
                about(ui, "Your agents", "Optional", &about_agents(agents));
                card_button(ui, |ui| match agents.state {
                    AgentState::Connected => done(ui, "Connected"),
                    state => {
                        if state == AgentState::Connecting {
                            ui.add_space(6.0);
                        }
                        self.connect_agents(ui, state, 31.0);
                    }
                });
                return;
            }
            self.picture(ui, "display", include_bytes!("../../../assets/welcome/display.png"), rect);
            about(ui, "Screen recording", "Needed", what);
            card_button(ui, |ui| {
                if allowed {
                    done(ui, "Allowed");
                } else if pill(ui, "Allow", true).clicked() {
                    self.allow(ui.ctx());
                }
            });
        });
        // Whoever has been through the rest goes on by themselves.
        if !self.welcomed {
            buttons(ui, |ui| {
                ui.add_enabled_ui(allowed, |ui| self.continued |= pill(ui, "Continue", allowed).clicked());
            });
        }
    }

    /// What is left to do about the agents.
    fn connect_agents(&self, ui: &mut Ui, state: AgentState, height: f32) {
        match state {
            AgentState::Ready if small_pill(ui, "Connect", false, height).clicked() => self.agents.borrow_mut().connect_all(),
            AgentState::Failed if small_pill(ui, "Open Settings", false, height).clicked() => share::spawn(["open-settings", "--tab", "agents"]),
            AgentState::Connecting => drop(ui.label(RichText::new("Connecting…").color(ui.visuals().weak_text_color()))),
            _ => {}
        }
    }

    /// Open the list of the permission, with the card next to it.
    fn allow(&mut self, ctx: &egui::Context) {
        if self.outdated {
            match share::screen_access() {
                // Turned on a moment ago. Removing the entry now would take the permission away again.
                Some(true) => return self.allowed.store(true, Ordering::Relaxed),
                Some(false) => self.outdated = !platform::forget_screen_recording(),
                None => {}
            }
        }
        self.been_there = true;
        let opened = platform::open_screen_recording_settings();
        // With the old entry in the list, or without the list, there is nothing to drag. The page says what to do.
        self.card = if opened && !self.outdated { PermissionCard::open(ctx) } else { None };
        if self.card.is_none() {
            // Puts ShotCraft into the list.
            capture::request_screen_access();
        }
        if !opened {
            share::warn("Could not open the privacy settings", "Open them yourself and turn on Screen Recording for ShotCraft.");
        }
    }

    fn choose_keys(&mut self, ui: &mut Ui, t: f32) {
        self.keyboard(ui, t);
        heading(ui, "Choose your screenshot keys", "3 captures the whole screen, 4 an area, and 5 shows all modes.");
        let keys = &self.settings.hotkeys;
        let separate = [&keys.capture_fullscreen, &keys.capture_area, &keys.all_in_one].map(String::as_str);
        let mut chosen = None;
        cards(ui, 1.0, |ui, card| {
            let (bindings, button) = if card == 0 { (mac_keys::KEYS.map(|key| key.binding), "Use the Mac's Keys") } else { (separate, "Use Separate Keys") };
            key_set(ui, bindings);
            if card == 0 {
                about(ui, "The Mac's own keys", "Needs System Settings", "ShotCraft takes over from Apple's screenshot tool.");
            } else {
                about(ui, "Separate keys", "Nothing to set up", "Apple's screenshot tool keeps its own.");
            }
            if card_button(ui, |ui| pill(ui, button, false).clicked()) {
                chosen = Some(card);
            }
        });
        buttons(ui, |ui| {
            if back(ui) {
                self.continued = false;
            }
        });
        match chosen {
            Some(0) => _ = mac_keys::want(ui.ctx()),
            Some(_) => self.keep_separate_keys(),
            None => {}
        }
    }

    /// The keys ShotCraft comes with stay, and no window asks again.
    fn keep_separate_keys(&mut self) {
        mac_keys::forget();
        self.welcomed = true;
        State::update(|s| s.welcomed = true);
    }

    fn free_keys(&mut self, ui: &mut Ui, blocked: &Blocked, t: f32) {
        self.keyboard(ui, t);
        let now = if blocked.waiting { "ShotCraft takes them over as soon as they are off." } else { "macOS and ShotCraft both use them right now." };
        heading(ui, "Turn off Apple's screenshot keys", now);
        ui.add_space(18.0);
        boxed(ui, |ui| {
            for (i, (key, used)) in blocked.keys.iter().enumerate() {
                if i > 0 {
                    ui.add(egui::Separator::default().spacing(0.0));
                }
                key_state(ui, key.binding, key.what, *used);
            }
        });
        hint(ui, if blocked.by_screenshots() { "In Keyboard Shortcuts, click Screenshots and turn them off there." } else { mac_keys::TURN_OFF_OTHER });
        if blocked.waiting {
            hint(ui, "You can close this window. ShotCraft keeps waiting for a day.");
        }
        buttons(ui, |ui| {
            if blocked.waiting {
                if back(ui) {
                    mac_keys::forget();
                }
            } else {
                // Not the id of the other button, which could take this place during a click.
                ui.skip_ahead_auto_ids(1);
                self.not_now |= pill(ui, "Not Now", false).clicked();
            }
            if pill(ui, "Open System Settings", true).clicked() {
                mac_keys::open_settings();
            }
        });
    }

    fn ready(&mut self, ui: &mut Ui, t: f32) {
        let set = self.settings.hotkeys.clone();
        let blocked = mac_keys::blocked(&set);
        let shortcuts = [
            ("Area", "capture-area", &set.capture_area),
            ("Whole screen", "capture-fullscreen", &set.capture_fullscreen),
            ("All modes", "all-in-one", &set.all_in_one),
        ]
        .map(|(name, cmd, binding)| (name, binding, Keys::of(cmd, binding, blocked.as_ref())));
        let states = shortcuts.map(|(.., keys)| keys);
        let (works, title, text) = if on_wayland() {
            (true, "ShotCraft is running", "Open it again at any time to see this window.")
        } else if states.contains(&Keys::Pending) {
            (false, "Almost ready", "ShotCraft is setting up your shortcuts.")
        } else if states.iter().any(|keys| matches!(keys, Keys::Taken(_))) {
            (false, "ShotCraft is running", "Some of these keys don't work. Choose others in Settings.")
        } else if states.contains(&Keys::NotSet) {
            (true, "You're all set", "You can choose the missing keys in Settings.")
        } else {
            (true, "You're all set", "Three keys worth knowing.")
        };
        let logo = self.logo(ui, t);
        if works {
            check_mark(ui, logo.right_bottom() - Vec2::splat(6.0), t);
        }
        heading(ui, title, text);
        wayland_banner(ui);
        let agents = self.agents.borrow_mut().together(ui.ctx());
        // With another one to connect, there is something new to tell.
        self.told &= agents.as_ref().is_none_or(|agents| agents.state == AgentState::Connected);
        let agents = agents.filter(|agents| agents.state != AgentState::Connected || agents.new && !self.told);
        group(ui, "", |rows| {
            if !on_wayland() {
                for (name, binding, keys) in shortcuts {
                    rows.row(name, None, |ui| row_keys(ui, name, binding, keys));
                }
            }
            self.login.row(rows);
            if let Some(agents) = &agents {
                let (text, help) = match agents.state {
                    AgentState::Failed => ("Not all agents are connected".into(), None),
                    _ if agents.asks => ("Cursor asks you to confirm it".into(), agents.new.then_some("Start a new session in the others")),
                    AgentState::Connected => {
                        let permission = "Its app, such as Terminal, needs the permission too";
                        ("Start a new session in your agent to use it".into(), cfg!(target_os = "macos").then_some(permission))
                    }
                    _ => (format!("Screenshots for {}", agents.names), None),
                };
                rows.row(&text, help, |ui| match agents.state {
                    AgentState::Connected => settings_view::done(ui, "Connected"),
                    state => self.connect_agents(ui, state, 27.0),
                });
            }
        });
        // The page has no room for both.
        let folder = self.folder.as_ref().filter(|folder| agents.is_none() && self.settings.save_dir == **folder);
        if let Some(folder) = folder.and_then(|folder| folder.file_name()) {
            hint(ui, &format!("You save to the folder “{}”, as with the Mac's own tool.", folder.display()));
        }
        hint(ui, WHERE_IS_IT);
        if agents.is_none() {
            ui.add_space(4.0);
        }
        ui.vertical_centered(|ui| {
            if ui.link("All shortcuts").clicked() {
                share::spawn(["open-settings", "--tab", "shortcuts"]);
            }
        });
        buttons(ui, |ui| {
            let done = pill(ui, "Done", false).clicked();
            let take = pill(ui, "Take a Screenshot", true).clicked();
            if take {
                self.try_it.set(true);
            }
            if done || take {
                ui.ctx().send_viewport_cmd(ViewportCommand::Close);
            }
        });
    }

    /// The first screenshot, to see that it worked.
    fn worked(&mut self, ui: &mut Ui, t: f32) {
        if let Some(image) = self.shot.lock().unwrap_or_else(PoisonError::into_inner).take() {
            self.pictures.insert("shot", ui.ctx().load_texture("shot", image, egui::TextureOptions::LINEAR));
        }
        let Some(shot) = self.pictures.get("shot") else { return };
        ui.add_space(14.0);
        let (room, response) = ui.allocate_exact_size(vec2(ui.available_width(), SHOT.y), Sense::hover());
        response.widget_info(|| WidgetInfo::labeled(Role::Image, true, "Your first screenshot"));
        let size = shot.resolution_vec2() * (SHOT / shot.resolution_vec2()).min_elem().min(1.0) * egui::lerp(0.94..=1.0, t);
        let rect = Rect::from_center_size(room.center(), size);
        let shadow = egui::Shadow { offset: [0, 10], blur: 26, spread: 0, color: Color32::from_black_alpha(90) };
        ui.painter().add(shadow.as_shape(rect, 10));
        egui::Image::new(shot).corner_radius(10).paint_at(ui, rect);
        ui.painter().rect_stroke(rect, 10, ui.visuals().widgets.noninteractive.bg_stroke, StrokeKind::Outside);
        check_mark(ui, rect.right_bottom() - Vec2::splat(4.0), t);
        ui.add_space(18.0);
        let card = self.settings.show_quick_access;
        heading(ui, "It works", if card { "Screenshots open as a card in the corner and stay in the history." } else { "Screenshots stay in the history." });
        buttons(ui, |ui| {
            if pill(ui, "Open History", false).clicked() {
                share::spawn(["open-history"]);
            }
            if pill(ui, "Done", true).clicked() {
                ui.ctx().send_viewport_cmd(ViewportCommand::Close);
            }
        });
    }
}

/// What agents can do, and what the user has to do for it. For the first page, which only a Mac has.
fn about_agents(agents: &Together) -> String {
    match agents.state {
        AgentState::Failed => "Something went wrong. Connect in Settings to see why.".into(),
        _ if agents.asks && agents.new => "Confirm it in Cursor. Start a new session in the others.".into(),
        _ if agents.asks => "Cursor asks you to confirm it.".into(),
        AgentState::Connected if agents.new => "Start a new session. The app it runs in, such as Terminal, needs the permission too.".into(),
        _ => format!("{} can take screenshots too.", agents.names),
    }
}

/// Small print in the middle, under what it is about.
fn hint(ui: &mut Ui, text: &str) {
    ui.add_space(6.0);
    ui.vertical_centered(|ui| ui.label(RichText::new(text).size(12.5).color(ui.visuals().weak_text_color())));
}

impl eframe::App for Welcome {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.card.as_mut().is_some_and(|card| card.follow(ctx, self.allowed.load(Ordering::Relaxed))) {
            self.card = None;
            self.shown = None; // The page comes in softly again.
        }
    }

    fn ui(&mut self, root: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = &root.ctx().clone();
        mac_keys::poll();
        let modified = Settings::modified();
        if modified != self.settings_modified {
            self.settings = Settings::load();
            self.settings_modified = modified;
        }
        self.login.poll(ctx);
        if self.card.as_mut().is_some_and(|card| card.show(root, frame)) {
            return;
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        let page = self.page();
        let kind = std::mem::discriminant(&page);
        let now = ctx.input(|i| i.time);
        if self.shown.is_none_or(|(shown, _)| shown != kind) {
            self.shown = Some((kind, now));
        }
        let since = self.shown.map_or(now, |(_, since)| since);
        // A page comes in softly. Without animations it is there at once.
        let t = if ctx.global_style().animation_time > 0.0 { ((now - since) as f32 / 0.35).clamp(0.0, 1.0) } else { 1.0 };
        if t < 1.0 {
            ctx.request_repaint();
        }
        let t = easing::cubic_out(t);
        let frame = Frame::central_panel(&ctx.global_style()).inner_margin(MARGIN);
        egui::CentralPanel::default().frame(frame).show(root, |ui| {
            if cfg!(target_os = "macos") {
                // The page covers the title bar, which moves the window.
                let bar = Rect::from_min_size(ui.max_rect().min - MARGIN.left_top(), vec2(SIZE.x, MARGIN.topf()));
                if ui.interact(bar, ui.scope_id().with("title bar"), Sense::drag()).drag_started() {
                    ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                }
            }
            if !ui.visuals().dark_mode {
                // The calm pages need fainter lines than a long list of settings.
                ui.visuals_mut().widgets.noninteractive.bg_stroke.color = Color32::from_gray(218);
            }
            ui.set_opacity(t);
            let size = vec2(ui.available_width(), ui.available_height().max(PAGE_HEIGHT));
            // Another page can take this one's place during a click. With ids of its own, it does not get that click.
            egui::ScrollArea::vertical().id_salt(kind).show(ui, |ui| {
                let all = Rect::from_min_size(ui.max_rect().min, size);
                ui.expand_to_include_rect(all);
                ui.scope_builder(UiBuilder::new().id_salt(kind).max_rect(all), |ui| {
                    ui.with_visual_transform(TSTransform::from_translation(vec2(0.0, 12.0 * (1.0 - t))), |ui| match page {
                        Page::Screen => self.screen(ui, t),
                        Page::ChooseKeys => self.choose_keys(ui, t),
                        Page::FreeKeys(blocked) => self.free_keys(ui, &blocked, t),
                        Page::Ready => self.ready(ui, t),
                        Page::Worked => self.worked(ui, t),
                    });
                });
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::agents_view::tests::{install, wait_for};
    #[cfg(target_os = "macos")]
    use crate::platform::stand_in;
    use crate::test_window::Window;

    const READY: &str = "You're all set";

    /// The window as it opens now, on a system that lets ShotCraft record the screen, with the first page behind it.
    fn opened() -> Welcome {
        Welcome {
            settings: Settings::load(),
            settings_modified: Settings::modified(),
            allowed: Arc::new(AtomicBool::new(true)),
            first: !State::load().welcomed,
            welcomed: State::load().welcomed,
            outdated: State::load().welcomed,
            continued: true,
            been_there: false,
            not_now: false,
            folder: None,
            login: StartAtLogin::new(std::thread::spawn(|| None)),
            agents: Rc::default(),
            told: false,
            try_it: Rc::default(),
            shot: Arc::default(),
            pictures: HashMap::new(),
            shown: None,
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

    /// Whether a keycap with the symbol of this key shows.
    #[cfg(target_os = "macos")]
    fn shows_key(window: &mut Window<Welcome>, part: &str) -> bool {
        symbol(part).is_some_and(|symbol| window.shows(symbol))
    }

    /// The tray process has tried to register the shortcuts as they are set now.
    fn tray(registered: bool) {
        let all = Settings::load().hotkeys.entries();
        tell(all.iter().map(|(cmd, keys)| (*cmd, keys.as_str(), registered)));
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
        const KEYS: &str = "Choose your screenshot keys";
        const ALLOW: &str = "Allow ShotCraft to take screenshots";
        window.app.continued = false;
        window.app.allowed.store(false, Ordering::Relaxed);
        assert!(window.shows(ALLOW) && window.shows("Allow"));
        window.click("Continue");
        assert!(!window.shows(KEYS), "there is no way on without the permission");
        window.app.allowed.store(true, Ordering::Relaxed);
        assert!(window.shows(&format!("{}Allowed", icon::CHECK_CIRCLE)) && !window.shows("Allow"));
        window.click("Continue");
        assert!(window.shows(KEYS) && !window.shows(READY));
        window.click(icon::ARROW_LEFT);
        assert!(window.shows(ALLOW));
        window.click("Continue");

        window.click("Use the Mac's Keys");
        assert_eq!(count(&mut window, "Still on"), 3);
        assert!(Settings::load() == Settings::default(), "macOS still has the keys");
        window.click("Open System Settings");
        assert_eq!(stand_in::OPENED.get(), 1);
        stand_in::TURNED_OFF.set(&[28, 184]);
        assert_eq!((count(&mut window, "Off"), count(&mut window, "Still on")), (2, 1));

        tray(true);
        stand_in::TURNED_OFF.set(&stand_in::ALL);
        window.frame(&[]);
        assert!(window.shows("Almost ready") && !window.shows(READY), "the tray process still has the old keys");
        tray(true);
        assert!(window.shows(READY) && shows_key(&mut window, "Shift") && shows_key(&mut window, "Super") && window.shows("4"));
        let mut expected = Settings::default();
        use_the_mac_keys(&mut expected);
        assert!(Settings::load() == expected);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn keys_that_macos_does_not_use_work_at_once() {
        let off = || stand_in::TURNED_OFF.set(&stand_in::ALL);
        let Some(mut window) = window("keys_that_macos_does_not_use_work_at_once", off) else { return };
        window.click("Use the Mac's Keys");
        window.frame(&[]);
        assert!(window.shows(READY) && shows_key(&mut window, "Super"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn separate_keys_are_a_choice_for_good() {
        let Some(mut window) = window("separate_keys_are_a_choice_for_good", || ()) else { return };
        window.click("Use the Mac's Keys");
        window.click(icon::ARROW_LEFT);
        window.click("Use Separate Keys");
        assert!(window.shows(READY) && shows_key(&mut window, "Control") && shows_key(&mut window, "Alt"));
        stand_in::TURNED_OFF.set(&stand_in::ALL); // for another reason
        window.frame(&[]);
        assert!(shows_key(&mut window, "Control") && Settings::load() == Settings::default());
        window.app = opened();
        assert!(window.shows(READY), "a window that opens later does not ask again");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn after_an_update_only_the_permission_is_missing() {
        let Some(mut window) = window("after_an_update_only_the_permission_is_missing", || State::update(|s| s.welcomed = true)) else { return };
        window.app.allowed.store(false, Ordering::Relaxed);
        assert!(window.shows("macOS forgets this permission when ShotCraft is updated.") && !window.shows("Continue"));
        let up = window.mouse_down("Allow");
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
        assert!(count(&mut window, "Used by macOS") == 1 && !window.shows(READY));
        window.app = opened();
        assert!(window.shows("Not Now"), "the next window says it again");
        stand_in::TURNED_OFF.set(&stand_in::ALL);
        assert!(window.shows(READY));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn whoever_has_changed_a_shortcut_is_not_asked_for_keys() {
        let change = || save(|s| s.hotkeys.capture_window = "Shift+Super+Digit4".into());
        let Some(mut window) = window("whoever_has_changed_a_shortcut_is_not_asked_for_keys", change) else { return };
        window.click("Not Now"); // macOS has these keys as well
        assert!(window.shows(READY) && shows_key(&mut window, "Alt"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn screen_readers_hear_which_keys_a_choice_is_about() {
        let Some(mut window) = window("screen_readers_hear_which_keys_a_choice_is_about", || ()) else { return };
        let said = window.spoken();
        assert!(said.iter().any(|name| name == "Shift Cmd 3, 4 and 5"), "{said:?}");
        assert!(said.iter().any(|name| name == "Ctrl Option 3, 4 and 5"), "{said:?}");
        assert!(said.iter().any(|name| name == "Back"), "{said:?}");
        window.click("Use the Mac's Keys");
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
        const SETTING_UP: &str = "Almost ready";
        const TAKEN: &str = "Some of these keys don't work. Choose others in Settings.";
        let Some(mut window) = window("a_shortcut_counts_only_once_the_tray_process_has_it", || State::update(|s| s.welcomed = true)) else { return };
        assert!(window.shows(READY), "an older tray process tells nothing");
        tell([]);
        assert!(window.shows(SETTING_UP) && !window.shows(READY), "the tray process is just starting");
        tray(true);
        assert!(window.shows(READY));

        save(|s| s.hotkeys.capture_area = "F9".into());
        assert!(window.shows(SETTING_UP) && window.shows("F9") && !window.shows(READY) && !window.shows(TAKEN));
        tray(false);
        let texts = window.frame(&[]);
        let (_, at) = texts.iter().find(|(text, _)| text == TAKEN).unwrap();
        assert!(at.left() > 40.0 && at.right() < 520.0 && at.height() < 24.0, "it does not fit into one line: {at}");
        assert!(texts.iter().filter(|(text, _)| text == "Not available").count() == 3 && !window.shows(READY));
        tray(true);
        assert!(window.shows(READY) && !window.shows(TAKEN));

        // Two commands with the same keys: only one of them gets the keys.
        save(|s| s.hotkeys.capture_fullscreen = "F9".into());
        let all = Settings::load().hotkeys.entries();
        tell(all.iter().map(|(cmd, keys)| (*cmd, keys.as_str(), *cmd != "capture-fullscreen")));
        assert!(window.shows(TAKEN) && window.frame(&[]).iter().filter(|(text, _)| text == "Not available").count() == 1);
    }

    #[test]
    fn a_short_display_scrolls_the_page() {
        let Some(mut window) = Window::open(module_path!(), "a_short_display_scrolls_the_page", vec2(560.0, 411.0), || {
            State::update(|s| s.welcomed = true);
            opened()
        }) else {
            return;
        };
        assert!(window.shows(READY) && !window.shows("Take a Screenshot"));
        window.scroll_down(300.0);
        window.click("Take a Screenshot");
        assert!(window.app.try_it.get());
    }

    #[test]
    fn the_folder_is_named_only_while_it_is_in_use() {
        let folder = PathBuf::from("/Users/you/Screenshots");
        let Some(mut window) = window("the_folder_is_named_only_while_it_is_in_use", || {
            State::update(|s| s.welcomed = true);
            save(|s| s.save_dir.clone_from(&folder));
        }) else {
            return;
        };
        const NAMED: &str = "You save to the folder “Screenshots”, as with the Mac's own tool.";
        assert!(!window.shows(NAMED), "the user has chosen it here");
        window.app.folder = Some(folder);
        assert!(window.shows(NAMED));
        save(|s| s.save_dir = "/Users/you/Desktop".into());
        window.frame(&[]);
        assert!(!window.shows(NAMED));
    }

    #[test]
    fn the_first_screenshot_shows_that_it_worked() {
        use image::{Rgba, RgbaImage};
        use shotcraft_engine::doc::model::Doc;
        let Some(mut window) = window("the_first_screenshot_shows_that_it_worked", || State::update(|s| s.welcomed = true)) else { return };
        let add = |red| history::add(&Doc::new(RgbaImage::from_pixel(900, 500, Rgba([red, 30, 30, 255]))), "test").unwrap().id;
        add(0);
        let known = captures();
        let me = std::process::id();
        assert!(window.shows(READY) && new_capture(&known, |_| true).is_none(), "one from before proves nothing");
        let id = add(200);
        // One that is still being saved, or never was.
        std::fs::create_dir(shotcraft_engine::config::history_dir().join("99991231-235959-999-1")).unwrap();
        assert!(new_capture(&known, |entry| entry.is_from(me + 1)).is_none(), "another process has made it");
        let picture = new_capture(&known, |entry| entry.is_from(me)).unwrap();
        assert_eq!((picture.resolution(), picture.pixels()[0]), ([840, 467], Color32::from_rgb(200, 30, 30)), "{id}");
        *window.app.shot.lock().unwrap() = Some(picture);
        for _ in 0..2 {
            assert!(window.shows("It works") && !window.shows(READY), "and it stays");
        }
        assert!(window.spoken().iter().any(|text| text == "Your first screenshot"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_first_page_connects_all_agents_in_one_step() {
        let Some(mut window) = window("the_first_page_connects_all_agents_in_one_step", || install("{}")) else { return };
        window.app.continued = false;
        assert!(window.shows("Screen recording") && !window.shows("Your agents"), "nobody waits for the agents");
        wait_for(&mut window, "Claude Code and Codex can take screenshots too.");
        window.click("Connect");
        wait_for(&mut window, &format!("{}Connected", icon::CHECK_CIRCLE));
        assert!(window.shows("Start a new session. The app it runs in, such as Terminal, needs the permission too."));
        window.click("Continue");
        window.click("Use Separate Keys");
        assert!(window.shows(READY) && !window.shows("Start a new session in your agent to use it"), "once is enough");

        State::update(|s| s.welcomed = false);
        window.app = opened();
        window.app.continued = false;
        wait_for(&mut window, &format!("{}Connected", icon::CHECK_CIRCLE));
        window.click("Continue");
        // Claude Code is there again, without ShotCraft.
        std::fs::write(run_dir().parent().unwrap().join(".claude").join(".claude.json"), "{}").unwrap();
        window.click("Use Separate Keys");
        wait_for(&mut window, "Screenshots for Claude Code and Codex");
        window.click("Connect");
        wait_for(&mut window, "Start a new session in your agent to use it");
    }

    /// Without a first page, or after it, the last one offers the same as long as there is something to do.
    #[cfg(unix)]
    #[test]
    fn the_last_page_connects_agents_that_are_not_connected() {
        let Some(mut window) = window("the_last_page_connects_agents_that_are_not_connected", || {
            State::update(|s| s.welcomed = true);
            install("{}");
        }) else {
            return;
        };
        let fail = run_dir().parent().unwrap().join("fail");
        std::fs::write(&fail, "").unwrap();
        const OFFER: &str = "Screenshots for Claude Code and Codex";
        wait_for(&mut window, OFFER);
        window.click("Connect");
        wait_for(&mut window, "Not all agents are connected");
        assert!(window.shows("Open Settings") && !window.shows("Connected"));

        std::fs::remove_file(fail).unwrap();
        window.app = opened();
        wait_for(&mut window, OFFER);
        window.click("Connect");
        wait_for(&mut window, "Connected");
        assert!(window.shows("Start a new session in your agent to use it"));
        window.app = opened();
        for _ in 0..40 {
            assert!(!window.shows(OFFER) && !window.shows("Connected"), "nothing is left to do");
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_screenshot_skips_no_page() {
        let Some(mut window) = window("a_screenshot_skips_no_page", || ()) else { return };
        *window.app.shot.lock().unwrap() = Some(ColorImage::filled([8, 4], Color32::RED));
        assert!(window.shows("Choose your screenshot keys") && !window.shows("It works"));
        window.click("Use Separate Keys");
        assert!(window.shows("It works"));
    }

    #[test]
    fn the_users_own_shortcut_shows_whatever_it_is() {
        let long = || save(|s| s.hotkeys.capture_area = "Control+Alt+Shift+Super+BracketLeft".into());
        let Some(mut window) = window("the_users_own_shortcut_shows_whatever_it_is", long) else { return };
        let texts = window.frame(&[]);
        assert!(texts.iter().any(|(text, _)| text == READY) && texts.iter().any(|(text, _)| text == "BracketLeft"));
        for (text, at) in texts {
            // Letters may reach a fraction of a pixel out of their line.
            assert!(at.left() > 39.0 && at.right() < 521.0, "{text} does not fit: {at}");
        }
        let said = window.spoken();
        assert!(said.iter().any(|text| text.starts_with("Area shortcut: Ctrl ") && text.ends_with(" BracketLeft")), "{said:?}");
        save(|s| s.hotkeys.capture_area.clear());
        tray(true);
        window.app = opened();
        assert!(window.shows("No shortcut") && window.shows(READY), "nothing is wrong with keys that are not there");
        window.click("Take a Screenshot");
        window.frame(&[]);
        assert!(window.app.try_it.get(), "another frame before the window closes must not call it off");
    }
}
