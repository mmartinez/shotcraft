//! Look and feel shared by all windows.

use std::fs::File;
use std::sync::Arc;

use egui::{
    Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame, Margin, Response, Sense, Stroke, Theme, ThemePreference, Ui, Vec2,
    Visuals, vec2,
};
use shotcraft_engine::config::run_dir;
use shotcraft_engine::doc::fonts;

use crate::platform;

pub use shotcraft_engine::APP_ID;

pub const ACCENT: Color32 = Color32::from_rgb(10, 132, 255);
/// Errors and warnings (toasts).
pub const WARNING: Color32 = Color32::from_rgb(232, 120, 20);
/// Dark translucent panel used over screenshots (overlay bars, toasts, quick access).
pub const HUD_FILL: Color32 = Color32::from_rgba_premultiplied(24, 24, 27, 236);
pub const HUD_TEXT: Color32 = Color32::from_rgb(235, 235, 240);
pub const HUD_MUTED: Color32 = Color32::from_rgb(160, 160, 168);

pub fn setup(ctx: &egui::Context) {
    install_fonts(ctx);
    ctx.set_visuals_of(Theme::Light, tuned(Visuals::light()));
    ctx.set_visuals_of(Theme::Dark, tuned(Visuals::dark()));
    ctx.options_mut(|o| o.theme_preference = ThemePreference::System);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.spacing.button_padding = vec2(10.0, 5.0);
        s.spacing.interact_size.y = 26.0;
        s.interaction.selectable_labels = false;
        if platform::reduce_motion() {
            s.animation_time = 0.0;
        }
    });
}

/// Inter for the UI plus the families annotations and headings use, then phosphor icons.
fn install_fonts(ctx: &egui::Context) {
    let mut defs = FontDefinitions::default();
    let fallbacks = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    for (name, bytes) in [("inter", fonts::INTER_400), ("inter-medium", fonts::INTER_500), ("inter-bold", fonts::INTER_700)] {
        defs.font_data.insert(name.into(), Arc::new(FontData::from_static(bytes)));
    }
    defs.families.entry(FontFamily::Proportional).or_default().insert(0, "inter".into());
    for (family, font) in [(fonts::MEDIUM_FAMILY, "inter-medium"), (fonts::ANNOTATION_FAMILY, "inter-bold")] {
        let mut list = vec![font.to_owned()];
        list.extend(fallbacks.iter().cloned());
        defs.families.insert(FontFamily::Name(family.into()), list);
    }
    egui_phosphor::add_to_fonts(&mut defs, egui_phosphor::Variant::Regular);
    ctx.set_fonts(defs);
}

fn tuned(mut v: Visuals) -> Visuals {
    let r = CornerRadius::same(7);
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.corner_radius = r;
    }
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    // egui's own grey for help text is too faint to read, and in dark windows its normal text is hardly brighter.
    if v.dark_mode {
        v.widgets.noninteractive.fg_stroke.color = Color32::from_gray(205);
        v.widgets.inactive.fg_stroke.color = Color32::from_gray(215);
        v.weak_text_color = Some(Color32::from_gray(150));
    } else {
        v.weak_text_color = Some(Color32::from_gray(110));
    }
    v.selection.bg_fill = ACCENT;
    v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    // The accent colour is hard to read as text in either theme.
    v.hyperlink_color = if v.dark_mode { Color32::from_rgb(65, 156, 255) } else { Color32::from_rgb(0, 100, 210) };
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(10);
    v
}

/// Behind groups of settings, a little lighter than the window.
pub fn box_fill(visuals: &Visuals) -> Color32 {
    Color32::from_gray(if visuals.dark_mode { 36 } else { 252 })
}

pub fn hud_frame() -> Frame {
    Frame::new().fill(HUD_FILL).corner_radius(14).inner_margin(Margin::same(8)).stroke(Stroke::new(1.0, Color32::from_white_alpha(28)))
}

/// Square-ish tool button: phosphor icon with an optional caption underneath.
pub fn tool_button(ui: &mut Ui, icon: &str, caption: Option<&str>, selected: bool, hud: bool) -> Response {
    let size = if caption.is_some() { vec2(78.0, 54.0) } else { vec2(32.0, 30.0) };
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let visuals = ui.visuals();
    let (fg, hover_bg) =
        if hud { (HUD_TEXT, Color32::from_white_alpha(22)) } else { (visuals.widgets.inactive.fg_stroke.color, visuals.widgets.hovered.weak_bg_fill) };
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, 8, ACCENT);
    } else if resp.hovered() {
        painter.rect_filled(rect, 8, hover_bg);
    }
    let color = if selected { Color32::WHITE } else { fg };
    match caption {
        Some(text) => {
            painter.text(rect.center_top() + vec2(0.0, 17.0), Align2::CENTER_CENTER, icon, FontId::proportional(20.0), color);
            painter.text(rect.center_bottom() - vec2(0.0, 13.0), Align2::CENTER_CENTER, text, FontId::proportional(12.5), color);
        }
        None => {
            painter.text(rect.center(), Align2::CENTER_CENTER, icon, FontId::proportional(18.0), color);
        }
    }
    resp
}

/// Round icon button used on top of screenshots (quick access corners).
pub fn round_button(ui: &mut Ui, center: egui::Pos2, icon: &str, id: &str) -> Response {
    let rect = egui::Rect::from_center_size(center, Vec2::splat(28.0));
    let resp = ui.interact(rect, ui.scope_id().with(id), Sense::click());
    let fill = if resp.hovered() { Color32::from_rgb(60, 60, 66) } else { Color32::from_rgba_premultiplied(30, 30, 34, 230) };
    ui.painter().circle_filled(rect.center(), 14.0, fill);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon, FontId::proportional(15.0), Color32::WHITE);
    resp
}

/// Pill-shaped text button for dark surfaces.
pub fn pill_button(ui: &mut Ui, text: &str) -> Response {
    let button = egui::Button::new(egui::RichText::new(text).color(Color32::WHITE).size(14.0))
        .fill(Color32::from_rgba_premultiplied(40, 40, 46, 235))
        .stroke(Stroke::new(1.0, Color32::from_white_alpha(40)))
        .corner_radius(16)
        .min_size(vec2(96.0, 30.0));
    ui.add(button)
}

/// Whether the user pressed Ctrl/Cmd+C. egui sends an event of its own for it and no key press, so
/// `key_pressed(Key::C)` never sees it.
pub fn copy_pressed(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.events.contains(&egui::Event::Copy))
}

/// Run one eframe window for this process with the shared theme, renderer and icon.
pub fn run<A: eframe::App + 'static>(name: &str, viewport: egui::ViewportBuilder, make: impl FnOnce(&egui::Context) -> A + 'static) -> anyhow::Result<()> {
    let mut viewport = viewport.with_app_id(APP_ID);
    if let Some((rgba, size)) = app_icon(64) {
        viewport = viewport.with_icon(egui::IconData { rgba, width: size, height: size });
    }
    let options = eframe::NativeOptions { viewport, renderer: eframe::Renderer::Glow, event_loop_builder: platform::menu_bar_only(), ..Default::default() };
    eframe::run_native(
        name,
        options,
        Box::new(|cc| {
            setup(&cc.egui_ctx);
            platform::open_in_front(&cc.egui_ctx);
            Ok(Box::new(make(&cc.egui_ctx)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("window failed: {e}"))
}

/// Lowest free stacking slot for a kind of floating window, so several stack instead of overlapping.
/// The lock is held for the window's lifetime and released when its process exits.
pub fn claim_slot(kind: &str) -> anyhow::Result<(usize, File)> {
    let dir = run_dir();
    std::fs::create_dir_all(&dir)?;
    for n in 0..32 {
        let file = File::options().create(true).truncate(false).write(true).open(dir.join(format!("{kind}-slot-{n}.lock")))?;
        if file.try_lock().is_ok() {
            return Ok((n, file));
        }
    }
    anyhow::bail!("too many {kind} windows open")
}

/// Builder for small floating HUD windows (toasts, quick access, pins).
pub fn floating(title: &str, pos: egui::Pos2, size: Vec2) -> egui::ViewportBuilder {
    egui::ViewportBuilder::default()
        .with_title(title)
        .with_decorations(false)
        .with_transparent(true)
        .with_resizable(false)
        .with_taskbar(false)
        .with_window_level(egui::WindowLevel::AlwaysOnTop)
        .with_position(pos)
        .with_inner_size(size)
}

/// App/tray icon (assets/app-icon, regenerated by packaging/icons.sh).
pub const APP_ICON: &[u8] = include_bytes!("../../../assets/app-icon/hicolor/256x256/apps/io.github.mmartinez.shotcraft.png");

/// The app icon as RGBA at `size` px.
pub fn app_icon(size: u32) -> Option<(Vec<u8>, u32)> {
    let img = image::load_from_memory_with_format(APP_ICON, image::ImageFormat::Png).ok()?.into_rgba8();
    let img = if img.width() == size { img } else { image::imageops::resize(&img, size, size, image::imageops::FilterType::Lanczos3) };
    Some((img.into_raw(), size))
}

/// One of the app's own pictures (PNG), smooth also where it is painted much smaller than it is.
pub fn picture(ctx: &egui::Context, name: &str, png: &[u8]) -> Option<egui::TextureHandle> {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?.into_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    let options = egui::TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear));
    Some(ctx.load_texture(name, egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()), options))
}

/// For the text that says something is done.
pub fn success(visuals: &Visuals) -> Color32 {
    if visuals.dark_mode { Color32::from_rgb(76, 200, 110) } else { Color32::from_rgb(20, 122, 54) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG asks for a contrast of 4.5 to 1 for text of this size.
    #[test]
    fn text_is_readable_in_both_themes() {
        let luminance = |color: Color32| {
            let color = egui::Rgba::from(color);
            0.2126 * color.r() + 0.7152 * color.g() + 0.0722 * color.b() + 0.05
        };
        for visuals in [tuned(Visuals::light()), tuned(Visuals::dark())] {
            let texts = [("help", visuals.weak_text_color()), ("normal", visuals.text_color()), ("link", visuals.hyperlink_color), ("done", success(&visuals))];
            for (name, text) in texts {
                for background in [visuals.panel_fill, box_fill(&visuals)] {
                    let (a, b) = (luminance(background.blend(text)), luminance(background));
                    let contrast = a.max(b) / a.min(b);
                    assert!(contrast >= 4.5, "{name} text, dark {}: {contrast:.1} to 1", visuals.dark_mode);
                }
            }
        }
    }
}
