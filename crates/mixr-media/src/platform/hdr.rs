//! scRGB (80 nits at 1.0) to BT.2020 ST 2084 in 10-bit P010. The UI's
//! 8-bit RGBA surface receives a tone-mapped rendition of HDR frames.
use crate::invalid;
use std::{io, sync::OnceLock};

fn linear(bits: u16) -> f32 {
    let exponent = ((bits >> 10) & 31) as i32;
    if exponent == 31 {
        return 0.;
    }
    let mantissa = (bits & 1023) as f32 + if exponent == 0 { 0. } else { 1024. };
    let v = mantissa * 2f32.powi(exponent.max(1) - 25);
    if bits & 32768 != 0 { -v } else { v }
}
fn pq(v: f32) -> f32 {
    let y = v.powf(2610. / 16384.);
    ((3424. / 4096. + 2413. / 128. * y) / (1. + 2392. / 128. * y)).powf(2523. / 32.)
}
fn unpq(v: f32) -> f32 {
    let y = v.powf(32. / 2523.);
    ((y - 3424. / 4096.).max(0.) / (2413. / 128. - 2392. / 128. * y)).powf(16384. / 2610.) * 125.
}

struct Tables {
    half: Vec<f32>,
    pq: Vec<f32>,
    linear: Vec<f32>,
}
impl Tables {
    fn get() -> &'static Self {
        static LOOKUP: OnceLock<Tables> = OnceLock::new();
        LOOKUP.get_or_init(|| Self {
            half: (0..=u16::MAX).map(linear).collect(),
            pq: (0..=u16::MAX).map(|i| pq(i as f32 / 65535.)).collect(),
            linear: (0..=u16::MAX).map(|i| unpq(i as f32 / 65535.)).collect(),
        })
    }
    fn encode(&self, v: f32) -> f32 {
        self.pq[(v * 65535. / 125.).clamp(0., 65535.) as usize]
    }
    fn decode(&self, v: f32) -> f32 {
        self.linear[(v * 65535.).clamp(0., 65535.) as usize]
    }
}

#[cfg(test)]
pub(super) fn p010(rgba16f: &[u8], width: usize, height: usize) -> Vec<u8> {
    encode(rgba16f, width, height, false)
}
pub(super) fn encode(rgba16f: &[u8], width: usize, height: usize, full: bool) -> Vec<u8> {
    let lut = Tables::get();
    let mut dst = vec![0; width * height * if full { 6 } else { 3 }];
    let mut write = |pos: usize, value: f32| {
        let code = (value.round().clamp(0., 1023.) as u16) << if full { 0 } else { 6 };
        dst[pos * 2..pos * 2 + 2].copy_from_slice(&code.to_le_bytes());
    };
    for y in (0..height).step_by(2) {
        for x in (0..width).step_by(2) {
            let first = y * width + x;
            let (mut u, mut v) = (0., 0.);
            for i in [first, first + 1, first + width, first + width + 1] {
                let value = |channel: usize| {
                    let j = i * 8 + channel * 2;
                    lut.half[u16::from_le_bytes([rgba16f[j], rgba16f[j + 1]]) as usize]
                };
                let (r, g, b) = (value(0), value(1), value(2));
                let red = lut.encode(0.627404 * r + 0.329283 * g + 0.043313 * b);
                let green = lut.encode(0.069097 * r + 0.919540 * g + 0.011363 * b);
                let blue = lut.encode(0.016391 * r + 0.088013 * g + 0.895596 * b);
                let luma = 0.2627 * red + 0.6780 * green + 0.0593 * blue;
                write(i, 64. + 876. * luma);
                if full {
                    write(width * height + i, 512. + 896. * (blue - luma) / 1.8814);
                    write(2 * width * height + i, 512. + 896. * (red - luma) / 1.4746);
                }
                u += (blue - luma) / 1.8814;
                v += (red - luma) / 1.4746;
            }
            if full {
                continue;
            }
            let j = width * height + y / 2 * width + x;
            write(j, 512. + 224. * u);
            write(j + 1, 512. + 224. * v);
        }
    }
    dst
}

pub(super) fn rgba(
    data: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    ten: bool,
) -> io::Result<Vec<u8>> {
    let bytes = if ten { 2 } else { 1 };
    if stride < width * bytes || stride > 65536 || data.len() < stride * height * 3 / 2 {
        return Err(invalid("truncated HDR picture"));
    }
    let value = |i| {
        if ten {
            (u16::from_le_bytes([data[i], data[i + 1]]) >> 6) as f32
        } else {
            (data[i] as f32) * 4.
        }
    };
    Ok(convert(width, height, |x, y| {
        let uv = (height + y / 2) * stride + (x & !1) * bytes;
        (value(y * stride + x * bytes), value(uv), value(uv + bytes))
    }))
}
pub(super) fn planar_rgba(data: &[u8], width: usize, height: usize, full: bool) -> Vec<u8> {
    let sample = |i: usize| u16::from_le_bytes([data[2 * i], data[2 * i + 1]]) as f32;
    convert(width, height, |x, y| {
        let i = y * width + x;
        let j = if full {
            i
        } else {
            (y / 2) * (width / 2) + x / 2
        };
        (
            sample(i),
            sample(width * height + j),
            sample(width * height + width * height / if full { 1 } else { 4 } + j),
        )
    })
}
fn convert(
    width: usize,
    height: usize,
    sample: impl Fn(usize, usize) -> (f32, f32, f32),
) -> Vec<u8> {
    let lut = Tables::get();
    let mut out = vec![255; width * height * 4];
    for y in 0..height {
        for x in 0..width {
            let (luma, u, v) = sample(x, y);
            let luma = (luma - 64.) / 876.;
            let u = (u - 512.) / 896.;
            let v = (v - 512.) / 896.;
            let r = lut.decode(luma + 1.4746 * v);
            let g = lut.decode(luma - 0.164553 * u - 0.571353 * v);
            let b = lut.decode(luma + 1.8814 * u);
            let c = [
                1.660491 * r - 0.587641 * g - 0.072850 * b,
                -0.124550 * r + 1.132900 * g - 0.008349 * b,
                -0.018151 * r - 0.100579 * g + 1.118730 * b,
            ];
            // Preserve hue in highlights and reserve some headroom above paper white.
            let peak = c.into_iter().fold(0f32, f32::max);
            let scale = 1. / (1. + peak * 0.25);
            let offset = (y * width + x) * 4;
            for (dst, channel) in out[offset..offset + 3].iter_mut().zip(c) {
                let linear = (channel * scale).clamp(0., 1.);
                let srgb = if linear <= 0.0031308 {
                    12.92 * linear
                } else {
                    1.055 * linear.powf(1. / 2.4) - 0.055
                };
                *dst = (srgb * 255.).round() as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn black_and_paper_white() {
        assert_eq!(linear(0xbc00), -1.);
        assert_eq!(linear(0x7c00), 0.);
        assert_eq!(linear(0x3c00), 1.);
        for (value, range) in [(0u16, 0..=1), (0x3c00, 225..=235)] {
            let source = value.to_le_bytes().repeat(4 * 4 * 4);
            let encoded = p010(&source, 4, 4);
            assert_eq!(encoded.len(), 48);
            let output = rgba(&encoded, 4, 4, 8, true).unwrap();
            assert!(range.contains(&output[0]), "{}", output[0]);
            assert!(output[0].abs_diff(output[1]) < 3);
            assert!(output[1].abs_diff(output[2]) < 3);
        }
    }
}
