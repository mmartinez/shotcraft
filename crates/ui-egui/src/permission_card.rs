//! The card next to System Settings: while the list "Screen & System Audio Recording" is open there, the welcome window
//! shrinks to a card with ShotCraft's icon, which the user drags into the list. It docks to the window of System
//! Settings, follows it, and becomes the welcome window again afterwards.
//!
//! Only macOS has such a list. Elsewhere no card opens.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use egui::accesskit::Live;
use egui::emath::easing::cubic_out;
use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontId, Key, Rect, Role, Sense, Shape, Stroke, TextureHandle, Ui, Vec2, ViewportCommand, WidgetInfo,
    WindowLevel, pos2, vec2,
};
use egui_phosphor::regular as icon;

use shotcraft_engine::capture;
use shotcraft_engine::config::run_dir;

use crate::platform::{self, OwnWindow, SettingsWindow, WindowLook};
use crate::settings_view::medium;
use crate::{dragout, theme};

const SIZE: Vec2 = vec2(416.0, 84.0);
const GAP: f32 = 16.0;
const FLIGHT: Duration = Duration::from_millis(300);

/// Between two steps of a flight. A covered window does not wait for the display, so it needs a limit.
const TICK: Duration = Duration::from_millis(4);

/// How long System Settings may take to open.
const PATIENCE: Duration = Duration::from_secs(10);

/// How long another app is in front, or System Settings out of sight, before that counts.
const A_WHILE: Duration = Duration::from_secs(1);

pub struct PermissionCard {
    bundle: PathBuf,
    icon: Option<TextureHandle>,
    seen: Arc<Mutex<Seen>>,
    opened: Instant,
    /// ShotCraft is in the list already and only has to be turned on.
    listed: bool,
    /// Before macOS 13, a padlock keeps the list from being changed.
    locked: bool,
    /// Ends with the drag of the icon.
    drag: Option<Receiver<bool>>,
    closed: bool,
    step: Step,
}

enum Step {
    /// System Settings is still opening. The welcome window stays as it is.
    Waiting,
    Docked(Docked),
    /// Back to the welcome window.
    Leaving(OwnWindow, WindowLook, Flight),
}

struct Docked {
    window: OwnWindow,
    before: WindowLook,
    arrival: Flight,
    flight: Flight,
    /// From the window of System Settings to the card.
    offset: Vec2,
    level: Option<WindowLevel>,
    /// The card has had the keyboard, or has no use for it: in the list already, ShotCraft is turned on over there.
    focused: bool,
    behind_since: Option<Instant>,
    lost_since: Option<Instant>,
}

#[derive(Clone, Copy)]
struct Flight {
    from: Rect,
    since: Instant,
}

impl Flight {
    /// From where the window is now.
    fn start(window: &OwnWindow) -> Option<Self> {
        Some(Self { from: window.frame()?, since: Instant::now() })
    }

    fn progress(&self) -> f32 {
        if platform::reduce_motion() { 1.0 } else { cubic_out((self.since.elapsed().as_secs_f32() / FLIGHT.as_secs_f32()).min(1.0)) }
    }

    /// Moves the window. Returns whether it has arrived.
    fn go(&self, window: &OwnWindow, to: Rect) -> bool {
        let t = self.progress();
        let frame = self.from.lerp_towards(&to, t);
        window.set_frame(Rect::from_min_size(frame.min.round(), frame.size().round()));
        t >= 1.0
    }
}

/// What happens outside the window.
#[derive(Clone, Copy, Default, PartialEq)]
struct Seen {
    window: Option<SettingsWindow>,
    /// System Settings or this window is the active one.
    in_front: bool,
}

/// Looks for the window of System Settings until the card is gone. macOS tells nobody without the Accessibility
/// permission that a window moves, so this has to ask: often while it moves, and rarely enough otherwise.
/// Fails when macOS starts no more threads.
fn watch(ctx: &egui::Context, seen: Weak<Mutex<Seen>>) -> std::io::Result<()> {
    let ctx = ctx.clone();
    let look = move || {
        let (mut last, mut changed) = (Seen::default(), None::<Instant>);
        while let Some(seen) = seen.upgrade() {
            let now = Seen { window: platform::settings_window(last.window.map(|w| w.id)), in_front: platform::settings_in_front() };
            if now != last {
                (last, changed) = (now, Some(Instant::now()));
                *seen.lock().unwrap_or_else(PoisonError::into_inner) = now;
                ctx.request_repaint();
            }
            drop(seen);
            let moving = changed.is_some_and(|at| at.elapsed() < Duration::from_secs(1));
            let out_of_sight = now.window.is_some_and(|w| !w.on_screen);
            std::thread::sleep(Duration::from_millis(if moving {
                8
            } else if out_of_sight {
                250
            } else {
                33
            }));
        }
    };
    std::thread::Builder::new().spawn(look).map(drop)
}

/// Where the card goes: below the window and in line with its right edge, where the list is. Without room there, on the
/// lower edge of the window, and if that would cover the middle of the list, above the window.
fn place(window: Rect, displays: &[Rect]) -> Option<Rect> {
    let shared = |display: &Rect| display.intersect(window).size().max(Vec2::ZERO).x * display.intersect(window).size().max(Vec2::ZERO).y;
    let display = displays.iter().max_by(|a, b| shared(a).total_cmp(&shared(b)))?;
    let below = window.bottom() + GAP;
    let inside = window.bottom().min(display.bottom()) - GAP - SIZE.y;
    let y = if below + SIZE.y <= display.bottom() {
        below
    } else if inside >= window.center().y {
        inside
    } else {
        window.top() - GAP - SIZE.y
    };
    let min = pos2(window.right() - SIZE.x, y).clamp(display.min, (display.max - SIZE).max(display.min));
    Some(Rect::from_min_size(min, SIZE))
}

/// `ShotCraft.app` for `ShotCraft.app/Contents/MacOS/ShotCraft`.
fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let contents = exe.parent()?.parent()?;
    let app = contents.parent()?;
    (contents.ends_with("Contents") && app.extension().is_some_and(|e| e == "app")).then(|| app.to_owned())
}

impl PermissionCard {
    /// For the click that opens the list. `None` when ShotCraft does not run from an app bundle, so there is nothing to
    /// drag, or when nothing can look for the list.
    pub fn open(ctx: &egui::Context) -> Option<Self> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        let bundle = bundle_of(&std::env::current_exe().ok()?)?;
        let seen = Arc::default();
        watch(ctx, Arc::downgrade(&seen)).ok()?;
        // These lists ignore apps dropped on them since macOS 27.3. Before, asking would put a dialog over the card.
        let listed = platform::macos_at_least(27, 3);
        if listed {
            capture::request_screen_access();
        }
        let icon = theme::picture(ctx, "app-icon", theme::APP_ICON);
        Some(Self {
            bundle,
            icon,
            seen,
            opened: Instant::now(),
            listed,
            locked: !platform::macos_at_least(13, 0),
            drag: None,
            closed: false,
            step: Step::Waiting,
        })
    }

    /// Moves the window and follows System Settings, also while the window is covered and paints nothing. `allowed` says
    /// that the permission is there. Returns whether the card is over.
    pub fn follow(&mut self, ctx: &egui::Context, allowed: bool) -> bool {
        let seen = *self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut self.step {
            Step::Waiting => {
                if allowed {
                    return true;
                }
                if let Some(window) = seen.window.filter(|w| w.on_screen)
                    && let Some(card) = place(window.rect, &platform::displays())
                    && let Some(own) = platform::own_window()
                    && let Some(flight) = Flight::start(&own)
                    && let Some(before) = own.become_card()
                {
                    let offset = card.min - window.rect.min;
                    self.step = Step::Docked(Docked {
                        window: own,
                        before,
                        arrival: flight,
                        flight,
                        offset,
                        level: None,
                        focused: self.listed,
                        behind_since: None,
                        lost_since: None,
                    });
                    ctx.request_repaint();
                } else if self.opened.elapsed() >= PATIENCE {
                    self.put_into_list(); // The written steps say to turn it on there.
                    return true;
                } else {
                    ctx.request_repaint_after(PATIENCE.saturating_sub(self.opened.elapsed()));
                }
                false
            }
            Step::Docked(docked) => {
                let there = seen.window.filter(|w| w.on_screen);
                // On another Space the card is out of sight together with System Settings, and waits there.
                let lost = there.is_none() && (seen.window.is_none() || docked.window.on_active_space());
                if allowed || self.closed || lasts(&mut docked.lost_since, lost, ctx) {
                    ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::Normal));
                    ctx.request_repaint();
                    let from = docked.window.frame().unwrap_or(docked.before.frame);
                    self.step = Step::Leaving(docked.window.clone(), docked.before.clone(), Flight { from, since: Instant::now() });
                    return false;
                }
                docked.focused |= self.listed;
                docked.stay_with(seen.in_front, ctx);
                if let Some(window) = there
                    && let Some(card) = place(window.rect, &platform::displays())
                {
                    docked.window.come_to_active_space();
                    let offset = card.min - window.rect.min;
                    // It changes sides rather than following the window.
                    if (offset - docked.offset).length() > SIZE.y
                        && let Some(flight) = Flight::start(&docked.window)
                    {
                        docked.flight = flight;
                    }
                    docked.offset = offset;
                    if !docked.flight.go(&docked.window, card) {
                        ctx.request_repaint_after(TICK);
                    }
                }
                false
            }
            Step::Leaving(window, before, flight) => {
                ctx.request_repaint_after(TICK);
                let arrived = flight.go(window, before.frame);
                if arrived {
                    window.become_window(before);
                }
                arrived
            }
        }
    }

    /// Without a mouse: macOS puts ShotCraft into the list, and shows its own dialog the first time.
    fn put_into_list(&mut self) {
        if !std::mem::replace(&mut self.listed, true) {
            capture::request_screen_access();
        }
    }

    /// Paints the card. Returns whether there is one, so that nothing else belongs into the window.
    pub fn show(&mut self, root: &mut Ui, frame: &eframe::Frame) -> bool {
        let opacity = match &self.step {
            Step::Waiting => return false,
            Step::Docked(docked) => docked.arrival.progress(),
            Step::Leaving(_, _, flight) => 1.0 - flight.progress(),
        };
        let fill = root.visuals().panel_fill.lerp_to_gamma(theme::box_fill(root.visuals()), opacity);
        egui::CentralPanel::default().frame(egui::Frame::new().fill(fill)).show(root, |ui| {
            ui.set_opacity(opacity);
            self.paint(ui, frame);
        });
        true
    }

    fn paint(&mut self, ui: &mut Ui, frame: &eframe::Frame) {
        let ctx = &ui.ctx().clone();
        self.closed |= ctx.input(|i| i.key_pressed(Key::Escape));
        // On its way back the card only looks like one.
        let over = self.closed || matches!(self.step, Step::Leaving(..));
        let then = if self.locked { "If the list is locked, click the padlock first." } else { "macOS then asks for your password." };
        if self.drag.as_ref().is_some_and(|drag| drag.try_recv() != Err(std::sync::mpsc::TryRecvError::Empty)) {
            self.drag = None;
            // macOS kept the release of the mouse button for itself.
            ctx.input_mut(|i| i.pointer = Default::default());
            ctx.stop_dragging();
        }
        let origin = ui.max_rect().min;
        let (strong, weak) = (ui.visuals().strong_text_color(), ui.visuals().weak_text_color());

        let at = Rect::from_min_size(origin + vec2(16.0, 14.0), Vec2::splat(56.0));
        if self.listed {
            self.paint_icon(ui, at);
        } else {
            let response = ui.interact(at, ui.scope_id().with("icon"), Sense::click_and_drag()).on_hover_cursor(CursorIcon::Grab);
            response.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Put ShotCraft into the list without dragging"));
            if response.drag_started() && self.drag.is_none() && !over {
                self.drag_out(ctx, frame);
            }
            if self.drag.is_some() {
                let mut outline = Vec::new();
                egui::epaint::tessellator::path::rounded_rectangle(&mut outline, egui::epaint::RoundedRect::new(at, CornerRadius::same(14)));
                outline.extend(outline.first().copied());
                ui.painter().extend(Shape::dashed_line(&outline, Stroke::new(1.5, weak.gamma_multiply(0.6)), 4.0, 4.0));
            } else {
                self.paint_icon(ui, at);
            }
            if response.has_focus() {
                ui.painter().rect_stroke(at.expand(2.0), 15, Stroke::new(2.0, theme::ACCENT), egui::StrokeKind::Outside);
            }
            let nothing_focused = ctx.memory(|m| m.focused().is_none());
            if !over && (response.clicked() || nothing_focused && ctx.input(|i| i.key_pressed(Key::Enter))) {
                self.put_into_list();
            }
        }

        let (title, without_mouse) = if self.listed {
            ("Turn on ShotCraft in the list", "")
        } else {
            ("Drag ShotCraft into the list", " Or press Return, then turn on ShotCraft in the list.")
        };
        let painter = ui.painter();
        let text = painter.text(origin + vec2(90.0, 43.0), Align2::LEFT_BOTTOM, title, medium(15.0), strong);
        let text = text.union(painter.text(origin + vec2(90.0, 45.0), Align2::LEFT_TOP, then, FontId::proportional(12.5), weak));
        let response = ui.interact(text, ui.scope_id().with("text"), Sense::hover());
        response.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{title}. {then}{without_mouse}")));
        ctx.accesskit_node_builder(response.id, |node| node.set_live(Live::Polite));

        let center = origin + vec2(SIZE.x - 24.0, 22.0);
        let response = ui.interact(Rect::from_center_size(center, Vec2::splat(28.0)), ui.scope_id().with("close"), Sense::click());
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Close"));
        let visuals = ui.visuals();
        let round = if response.hovered() { visuals.widgets.hovered.bg_fill } else { visuals.widgets.inactive.bg_fill };
        ui.painter().circle_filled(center, 9.0, round);
        ui.painter().text(center, Align2::CENTER_CENTER, icon::X, FontId::proportional(11.0), visuals.text_color());
        if response.has_focus() {
            ui.painter().circle_stroke(center, 11.0, Stroke::new(2.0, theme::ACCENT));
        }
        self.closed |= response.clicked();
    }

    fn paint_icon(&self, ui: &Ui, at: Rect) {
        if let Some(icon) = &self.icon {
            egui::Image::new(icon).tint(Color32::WHITE).paint_at(ui, at);
        }
    }

    fn drag_out(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        let (tx, rx) = channel();
        let repaint = ctx.clone();
        let started = (|| {
            // macOS shows an image with this name at half its size in points, so it is sharp.
            let preview = run_dir().join("drag@2x.png");
            let (rgba, size) = theme::app_icon(112).ok_or_else(|| anyhow::anyhow!("no icon"))?;
            image::save_buffer(&preview, &rgba, size, size, image::ExtendedColorType::Rgba8)?;
            dragout::start(frame, &self.bundle, &preview, move |dropped| {
                let _ = tx.send(dropped);
                repaint.request_repaint();
            })
        })();
        match started {
            Ok(()) => self.drag = Some(rx),
            Err(e) => {
                eprintln!("could not drag ShotCraft into the list: {e:#}");
                self.put_into_list();
            }
        }
    }
}

impl Docked {
    /// Above System Settings while the user is there or here, and below all other windows once the user has gone on to
    /// another app. The normal level would not do: a window that enters it comes to the front of all others.
    fn stay_with(&mut self, in_front: bool, ctx: &egui::Context) {
        let level = if in_front {
            self.behind_since = None;
            // Once, so that Return and screen readers reach the card. Without an icon in the Dock, Cmd+Tab does not. While
            // the user is in another app, the keyboard stays there. If System Settings was open already, the card is there
            // before System Settings takes the keyboard, so it waits for that.
            if !self.focused && !ctx.input(|i| i.focused) {
                self.focused = true;
                ctx.send_viewport_cmd(ViewportCommand::Focus);
            }
            WindowLevel::AlwaysOnTop
        } else if lasts(&mut self.behind_since, true, ctx) {
            WindowLevel::AlwaysOnBottom
        } else {
            return;
        };
        if self.level.replace(level) != Some(level) {
            ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
            ctx.request_repaint(); // Hidden windows run the command with the next frame.
        }
    }
}

/// Whether `now` has been true for a while. Wakes the window to look again.
fn lasts(since: &mut Option<Instant>, now: bool, ctx: &egui::Context) -> bool {
    if !now {
        *since = None;
        return false;
    }
    let left = A_WHILE.saturating_sub(since.get_or_insert_with(Instant::now).elapsed());
    if !left.is_zero() {
        ctx.request_repaint_after(left);
    }
    left.is_zero()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_window::Window;

    /// The card alone, without the window around it.
    struct Alone(PermissionCard);

    impl eframe::App for Alone {
        fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
            self.0.paint(ui, frame);
        }
    }

    #[test]
    fn screen_readers_hear_what_to_do_in_both_kinds_of_list() {
        let card = |listed| {
            Alone(PermissionCard {
                bundle: PathBuf::new(),
                icon: None,
                seen: Arc::default(),
                opened: Instant::now(),
                listed,
                locked: false,
                drag: None,
                closed: false,
                step: Step::Waiting,
            })
        };
        let Some(mut window) = Window::open(module_path!(), "screen_readers_hear_what_to_do_in_both_kinds_of_list", SIZE, || card(false)) else { return };
        let said = window.spoken();
        assert!(said.iter().any(|text| text.starts_with("Drag ShotCraft into the list.") && text.contains("press Return")), "{said:?}");
        assert!(said.iter().any(|text| text == "Put ShotCraft into the list without dragging"), "{said:?}");

        window.app = card(true);
        let said = window.spoken();
        assert!(said.iter().any(|text| text.starts_with("Turn on ShotCraft in the list.")), "{said:?}");
        assert!(!said.iter().any(|text| text.contains("drag") || text.contains("Drag")), "{said:?}");

        window.click(icon::X);
        assert!(window.app.0.closed);
    }

    const DISPLAY: Rect = Rect { min: pos2(0.0, 25.0), max: pos2(1440.0, 900.0) };

    fn window(x: f32, y: f32) -> Rect {
        Rect::from_min_size(pos2(x, y), vec2(715.0, 600.0))
    }

    #[test]
    fn the_card_docks_below_the_window_in_line_with_the_list() {
        let card = place(window(300.0, 100.0), &[DISPLAY]).unwrap();
        assert_eq!((card.min, card.size()), (pos2(300.0 + 715.0 - 416.0, 716.0), SIZE));
    }

    #[test]
    fn without_room_below_the_card_keeps_the_middle_of_the_list_free() {
        let settings = window(300.0, 250.0);
        let card = place(settings, &[DISPLAY]).unwrap();
        assert_eq!(card.bottom(), settings.bottom() - GAP);
        assert!(card.top() >= settings.center().y);

        let hanging_out = window(300.0, 330.0);
        let card = place(hanging_out, &[DISPLAY]).unwrap();
        assert_eq!(card.bottom(), DISPLAY.bottom() - GAP);
        assert!(card.top() >= hanging_out.center().y);

        let far_down = window(300.0, 700.0);
        assert_eq!(place(far_down, &[DISPLAY]).unwrap().bottom(), far_down.top() - GAP);
    }

    #[test]
    fn the_card_stays_on_the_display_at_its_edges() {
        for (x, y) in [(-600.0, 100.0), (1200.0, 100.0), (1300.0, 850.0), (-690.0, 25.0)] {
            let card = place(window(x, y), &[DISPLAY]).unwrap();
            assert!(DISPLAY.contains_rect(card), "{x},{y}: {card}");
        }
        let small = Rect::from_min_size(DISPLAY.min, vec2(300.0, 60.0));
        assert_eq!(place(window(0.0, 25.0), &[small]).unwrap().min, small.min);
    }

    #[test]
    fn the_card_goes_to_the_display_that_shows_most_of_the_window() {
        let second = Rect::from_min_size(pos2(-1920.0, -300.0), vec2(1920.0, 1080.0));
        for displays in [[DISPLAY, second], [second, DISPLAY]] {
            assert_eq!(place(window(-1500.0, -200.0), &displays).unwrap().min, pos2(-1201.0, 416.0));
            let across = place(window(-500.0, 100.0), &displays).unwrap();
            assert!(second.contains_rect(across), "{across}");
            assert!(DISPLAY.contains_rect(place(window(-200.0, 100.0), &displays).unwrap()));
        }
        assert_eq!(place(window(0.0, 0.0), &[]), None);
    }

    #[test]
    fn only_an_app_bundle_can_be_dragged() {
        let bundle = |exe: &str| bundle_of(Path::new(exe));
        assert_eq!(bundle("/Applications/ShotCraft.app/Contents/MacOS/ShotCraft"), Some("/Applications/ShotCraft.app".into()));
        assert_eq!(bundle("/Users/you/shotcraft/target/debug/shotcraft"), None);
        assert_eq!(bundle("/Contents/MacOS/shotcraft"), None);
        assert_eq!(bundle("shotcraft"), None);
    }
}
