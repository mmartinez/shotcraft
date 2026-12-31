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

struct Key {
    binding: &'static str,
    /// What ShotCraft does with it: the same as macOS, except that 5 opens All-In-One.
    cmd: &'static str,
    /// The number of macOS's own shortcut for it, and the key code of 3, 4 or 5.
    macos: i64,
    code: i64,
}

const KEYS: [Key; 3] = [
    Key { binding: "Shift+Super+Digit3", cmd: "capture-fullscreen", macos: 28, code: 20 },
    Key { binding: "Shift+Super+Digit4", cmd: "capture-area", macos: 30, code: 21 },
    Key { binding: "Shift+Super+Digit5", cmd: "all-in-one", macos: 184, code: 23 },
];

/// The numbers of the shortcuts under Screenshots in the macOS settings.
const SCREENSHOTS: [i64; 5] = [28, 29, 30, 31, 184];
const SHIFT_CMD: i64 = 0x12_0000;
/// The flags of Shift, Control, Option and Command.
const MODIFIERS: i64 = 0x1e_0000;

const TURN_OFF: &str = "In Keyboard Shortcuts, click Screenshots and turn off the ones with Shift+Cmd+3, 4 and 5.";
const TURN_OFF_AND_WAIT: &str = "In Keyboard Shortcuts, click Screenshots and turn off the ones with Shift+Cmd+3, 4 and 5. ShotCraft then takes them over.";
const TURN_OFF_OTHER: &str = "Another shortcut in Keyboard Shortcuts uses these keys, not one of those for screenshots. Turn it off or give it other keys.";

/// A click on the button leaves this file, which stays until ShotCraft has the keys. All windows and the tray daemon
/// look for it, because the window with the button may be closed by then.
fn wanted_file() -> PathBuf {
    run_dir().join("mac-keys")
}

/// Whether the user has clicked the button within the last day. Whoever has not turned macOS's shortcuts off by then has
/// given up, and does not expect ShotCraft to change its own weeks later.
pub(crate) fn wanted() -> bool {
    let clicked = std::fs::metadata(wanted_file()).and_then(|file| file.modified());
    clicked.is_ok_and(|at| at.elapsed().is_ok_and(|age| age < Duration::from_hours(24)))
}

fn want() -> std::io::Result<()> {
    std::fs::create_dir_all(run_dir())?;
    std::fs::write(wanted_file(), "")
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

fn open_settings() {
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

/// The offer to use the keys, for the welcome window and Settings. Returns what the user has to do while macOS is
/// in the way.
pub(crate) fn row(rows: &mut Rows<'_>, hotkeys: &Hotkeys) -> Option<&'static str> {
    let taken = taken(&platform::changed_system_shortcuts());
    let clash = hotkeys.entries().iter().any(|(_, keys)| taken.iter().any(|(key, _)| same(keys, key.binding)));
    let waiting = !taken.is_empty() && wanted();
    let blocked = clash || waiting;
    let help = if blocked { "macOS still uses them" } else { "The keys you know from the Mac" };
    rows.row("Shift+Cmd+3, 4 and 5", Some(help), |ui| {
        if blocked {
            // The other button can take this place during a click. With an id of its own, it does not get that click.
            ui.skip_ahead_auto_ids(1);
            if ui.button("Open Keyboard Settings").clicked() {
                open_settings();
            }
        } else if in_use(hotkeys) {
            done(ui, "In use");
        } else if ui.button("Use These Keys").clicked() {
            ui.ctx().request_repaint();
            if let Err(e) = want() {
                share::warn("Could not save the shortcuts", &e.to_string());
            } else if !taken.is_empty() {
                open_settings();
            }
        }
    });
    let elsewhere = taken.iter().all(|(_, by)| !SCREENSHOTS.contains(by));
    blocked.then_some(match (elsewhere, waiting) {
        (true, _) => TURN_OFF_OTHER,
        (false, true) => TURN_OFF_AND_WAIT,
        (false, false) => TURN_OFF,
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
