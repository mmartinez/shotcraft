//! A window without a screen, for tests. A test finds things by their text and clicks there.

use egui::{Event, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton, Pos2, TouchPhase, Vec2};
use shotcraft_engine::config::run_dir;

use crate::theme;

pub struct Window<A> {
    pub app: A,
    ctx: egui::Context,
    size: Vec2,
}

impl<A: eframe::App> Window<A> {
    /// A window that saves needs a home of its own, and the home is the same for a whole process. So the test runs
    /// itself again in another one, and gets `None` in the first. `module` is the `module_path!()` of the test.
    pub fn open(module: &str, test: &str, size: Vec2, app: impl FnOnce() -> A) -> Option<Self> {
        const CHILD: &str = "SHOTCRAFT_TEST_WINDOW";
        if std::env::var_os(CHILD).is_none() {
            let home = std::env::temp_dir().join(format!("shotcraft-{test}-{}", std::process::id()));
            let (_, module) = module.split_once("::").unwrap();
            let mut again = std::process::Command::new(std::env::current_exe().unwrap());
            again.args(["--exact", &format!("{module}::{test}")]).env("SHOTCRAFT_HOME", &home).env(CHILD, "1");
            again.env_remove("XDG_SESSION_TYPE"); // The windows differ in a Wayland session.
            if cfg!(unix) {
                // The programs of the test, not those of the user.
                again.env("PATH", format!("{}/.local/bin:/usr/bin:/bin", home.display())).env("SHELL", home.join("no shell"));
            }
            let out = again.output().unwrap();
            std::fs::remove_dir_all(&home).ok();
            let report = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && report.contains("1 passed"), "{report}");
            return None;
        }
        std::fs::create_dir_all(run_dir()).unwrap();
        let ctx = egui::Context::default();
        theme::setup(&ctx);
        ctx.all_styles_mut(|style| style.animation_time = 0.0); // A page that fades in shows nothing in its first frame.
        ctx.enable_accesskit();
        Some(Self { app: app(), ctx, size })
    }

    fn run(&mut self, events: &[Event]) -> egui::FullOutput {
        let screen = egui::Rect::from_min_size(Pos2::ZERO, self.size);
        let input = egui::RawInput { screen_rect: Some(screen), events: events.to_vec(), ..Default::default() };
        let mut out = self.ctx.run_ui(input, |ui| self.app.ui(ui, &mut eframe::Frame::_new_kittest()));
        out.textures_delta.clear();
        out
    }

    /// One frame. Returns the texts it shows and where they are.
    pub fn frame(&mut self, events: &[Event]) -> Vec<(String, egui::Rect)> {
        let text = |shape| if let egui::Shape::Text(text) = shape { Some(text) } else { None };
        let shapes = self.run(events).shapes.into_iter();
        shapes.filter_map(|s| text(s.shape)).map(|t| (t.galley.text().to_owned(), t.visual_bounding_rect())).collect()
    }

    /// What a screen reader finds in the window: the names of controls, and texts.
    pub fn spoken(&mut self) -> Vec<String> {
        let nodes = self.run(&[]).platform_output.accesskit_update.unwrap().nodes;
        nodes.iter().filter_map(|(_, node)| node.label().or(node.value()).map(str::to_owned)).collect()
    }

    pub fn find(&mut self, text: &str) -> Option<Pos2> {
        self.frame(&[]).into_iter().find_map(|(shown, at)| (shown == text).then_some(at.center()))
    }

    pub fn shows(&mut self, text: &str) -> bool {
        self.find(text).is_some()
    }

    /// Presses the mouse button on a text. Returns the event that releases it.
    pub fn mouse_down(&mut self, text: &str) -> Event {
        let pos = self.find(text).unwrap_or_else(|| panic!("{text} is not there"));
        let mouse = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        self.frame(&[mouse(true)]);
        mouse(false)
    }

    /// Scrolls with the mouse in the middle of the window, until it has come to rest.
    pub fn scroll_down(&mut self, points: f32) {
        let (unit, phase, source) = (MouseWheelUnit::Point, TouchPhase::Move, MouseWheelSource::Unknown);
        let wheel = Event::MouseWheel { unit, delta: egui::vec2(0.0, -points), phase, source, modifiers: Modifiers::NONE };
        self.frame(&[Event::PointerMoved((self.size / 2.0).to_pos2()), wheel]);
        for _ in 0..60 {
            self.frame(&[]);
        }
    }

    pub fn click(&mut self, text: &str) {
        let up = self.mouse_down(text);
        self.frame(&[up]);
    }
}
