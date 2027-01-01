//! The screenshot document: model, rendering, pixel effects and scrolling-capture stitching.
//! Pure data and pixels; nothing here touches the screen, the file system layout or a UI toolkit.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod effects;
pub mod fonts;
pub mod model;
pub mod render;
pub mod stitch;

use std::io::Write;
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("invalid project file: {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Image(#[from] image::ImageError),
    #[error("not a ShotCraft project")]
    NotAProject,
    #[error("project version {0} is newer than this app")]
    TooNew(u32),
    #[error("image too large ({0}x{1})")]
    TooLarge(u32, u32),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Replace `path` with `bytes` in one step: write a fresh temp file next to it, then rename it over.
/// The temp file is created exclusively, so a file or symlink planted at its name is never written through.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_all(&[(path, bytes)])
}

/// `write_atomic` for files that belong together: when one of them cannot be written or replaced, none of them changes.
pub fn write_atomic_all<P: AsRef<Path>, B: AsRef<[u8]>>(files: &[(P, B)]) -> std::io::Result<()> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or_default();
    let mut temps = Vec::with_capacity(files.len());
    let written = files.iter().try_for_each(|(path, bytes)| {
        let path = path.as_ref();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let tmp = path.with_file_name(format!(".{name}.{}-{nanos}.tmp", std::process::id()));
        let mut new = std::fs::File::options();
        new.write(true).create_new(true);
        #[cfg(unix)]
        let old = std::fs::metadata(path).ok().map(|old| old.permissions());
        // A file that only its owner may read stays that way, and from the start: some drives refuse to change it later.
        #[cfg(unix)]
        if let Some(old) = &old {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            new.mode(old.mode() & 0o777);
        }
        let mut file = new.open(&tmp)?;
        temps.push((tmp, path));
        // A new file can start with fewer than it asked for.
        #[cfg(unix)]
        if let Some(old) = old {
            let _ = file.set_permissions(old);
        }
        file.write_all(bytes.as_ref())?;
        file.sync_all()
    });
    let mut replaced = Vec::new();
    let result = written.and_then(|()| {
        let Some(((last_tmp, last), others)) = temps.split_last() else { return Ok(()) };
        for (tmp, path) in others {
            // Windows refuses to replace a file that another program has open. If that happens to a later one, this one
            // gets its old contents back.
            let old = if std::fs::exists(path)? { Some(std::fs::read(path)?) } else { None };
            std::fs::rename(tmp, path)?;
            replaced.push((path, old));
        }
        std::fs::rename(last_tmp, last)
    });
    if result.is_err() {
        // The temp files go first, to make room for the old contents.
        for (tmp, _) in &temps {
            let _ = std::fs::remove_file(tmp);
        }
        for (path, old) in &replaced {
            let _ = match old {
                Some(bytes) => write_atomic(path, bytes),
                None => std::fs::remove_file(path),
            };
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_atomic_replaces_the_target_and_leaves_no_temp_files() {
        let dir = std::env::temp_dir().join(format!("shotcraft-atomic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.json");
        std::fs::write(&path, b"old").unwrap();
        write_atomic(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("shotcraft-private-file-{}", std::process::id()));
        for mode in [0o600, 0o666] {
            std::fs::write(&path, b"old").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            write_atomic(&path, b"new").unwrap();
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, mode);
        }
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn files_that_belong_together_are_all_replaced_or_none() {
        let dir = std::env::temp_dir().join(format!("shotcraft-together-{}", std::process::id()));
        let [file, added, folder] = ["file", "added", "folder"].map(|name| dir.join(name));
        // A file cannot replace a folder that is not empty.
        std::fs::create_dir_all(folder.join("inside")).unwrap();
        std::fs::write(&file, b"old").unwrap();
        for files in [[&file, &added, &folder], [&file, &folder, &added]] {
            assert!(write_atomic_all(&files.map(|path| (path, b"new"))).is_err());
            assert_eq!(std::fs::read(&file).unwrap(), b"old", "a file replaced before the failure is put back");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "one added before it is removed, like the temp files");
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
