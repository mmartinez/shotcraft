//! The screenshot document: model, rendering, pixel effects and scrolling-capture stitching.
//! Pure data and pixels; nothing here touches the screen, the file system layout or a UI toolkit.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod effects;
pub mod fonts;
pub mod model;
pub mod render;
pub mod stitch;

use std::io::Write;
use std::path::{Path, PathBuf};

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

/// `write_atomic` for files that belong together: all of them are replaced or none. Nothing is replaced until every new
/// file is on disk, so a full disk changes nothing.
pub fn write_atomic_all<P: AsRef<Path>, B: AsRef<[u8]>>(files: &[(P, B)]) -> std::io::Result<()> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or_default();
    let mut written = Vec::with_capacity(files.len());
    let result = files
        .iter()
        .try_for_each(|(path, bytes)| {
            let path = path.as_ref();
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let tmp = path.with_file_name(format!(".{name}.{}-{nanos}.tmp", std::process::id()));
            let mut file = std::fs::File::options().write(true).create_new(true).open(&tmp)?;
            written.push((tmp, path));
            file.write_all(bytes.as_ref())?;
            file.sync_all()
        })
        .and_then(|()| replace_all(&written));
    if result.is_err() {
        for (tmp, _) in &written {
            let _ = std::fs::remove_file(tmp);
        }
    }
    result
}

/// Rename each temp file over its target. When one cannot be replaced (Windows refuses while another program has it
/// open), the ones before it are put back.
fn replace_all(files: &[(PathBuf, &Path)]) -> std::io::Result<()> {
    let [(tmp, path), rest @ ..] = files else { return Ok(()) };
    if rest.is_empty() {
        return std::fs::rename(tmp, path);
    }
    let old = tmp.with_extension("old");
    let existed = std::fs::exists(path)?;
    // A link costs nothing, but not every file system has them (exFAT).
    let kept = if existed { std::fs::hard_link(path, &old).or_else(|_| std::fs::copy(path, &old).map(|_| ())) } else { Ok(()) };
    if let Err(e) = kept.and_then(|()| std::fs::rename(tmp, path)) {
        let _ = std::fs::remove_file(&old);
        return Err(e);
    }
    let result = replace_all(rest);
    if result.is_err() {
        let undone = if existed { std::fs::rename(&old, path) } else { std::fs::remove_file(path) };
        if undone.is_err() {
            // `old` may be the only copy left.
            return result;
        }
    }
    let _ = std::fs::remove_file(&old);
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

    #[test]
    fn files_that_belong_together_are_all_replaced_or_none() {
        let dir = std::env::temp_dir().join(format!("shotcraft-together-{}", std::process::id()));
        let [file, added, folder] = ["file", "added", "folder"].map(|name| dir.join(name));
        // A file cannot replace a folder that is not empty.
        std::fs::create_dir_all(folder.join("inside")).unwrap();
        std::fs::write(&file, b"old").unwrap();
        assert!(write_atomic_all(&[(&file, b"new"), (&added, b"new"), (&folder, b"new")]).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"old", "a file replaced before the failure is put back");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "one added before it is removed, like the temp files");
        std::fs::remove_dir_all(&dir).ok();
    }
}
