//! Shift+Cmd+3, 4 and 5, the screenshot keys people know from the Mac. macOS answers them itself until the user
//! turns its own screenshot shortcuts off, so ShotCraft waits for that before it takes them.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use shotcraft_engine::config::{Hotkeys, Settings};
use shotcraft_engine::share;

use crate::platform::{self, SystemShortcut};
use crate::settings_view::{Rows, done};

/// ShotCraft's commands for the keys: what macOS does with them, except that 5 opens All-In-One.
const KEYS: [(&str, &str); 3] = [("capture-fullscreen", "Shift+Super+Digit3"), ("capture-area", "Shift+Super+Digit4"), ("all-in-one", "Shift+Super+Digit5")];

/// macOS's own shortcuts for the keys: their numbers, and the key codes of 3, 4 and 5.
const MACOS: [(i64, i64); 3] = [(28, 20), (30, 21), (184, 23)];
const SHIFT_CMD: i64 = 0x12_0000;
/// The flags of Shift, Control, Option and Command.
const MODIFIERS: i64 = 0x1e_0000;

/// The user wants the keys but has not turned macOS's shortcuts off yet. Every process shows one window.
static WAITING: AtomicBool = AtomicBool::new(false);

const TURN_OFF: &str = "In Keyboard Shortcuts, click Screenshots and turn off the ones with Shift+Cmd+3, 4 and 5. ShotCraft then takes them over.";

fn free() -> bool {
    !taken(&platform::changed_system_shortcuts())
}

/// Whether macOS itself answers one of the keys. It stores only shortcuts that were changed at some point; the
/// others are on, with their default keys.
fn taken(changed: &[SystemShortcut]) -> bool {
    MACOS.iter().any(|(id, _)| changed.iter().all(|s| s.id != *id))
        || changed.iter().filter(|s| s.enabled).any(|s| {
            let default = MACOS.iter().find(|(id, _)| *id == s.id).map(|(_, key)| (*key, SHIFT_CMD));
            s.keys.or(default).is_some_and(|(key, flags)| flags & MODIFIERS == SHIFT_CMD && MACOS.iter().any(|m| m.1 == key))
        })
}

fn in_use(hotkeys: &Hotkeys) -> bool {
    let set = hotkeys.entries();
    KEYS.iter().all(|(cmd, keys)| set.iter().any(|(c, k)| c == cmd && k == keys))
}

fn take_over(hotkeys: &mut Hotkeys) {
    for (_, cmd, keys) in hotkeys.entries_mut() {
        if let Some((_, new)) = KEYS.iter().find(|k| k.0 == cmd) {
            *keys = (*new).to_owned();
        }
    }
}

fn open_settings() {
    if !platform::open_keyboard_shortcuts_settings() {
        share::warn("Could not open the keyboard settings", "Open System Settings yourself, then Keyboard and Keyboard Shortcuts.");
    }
}

/// Takes the keys over once the user, who wants them, has turned macOS's shortcuts off. For every frame of a window
/// with a `row`, also while it shows another page.
pub(crate) fn poll(ctx: &egui::Context, hotkeys: &mut Hotkeys) {
    if !WAITING.load(Ordering::Relaxed) {
        return;
    }
    if free() {
        take_over(hotkeys);
        WAITING.store(false, Ordering::Relaxed);
    } else {
        ctx.request_repaint_after(Duration::from_secs(1));
    }
}

/// The offer to use the keys, for the welcome window and Settings. Returns what the user has to do while macOS is
/// in the way.
pub(crate) fn row(rows: &mut Rows<'_>, hotkeys: &Hotkeys) -> Option<&'static str> {
    let free = free();
    let ours = in_use(hotkeys);
    let blocked = !free && (ours || WAITING.load(Ordering::Relaxed));
    let help = if blocked { "macOS still uses them" } else { "The keys you know from the Mac" };
    rows.row("Shift+Cmd+3, 4 and 5", Some(help), |ui| {
        if blocked {
            if ui.button("Open Keyboard Settings").clicked() {
                open_settings();
            }
        } else if ours {
            done(ui, "In use");
        } else if ui.button("Use These Keys").clicked() {
            WAITING.store(true, Ordering::Relaxed);
            ui.ctx().request_repaint();
            if !free {
                open_settings();
            }
        }
    });
    blocked.then_some(TURN_OFF)
}

/// Once the window is closed: if the user has yet to turn macOS's shortcuts off, wait for that for ten minutes.
/// Without this, the keys would do nothing at all afterwards.
pub(crate) fn finish() -> shotcraft_engine::Result<()> {
    for _ in 0..600 {
        if !WAITING.load(Ordering::Relaxed) {
            break;
        }
        if free() {
            Settings::update(|s| take_over(&mut s.hotkeys))?;
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use global_hotkey::hotkey::HotKey;

    use super::*;

    fn off(id: i64) -> SystemShortcut {
        SystemShortcut { id, enabled: false, keys: None }
    }

    #[test]
    fn macos_has_the_keys_until_all_three_are_off() {
        assert!(taken(&[]), "never changed");
        assert!(taken(&[off(28), off(30)]), "5 was never changed");
        assert!(taken(&[off(28), off(30), SystemShortcut { enabled: true, ..off(184) }]), "5 is on again");
        assert!(!taken(&[off(28), off(30), off(184)]));
    }

    #[test]
    fn a_moved_shortcut_counts_with_its_new_keys() {
        let moved = |id, keys| SystemShortcut { id, enabled: true, keys: Some(keys) };
        assert!(!taken(&[off(28), off(30), moved(184, (22, SHIFT_CMD))]), "5 moved to Shift+Cmd+6");
        assert!(!taken(&[off(28), off(30), off(184), moved(31, (21, 0x16_0000))]), "Control+Shift+Cmd+4 is another shortcut");
        assert!(taken(&[off(28), off(30), off(184), moved(31, (21, SHIFT_CMD))]), "copying an area moved to Shift+Cmd+4");
    }

    #[test]
    fn taking_the_keys_over_changes_only_those_three() {
        let before = Hotkeys::default();
        let mut hotkeys = before.clone();
        assert!(!in_use(&hotkeys));
        take_over(&mut hotkeys);
        assert!(in_use(&hotkeys));
        for ((cmd, old), (_, new)) in before.entries().into_iter().zip(hotkeys.entries()) {
            match KEYS.iter().find(|k| k.0 == cmd) {
                Some((_, keys)) => assert!(new == *keys && HotKey::from_str(&new).is_ok(), "{cmd}: {new}"),
                None => assert_eq!(new, old, "{cmd}"),
            }
        }
    }
}
