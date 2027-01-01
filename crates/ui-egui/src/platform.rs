//! Small per-OS shims winit/egui do not cover.

use egui::Rect;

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

/// The window of System Settings.
#[derive(Clone, Copy, PartialEq)]
pub struct SettingsWindow {
    pub id: u32,
    /// Like all positions here, in points from the top left corner of the primary display.
    pub rect: Rect,
    /// Not minimized, hidden or on another Space.
    pub on_screen: bool,
}

/// What a window looked like before it became a card.
#[derive(Clone)]
pub struct WindowLook {
    pub frame: Rect,
    #[cfg(target_os = "macos")]
    mac: mac_window::Look,
}

#[cfg(target_os = "macos")]
pub use mac_window::*;

/// What the card next to System Settings needs to know and to do.
#[cfg(target_os = "macos")]
mod mac_window {
    use std::process::{Command, Stdio};

    use egui::{Rect, pos2, vec2};
    use objc2::MainThreadMarker;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{
        NSApplication, NSRunningApplication, NSScreen, NSWindow, NSWindowButton, NSWindowCollectionBehavior, NSWindowStyleMask, NSWindowTitleVisibility,
        NSWorkspace,
    };
    use objc2_core_graphics::{CGWindowListCopyWindowInfo, CGWindowListOption};
    use objc2_foundation::{NSArray, NSBundle, NSDictionary, NSNumber, NSOperatingSystemVersion, NSPoint, NSProcessInfo, NSRect, NSSize, NSString, ns_string};

    use super::{SettingsWindow, WindowLook};

    const SYSTEM_SETTINGS: &str = "com.apple.systempreferences";

    #[derive(Clone)]
    pub(super) struct Look {
        style: NSWindowStyleMask,
        transparent_title_bar: bool,
        title: NSWindowTitleVisibility,
        buttons_hidden: bool,
        movable: bool,
        spaces: NSWindowCollectionBehavior,
    }

    pub fn macos_at_least(major: isize, minor: isize) -> bool {
        NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(NSOperatingSystemVersion { majorVersion: major, minorVersion: minor, patchVersion: 0 })
    }

    /// Remove ShotCraft, and only ShotCraft, from the list of apps that may record the screen; whether that worked.
    pub fn forget_screen_recording() -> bool {
        // Without an identifier, tccutil would remove every app.
        let Some(id) = NSBundle::mainBundle().bundleIdentifier().map(|id| id.to_string()).filter(|id| !id.trim().is_empty()) else { return false };
        let done = Command::new("/usr/bin/tccutil").args(["reset", "ScreenCapture", &id]).stdin(Stdio::null()).stdout(Stdio::null()).status();
        done.is_ok_and(|status| status.success())
    }

    /// Whether System Settings or this process is the active app.
    pub fn settings_in_front() -> bool {
        autoreleasepool(|_| {
            let front = NSWorkspace::sharedWorkspace().frontmostApplication();
            front.is_some_and(|app| {
                app.processIdentifier() as u32 == std::process::id() || app.bundleIdentifier().is_some_and(|id| id.to_string() == SYSTEM_SETTINGS)
            })
        })
    }

    /// The window with this id, wherever it is, else the largest one of System Settings on the screen. macOS tells every
    /// app where windows are. `xcap` leaves out those without a title, and titles need the permission.
    ///
    /// So without the permission, macOS does not tell which page System Settings shows. The link that opens it leads to
    /// the right one, and when that fails, no card opens. Whoever goes to another page keeps the card until they close it.
    pub fn settings_window(id: Option<u32>) -> Option<SettingsWindow> {
        autoreleasepool(|_| match id {
            // Asked for alone, a window is only found while it is on the screen. The list of all windows has it on another
            // Space too, and takes longer.
            Some(id) => [(CGWindowListOption::OptionIncludingWindow, id), (CGWindowListOption::OptionAll, 0)]
                .into_iter()
                .find_map(|(option, of)| windows(option, of).find(|w| number(w, ns_string!("kCGWindowNumber")) == Some(id.into())))
                .and_then(|w| read(&w)),
            None => {
                let app = NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(SYSTEM_SETTINGS)).firstObject()?;
                let pid = f64::from(app.processIdentifier());
                windows(CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements, 0)
                    .filter(|w| number(w, ns_string!("kCGWindowOwnerPID")) == Some(pid) && number(w, ns_string!("kCGWindowLayer")) == Some(0.0))
                    .filter_map(|w| read(&w))
                    .filter(|w| w.rect.width() >= 400.0 && w.rect.height() >= 300.0) // not its dialogs
                    .max_by(|a, b| a.rect.area().total_cmp(&b.rect.area()))
            }
        })
    }

    fn windows(option: CGWindowListOption, id: u32) -> impl Iterator<Item = Retained<NSDictionary>> {
        let list = CGWindowListCopyWindowInfo(option, id);
        let list = list.as_ref().and_then(|list| AsRef::<AnyObject>::as_ref(&***list).downcast_ref::<NSArray>());
        list.map(NSArray::to_vec).unwrap_or_default().into_iter().filter_map(|window| window.downcast().ok())
    }

    fn number(window: &NSDictionary, key: &NSString) -> Option<f64> {
        window.objectForKey(key)?.downcast_ref::<NSNumber>().map(NSNumber::as_f64)
    }

    fn read(window: &NSDictionary) -> Option<SettingsWindow> {
        let bounds = window.objectForKey(ns_string!("kCGWindowBounds"))?.downcast::<NSDictionary>().ok()?;
        let side = |key| number(&bounds, key).map(|side| side as f32);
        let min = pos2(side(ns_string!("X"))?, side(ns_string!("Y"))?);
        let rect = Rect::from_min_size(min, vec2(side(ns_string!("Width"))?, side(ns_string!("Height"))?));
        let on_screen = number(window, ns_string!("kCGWindowIsOnscreen")) == Some(1.0);
        Some(SettingsWindow { id: number(window, ns_string!("kCGWindowNumber"))? as u32, rect, on_screen })
    }

    /// AppKit counts from the bottom of the primary display, which is the first one.
    fn primary_height(mtm: MainThreadMarker) -> Option<f64> {
        Some(NSScreen::screens(mtm).firstObject()?.frame().size.height)
    }

    fn from_appkit(rect: NSRect, height: f64) -> Rect {
        let min = pos2(rect.origin.x as f32, (height - rect.origin.y - rect.size.height) as f32);
        Rect::from_min_size(min, vec2(rect.size.width as f32, rect.size.height as f32))
    }

    /// The displays without the menu bar and the Dock.
    pub fn displays() -> Vec<Rect> {
        let Some(mtm) = MainThreadMarker::new() else { return Vec::new() };
        let Some(height) = primary_height(mtm) else { return Vec::new() };
        NSScreen::screens(mtm).iter().map(|screen| from_appkit(screen.visibleFrame(), height)).collect()
    }

    /// The window of this process. It is kept from when it could be seen: AppKit does not count hidden windows among
    /// those that can become the main one.
    #[derive(Clone)]
    pub struct OwnWindow(Retained<NSWindow>);

    pub fn own_window() -> Option<OwnWindow> {
        let windows = NSApplication::sharedApplication(MainThreadMarker::new()?).windows();
        windows.iter().find(|window| window.canBecomeMainWindow()).map(OwnWindow)
    }

    impl OwnWindow {
        pub fn frame(&self) -> Option<Rect> {
            Some(from_appkit(self.0.frame(), primary_height(MainThreadMarker::new()?)?))
        }

        /// Position and size in one step; winit sets one after the other, which shows.
        pub fn set_frame(&self, frame: Rect) {
            let Some(height) = MainThreadMarker::new().and_then(primary_height) else { return };
            let origin = NSPoint::new(frame.left().into(), height - f64::from(frame.bottom()));
            let frame = NSRect::new(origin, NSSize::new(frame.width().into(), frame.height().into()));
            if self.0.frame() != frame {
                self.0.setFrame_display(frame, false);
            }
        }

        pub fn on_active_space(&self) -> bool {
            self.0.isOnActiveSpace()
        }

        /// Follow the user to the Space that shows System Settings, without becoming the active app.
        pub fn come_to_active_space(&self) {
            if !self.0.isOnActiveSpace() {
                self.0.orderFrontRegardless();
            }
        }

        /// Hide the title bar. The window keeps the round corners and the shadow macOS gives to windows with one.
        pub fn become_card(&self) -> Option<WindowLook> {
            let (frame, window) = (self.frame()?, &self.0);
            let look = Look {
                style: window.styleMask(),
                transparent_title_bar: window.titlebarAppearsTransparent(),
                title: window.titleVisibility(),
                buttons_hidden: window.standardWindowButton(NSWindowButton::CloseButton).is_some_and(|button| button.isHidden()),
                movable: window.isMovable(),
                spaces: window.collectionBehavior(),
            };
            let card = Look {
                style: look.style | NSWindowStyleMask::FullSizeContentView,
                transparent_title_bar: true,
                title: NSWindowTitleVisibility::Hidden,
                buttons_hidden: true,
                // Or a drag that starts in the upper part of the icon would move the window.
                movable: false,
                spaces: NSWindowCollectionBehavior::MoveToActiveSpace,
            };
            wear(window, &card);
            Some(WindowLook { frame, mac: look })
        }

        /// Undo `become_card`.
        pub fn become_window(&self, before: &WindowLook) {
            wear(&self.0, &before.mac);
            self.set_frame(before.frame);
        }
    }

    fn wear(window: &NSWindow, look: &Look) {
        window.setStyleMask(look.style);
        window.setTitlebarAppearsTransparent(look.transparent_title_bar);
        window.setTitleVisibility(look.title);
        for button in [NSWindowButton::CloseButton, NSWindowButton::MiniaturizeButton, NSWindowButton::ZoomButton] {
            if let Some(button) = window.standardWindowButton(button) {
                button.setHidden(look.buttons_hidden);
            }
        }
        window.setMovable(look.movable);
        window.setCollectionBehavior(look.spaces);
        // Another style takes the keyboard away from the content, as in winit.
        window.makeFirstResponder(window.contentView().as_ref().map(|view| &***view));
    }
}

#[cfg(not(target_os = "macos"))]
pub use no_card::*;

/// Other systems have no such list, so no card ever opens.
#[cfg(not(target_os = "macos"))]
mod no_card {
    use egui::Rect;

    use super::{SettingsWindow, WindowLook};

    pub fn macos_at_least(_major: isize, _minor: isize) -> bool {
        false
    }

    pub fn forget_screen_recording() -> bool {
        false
    }

    pub fn settings_in_front() -> bool {
        false
    }

    pub fn settings_window(_id: Option<u32>) -> Option<SettingsWindow> {
        None
    }

    pub fn displays() -> Vec<Rect> {
        Vec::new()
    }

    #[derive(Clone)]
    pub struct OwnWindow;

    pub fn own_window() -> Option<OwnWindow> {
        None
    }

    impl OwnWindow {
        pub fn frame(&self) -> Option<Rect> {
            None
        }

        pub fn set_frame(&self, _frame: Rect) {}

        pub fn on_active_space(&self) -> bool {
            false
        }

        pub fn come_to_active_space(&self) {}

        pub fn become_card(&self) -> Option<WindowLook> {
            None
        }

        pub fn become_window(&self, _before: &WindowLook) {}
    }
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
