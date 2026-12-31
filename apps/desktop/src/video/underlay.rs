//! The direct-present child HWND is clipped around the floating controls.
//! Paint only the video behind those holes before egui blends the controls.
use eframe::egui::{
    Color32, ColorImage, Context, Rect, TextureHandle, TextureId, TextureOptions, Ui, pos2, vec2,
};
use mixr_media::Picture;

// Per axis, even if a very large desktop is streamed to a tiny window.
const LIMIT: usize = 192;

struct Region {
    target: Rect,
    uv: Rect,
    origin: [usize; 2],
    extent: [usize; 2],
    size: [usize; 2],
}

impl Region {
    fn new(image: Rect, overlay: Rect, pic: &Picture, scale: f32) -> Option<Self> {
        // Match surface::Layout's absolute edge rounding. Include a one-pixel
        // guard at the hole and a source texel for bilinear filtering.
        let snap = |r: Rect| {
            Rect::from_min_max(
                pos2((r.min.x * scale).round(), (r.min.y * scale).round()),
                pos2((r.max.x * scale).round(), (r.max.y * scale).round()),
            )
        };
        let image = snap(image);
        let overlay = snap(overlay);
        if !image.is_finite()
            || !image.is_positive()
            || !overlay.is_positive()
            || !overlay.intersect(image).is_positive()
        {
            return None;
        }
        let visible = overlay.expand(1.).intersect(image);
        let source = vec2(pic.width as f32, pic.height as f32);
        let map = |p| (p - image.min) * source / image.size();
        let start = map(visible.min);
        let end = map(visible.max);
        let lo = (start.floor() - vec2(1., 1.)).max(vec2(0., 0.));
        let hi = (end.ceil() + vec2(1., 1.)).min(source);
        let span = hi - lo;
        if span.x < 1. || span.y < 1. {
            return None;
        }
        let extent = [span.x as usize, span.y as usize];
        Some(Self {
            target: Rect::from_min_max(visible.min / scale, visible.max / scale),
            uv: Rect::from_min_max(
                ((start - lo) / span).to_pos2(),
                ((end - lo) / span).to_pos2(),
            ),
            origin: [lo.x as usize, lo.y as usize],
            extent,
            size: extent.map(|v| v.min(LIMIT)),
        })
    }

    fn sample(&self, pic: &Picture, dst: &mut Vec<u8>) {
        let [w, h] = self.size;
        let [left, top] = self.origin;
        let [width, height] = self.extent;
        dst.clear();
        dst.reserve(w * h * 4);
        let midpoint = |i, length, count| (2 * i + 1) * length / (2 * count);
        for y in 0..h {
            let row = top + midpoint(y, height, h);
            let offset = (row * pic.width as usize + left) * 4;
            let pixels = &pic.rgba[offset..offset + width * 4];
            if width == w {
                dst.extend_from_slice(pixels);
            } else {
                for x in 0..w {
                    let at = midpoint(x, width, w) * 4;
                    dst.extend_from_slice(&pixels[at..at + 4]);
                }
            }
        }
    }
}

#[derive(Default)]
struct Tile {
    texture: Option<TextureHandle>,
    raw: Vec<u8>,
    hdr: bool,
}
impl Tile {
    fn update(
        &mut self,
        ctx: &Context,
        region: &Region,
        pic: &Picture,
        bytes: &mut Vec<u8>,
    ) -> TextureId {
        let size = region.size;
        region.sample(pic, bytes);
        // Compare the sampled pixels, not frame pointers which the decoder
        // may recycle. An unchanged tile needs no conversion or GPU upload.
        if let Some(tex) = &self.texture
            && tex.size() == size
            && self.hdr == pic.hdr
            && self.raw == *bytes
        {
            return tex.id();
        }
        self.hdr = pic.hdr;
        self.raw.clone_from(bytes);
        if pic.hdr {
            *bytes = Picture {
                width: size[0] as u32,
                height: size[1] as u32,
                rgba: std::mem::take(bytes),
                hdr: true,
            }
            .into_sdr();
        }
        // DXGI_ALPHA_MODE_IGNORE also treats the underlying video as opaque.
        let pixels = bytes
            .chunks_exact(4)
            .map(|v| Color32::from_rgb(v[0], v[1], v[2]))
            .collect();
        let data = ColorImage::new(size, pixels);
        match &mut self.texture {
            Some(tex) => {
                if tex.size() == size {
                    tex.set_partial([0, 0], data, TextureOptions::LINEAR);
                } else {
                    tex.set(data, TextureOptions::LINEAR);
                }
                tex.id()
            }
            slot => slot
                .insert(ctx.load_texture("video inset", data, TextureOptions::LINEAR))
                .id(),
        }
    }
}

#[derive(Default)]
pub(super) struct Underlay {
    tiles: [Tile; 2],
    scratch: Vec<u8>,
}

impl Underlay {
    pub(super) fn paint(
        &mut self,
        ui: &Ui,
        image: Rect,
        pic: &Picture,
        overlays: [Option<Rect>; 2],
    ) {
        if pic.width > 16384
            || pic.height > 16384
            || pic.rgba.len() != (pic.width * pic.height * 4) as usize
        {
            return;
        }
        let scale = ui.ctx().pixels_per_point();
        for (tile, overlay) in self.tiles.iter_mut().zip(overlays) {
            if let Some(area) = overlay
                && let Some(region) = Region::new(image, area, pic, scale)
            {
                let id = tile.update(ui.ctx(), &region, pic, &mut self.scratch);
                ui.painter()
                    .image(id, region.target, region.uv, Color32::WHITE);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rect;

    #[test]
    fn physical_clip_and_source_align_at_fractional_dpi() {
        let pic = Picture {
            width: 1200,
            height: 720,
            hdr: false,
            rgba: vec![],
        };
        let image = rect(10., 42., 800., 480.);
        let overlay = rect(740., 54., 44., 44.);
        let region = Region::new(image, overlay, &pic, 1.5).unwrap();
        assert_eq!(region.origin, [1093, 16]);
        assert_eq!(region.extent, [70, 70]);
        assert_eq!((region.target.min.x * 1.5).round(), 1109.);
        assert_eq!((region.target.max.y * 1.5).round(), 148.);
        assert_eq!(region.uv.min, pos2(1. / 70., 1. / 70.));
        let at_edge = Region::new(image, rect(0., 40., 30., 20.), &pic, 1.5).unwrap();
        assert_eq!(at_edge.origin, [0, 0]);
        assert_eq!(at_edge.target.min, image.min);
        assert!(Region::new(image, rect(0., 0., 44., 40.), &pic, 1.5).is_none());
    }

    #[test]
    fn large_downscale_bounds_sampling_and_never_touches_padding() {
        let mut pic = Picture {
            width: 768,
            height: 384,
            hdr: false,
            rgba: vec![0; 768 * 384 * 4],
        };
        let image = rect(0., 0., 64., 32.);
        let region = Region::new(image, image, &pic, 2.).unwrap();
        assert_eq!(region.size, [LIMIT, LIMIT]);
        let at = 4 * (768 + 2);
        pic.rgba[at..at + 4].copy_from_slice(&[1, 2, 3, 4]);
        let mut samples = Vec::new();
        region.sample(&pic, &mut samples);
        assert_eq!(samples.len(), 4 * LIMIT * LIMIT);
        assert_eq!(&samples[..4], &[1, 2, 3, 4]);
    }

    #[test]
    fn texture_reused_for_static_and_hdr_regions() {
        let ctx = Context::default();
        let mut tile = Tile::default();
        let mut scratch = Vec::new();
        let mut pic = Picture {
            width: 128,
            height: 64,
            hdr: false,
            rgba: vec![0; 128 * 64 * 4],
        };
        let r = Region::new(rect(0., 0., 128., 64.), rect(30., 20., 16., 16.), &pic, 1.).unwrap();
        let mut update = |pic: &Picture| {
            let id = tile.update(&ctx, &r, pic, &mut scratch);
            let deltas = ctx.tex_manager().write().take_delta();
            let upload = deltas.set.iter().find(|(tid, _)| *tid == id);
            if let Some((_, delta)) = upload {
                let eframe::egui::ImageData::Color(pixels) = &delta.image;
                assert!(pixels.pixels.iter().all(|c| c.a() == 255));
            }
            (id, upload.map(|(_, d)| d.pos))
        };
        let (id, first) = update(&pic);
        assert_eq!(first, Some(None));
        pic.rgba[0] = 255;
        assert_eq!(update(&pic), (id, None));
        pic.rgba[(128 * 30 + 36) * 4] = 200;
        assert_eq!(update(&pic), (id, Some(Some([0, 0]))));
        pic.hdr = true;
        assert_eq!(update(&pic), (id, Some(Some([0, 0]))));
        assert_eq!(update(&pic), (id, None));
        assert_eq!(tile.raw.len(), 20 * 20 * 4);
        // A cache hit stops before conversion. The sampling buffer is still raw HDR.
        assert_eq!(scratch, tile.raw);
    }
}
