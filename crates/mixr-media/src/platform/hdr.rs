//! Convert scRGB (80 nits at 1.0) to packed PQ / BT.2020 X2BGR10LE.
//! The encoder handles scaling and chroma subsampling from this RGB source.
use super::CursorBitmap;
use crate::Area;
use std::sync::OnceLock;

fn linear(bits: u16) -> f32 {
    let exponent = ((bits >> 10) & 31) as i32;
    if exponent == 31 {
        return 0.;
    }
    let mantissa = (bits & 1023) as f32 + if exponent == 0 { 0. } else { 1024. };
    let v = mantissa * 2f32.powi(exponent.max(1) - 25);
    if bits & 32768 != 0 { -v } else { v }
}

struct Tables {
    half: Vec<f32>,
    codes: Vec<u16>,
    decoded: [f32; 1024],
}

impl Tables {
    fn get() -> &'static Self {
        static TABLES: OnceLock<Tables> = OnceLock::new();
        TABLES.get_or_init(|| Self {
            half: (0..=u16::MAX).map(linear).collect(),
            decoded: std::array::from_fn(|i| {
                let e = (i as f64 / 1023.).powf(32. / 2523.);
                let v = (e - 3424. / 4096.).max(0.) / (2413. / 128. - 2392. / 128. * e);
                (v.powf(16384. / 2610.) * 10000. / 80.) as f32
            }),
            codes: (0..=u16::MAX)
                .map(|i| {
                    let x = (f64::from(i) / 65535.).powf(2610. / 16384.);
                    let y = ((3424. / 4096. + 2413. / 128. * x) / (1. + 2392. / 128. * x))
                        .powf(2523. / 32.);
                    (y * 1023.).round() as u16
                })
                .collect(),
        })
    }

    fn code(&self, v: f32) -> u32 {
        self.codes[(v * (65535. * 80. / 10000.)).clamp(0., 65535.) as usize] as u32
    }

    fn pack(&self, rgb: [f32; 3]) -> u32 {
        0xc0000000 | (self.code(rgb[2]) << 20) | (self.code(rgb[1]) << 10) | self.code(rgb[0])
    }
}

fn bt2020(r: f32, g: f32, b: f32) -> [f32; 3] {
    [
        0.627404 * r + 0.329283 * g + 0.043313 * b,
        0.069097 * r + 0.919540 * g + 0.011363 * b,
        0.016391 * r + 0.088013 * g + 0.895596 * b,
    ]
}

pub(super) fn convert_row(rgba16f: &[u8], packed: &mut [u8]) {
    debug_assert_eq!(rgba16f.len(), 2 * packed.len());
    let lut = Tables::get();
    for (src, dst) in rgba16f.chunks_exact(8).zip(packed.chunks_exact_mut(4)) {
        let channel = |n: usize| lut.half[u16::from_le_bytes([src[n], src[n + 1]]) as usize];
        let (r, g, b) = (channel(0), channel(2), channel(4));
        let pixel = lut.pack(bt2020(r, g, b));
        dst.copy_from_slice(&pixel.to_le_bytes());
    }
}

/// Blend only the clipped cursor rectangle in linear light, leaving the
/// cached cursor-free desktop and the encoder padding untouched.
pub(super) fn draw_pointer(pixels: &mut [u8], area: Area, x: i32, y: i32, icon: &CursorBitmap) {
    let lut = Tables::get();
    let left = i64::from(x) - i64::from(area.x) - i64::from(icon.hot_x);
    let top = i64::from(y) - i64::from(area.y) - i64::from(icon.hot_y);
    for (i, bgra) in icon.bgra.chunks_exact(4).enumerate() {
        let x = left + i as i64 % i64::from(icon.width);
        let y = top + i as i64 / i64::from(icon.width);
        if !(0..i64::from(area.width)).contains(&x) || !(0..i64::from(area.height)).contains(&y) {
            continue;
        }
        let at = (y as usize * area.width as usize + x as usize) * 4;
        let dst = &mut pixels[at..at + 4];
        let src = u32::from_le_bytes(dst[..].try_into().unwrap());
        let background = [0, 10, 20].map(|shift| lut.decoded[((src >> shift) & 1023u32) as usize]);
        let color = if icon.mask.get(i) == Some(&255) {
            // AND + XOR cursors (e.g. the I-beam) use transparent and inverted pixels.
            if bgra[..3] == [0; 3] {
                continue;
            }
            std::array::from_fn(|c| {
                if bgra[2 - c] == 0 {
                    background[c]
                } else {
                    (1. - background[c]).max(0.)
                }
            })
        } else {
            let alpha = if icon.mask.is_empty() { bgra[3] } else { 255 };
            if alpha == 0 {
                continue;
            }
            let channel = |v: u8| {
                // GetDIBits returns straight (unassociated) cursor colors.
                let v = f32::from(v) / 255.;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            let fg = bt2020(channel(bgra[2]), channel(bgra[1]), channel(bgra[0]));
            let a = f32::from(alpha) / 255.;
            std::array::from_fn(|c| fg[c] * a + background[c] * (1. - a))
        };
        dst.copy_from_slice(&lut.pack(color).to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pointer_clips_at_hotspot_and_preserves_transparency_and_padding() {
        let area = Area {
            x: -4,
            y: 40,
            width: 3,
            height: 1,
        };
        let white = Tables::get().pack([1.; 3]).to_le_bytes();
        let black = Tables::get().pack([0.; 3]).to_le_bytes();
        let mut data = [black, black, white, [19; 4]].concat();
        let mut icon = CursorBitmap {
            width: 4,
            height: 1,
            hot_x: 1,
            hot_y: 0,
            bgra: vec![0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0, 255],
            mask: vec![],
        };
        draw_pointer(&mut data, area, -4, 40, &icon);
        assert_eq!(data, [white, black, black, [19; 4]].concat());
        icon.mask = vec![255; 4];
        draw_pointer(&mut data, area, -3, 40, &icon);
        assert_eq!(data, [white, white, black, [19; 4]].concat());
        draw_pointer(&mut data, area, i32::MAX, 41, &icon);
        assert_eq!(data, [white, white, black, [19; 4]].concat());
    }

    #[test]
    fn partially_transparent_color_is_blended_once_in_linear_light() {
        let area = Area {
            width: 1,
            height: 1,
            ..Default::default()
        };
        let mut pixel = [0; 4];
        let icon = CursorBitmap {
            width: 1,
            height: 1,
            hot_x: 0,
            hot_y: 0,
            bgra: vec![0, 0, 128, 128],
            mask: vec![],
        };
        draw_pointer(&mut pixel, area, 0, 0, &icon);
        let red = 0.2158605 * 128. / 255.;
        assert_eq!(pixel, Tables::get().pack(bt2020(red, 0., 0.)).to_le_bytes());
    }

    #[test]
    fn packed_hdr_matches_capture_layout() {
        assert_eq!(linear(0xbc00), -1.);
        assert_eq!(linear(0x7c00), 0.);
        assert_eq!(linear(0x3c00), 1.);
        let one = 0x3c00u16;
        let source = [0, 0, 0, one, one, one, one, one, one, 0, 0, one]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        let mut output = [0; 12];
        convert_row(&source, &mut output);
        let expected: [u32; 3] = [
            0xc0000000,
            0xc0000000 | (497 << 20) | (497 << 10) | 497,
            0xc0000000 | (164 << 20) | (260 << 10) | 451,
        ];
        for (actual, value) in output.chunks_exact(4).zip(expected) {
            assert_eq!(actual, value.to_le_bytes());
        }
    }
}
