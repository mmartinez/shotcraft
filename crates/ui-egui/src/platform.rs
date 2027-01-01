//! Small per-OS shims winit/egui do not cover.

/// Lift every window of this process above the menu bar and Dock (macOS). The capture
/// overlay must cover the whole display; winit's "always on top" level stays below them.
#[cfg(target_os = "macos")]
pub fn raise_all_windows() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;
    // NSScreenSaverWindowLevel
    const LEVEL: isize = 1000;
    let Some(mtm) = MainThreadMarker::new() else { return };
    for window in NSApplication::sharedApplication(mtm).windows().iter() {
        window.setLevel(LEVEL);
    }
}

#[cfg(not(target_os = "macos"))]
pub fn raise_all_windows() {}

/// For a process that goes on after its last window has closed (macOS). The window fades out, and is gone only once the
/// process has handled events for that long.
#[cfg(target_os = "macos")]
pub fn let_windows_go() {
    use objc2_foundation::{NSDate, NSRunLoop};
    NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.5));
}

#[cfg(not(target_os = "macos"))]
pub fn let_windows_go() {}

/// Whether this process is the active app (macOS).
#[cfg(target_os = "macos")]
pub fn is_active() -> bool {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;
    MainThreadMarker::new().is_some_and(|mtm| NSApplication::sharedApplication(mtm).isActive())
}

#[cfg(not(target_os = "macos"))]
pub fn is_active() -> bool {
    false
}

/// Stop being the active app (macOS).
#[cfg(target_os = "macos")]
pub fn step_back() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;
    if let Some(mtm) = MainThreadMarker::new() {
        NSApplication::sharedApplication(mtm).deactivate();
    }
}

#[cfg(not(target_os = "macos"))]
pub fn step_back() {}

/// Bring a new window in front of the other apps' (macOS). The tray daemon and the other modes start every
/// window, not the user, so macOS leaves it behind the app in use, where a full-screen window hides it.
#[cfg(target_os = "macos")]
pub fn open_in_front(ctx: &egui::Context) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;
    ctx.on_end_pass(
        "open in front",
        std::sync::Arc::new(|ui| {
            // eframe shows the window once its first frame is painted.
            if ui.ctx().cumulative_pass_nr() >= 4 {
                return;
            }
            ui.ctx().request_repaint();
            let Some(mtm) = MainThreadMarker::new() else { return };
            for window in NSApplication::sharedApplication(mtm).windows().iter().filter(|w| w.isVisible()) {
                window.orderFrontRegardless();
            }
        }),
    );
}

#[cfg(not(target_os = "macos"))]
pub fn open_in_front(_ctx: &egui::Context) {}

/// Open the page of the macOS settings where the user turns on Screen Recording; whether that worked.
pub fn open_screen_recording_settings() -> bool {
    open_system_settings("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
}

/// Open the list of the shortcuts macOS uses itself, where the user turns off those for screenshots; whether that worked.
#[cfg(not(test))]
pub fn open_keyboard_shortcuts_settings() -> bool {
    open_system_settings("x-apple.systempreferences:com.apple.preference.keyboard?Shortcuts")
}

fn open_system_settings(page: &str) -> bool {
    cfg!(target_os = "macos") && std::process::Command::new("open").arg(page).status().is_ok_and(|s| s.success())
}

/// One of the shortcuts macOS uses itself, as the user has set it.
pub struct SystemShortcut {
    pub id: i64,
    pub enabled: bool,
    /// Key code and modifier flags, where macOS stored them.
    pub keys: Option<(i64, i64)>,
}

/// The system shortcuts that were changed at some point, as they are now; macOS does not store the others.
#[cfg(all(target_os = "macos", not(test)))]
pub fn changed_system_shortcuts() -> Vec<SystemShortcut> {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSUserDefaults, ns_string};

    fn dictionary(value: Retained<AnyObject>) -> Option<Retained<NSDictionary>> {
        value.downcast().ok()
    }
    // Scripts that change the shortcuts with `defaults write` often store numbers as text.
    fn number(value: &AnyObject) -> Option<i64> {
        match value.downcast_ref::<NSNumber>() {
            Some(number) => Some(number.as_i64()),
            None => value.downcast_ref::<NSString>()?.to_string().trim().parse().ok(),
        }
    }
    fn keys(shortcut: &NSDictionary) -> Option<(i64, i64)> {
        let value = dictionary(shortcut.objectForKey(ns_string!("value"))?)?;
        let parameters = value.objectForKey(ns_string!("parameters"))?.downcast::<NSArray>().ok()?.to_vec();
        Some((number(parameters.get(1)?)?, number(parameters.get(2)?)?))
    }

    let all = NSUserDefaults::standardUserDefaults()
        .persistentDomainForName(ns_string!("com.apple.symbolichotkeys"))
        .and_then(|domain| domain.objectForKey(ns_string!("AppleSymbolicHotKeys")))
        .and_then(dictionary);
    let Some(all) = all else { return Vec::new() };
    let (ids, shortcuts) = all.to_vecs();
    let shortcut = |(id, shortcut): (Retained<AnyObject>, Retained<AnyObject>)| {
        let shortcut = dictionary(shortcut)?;
        let enabled = shortcut.objectForKey(ns_string!("enabled")).and_then(|on| number(&on)) != Some(0);
        Some(SystemShortcut { id: number(&id)?, enabled, keys: keys(&shortcut) })
    };
    ids.into_iter().zip(shortcuts).filter_map(shortcut).collect()
}

#[cfg(not(any(target_os = "macos", test)))]
pub fn changed_system_shortcuts() -> Vec<SystemShortcut> {
    Vec::new()
}

/// The folder for the Mac's own screenshots, if the user has chosen one.
#[cfg(all(target_os = "macos", not(test)))]
pub fn screenshot_folder() -> Option<std::path::PathBuf> {
    use objc2_foundation::{NSString, NSUserDefaults, ns_string};

    let settings = NSUserDefaults::standardUserDefaults().persistentDomainForName(ns_string!("com.apple.screencapture"))?;
    let folder = settings.objectForKey(ns_string!("location"))?.downcast::<NSString>().ok()?;
    let folder = std::path::PathBuf::from(folder.stringByExpandingTildeInPath().to_string());
    folder.is_dir().then_some(folder)
}

#[cfg(not(all(target_os = "macos", not(test))))]
pub fn screenshot_folder() -> Option<std::path::PathBuf> {
    None
}

/// Wait until the window that has just closed is gone from the screen, or it ends up in the next capture.
#[cfg(target_os = "macos")]
pub fn let_window_go() {
    use objc2_foundation::{NSDate, NSRunLoop};
    // macOS fades it out within 0.3 s, but only while the app handles its events. Without them it stays halfway.
    NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.5));
}

#[cfg(not(target_os = "macos"))]
pub fn let_window_go() {
    std::thread::sleep(std::time::Duration::from_millis(250));
}

/// Whether the user has asked the system for less movement.
#[cfg(target_os = "macos")]
pub fn reduce_motion() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

#[cfg(windows)]
pub fn reduce_motion() -> bool {
    // "Animation effects" in the accessibility settings is the 34th of these flags (SPI_GETCLIENTAREAANIMATION).
    let flags = windows_registry::CURRENT_USER.open(r"Control Panel\Desktop").and_then(|key| key.get_value("UserPreferencesMask"));
    flags.is_ok_and(|flags| flags.get(4).is_some_and(|flags| flags & 0b10 == 0))
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn reduce_motion() -> bool {
    false
}

/// Keep the windows out of the Dock (macOS), like the tray daemon. The app bundle says the same in its
/// Info.plist, but a bare binary has none.
#[cfg(target_os = "macos")]
pub fn menu_bar_only() -> Option<eframe::EventLoopBuilderHook> {
    use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
    Some(Box::new(|builder| {
        builder.with_activation_policy(ActivationPolicy::Accessory);
    }))
}

#[cfg(not(target_os = "macos"))]
pub fn menu_bar_only() -> Option<eframe::EventLoopBuilderHook> {
    None
}

#[cfg(test)]
pub use stand_in::{changed_system_shortcuts, open_keyboard_shortcuts_settings};

/// Stands in for the macOS settings in tests, which must not depend on the user's own.
#[cfg(test)]
pub mod stand_in {
    use std::cell::Cell;

    use super::SystemShortcut;

    /// The shortcuts with Shift+Cmd+3, 4 and 5.
    pub const ALL: [i64; 3] = [28, 30, 184];

    thread_local! {
        /// The shortcuts the user has turned off.
        pub static TURNED_OFF: Cell<&'static [i64]> = const { Cell::new(&[]) };
        /// How often the list of shortcuts was opened.
        pub static OPENED: Cell<u32> = const { Cell::new(0) };
    }

    pub fn changed_system_shortcuts() -> Vec<SystemShortcut> {
        TURNED_OFF.get().iter().map(|&id| SystemShortcut { id, enabled: false, keys: None }).collect()
    }

    pub fn open_keyboard_shortcuts_settings() -> bool {
        OPENED.set(OPENED.get() + 1);
        true
    }
}
