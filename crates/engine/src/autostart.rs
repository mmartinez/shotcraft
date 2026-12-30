//! Starting ShotCraft when the user logs in. The operating system keeps this setting, not `settings.json`: people
//! also change it in the system's own list of login items.

use std::path::PathBuf;

use auto_launch::{AutoLaunch, AutoLaunchBuilder, LinuxLaunchMode, MacOSLaunchMode, WindowsEnableMode};

use crate::Result;
use crate::share::installed_path;

fn login_item() -> Result<AutoLaunch> {
    let path = start_path(installed_path(std::env::current_exe()?), var("APPDIR"), var("APPIMAGE"));
    let item = AutoLaunchBuilder::new()
        .set_app_name("ShotCraft")
        .set_app_path(&path.to_string_lossy())
        .set_linux_launch_mode(LinuxLaunchMode::XdgAutostart)
        .set_macos_launch_mode(MacOSLaunchMode::SMAppService)
        .set_windows_enable_mode(WindowsEnableMode::CurrentUser)
        .build()?;
    Ok(item)
}

fn var(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from)
}

/// A running AppImage unpacks itself into a folder (`$APPDIR`) that is gone at the next login, so start the file
/// itself. Another app's AppImage may have started us, so the variables count only when we run from that folder.
fn start_path(exe: PathBuf, appdir: Option<PathBuf>, appimage: Option<PathBuf>) -> PathBuf {
    match (appdir, appimage) {
        (Some(dir), Some(file)) if exe.starts_with(&dir) => file,
        _ => exe,
    }
}

/// Whether ShotCraft starts at login, or `None` where the system cannot do it (macOS before 13).
pub fn is_on() -> Option<bool> {
    login_item().ok()?.is_enabled().ok()
}

pub fn set(on: bool) -> Result<()> {
    let item = login_item()?;
    let result = if on { item.enable() } else { item.disable() };
    result.map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_appimage_starts_the_file_not_its_unpacked_folder() {
        let path = |s: &str| PathBuf::from(s);
        let start = |exe, appdir: Option<&str>, appimage: Option<&str>| start_path(path(exe), appdir.map(path), appimage.map(path));
        let image = Some("/home/me/ShotCraft.AppImage");
        assert_eq!(start("/tmp/.mount_Sho/usr/bin/shotcraft", Some("/tmp/.mount_Sho"), image), path("/home/me/ShotCraft.AppImage"));
        assert_eq!(start("/usr/bin/shotcraft", None, None), path("/usr/bin/shotcraft"));
        assert_eq!(start("/usr/bin/shotcraft", Some("/tmp/.mount_Ter"), Some("/home/me/Terminal.AppImage")), path("/usr/bin/shotcraft"));
    }
}
