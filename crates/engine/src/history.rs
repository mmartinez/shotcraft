//! Capture history: every capture is kept on disk with its editable project.
//!
//! Layout: `<data>/history/<id>/{capture.png, project.shotcraft, meta.json, thumb.png}`.

use std::fmt;
use std::path::{Path, PathBuf};

use image::RgbaImage;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::config::{ExportFormat, history_dir, run_dir, write_json};
use crate::doc::model::Doc;
use crate::doc::{render, write_atomic};
use crate::share::encode;
use crate::{Error, Result};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Entry {
    pub id: String,
    /// Unix seconds.
    pub created: i64,
    pub kind: String,
    pub width: u32,
    pub height: u32,
}

/// A history id returned by a capture or by `list_captures`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(try_from = "String")]
#[schemars(inline)]
pub struct HistoryId(String);

impl HistoryId {
    pub fn parse(id: &str) -> Result<Self> {
        Self::try_from(id.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The trust boundary for ids from outside: an id names exactly one folder inside the history folder.
/// Only the characters `new_id` produces are allowed; a deny-list misses Windows prefixes (`C:x` replaces the root in `join`).
impl TryFrom<String> for HistoryId {
    type Error = Error;

    fn try_from(id: String) -> Result<Self> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(Error::InvalidHistoryId(id));
        }
        Ok(Self(id))
    }
}

impl fmt::Display for HistoryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub fn entry_dir(id: &str) -> PathBuf {
    history_dir().join(id)
}

pub fn image_path(id: &str) -> PathBuf {
    entry_dir(id).join("capture.png")
}

pub fn project_path(id: &str) -> PathBuf {
    entry_dir(id).join("project.shotcraft")
}

fn new_id() -> String {
    let now = chrono::Local::now();
    format!("{}-{:05}", now.format("%Y%m%d-%H%M%S%3f"), std::process::id() % 100_000)
}

/// Store a new capture and return its entry.
pub fn add(doc: &Doc, kind: &str) -> Result<Entry> {
    let flat = render::flatten(doc)?;
    let id = create_unique_dir(&history_dir(), &new_id())?;
    let entry = Entry { id, created: chrono::Utc::now().timestamp(), kind: kind.into(), width: flat.width(), height: flat.height() };
    let saved = save_files(&entry.id, doc, &flat).and_then(|()| write_json(&entry_dir(&entry.id).join("meta.json"), &entry));
    if saved.is_err() {
        // A folder without meta.json is never listed, so nothing else would remove it.
        let _ = std::fs::remove_dir_all(entry_dir(&entry.id));
    }
    saved.map(|()| entry)
}

/// Write an entry's project and image. Each replaces the old file in one step, so on a full disk the old one stays.
/// The project goes first, because the image can be rendered from it again.
fn save_files(id: &str, doc: &Doc, flat: &RgbaImage) -> Result<()> {
    doc.save_project(&project_path(id))?;
    write_atomic(&image_path(id), &encode(flat, ExportFormat::Png, 0)?)?;
    Ok(())
}

/// Create `root/base`, or `base-1`, `base-2`… when taken, and return the name. Creation is exclusive:
/// ids are milliseconds plus the pid, which parallel captures in one process (the MCP server) can share.
fn create_unique_dir(root: &Path, base: &str) -> Result<String> {
    std::fs::create_dir_all(root)?;
    let mut id = base.to_owned();
    for n in 1..=100 {
        match std::fs::create_dir(root.join(&id)) {
            Ok(()) => return Ok(id),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => id = format!("{base}-{n}"),
            Err(e) => return Err(e.into()),
        }
    }
    Err(Error::Other(format!("no free history folder for {base}")))
}

/// Replace an entry's project and image after editing.
pub fn update(id: &str, doc: &Doc) -> Result<()> {
    let flat = render::flatten(doc)?;
    save_files(id, doc, &flat)?;
    let _ = std::fs::remove_file(entry_dir(id).join("thumb.png"));
    if let Some(mut entry) = get(id) {
        (entry.width, entry.height) = flat.dimensions();
        write_json(&entry_dir(id).join("meta.json"), &entry)?;
    }
    Ok(())
}

pub fn get(id: &str) -> Option<Entry> {
    serde_json::from_slice(&std::fs::read(entry_dir(id).join("meta.json")).ok()?).ok()
}

/// The entry for an id from outside: one that is well formed but names no entry is as invalid as a malformed one.
pub fn find(id: &HistoryId) -> Result<Entry> {
    get(id.as_str()).ok_or_else(|| Error::InvalidHistoryId(id.to_string()))
}

/// Newest first.
pub fn list() -> Vec<Entry> {
    let Ok(dir) = std::fs::read_dir(history_dir()) else { return Vec::new() };
    let mut v: Vec<Entry> = dir.flatten().filter_map(|e| get(e.file_name().to_str()?)).collect();
    v.sort_by(|a, b| b.id.cmp(&a.id));
    v
}

pub fn load_doc(id: &str) -> Result<Doc> {
    let project = project_path(id);
    Ok(if project.exists() { Doc::load_project(&project)? } else { Doc::open(&image_path(id))? })
}

pub fn load_image(id: &str) -> Result<RgbaImage> {
    Ok(image::open(image_path(id))?.into_rgba8())
}

pub fn delete(id: &str) -> Result<()> {
    HistoryId::parse(id)?;
    std::fs::remove_dir_all(entry_dir(id))?;
    let _ = std::fs::remove_dir_all(drag_dir(id));
    Ok(())
}

/// Where Quick Access stages a copy of the capture for drag and drop; it goes when the entry goes.
pub fn drag_dir(id: &str) -> PathBuf {
    run_dir().join(format!("drag-{id}"))
}

/// Drop entries older than `days`.
pub fn prune(days: u32) {
    let cutoff = chrono::Utc::now().timestamp() - days as i64 * 86_400;
    for e in list().into_iter().filter(|e| e.created < cutoff) {
        let _ = delete(&e.id);
    }
}

/// Cached thumbnail fitting in `max`x`max`.
pub fn thumbnail(id: &str, max: u32) -> Result<RgbaImage> {
    let path = entry_dir(id).join("thumb.png");
    if let Ok(img) = image::open(&path) {
        let img = img.into_rgba8();
        if img.width().max(img.height()) == max {
            return Ok(img);
        }
    }
    let full = load_image(id)?;
    let k = max as f32 / full.width().max(full.height()) as f32;
    let thumb = image::imageops::thumbnail(&full, ((full.width() as f32 * k) as u32).max(1), ((full.height() as f32 * k) as u32).max(1));
    let _ = thumb.save(&path);
    Ok(thumb)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::doc::model::Background;

    #[test]
    fn history_ids_name_exactly_one_folder() {
        for bad in ["", "..", "a/b", "a\\b", "C:x", "a b"] {
            assert!(matches!(HistoryId::parse(bad), Err(Error::InvalidHistoryId(_))), "{bad:?} was accepted");
            assert!(matches!(delete(bad), Err(Error::InvalidHistoryId(_))), "delete accepted {bad:?}");
        }
        assert_eq!(HistoryId::parse("20261017-101502117-04211").unwrap().as_str(), "20261017-101502117-04211");
    }

    /// Runs itself again with its own home and a cap on the size of every file, which stands in for a full disk.
    #[cfg(unix)]
    #[test]
    fn a_full_disk_leaves_no_broken_image() {
        const CHILD: &str = "SHOTCRAFT_TEST_FULL_DISK";
        if std::env::var_os(CHILD).is_none() {
            let home = std::env::temp_dir().join(format!("shotcraft-full-disk-{}", std::process::id()));
            let run = r#"trap "" XFSZ; ulimit -f 8; exec "$0" --exact history::tests::a_full_disk_leaves_no_broken_image"#;
            let test = std::env::current_exe().unwrap();
            let out = std::process::Command::new("sh").args(["-c", run]).arg(test).env("SHOTCRAFT_HOME", &home).env(CHILD, "1").output().unwrap();
            std::fs::remove_dir_all(&home).ok();
            let report = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && report.contains("1 passed"), "{report}");
            return;
        }
        let small = Doc::new(RgbaImage::from_pixel(4, 4, image::Rgba([200, 30, 30, 255])));
        let id = add(&small, "test").unwrap().id;
        // A wide background makes a large image out of a small project, so only the image does not fit.
        let large = Doc { background: Some(Background { padding: 300.0, ..Default::default() }), ..small.clone() };
        assert!(update(&id, &large).is_err() && add(&large, "test").is_err(), "a save that does not fit is reported");
        assert_eq!(load_image(&id).unwrap(), render::flatten(&small).unwrap(), "the old image stays");
        assert_eq!(std::fs::read_dir(history_dir()).unwrap().count(), 1, "a failed capture leaves no folder behind");
    }

    #[test]
    fn entry_folders_are_created_exclusively() {
        let root = std::env::temp_dir().join(format!("shotcraft-history-{}", std::process::id()));
        let ids = [create_unique_dir(&root, "x").unwrap(), create_unique_dir(&root, "x").unwrap()];
        let unreachable = create_unique_dir(&root, "missing/x");
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(ids, ["x", "x-1"]);
        assert!(matches!(&unreachable, Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound), "only a taken name is retried: {unreachable:?}");
    }
}
