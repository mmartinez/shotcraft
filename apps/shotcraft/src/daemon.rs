//! Background process: tray menu and global shortcuts. Each action runs as a child process
//! (`shotcraft <command>`), so a crashing capture never takes the tray down.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{TrayIcon, TrayIconBuilder};
use winit::application::ApplicationHandler;
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::WindowId;

use shotcraft_engine::config::{Settings, State, run_dir};
use shotcraft_engine::{autostart, capture, share};
use shotcraft_ui_egui::{mac_keys, platform, theme, welcome};

enum UserEvent {
    Hotkey(GlobalHotKeyEvent),
    Menu(MenuEvent),
}

struct Daemon {
    tray: Option<TrayIcon>,
    manager: Option<GlobalHotKeyManager>,
    registered: Vec<HotKey>,
    hotkey_cmds: HashMap<u32, &'static str>,
    /// The shortcuts that the system has refused, mostly because another app has them.
    refused: VecDeque<(&'static str, HotKey)>,
    settings_mtime: Option<SystemTime>,
    next_check: Instant,
    /// Whether this was the active app at the last look (macOS).
    active: bool,
    _lock: File,
}

pub(crate) const MENU: [Option<(&str, &str)>; 18] = [
    Some(("All-In-One", "all-in-one")),
    Some(("Capture Area", "capture-area")),
    Some(("Capture Previous Area", "capture-previous-area")),
    Some(("Capture Fullscreen", "capture-fullscreen")),
    Some(("Capture Window", "capture-window")),
    Some(("Self-Timer", "self-timer")),
    Some(("Scrolling Capture", "scrolling-capture")),
    Some(("Capture Text (OCR)", "capture-text")),
    None,
    Some(("Annotate Image…", "open-annotate")),
    Some(("Annotate from Clipboard", "open-from-clipboard")),
    Some(("Pin Image…", "pin")),
    None,
    Some(("Capture History", "open-history")),
    Some(("Restore Recently Closed", "restore-recently-closed")),
    None,
    Some(("Settings…", "open-settings")),
    Some(("Quit ShotCraft", "quit")),
];

pub fn run() -> anyhow::Result<()> {
    std::fs::create_dir_all(run_dir())?;
    let lock = File::options().create(true).truncate(false).write(true).open(run_dir().join("daemon.lock"))?;
    if lock.try_lock().is_err() {
        // The user has opened ShotCraft again, perhaps because nothing shows that it is running.
        return welcome::run();
    }
    welcome::tell([]); // What the last one has told does not count any more.
    #[allow(unused_mut)]
    let mut builder = EventLoop::<UserEvent>::with_user_event();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Accessory);
    }
    let event_loop = builder.build()?;
    let proxy = event_loop.create_proxy();
    GlobalHotKeyEvent::set_event_handler(Some(move |e| {
        let _ = proxy.send_event(UserEvent::Hotkey(e));
    }));
    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(Arc::new(move |e| {
        let _ = proxy.send_event(UserEvent::Menu(e));
    })));
    event_loop.run_app(&mut Daemon::new(lock))?;
    Ok(())
}

impl Daemon {
    fn new(lock: File) -> Self {
        Self {
            tray: None,
            manager: None,
            registered: Vec::new(),
            hotkey_cmds: HashMap::new(),
            refused: VecDeque::new(),
            settings_mtime: None,
            next_check: Instant::now(),
            active: true,
            _lock: lock,
        }
    }

    /// Rebuild the tray menu from the current shortcuts. Each item's accelerator is a snapshot:
    /// changing a binding in Settings must replace the menu, not just the global hotkeys.
    fn build_menu(settings: &Settings) -> Menu {
        let menu = Menu::new();
        let shortcuts: HashMap<&str, String> = settings.hotkeys.entries().into_iter().collect();
        for entry in MENU {
            let added = match entry {
                Some((label, cmd)) => {
                    let accel = shortcuts.get(cmd).and_then(|k| k.parse().ok());
                    let item = MenuItem::with_id(cmd, label, true, accel);
                    menu.append(&item)
                }
                None => menu.append(&PredefinedMenuItem::separator()),
            };
            if let Err(e) = added {
                eprintln!("tray menu: {e}");
            }
        }
        menu
    }

    fn init(&mut self) {
        self.settings_mtime = Settings::modified();
        let settings = Settings::load();
        let menu = Self::build_menu(&settings);
        let mut tray = TrayIconBuilder::new().with_menu(Box::new(menu)).with_tooltip("ShotCraft");
        if let Some(icon) = theme::app_icon(64).and_then(|(rgba, size)| tray_icon::Icon::from_rgba(rgba, size, size).ok()) {
            tray = tray.with_icon(icon);
        }
        match tray.build() {
            Ok(tray) => self.tray = Some(tray),
            Err(e) => eprintln!("tray icon unavailable ({e}); shortcuts still work"),
        }
        self.connect();
        self.apply_hotkeys(&settings);
        if let Err(e) = autostart::refresh() {
            eprintln!("could not update the login item: {e}");
        }
        if welcome::goes_on() || !State::load().welcomed || !capture::screen_access() {
            share::spawn(["welcome"]);
        }
    }

    /// Ask the system for global shortcuts, unless it has granted them already.
    fn connect(&mut self) {
        if self.manager.is_none() {
            match GlobalHotKeyManager::new() {
                Ok(m) => self.manager = Some(m),
                Err(e) => share::warn("Shortcuts are unavailable", &e.to_string()),
            }
        }
    }

    fn apply_hotkeys(&mut self, settings: &Settings) {
        let Some(manager) = &self.manager else { return self.tell(settings) };
        let _ = manager.unregister_all(&self.registered);
        self.registered.clear();
        self.hotkey_cmds.clear();
        self.refused.clear();
        let mut failed = Vec::new();
        for (cmd, key) in settings.hotkeys.entries() {
            if key.is_empty() {
                continue;
            }
            match HotKey::from_str(&key) {
                Ok(hk) => match manager.register(hk) {
                    Ok(()) => {
                        self.hotkey_cmds.insert(hk.id(), cmd);
                        self.registered.push(hk);
                    }
                    Err(e) => {
                        failed.push(format!("{key} ({e})"));
                        // The first command with a shortcut has it, so the next ones do not wait for it.
                        if !self.registered.contains(&hk) && !self.refused.iter().any(|(_, first)| *first == hk) {
                            self.refused.push_back((cmd, hk));
                        }
                    }
                },
                Err(e) => failed.push(format!("{key} ({e})")),
            }
        }
        if !failed.is_empty() {
            share::warn("Some shortcuts are unavailable", &failed.join(", "));
        }
        self.tell(settings);
    }

    /// Take the shortcuts that the other app has given up since.
    /// Ends with the first that is still refused, because each try takes 50 ms on X11.
    fn try_again(&mut self) {
        let Some(manager) = &self.manager else { return };
        while let Some((cmd, hk)) = self.refused.pop_front() {
            if manager.register(hk).is_err() {
                return self.refused.push_back((cmd, hk));
            }
            self.hotkey_cmds.insert(hk.id(), cmd);
            self.registered.push(hk);
            self.tell(&Settings::load());
        }
    }

    /// Tell the welcome window which shortcuts work.
    fn tell(&self, settings: &Settings) {
        let all = settings.hotkeys.entries();
        welcome::tell(all.iter().map(|(cmd, keys)| (*cmd, keys.as_str(), self.hotkey_cmds.values().any(|has| has == cmd))));
    }

    fn reload_if_changed(&mut self) {
        let mtime = Settings::modified();
        if mtime != self.settings_mtime {
            self.settings_mtime = mtime;
            let settings = Settings::load();
            self.connect();
            self.apply_hotkeys(&settings);
            let menu = Self::build_menu(&settings);
            if let Some(tray) = &self.tray {
                tray.set_menu(Some(Box::new(menu)));
            }
        }
    }
}

impl ApplicationHandler<UserEvent> for Daemon {
    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) {
        // macOS requires the tray to be created once the loop is running.
        if cause == StartCause::Init {
            self.init();
        }
    }

    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}

    fn window_event(&mut self, _event_loop: &ActiveEventLoop, _id: WindowId, _event: WindowEvent) {}

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Hotkey(e) if e.state == HotKeyState::Pressed => {
                if let Some(cmd) = self.hotkey_cmds.get(&e.id) {
                    share::spawn([cmd]);
                }
            }
            UserEvent::Hotkey(_) => {}
            UserEvent::Menu(e) => match e.id.as_ref() {
                "quit" => {
                    welcome::close();
                    event_loop.exit();
                }
                cmd if MENU.iter().flatten().any(|&(_, c)| c == cmd) => share::spawn([cmd]),
                _ => {}
            },
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // macOS starts no second ShotCraft when the user opens it again, but makes this one the active app. Nothing
        // else does: the daemon has no window that macOS could go back to, and the menu of its icon leaves the app in
        // use active.
        let was_active = std::mem::replace(&mut self.active, platform::is_active());
        if self.active && !was_active {
            platform::step_back(); // Or macOS would have nothing to activate the next time.
            share::spawn(["welcome"]);
        }
        if Instant::now() >= self.next_check {
            mac_keys::poll();
            self.reload_if_changed();
            self.try_again();
            // Somebody who has just turned the shortcuts of macOS or of another app off is waiting for the keys.
            let waiting = mac_keys::wanted() || !self.refused.is_empty();
            self.next_check = Instant::now() + Duration::from_millis(if waiting { 500 } else { 2000 });
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_check));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_learns_that_no_shortcut_can_work() {
        // The answer goes into the home of the process, so this runs itself again with another one.
        const CHILD: &str = "SHOTCRAFT_TEST_DAEMON";
        if std::env::var_os(CHILD).is_none() {
            let home = std::env::temp_dir().join(format!("shotcraft-daemon-{}", std::process::id()));
            let mut again = std::process::Command::new(std::env::current_exe().unwrap());
            again.args(["--exact", "daemon::tests::the_window_learns_that_no_shortcut_can_work"]);
            let out = again.env("SHOTCRAFT_HOME", &home).env(CHILD, "1").output().unwrap();
            std::fs::remove_dir_all(&home).ok();
            let report = String::from_utf8_lossy(&out.stdout);
            return assert!(out.status.success() && report.contains("1 passed"), "{report}");
        }
        std::fs::create_dir_all(run_dir()).unwrap();
        let settings = Settings::default();
        let keys = &settings.hotkeys.capture_area;
        welcome::tell([]);
        assert_eq!(welcome::registered("capture-area", keys), None);
        // The system has refused the hotkey manager.
        Daemon::new(File::create(run_dir().join("daemon.lock")).unwrap()).apply_hotkeys(&settings);
        assert_eq!(welcome::registered("capture-area", keys), Some(false));
    }
}
