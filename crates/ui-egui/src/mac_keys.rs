//! Shift+Cmd+3, 4 and 5, the screenshot keys people know from the Mac. macOS answers them itself until the user
//! turns its own screenshot shortcuts off, so ShotCraft waits for that before it takes them.

use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use global_hotkey::hotkey::HotKey;

use shotcraft_engine::config::{Hotkeys, Settings, run_dir};
use shotcraft_engine::share;

use crate::platform::{self, SystemShortcut};
use crate::settings_view::{Rows, done};

pub(crate) struct Key {
    pub(crate) binding: &'static str,
    /// What macOS and ShotCraft capture with it. For 5, ShotCraft opens All-In-One.
    pub(crate) what: &'static str,
    cmd: &'static str,
    /// The number of macOS's own shortcut for it, and the key code of 3, 4 or 5.
    macos: i64,
    code: i64,
}

pub(crate) const KEYS: [Key; 3] = [
    Key { binding: "Shift+Super+Digit3", what: "Whole screen", cmd: "capture-fullscreen", macos: 28, code: 20 },
    Key { binding: "Shift+Super+Digit4", what: "Area", cmd: "capture-area", macos: 30, code: 21 },
    Key { binding: "Shift+Super+Digit5", what: "All modes", cmd: "all-in-one", macos: 184, code: 23 },
];

/// The numbers of the shortcuts under Screenshots in the macOS settings.
const SCREENSHOTS: [i64; 5] = [28, 29, 30, 31, 184];
const SHIFT_CMD: i64 = 0x12_0000;
/// The flags of Shift, Control, Option and Command.
const MODIFIERS: i64 = 0x1e_0000;

const TURN_OFF: &str = "In Keyboard Shortcuts, click Screenshots and turn off the ones with Shift+Cmd+3, 4 and 5.";
const TURN_OFF_AND_WAIT: &str = "In Keyboard Shortcuts, click Screenshots and turn off the ones with Shift+Cmd+3, 4 and 5. ShotCraft then takes them over.";
pub(crate) const TURN_OFF_OTHER: &str =
    "Another shortcut in Keyboard Shortcuts uses these keys, not one of those for screenshots. Turn it off or give it other keys.";

/// A click on the button leaves this file, which stays until ShotCraft has the keys. All windows and the tray daemon
/// look for it, because the window with the button may be closed by then.
fn wanted_file() -> PathBuf {
    run_dir().join("mac-keys")
}

/// Whether the user has clicked the button within the last day. Whoever has not turned macOS's shortcuts off by then has
/// given up, and does not expect ShotCraft to change its own weeks later.
pub fn wanted() -> bool {
    let clicked = std::fs::metadata(wanted_file()).and_then(|file| file.modified());
    clicked.is_ok_and(|at| at.elapsed().is_ok_and(|age| age < Duration::from_hours(24)))
}

/// The user wants the keys. `poll` takes them over once macOS has let go of them; whether that is under way.
pub(crate) fn want(ctx: &egui::Context) -> bool {
    ctx.request_repaint();
    let saved = std::fs::create_dir_all(run_dir()).and_then(|()| std::fs::write(wanted_file(), ""));
    if let Err(e) = &saved {
        share::warn("Could not save the shortcuts", &e.to_string());
    }
    saved.is_ok()
}

/// The user has changed a shortcut meanwhile, so ShotCraft must not replace any.
pub(crate) fn forget() {
    let _ = std::fs::remove_file(wanted_file());
}

/// The keys that macOS itself answers, each with the number of the shortcut that does. macOS stores only shortcuts
/// that were changed at some point; the others are on, with their default keys.
fn taken(changed: &[SystemShortcut]) -> Vec<(&'static Key, i64)> {
    let answers = |shortcut: &SystemShortcut, key: &Key| {
        let default = (shortcut.id == key.macos).then_some((key.code, SHIFT_CMD));
        shortcut.enabled && shortcut.keys.or(default).is_some_and(|(code, flags)| code == key.code && flags & MODIFIERS == SHIFT_CMD)
    };
    let by = |key: &Key| {
        let unchanged = changed.iter().all(|s| s.id != key.macos);
        if unchanged { Some(key.macos) } else { changed.iter().find(|s| answers(s, key)).map(|s| s.id) }
    };
    KEYS.iter().filter_map(|key| Some((key, by(key)?))).collect()
}

/// Whether two stored shortcuts are the same keys, however they are written.
fn same(a: &str, b: &str) -> bool {
    matches!((HotKey::from_str(a), HotKey::from_str(b)), (Ok(a), Ok(b)) if a == b)
}

/// What macOS does with a key.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MacUse {
    Nothing,
    /// One of the shortcuts under Screenshots in the macOS settings.
    Screenshots,
    Other,
}

/// macOS answers keys that ShotCraft uses or waits for.
pub(crate) struct Blocked {
    pub(crate) keys: Vec<(&'static Key, MacUse)>,
    /// ShotCraft takes the keys over once they are free. If not, it uses them already.
    pub(crate) waiting: bool,
}

impl Blocked {
    /// Whether a shortcut under Screenshots is in the way. If not, it is another one.
    pub(crate) fn by_screenshots(&self) -> bool {
        self.keys.iter().any(|(_, used)| *used == MacUse::Screenshots)
    }

    /// Whether macOS answers these keys.
    pub(crate) fn has(&self, keys: &str) -> bool {
        self.keys.iter().any(|(key, used)| *used != MacUse::Nothing && same(key.binding, keys))
    }
}

pub(crate) fn blocked(hotkeys: &Hotkeys) -> Option<Blocked> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let (set, taken) = (hotkeys.entries(), taken(&platform::changed_system_shortcuts()));
    let waiting = !taken.is_empty() && wanted();
    let used = |key: &Key| match taken.iter().find(|(other, _)| other.macos == key.macos) {
        None => MacUse::Nothing,
        Some((_, by)) if SCREENSHOTS.contains(by) => MacUse::Screenshots,
        Some(_) => MacUse::Other,
    };
    let ours = |key: &&Key| waiting || set.iter().any(|(_, keys)| same(keys, key.binding));
    let keys: Vec<_> = KEYS.iter().filter(ours).map(|key| (key, used(key))).collect();
    keys.iter().any(|(_, used)| *used != MacUse::Nothing).then_some(Blocked { keys, waiting })
}

fn in_use(hotkeys: &Hotkeys) -> bool {
    let set = hotkeys.entries();
    KEYS.iter().all(|key| set.iter().any(|(cmd, keys)| *cmd == key.cmd && same(keys, key.binding)))
}

fn take_over(hotkeys: &mut Hotkeys) {
    for (_, cmd, keys) in hotkeys.entries_mut() {
        if let Some(key) = KEYS.iter().find(|key| key.cmd == cmd) {
            *keys = key.binding.to_owned();
        } else if KEYS.iter().any(|key| same(keys, key.binding)) {
            // Only one command can have a key.
            keys.clear();
        }
    }
}

pub(crate) fn open_settings() {
    if !platform::open_keyboard_shortcuts_settings() {
        share::warn("Could not open the keyboard settings", "Open System Settings yourself, then Keyboard and Keyboard Shortcuts.");
    }
}

/// Takes the keys over once the user, who wants them, has turned macOS's shortcuts off. For the tray daemon every few
/// seconds, and for every frame of a window with a `row`: one a second, but none while the window is covered.
pub fn poll() {
    if cfg!(target_os = "macos")
        && wanted()
        && taken(&platform::changed_system_shortcuts()).is_empty()
        // Only one process can remove the file, and only that one saves.
        && std::fs::remove_file(wanted_file()).is_ok()
        && let Err(e) = Settings::update(|s| take_over(&mut s.hotkeys))
    {
        share::warn("Could not save the shortcuts", &e.to_string());
    }
}

/// The offer to use the keys, for Settings. Returns what the user has to do while macOS is in the way.
pub(crate) fn row(rows: &mut Rows<'_>, hotkeys: &Hotkeys) -> Option<&'static str> {
    let blocked = blocked(hotkeys);
    let help = if blocked.is_some() { "macOS still uses them" } else { "The keys you know from the Mac" };
    rows.row("Shift+Cmd+3, 4 and 5", Some(help), |ui| {
        if blocked.is_some() {
            // The other button can take this place during a click. With an id of its own, it does not get that click.
            ui.skip_ahead_auto_ids(1);
            if ui.button("Open Keyboard Settings").clicked() {
                open_settings();
            }
        } else if in_use(hotkeys) {
            done(ui, "In use");
        } else if ui.button("Use These Keys").clicked() && want(ui.ctx()) && !taken(&platform::changed_system_shortcuts()).is_empty() {
            open_settings();
        }
    });
    blocked.map(|blocked| match (blocked.by_screenshots(), blocked.waiting) {
        (false, _) => TURN_OFF_OTHER,
        (true, true) => TURN_OFF_AND_WAIT,
        (true, false) => TURN_OFF,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn off(id: i64) -> SystemShortcut {
        SystemShortcut { id, enabled: false, keys: None }
    }

    fn on(id: i64, code: i64, flags: i64) -> SystemShortcut {
        SystemShortcut { id, enabled: true, keys: Some((code, flags)) }
    }

    /// Which of 3, 4 and 5 macOS answers, and with which of its shortcuts.
    fn taken_by(changed: &[SystemShortcut]) -> Vec<(char, i64)> {
        taken(changed).into_iter().map(|(key, by)| (key.binding.chars().last().unwrap(), by)).collect()
    }

    #[test]
    fn macos_has_a_key_until_its_shortcut_is_off() {
        assert_eq!(taken_by(&[]), [('3', 28), ('4', 30), ('5', 184)], "never changed");
        assert_eq!(taken_by(&[off(28), off(30)]), [('5', 184)]);
        assert_eq!(taken_by(&[off(28), off(30), SystemShortcut { enabled: true, ..off(184) }]), [('5', 184)], "on again");
        assert_eq!(taken_by(&[off(28), off(30), off(184)]), []);
    }

    #[test]
    fn a_moved_shortcut_counts_with_its_new_keys() {
        let with = |other| taken_by(&[off(28), off(30), off(184), other]);
        assert_eq!(with(on(31, 21, SHIFT_CMD)), [('4', 31)], "copying an area moved to Shift+Cmd+4");
        assert_eq!(with(on(31, 21, SHIFT_CMD | 0x4_0000)), [], "Control+Shift+Cmd+4 is another shortcut");
        assert_eq!(taken_by(&[off(28), off(30), on(184, 22, SHIFT_CMD)]), [], "5 moved to Shift+Cmd+6");
    }

    #[test]
    fn taking_the_keys_over_leaves_the_other_shortcuts_alone() {
        let before = Hotkeys { capture_window: "Super+Shift+Digit4".into(), ..Default::default() };
        let mut hotkeys = before.clone();
        assert!(!in_use(&hotkeys));
        take_over(&mut hotkeys);
        assert!(in_use(&hotkeys));
        let expected = Hotkeys {
            capture_fullscreen: "Shift+Super+Digit3".into(),
            capture_area: "Shift+Super+Digit4".into(),
            all_in_one: "Shift+Super+Digit5".into(),
            // It had one of the keys, and only one command can.
            capture_window: String::new(),
            ..before
        };
        assert_eq!(hotkeys, expected);
    }
}
