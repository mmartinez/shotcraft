//! Starting ShotCraft when the user logs in. The operating system keeps this setting, not `settings.json`: people
//! also change it in the system's own list of login items.

use crate::{Result, config};

/// Whether ShotCraft starts at login, or `None` where the system cannot do it (macOS before 13).
pub fn is_on() -> Option<bool> {
    system::is_on()
}

pub fn set(on: bool) -> Result<()> {
    system::set(on)
}

/// For the tray daemon: if ShotCraft starts at login, let this copy be the one. After an update the login item can
/// still name the old AppImage or the old folder of a .zip. A scratch run leaves the user's login item alone.
pub fn refresh() -> Result<()> {
    if config::home_override().is_some() { Ok(()) } else { system::refresh() }
}

#[cfg(target_os = "linux")]
mod system {
    use std::io::ErrorKind;
    use std::path::PathBuf;

    use super::desktop_entry::{desktop_entry, differs_only_in_program, start_command, starts};
    use crate::share::installed_path;
    use crate::{APP_ID, Error, Result, doc};

    fn entry_path() -> Result<PathBuf> {
        let config = dirs::config_dir().ok_or_else(|| Error::Other("there is no configuration folder".into()))?;
        Ok(config.join("autostart").join(format!("{APP_ID}.desktop")))
    }

    fn this_entry() -> Result<String> {
        let var = |name| std::env::var_os(name).map(PathBuf::from);
        let (program, unpack) = start_command(installed_path(std::env::current_exe()?), var("APPDIR"), var("APPIMAGE"));
        // GNOME's library finds no program with a % in its path, however it is written.
        let text = program.to_str().filter(|path| !path.contains(|c: char| c == '%' || c.is_control()));
        let text = text.ok_or_else(|| Error::Other(format!("desktops cannot start it, because its path has a special character: {}", program.display())))?;
        Ok(desktop_entry(text, unpack))
    }

    pub fn is_on() -> Option<bool> {
        Some(starts(&std::fs::read_to_string(entry_path().ok()?).unwrap_or_default()))
    }

    pub fn set(on: bool) -> Result<()> {
        let path = entry_path()?;
        if on {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            doc::write_atomic(&path, this_entry()?.as_bytes())?;
        } else if let Err(e) = std::fs::remove_file(&path)
            && e.kind() != ErrorKind::NotFound
        {
            return Err(e.into());
        }
        Ok(())
    }

    pub fn refresh() -> Result<()> {
        let path = entry_path()?;
        let old = std::fs::read_to_string(&path).unwrap_or_default();
        let new = this_entry()?;
        if starts(&old) && old != new && differs_only_in_program(&old, &new) {
            doc::write_atomic(&path, new.as_bytes())?;
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
mod system {
    use auto_launch::{AutoLaunch, AutoLaunchBuilder, MacOSLaunchMode, WindowsEnableMode};

    use crate::Result;

    fn login_item() -> Result<AutoLaunch> {
        let program = std::env::current_exe()?;
        let item = AutoLaunchBuilder::new()
            .set_app_name("ShotCraft")
            .set_app_path(&program.to_string_lossy())
            .set_macos_launch_mode(MacOSLaunchMode::SMAppService)
            .set_windows_enable_mode(WindowsEnableMode::CurrentUser)
            .build()?;
        Ok(item)
    }

    pub fn is_on() -> Option<bool> {
        login_item().ok()?.is_enabled().ok()
    }

    pub fn set(on: bool) -> Result<()> {
        let item = login_item()?;
        let result = if on { item.enable() } else { item.disable() };
        result.map_err(Into::into)
    }

    pub fn refresh() -> Result<()> {
        // macOS finds the app by its identifier, wherever it is.
        if cfg!(windows) && is_on() == Some(true) { set(true) } else { Ok(()) }
    }
}

/// The file in the user's autostart folder (freedesktop.org Autostart and Desktop Entry specifications).
#[cfg(any(target_os = "linux", test))]
mod desktop_entry {
    use std::path::PathBuf;

    /// For AppImages on systems without FUSE.
    const UNPACK: &str = "\" --appimage-extract-and-run";

    /// The program to start, and whether it is an AppImage that has to unpack itself. An AppImage runs from a
    /// temporary `$APPDIR` that is gone at the next login, so it is the file itself that has to start. Another app's
    /// AppImage may have started us, so the variables count only when we run from that folder.
    pub fn start_command(exe: PathBuf, appdir: Option<PathBuf>, appimage: Option<PathBuf>) -> (PathBuf, bool) {
        match (appdir, appimage) {
            (Some(dir), Some(file)) if exe.starts_with(&dir) => {
                let unpacked = dir.file_name().is_some_and(|name| name.to_string_lossy().starts_with("appimage_extracted_"));
                (file, unpacked)
            }
            _ => (exe, false),
        }
    }

    pub fn desktop_entry(program: &str, unpack: bool) -> String {
        // Quoting for Exec puts a backslash before these; a desktop entry then needs every backslash doubled.
        let program = program.replace('\\', r"\\\\").replace('"', r#"\\""#).replace('`', r"\\`").replace('$', r"\\$");
        let end = if unpack { UNPACK } else { "\"" };
        format!("[Desktop Entry]\nType=Application\nName=ShotCraft\nIcon={}\nExec=\"{program}{end}\n", crate::APP_ID)
    }

    /// Whether the desktop starts this entry. Desktops switch an entry off with a key instead of removing the file.
    pub fn starts(entry: &str) -> bool {
        let has = |key: &str, value: &str| entry.lines().filter_map(|line| line.split_once('=')).any(|(k, v)| k.trim() == key && v.trim() == value);
        has("Type", "Application") && !has("Hidden", "true") && !has("X-GNOME-Autostart-enabled", "false")
    }

    /// Whether `old` is an entry of ours for another copy of ShotCraft, and not one that someone has edited.
    pub fn differs_only_in_program(old: &str, new: &str) -> bool {
        // One quoted path. Another quote that is not an escaped one of `desktop_entry` starts a second argument.
        let is_program = |line: &str| {
            let path = line.strip_prefix("Exec=\"").and_then(|line| line.strip_suffix(UNPACK).or(line.strip_suffix('"')));
            path.is_some_and(|path| !path.replace(r"\\\\", "").replace(r#"\\""#, "").contains('"'))
        };
        let rest = |entry: &str| entry.lines().filter(|line| !is_program(line)).map(str::to_owned).collect::<Vec<_>>();
        rest(old) == rest(new)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::desktop_entry::*;

    #[test]
    fn an_appimage_starts_its_file_not_the_unpacked_folder() {
        let start = |exe: &str, appdir: Option<&str>, appimage: Option<&str>| {
            let (program, unpack) = start_command(exe.into(), appdir.map(PathBuf::from), appimage.map(PathBuf::from));
            (program.to_string_lossy().into_owned(), unpack)
        };
        let image = Some("/home/me/ShotCraft.AppImage");
        assert_eq!(start("/tmp/.mount_Sho/usr/bin/shotcraft", Some("/tmp/.mount_Sho"), image), ("/home/me/ShotCraft.AppImage".into(), false));
        let unpacked = "/tmp/appimage_extracted_0a1b";
        assert_eq!(start(&format!("{unpacked}/usr/bin/shotcraft"), Some(unpacked), image), ("/home/me/ShotCraft.AppImage".into(), true));
        assert_eq!(start("/usr/bin/shotcraft", None, None), ("/usr/bin/shotcraft".into(), false));
        assert_eq!(start("/usr/bin/shotcraft", Some("/tmp/.mount_Ter"), Some("/home/me/Terminal.AppImage")), ("/usr/bin/shotcraft".into(), false));
    }

    #[test]
    fn the_program_is_quoted_for_the_desktop() {
        let exec = |program, unpack| desktop_entry(program, unpack).lines().find_map(|line| line.strip_prefix("Exec=").map(str::to_owned)).unwrap();
        assert_eq!(exec("/home/me/My Apps/shotcraft", false), r#""/home/me/My Apps/shotcraft""#);
        assert_eq!(exec("/a/$x `y` \"z\" \\", false), r#""/a/\\$x \\`y\\` \\"z\\" \\\\""#);
        assert_eq!(exec("/a/S.AppImage", true), r#""/a/S.AppImage" --appimage-extract-and-run"#);
    }

    #[test]
    fn an_entry_that_a_desktop_switched_off_does_not_start() {
        let entry = desktop_entry("/usr/bin/shotcraft", false);
        assert!(starts(&entry));
        assert!(!starts(""), "no entry");
        assert!(!starts(&format!("{entry}Hidden=true\n")));
        assert!(!starts(&format!("{entry}X-GNOME-Autostart-enabled = false\n")));
        assert!(starts(&format!("{entry}Hidden=false\nX-GNOME-Autostart-enabled=true\n")));
    }

    #[test]
    fn only_our_own_entry_moves_to_another_copy() {
        let new = desktop_entry("/home/me/new.AppImage", false);
        assert!(differs_only_in_program(&desktop_entry("/home/me/old.AppImage", false), &new));
        assert!(differs_only_in_program(&desktop_entry("/home/me/old.AppImage", true), &new));
        let edited = |from: &str, to: &str| desktop_entry("/home/me/old.AppImage", false).replace(from, to);
        assert!(differs_only_in_program(&desktop_entry("/home/me/\"old\\\" \\", false), &new), "quotes and backslashes in its path");
        assert!(!differs_only_in_program(&edited("Exec=\"", "Exec=env -u WAYLAND_DISPLAY \""), &new));
        assert!(!differs_only_in_program(&edited("Exec=\"", "Exec=\"/usr/bin/env\" \"-u\" \"WAYLAND_DISPLAY\" \""), &new));
        assert!(!differs_only_in_program(&edited("Exec=\"", "Exec=\"/opt/wrapper\\\\\\\\\" \""), &new), "a program that ends in a backslash");
        assert!(!differs_only_in_program(&edited(".AppImage\"", ".AppImage\" --verbose"), &new));
        assert!(!differs_only_in_program(&edited("Name=", "X-GNOME-Autostart-Delay=5\nName="), &new));
    }
}
