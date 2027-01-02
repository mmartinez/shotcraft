//! Native file dialogs.

use std::path::PathBuf;

use image::RgbaImage;
use shotcraft_engine::config::{ExportFormat, Settings};
use shotcraft_engine::doc::model::PROJECT_EXT;
use shotcraft_engine::share;

/// The formats for the dialog, the one from Settings first: macOS and Windows give it to a name without an extension.
fn formats(first: ExportFormat) -> [ExportFormat; 3] {
    let mut all = ExportFormat::ALL;
    all.sort_by_key(|f| *f != first);
    all
}

/// Ask where to save; the extension picks the format. Returns `None` if cancelled.
pub fn save_as(img: &RgbaImage, settings: &Settings) -> shotcraft_engine::Result<Option<PathBuf>> {
    let mut dialog = rfd::FileDialog::new().set_directory(&settings.save_dir).set_file_name(share::default_file_name(settings.export_format));
    let formats = formats(settings.export_format);
    if cfg!(target_os = "macos") {
        // With a filter for each format, rfd 0.18 adds a menu with them. Its choice leaves the extension in the name
        // as it is, and macOS then refuses to save (PolyMeilex/rfd#369).
        dialog = dialog.add_filter("Images", &formats.map(|f| f.ext()));
    } else {
        for f in formats {
            dialog = dialog.add_filter(f.label(), &[f.ext()]);
        }
    }
    let Some(chosen) = dialog.save_file() else { return Ok(None) };
    let (path, format) = match ExportFormat::from_path(&chosen) {
        Some(format) => (chosen, format),
        None => {
            // Append rather than replace: "Shot 18.25.31" must not become "Shot 18.25.png".
            let mut name = chosen.into_os_string();
            name.push(".");
            name.push(settings.export_format.ext());
            let path = PathBuf::from(name);
            // The dialog only confirmed overwriting the name it showed.
            if path.exists() {
                return Err(shotcraft_engine::Error::Other(format!("{} already exists; choose another name", path.display())));
            }
            (path, settings.export_format)
        }
    };
    share::write_image(img, &path, format, settings)?;
    Ok(Some(path))
}

pub fn pick_image() -> Option<PathBuf> {
    rfd::FileDialog::new().add_filter("Images and projects", &["png", "jpg", "jpeg", "webp", "gif", "bmp", PROJECT_EXT]).pick_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_format_from_settings_comes_first() {
        assert_eq!(formats(ExportFormat::Png), ExportFormat::ALL);
        assert_eq!(formats(ExportFormat::Jpeg), [ExportFormat::Jpeg, ExportFormat::Png, ExportFormat::Webp]);
        assert_eq!(formats(ExportFormat::Webp), [ExportFormat::Webp, ExportFormat::Png, ExportFormat::Jpeg]);
    }
}
