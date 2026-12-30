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
    let page = "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";
    cfg!(target_os = "macos") && std::process::Command::new("open").arg(page).status().is_ok_and(|s| s.success())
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
