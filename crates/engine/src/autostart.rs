//! Starting ShotCraft when the user logs in. The operating system keeps this setting, not `settings.json`: people
//! also change it in the system's own list of login items.

use crate::{Result, config};

/// Whether ShotCraft starts at login, or `None` where it is not on offer: on macOS before 13, and in a scratch run,
/// which must leave the user's own login item alone.
pub fn is_on() -> Option<bool> {
    if config::home_override().is_some() { None } else { system::is_on() }
}

pub fn set(on: bool) -> Result<()> {
    system::set(on)
}

/// For the tray daemon: if the program in the login item is gone, as an old AppImage or the folder of an old .zip can be
/// after an update, this copy takes its place. One that is still there may be the installed copy or the user's own script.
pub fn refresh() -> Result<()> {
    if config::home_override().is_some() { Ok(()) } else { system::refresh() }
}

#[cfg(target_os = "linux")]
mod system {
    use std::io::ErrorKind;
    use std::path::{Path, PathBuf};

    use super::desktop_entry::{desktop_entry, program, start_command, starts};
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
        let entry = std::fs::read_to_string(&path).unwrap_or_default();
        if program(&entry).is_some_and(|program| !Path::new(&program).exists()) {
            doc::write_atomic(&path, this_entry()?.as_bytes())?;
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
mod system {
    use auto_launch::{AutoLaunch, AutoLaunchBuilder, MacOSLaunchMode, WindowsEnableMode};

    use crate::Result;

    const NAME: &str = "ShotCraft";

    fn login_item() -> Result<AutoLaunch> {
        let program = std::env::current_exe()?;
        let item = AutoLaunchBuilder::new()
            .set_app_name(NAME)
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

    #[cfg(windows)]
    pub fn refresh() -> Result<()> {
        let key = windows_registry::CURRENT_USER.open(r"Software\Microsoft\Windows\CurrentVersion\Run");
        let command = key.and_then(|key| key.get_string(NAME)).unwrap_or_default();
        let gone = super::only_program(&command).is_some_and(|program| !std::path::Path::new(program).exists());
        if gone && is_on() == Some(true) { set(true) } else { Ok(()) }
    }

    /// macOS finds the app by its identifier, wherever it is.
    #[cfg(not(windows))]
    pub fn refresh() -> Result<()> {
        Ok(())
    }
}

/// The program in a command that consists of its path in quotes, as `auto_launch` writes it on Windows. `None` for
/// any other command: someone has edited it.
#[cfg(any(windows, test))]
fn only_program(command: &str) -> Option<&str> {
    command.strip_prefix('"')?.strip_suffix('"').filter(|path| !path.contains('"'))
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

    /// The program in an entry that is just as `desktop_entry` writes it, or `None` if someone has edited it.
    pub fn program(entry: &str) -> Option<String> {
        let exec = entry.lines().find_map(|line| line.strip_prefix("Exec=\""))?;
        let (quoted, unpack) = match exec.strip_suffix(UNPACK) {
            Some(quoted) => (quoted, true),
            None => (exec.strip_suffix('"')?, false),
        };
        let program = quoted.replace(r#"\\""#, "\"").replace(r"\\`", "`").replace(r"\\$", "$").replace(r"\\\\", r"\");
        (desktop_entry(&program, unpack) == entry).then_some(program)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::desktop_entry::*;
    use super::only_program;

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
    fn an_unedited_entry_tells_its_program() {
        for path in ["/usr/bin/shotcraft", "/home/me/My Apps/S.AppImage", "/a/$x `y` \"z\" \\", "/a/\\\"\\$\\\\"] {
            assert_eq!(program(&desktop_entry(path, false)).as_deref(), Some(path));
            assert_eq!(program(&desktop_entry(path, true)).as_deref(), Some(path));
        }
        let edited = |from: &str, to: &str| program(&desktop_entry("/a/S.AppImage", false).replace(from, to));
        assert_eq!(edited("Exec=\"", "Exec=env -u WAYLAND_DISPLAY \""), None);
        assert_eq!(edited("Exec=\"", "Exec=\"/usr/bin/env\" \"-u\" \"WAYLAND_DISPLAY\" \""), None);
        assert_eq!(edited("Exec=\"", "Exec=\"/opt/wrapper\\\\\\\\\" \""), None, "a first program that ends in a backslash");
        assert_eq!(edited(".AppImage\"", ".AppImage\" --verbose"), None);
        assert_eq!(edited("Name=", "Hidden=true\nName="), None);
        assert_eq!(program(""), None);
    }

    /// The home folder is the same for a whole process, so this runs itself again with one of its own. It does not set
    /// `XDG_CONFIG_HOME`: a relative path there is ignored, and the test would change the user's own entry.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_switch_adds_and_removes_the_entry() {
        const CHILD: &str = "SHOTCRAFT_TEST_AUTOSTART";
        if std::env::var_os(CHILD).is_none() {
            let home = std::env::temp_dir().join(format!("shotcraft-autostart-{}", std::process::id()));
            let mut again = std::process::Command::new(std::env::current_exe().unwrap());
            again.args(["--exact", "autostart::tests::the_switch_adds_and_removes_the_entry"]);
            let out = again.env("HOME", &home).env_remove("XDG_CONFIG_HOME").env_remove("SHOTCRAFT_HOME").env(CHILD, "1").output().unwrap();
            std::fs::remove_dir_all(&home).ok();
            let report = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && report.contains("1 passed"), "{report}");
            return;
        }
        let path = dirs::config_dir().unwrap().join("autostart").join(format!("{}.desktop", crate::APP_ID));
        let entry = || std::fs::read_to_string(&path).unwrap();
        super::refresh().unwrap();
        assert_eq!((super::is_on(), path.exists()), (Some(false), false), "off until the user turns it on");

        super::set(true).unwrap();
        assert_eq!(super::is_on(), Some(true));
        let ours = entry();
        assert_eq!(program(&ours).map(PathBuf::from), std::env::current_exe().ok());
        std::fs::write(&path, desktop_entry("/gone/shotcraft", false)).unwrap();
        super::refresh().unwrap();
        assert_eq!(entry(), ours, "this program takes the place of one that is gone");
        let other = desktop_entry("/bin/sh", false);
        std::fs::write(&path, &other).unwrap();
        super::refresh().unwrap();
        assert_eq!(entry(), other, "one that is still there keeps it");

        super::set(false).unwrap();
        assert_eq!((super::is_on(), path.exists()), (Some(false), false));
        super::set(false).unwrap(); // nothing left to remove
    }

    #[test]
    fn a_command_on_windows_is_ours_if_it_is_only_a_program() {
        assert_eq!(only_program(r#""C:\Program Files\ShotCraft\shotcraft.exe""#), Some(r"C:\Program Files\ShotCraft\shotcraft.exe"));
        assert_eq!(only_program(r#""C:\ShotCraft\shotcraft.exe" --verbose"#), None);
        assert_eq!(only_program(r#""C:\wrapper.exe" "C:\ShotCraft\shotcraft.exe""#), None);
        assert_eq!(only_program(r"C:\Users\me\start.cmd"), None);
        assert_eq!(only_program(""), None);
    }
}
