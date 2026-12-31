//! Per-tab cursor ownership. Windows owns the shared stock handles. A cursor
//! recreated from the host's pixels is owned only by the tab that received it.
mod binding;
pub(super) use binding::CursorBinding;
use mixr_media::stock_cursor as stock;
use mixr_transfer::records::{CursorImage, CursorPosition};
use std::time::{Duration, Instant};
use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};

enum MappedCursor {
    Shared(usize),
    Owned(usize),
}
impl MappedCursor {
    fn new(shape: u32, image: &CursorImage) -> Option<Self> {
        if !image.valid() {
            return None;
        }
        // Keep Windows' native wait animation only when its image and hotspot
        // actually match. Otherwise the host's theme and pixel size win.
        if matches!(shape, 2 | 12) {
            let handle = stock(shape);
            if let Some(local) = mixr_media::cursor_bitmap(handle)
                && local.width == image.width
                && local.height == image.height
                && local.hot_x == image.hot_x
                && local.hot_y == image.hot_y
                && local.bgra == image.bgra
                && local.mask == image.mask
            {
                return Some(Self::Shared(handle));
            }
        }
        let (width, height) = (image.width as usize, image.height as usize);
        // CreateBitmap expects high bit first and 16-bit aligned scan lines.
        let stride = width.div_ceil(16) * 2;
        let mut mask = vec![0u8; stride * height];
        for (index, pixel) in image.bgra.chunks_exact(4).enumerate() {
            let transparent = if image.mask.is_empty() {
                pixel[3] == 0
            } else {
                image.mask[index] == 255
            };
            if transparent {
                let x = index % width;
                mask[index / width * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
        let (w, h) = (width as i32, height as i32);
        unsafe {
            let color = CreateBitmap(w, h, 1, 32, image.bgra.as_ptr().cast());
            if color.is_null() {
                return None;
            }
            let and = CreateBitmap(w, h, 1, 1, mask.as_ptr().cast());
            if and.is_null() {
                DeleteObject(color);
                return None;
            }
            let cursor = CreateIconIndirect(&ICONINFO {
                fIcon: 0,
                xHotspot: image.hot_x,
                yHotspot: image.hot_y,
                hbmColor: color,
                hbmMask: and,
            });
            DeleteObject(and);
            DeleteObject(color);
            (!cursor.is_null()).then(|| Self::Owned(cursor as usize))
        }
    }
    fn handle(&self) -> usize {
        match self {
            Self::Shared(value) | Self::Owned(value) => *value,
        }
    }
}
impl Drop for MappedCursor {
    fn drop(&mut self) {
        let Self::Owned(handle) = *self else { return };
        unsafe {
            if GetCursor() as usize == handle {
                SetCursor(stock(0) as HCURSOR);
            }
            DestroyCursor(handle as HCURSOR);
        }
    }
}

// Use the same physical picture edges as the video child, excluding the
// title bar and any letterboxing. The host bitmap is already in pixels.
pub(super) fn picture_scale(image: eframe::egui::Rect, video: eframe::egui::Vec2, dpi: f32) -> f32 {
    if video.x <= 0. || video.y <= 0. || !image.is_positive() {
        return 1.0;
    }
    let px = |x: f32| (x * dpi).round();
    let w = px(image.right()) - px(image.left());
    let h = px(image.bottom()) - px(image.top());
    (w / video.x).min(h / video.y)
}

fn resize(src: &CursorImage, width: u32, height: u32) -> Option<CursorImage> {
    use image::{
        GrayImage, RgbaImage,
        imageops::{
            FilterType::{Nearest, Triangle},
            resize,
        },
    };
    let mut pixels = RgbaImage::from_raw(src.width, src.height, src.bgra.clone())?;
    let (bgra, mask) = if src.mask.is_empty() {
        // Filter transparent edges in premultiplied color.
        for p in pixels.pixels_mut() {
            let a = u16::from(p[3]);
            for c in &mut p.0[..3] {
                *c = ((u16::from(*c) * a + 127) / 255) as u8;
            }
        }
        let mut out = resize(&pixels, width, height, Triangle);
        for p in out.pixels_mut() {
            let a = u16::from(p[3]);
            if a != 0 {
                for c in &mut p.0[..3] {
                    *c = ((u16::from(*c) * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        (out.into_raw(), Vec::new())
    } else {
        // The AND and XOR planes must sample the same pixel for inversion.
        let mask = GrayImage::from_raw(src.width, src.height, src.mask.clone())?;
        (
            resize(&pixels, width, height, Nearest).into_raw(),
            resize(&mask, width, height, Nearest).into_raw(),
        )
    };
    let hot = |p: u32, from: u32, to: u32| ((p * to + from / 2) / from).min(to - 1);
    Some(CursorImage {
        width,
        height,
        hot_x: hot(src.hot_x, src.width, width),
        hot_y: hot(src.hot_y, src.height, height),
        bgra,
        mask,
    })
}

#[derive(Default)]
pub(super) struct Pointer {
    source: Option<CursorImage>,
    custom: Option<MappedCursor>,
    size: (u32, u32),
    visible: bool,
    shape: u32,
    use_custom: bool,
    missing_since: Option<Instant>,
}
impl Pointer {
    const GRACE: Duration = Duration::from_secs(1);

    pub(super) fn update(&mut self, c: &CursorPosition) {
        if let Some(image) = &c.mixr_image {
            self.source = image.valid().then(|| image.clone());
            self.size = (0, 0);
        }
        if c.mixr_custom || !c.mixr_visible {
            self.missing_since = None;
        }
        self.visible = c.mixr_visible;
        self.shape = c.mixr_shape;
        self.use_custom = self.visible
            && self.source.is_some()
            && (c.mixr_custom
                || self
                    .missing_since
                    .get_or_insert_with(Instant::now)
                    .elapsed()
                    < Self::GRACE);
    }

    pub(super) fn scaled_handle(
        &mut self,
        scale: f32,
        binding: &mut Option<CursorBinding>,
    ) -> usize {
        if !self.visible {
            return 0;
        }
        let Some(src) = self.source.as_ref().filter(|_| self.use_custom) else {
            return stock(self.shape);
        };
        let scale =
            scale.min(mixr_media::MAX_CURSOR_EDGE as f32 / src.width.max(src.height) as f32);
        let edge = |n: u32| ((n as f32 * scale).round() as u32).max(1);
        let size = (edge(src.width), edge(src.height));
        if self.size != size {
            // Always start with the host pixels, even during continuous resizing.
            let next = if size == (src.width, src.height) {
                MappedCursor::new(self.shape, src)
            } else {
                resize(src, size.0, size.1)
                    .and_then(|scaled| MappedCursor::new(self.shape, &scaled))
            };
            // Rebind before destroying a handle still referenced by the HWND.
            if let Some(old) = &self.custom
                && binding.as_ref().is_some_and(|b| b.uses(old.handle()))
            {
                CursorBinding::update(
                    binding,
                    next.as_ref()
                        .map_or_else(|| stock(self.shape), MappedCursor::handle),
                );
            }
            self.custom = next;
            self.size = size;
        }
        self.custom
            .as_ref()
            .map_or_else(|| stock(self.shape), MappedCursor::handle)
    }

    #[cfg(test)]
    fn handle(&mut self) -> usize {
        self.scaled_handle(1., &mut None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_tracks_picture_pixels_without_resampling_previous_sizes() {
        use eframe::egui::{Rect, pos2, vec2};
        // 640×360 points at 150% = 960×540 pixels, half the host desktop.
        let image = Rect::from_min_size(pos2(0., 42.), vec2(640., 360.));
        let half = picture_scale(image, vec2(1920., 1080.), 1.5);
        assert_eq!(half, 0.5);
        for masked in [false, true] {
            let mut pointer = Pointer::default();
            let mut record = CursorPosition {
                mixr_visible: true,
                mixr_custom: true,
                mixr_image: Some(CursorImage {
                    width: 32,
                    height: 24,
                    hot_x: 8,
                    hot_y: 6,
                    bgra: [10, 40, 200, if masked { 0 } else { 255 }].repeat(32 * 24),
                    mask: if masked { vec![255; 32 * 24] } else { vec![] },
                }),
                ..Default::default()
            };
            pointer.update(&record);
            let original = record.mixr_image.take().unwrap();
            for (scale, expected) in [
                (half, (16, 12, 4, 3)),
                (2., (64, 48, 16, 12)),
                (1., (32, 24, 8, 6)),
            ] {
                let handle = pointer.scaled_handle(scale, &mut None);
                let bitmap = mixr_media::cursor_bitmap(handle).unwrap();
                assert_eq!(
                    (bitmap.width, bitmap.height, bitmap.hot_x, bitmap.hot_y),
                    expected
                );
                assert_eq!(bitmap.mask.is_empty(), !masked);
                if scale == 1. {
                    assert_eq!(bitmap.bgra, original.bgra);
                }
                pointer.update(&record);
                assert_eq!(pointer.scaled_handle(scale, &mut None), handle);
            }
        }
    }

    #[test]
    fn stock_cursors_include_animated_and_resize_states() {
        let mut pointer = Pointer::default();
        // The local arrow must not appear before the first observation.
        assert_eq!(pointer.handle(), 0);
        for shape in 0..14 {
            pointer.update(&CursorPosition {
                mixr_visible: true,
                mixr_shape: shape,
                ..Default::default()
            });
            assert_eq!(pointer.handle(), stock(shape));
            assert_ne!(pointer.handle(), 0);
        }
        pointer.update(&CursorPosition::default());
        assert_eq!(pointer.handle(), 0);
    }

    #[test]
    fn short_shape_only_gap_preserves_pixels_and_permanent_failure_tracks_shape() {
        let mut pointer = Pointer::default();
        let mut record = CursorPosition {
            mixr_visible: true,
            mixr_custom: true,
            mixr_image: Some(CursorImage {
                width: 24,
                height: 32,
                hot_x: 2,
                hot_y: 4,
                bgra: [42, 82, 142, 255].repeat(24 * 32),
                mask: Vec::new(),
            }),
            ..Default::default()
        };
        pointer.update(&record);
        let actual = pointer.handle();
        assert_ne!(actual, stock(0));
        record.mixr_image = None;
        record.mixr_custom = false;
        record.mixr_shape = 11;
        pointer.update(&record);
        assert_eq!(pointer.handle(), actual);
        pointer.missing_since = Some(Instant::now() - Pointer::GRACE);
        pointer.update(&record);
        assert_eq!(pointer.handle(), stock(11));
        record.mixr_shape = 1;
        pointer.update(&record);
        assert_eq!(pointer.handle(), stock(1));
        record.mixr_custom = true;
        pointer.update(&record);
        assert_eq!(pointer.handle(), actual);
        record.mixr_custom = false;
        record.mixr_visible = false;
        pointer.update(&record);
        assert_eq!(pointer.handle(), 0);
        record.mixr_visible = true;
        pointer.update(&record);
        assert_eq!(pointer.handle(), actual);
    }

    #[test]
    fn custom_shape_and_hotspot_round_trip_through_windows() {
        // Odd width exercises word-aligned AND scanlines. Include inversion,
        // transparency, and partially transparent color pixels.
        for masked in [false, true] {
            let image = CursorImage {
                width: 33,
                height: 23,
                hot_x: 9,
                hot_y: 17,
                bgra: (0..33 * 23)
                    .flat_map(|i| {
                        if masked {
                            [if i % 2 == 0 { 255 } else { 0 }, 255, 0, 0]
                        } else {
                            [12, 64, 128, if i % 3 == 0 { 128 } else { 255 }]
                        }
                    })
                    .collect(),
                mask: if masked {
                    (0..33 * 23)
                        .map(|i| if i % 3 == 0 { 255 } else { 0 })
                        .collect()
                } else {
                    Vec::new()
                },
            };
            let mut pointer = Pointer::default();
            let mut record = CursorPosition {
                mixr_visible: true,
                mixr_custom: true,
                mixr_image: Some(image.clone()),
                ..Default::default()
            };
            pointer.update(&record);
            let handle = pointer.handle();
            assert_ne!(handle, 0);
            assert_ne!(handle, stock(0));
            let actual = mixr_media::cursor_bitmap(handle).unwrap();
            assert_eq!(
                (actual.width, actual.height, actual.hot_x, actual.hot_y),
                (33, 23, 9, 17)
            );
            assert_eq!(actual.mask, image.mask);
            assert_eq!(actual.bgra, image.bgra);
            record.mixr_image = None;
            record.mixr_visible = false;
            pointer.update(&record);
            assert_eq!(pointer.handle(), 0);
            record.mixr_visible = true;
            pointer.update(&record);
            assert_eq!(pointer.handle(), handle);
        }
    }

    #[test]
    fn different_system_cursor_never_replaces_the_remote_size_or_hotspot() {
        let mut pointer = Pointer::default();
        for (shape, width, height, hot_x, hot_y) in
            [(2, 39, 37, 13, 19), (12, 72, 64, 7, 2), (11, 48, 48, 11, 0)]
        {
            let image = CursorImage {
                width,
                height,
                hot_x,
                hot_y,
                bgra: [42, 82, 142, 255].repeat((width * height) as usize),
                mask: Vec::new(),
            };
            let mut record = CursorPosition {
                mixr_visible: true,
                mixr_custom: true,
                mixr_shape: shape,
                mixr_image: Some(image),
                ..Default::default()
            };
            pointer.update(&record);
            let actual = mixr_media::cursor_bitmap(pointer.handle()).unwrap();
            assert_eq!(
                (actual.width, actual.height, actual.hot_x, actual.hot_y),
                (width, height, hot_x, hot_y)
            );
            assert_eq!(actual.bgra, record.mixr_image.take().unwrap().bgra);
            let cursor = pointer.handle();
            record.x = 32767;
            record.y = 16383;
            pointer.update(&record);
            assert_eq!(pointer.handle(), cursor);
        }
    }
}
