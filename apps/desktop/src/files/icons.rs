use crate::ui::raster;
use eframe::egui::{
    Color32, ColorImage, Id, Pos2, Rect, TextureHandle, TextureOptions, Ui, Vec2,
    emath::GuiRounding, pos2, vec2,
};
use std::path::Path;

const SHEET: &[u8] = include_bytes!("icons/explorer.svg");
const COLUMNS: u32 = 8;
const ROWS: u32 = 4;

// Slot numbers in explorer.svg. The drop target occupies the last three columns
// of rows 2–4, so it can use the same texture as the small navigation icons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Icon {
    Computer,
    SystemDrive,
    Drive,
    Desktop,
    Documents,
    Downloads,
    Pictures,
    Videos,
    Music,
    Folder,
    Mixr,
    Page,
    Text,
    Upload,
    Pdf = 16,
    Archive,
    Application,
    Shortcut,
    Code,
    Word = 24,
    Spreadsheet,
    Presentation,
    MixrApp,
    MixrShortcut,
}

impl Icon {
    // Remote file names are metadata, never paths to open on this computer.
    pub(super) fn file(name: &str) -> Self {
        let Some(ext) = Path::new(name).extension().and_then(|s| s.to_str()) else {
            return Self::Page;
        };
        match ext.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "svg" | "avif" | "heic" | "ico" => {
                Self::Pictures
            }
            "mp4" | "mov" | "mkv" | "avi" | "wmv" | "webm" | "m4v" | "flv" => Self::Videos,
            "mp3" | "wav" | "m4a" | "aac" | "ogg" | "flac" | "wma" | "opus" => Self::Music,
            "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "bz2" => Self::Archive,
            "txt" | "md" | "rtf" | "log" | "ini" => Self::Text,
            "pdf" => Self::Pdf,
            "doc" | "docx" | "odt" => Self::Word,
            "csv" | "xls" | "xlsx" | "ods" => Self::Spreadsheet,
            "ppt" | "pptx" | "odp" => Self::Presentation,
            "rs" | "py" | "js" | "ts" | "html" | "css" | "xml" | "json" | "toml" | "ps1"
            | "bat" | "cmd" | "cpp" | "c" | "h" | "cs" | "go" => Self::Code,
            "exe"
                if name.eq_ignore_ascii_case("MIXR.exe")
                    || name
                        .get(..5)
                        .is_some_and(|s| s.eq_ignore_ascii_case("MIXR-")) =>
            {
                Self::MixrApp
            }
            "lnk" if name.eq_ignore_ascii_case("MIXR.lnk") => Self::MixrShortcut,
            "exe" | "msi" | "msix" => Self::Application,
            "lnk" | "url" => Self::Shortcut,
            _ => Self::Page,
        }
    }

    fn span(self) -> u32 {
        if self == Self::Upload { 3 } else { 1 }
    }

    fn uv(self) -> Rect {
        let index = self as u32;
        let step = vec2(1. / COLUMNS as f32, 1. / ROWS as f32);
        Rect::from_min_size(
            pos2(
                (index % COLUMNS) as f32 * step.x,
                (index / COLUMNS) as f32 * step.y,
            ),
            step * self.span() as f32,
        )
    }

    pub(super) fn paint(self, ui: &Ui, center: Pos2, size: f32) {
        let scale = ui.pixels_per_point();
        let side = Vec2::splat(size.round_to_pixels(scale));
        let target = Rect::from_min_size((center - side * 0.5).round_to_pixels(scale), side);
        if !ui.is_rect_visible(target) {
            return;
        }
        // Match the display's physical resolution, including fractional Windows scaling.
        let pixels = (side.x * scale / self.span() as f32).round().clamp(1., 96.) as u32;
        let key = Id::new(("mixr-file-icons", pixels));
        let cached = ui.data(|data| data.get_temp::<TextureHandle>(key));
        let texture = cached.unwrap_or_else(|| {
            let map = raster(SHEET, COLUMNS * pixels);
            let dimensions = [map.width() as usize, map.height() as usize];
            let image = ColorImage::from_rgba_premultiplied(dimensions, map.data());
            let texture = ui
                .ctx()
                .load_texture("mixr-file-icons", image, TextureOptions::LINEAR);
            ui.data_mut(|data| data.insert_temp(key, texture.clone()));
            texture
        });
        ui.painter()
            .image(texture.id(), target, self.uv(), Color32::WHITE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_types_are_case_insensitive_and_unknown_types_use_a_plain_page() {
        assert_eq!(Icon::file("屏幕截图.PNG"), Icon::Pictures);
        assert_eq!(Icon::file("资料.tar.GZ"), Icon::Archive);
        assert_eq!(Icon::file("MIXR-0.6.1-windows-x64.exe"), Icon::MixrApp);
        assert_eq!(Icon::file("演示.exe"), Icon::Application);
        assert_eq!(Icon::file("zip"), Icon::Page);
        assert_eq!(Icon::file(".env"), Icon::Page);
    }

    #[test]
    fn every_tile_has_visible_pixels_at_small_and_large_display_scales() {
        for pixels in [18, 40] {
            let map = raster(SHEET, COLUMNS * pixels);
            assert_eq!(map.height(), ROWS * pixels);
            let visible = |x, y| map.pixel(x, y).unwrap().alpha() > 128;
            for slot in (0..=13).chain(16..=20).chain(24..=28) {
                let left = slot % COLUMNS * pixels;
                let top = slot / COLUMNS * pixels;
                let size = if slot == Icon::Upload as u32 { 3 } else { 1 } * pixels;
                assert!(
                    (top..top + size).any(|y| (left..left + size).any(|x| visible(x, y))),
                    "empty icon at slot {slot}"
                );
            }
        }
    }
}
