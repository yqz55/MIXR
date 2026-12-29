use crate::invalid;
use std::io;

#[inline]
fn byte(v: i32) -> u8 {
    (v >> 8).clamp(0, 255) as u8
}

/// BT.709 limited range with 2x2 chroma filtering. Input is top-down BGRA.
pub(super) fn nv12(bgra: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut out = vec![0; width * height * 3 / 2];
    let (luma, chroma) = out.split_at_mut(width * height);
    for y in (0..height).step_by(2) {
        for x in (0..width).step_by(2) {
            let mut rgb = [0; 3];
            let i = y * width + x;
            for k in [i, i + 1, i + width, i + width + 1] {
                let (r, g, b) = (
                    bgra[k * 4 + 2] as i32,
                    bgra[k * 4 + 1] as i32,
                    bgra[k * 4] as i32,
                );
                luma[k] = byte(47 * r + 157 * g + 16 * b + 128 + 16 * 256);
                rgb[0] += r;
                rgb[1] += g;
                rgb[2] += b;
            }
            let [r, g, b] = rgb;
            let j = y / 2 * width + x;
            chroma[j] = byte((-26 * r - 86 * g + 112 * b) / 4 + 128 + 128 * 256);
            chroma[j + 1] = byte((112 * r - 102 * g - 10 * b) / 4 + 128 + 128 * 256);
        }
    }
    out
}

pub(super) fn rgba(data: &[u8], width: usize, height: usize, stride: usize) -> io::Result<Vec<u8>> {
    if stride < width || stride > 65536 || data.len() < stride * height * 3 / 2 {
        return Err(invalid("truncated NV12 picture"));
    }
    let mut out = vec![255; width * height * 4];
    let (luma, chroma) = data.split_at(stride * height);
    for y in 0..height {
        for x in 0..width {
            let i = (y * width + x) * 4;
            let j = y / 2 * stride + (x & !1);
            let light = 298 * (luma[y * stride + x] as i32 - 16) + 128;
            let u = chroma[j] as i32 - 128;
            let v = chroma[j + 1] as i32 - 128;
            out[i] = byte(light + 459 * v);
            out[i + 1] = byte(light - 55 * u - 136 * v);
            out[i + 2] = byte(light + 541 * u);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn yuv_conversion() {
        for (r, g, b) in [(230, 17, 9), (12, 55, 108), (0, 0, 0), (255, 255, 255)] {
            let picture = nv12(&[b, g, r, 255].repeat(16), 4, 4);
            let out = rgba(&picture, 4, 4, 4).unwrap();
            for (&actual, expected) in out.iter().zip([r, g, b, 255].into_iter().cycle()) {
                assert!(actual.abs_diff(expected) <= 2);
            }
            assert!(rgba(&picture[..23], 4, 4, 4).is_err());
        }
    }
}
