//! H.264 high-profile fallback for full chroma and ten-bit capture. The
//! standard Annex B bitstream is carried in the existing video envelope.
use super::{
    codec::{Picture, check_size},
    hdr,
};
use crate::{Frame, Op, invalid};
use oxideav_core::{
    CodecId, CodecParameters, Decoder, Encoder, Frame as AvFrame, Packet, PixelFormat, Rational,
    TimeBase, VideoFrame, VideoPlane,
};
use oxideav_h264::{
    nal::{AnnexBSplitter, parse_nal_unit},
    sps::Sps,
};
use std::io;

pub(super) struct Software {
    inner: Box<dyn Encoder>,
    width: u32,
    height: u32,
    ten: bool,
    full: bool,
}
impl Software {
    pub fn new(w: u32, h: u32, fps: u32, rate: u32, ten: bool, full: bool) -> io::Result<Self> {
        check_size(w, h)?;
        if w > 8176 || h > 8176 || fps == 0 {
            return Err(invalid("software video format out of bounds"));
        }
        let mut params = CodecParameters::video(CodecId::new("h264"));
        params.width = Some(w);
        params.height = Some(h);
        params.frame_rate = Some(Rational::new(fps as i64, 1));
        params.pixel_format = Some(match (ten, full) {
            (false, false) => PixelFormat::Yuv420P,
            (false, true) => PixelFormat::Yuv444P,
            (true, true) => PixelFormat::Yuv444P10Le,
            (true, false) => PixelFormat::Yuv420P10Le,
        });
        // The high-profile path is constant QP. Scale its quality by the
        // target bits per pixel instead of silently dropping chroma.
        let bpp = (rate as f64 * 1000.) / (w as f64 * h as f64 * fps as f64);
        let qp = (26. - 6. * (bpp / 0.15).log2()).round().clamp(12., 42.) as i32;
        params.options = params
            .options
            .set("gop", (fps * 2).to_string())
            .set("qp", qp.to_string());
        let inner = oxideav_h264::h264_encoder::make_encoder(&params).map_err(io::Error::other)?;
        Ok(Self {
            inner,
            width: w,
            height: h,
            ten,
            full,
        })
    }
    pub fn encode(&mut self, data: &[u8]) -> io::Result<Frame> {
        let w = self.width as usize;
        let size = w * self.height as usize;
        let bytes = if self.ten { 2 } else { 1 };
        let mut planes = Vec::with_capacity(3);
        if self.full {
            if data.len() != size * bytes * 3 {
                return Err(invalid("bad full chroma planes"));
            }
            for part in data.chunks_exact(size * bytes) {
                planes.push(VideoPlane {
                    stride: w * bytes,
                    data: part.to_vec(),
                });
            }
        } else {
            if data.len() != size * bytes * 3 / 2 {
                return Err(invalid("bad semiplanar picture"));
            }
            let (y, uv) = data.split_at(size * bytes);
            let planar = |src: &[u8], step: usize| {
                if self.ten {
                    src.chunks_exact(2)
                        .step_by(step)
                        .flat_map(|v| (u16::from_le_bytes([v[0], v[1]]) >> 6).to_le_bytes())
                        .collect()
                } else {
                    src.iter().copied().step_by(step).collect()
                }
            };
            planes.push(VideoPlane {
                stride: w * bytes,
                data: planar(y, 1),
            });
            for n in 0..2 {
                planes.push(VideoPlane {
                    stride: w * bytes / 2,
                    data: planar(&uv[n * bytes..], 2),
                });
            }
        }
        self.inner
            .send_frame(&AvFrame::Video(VideoFrame { pts: None, planes }))
            .map_err(io::Error::other)?;
        let packet = self.inner.receive_packet().map_err(io::Error::other)?;
        if packet.data.len() > Op::Video.max_len() {
            return Err(invalid("compressed frame too large"));
        }
        let format = 0x01000000
            | ((self.full as i32) << 16)
            | ((self.ten as i32) << 17)
            | ((packet.flags.keyframe as i32) << 18);
        Ok(Frame::new(Op::Video, format, 0, packet.data))
    }
}

pub(super) struct Reader {
    inner: Box<dyn Decoder>,
    pub flags: i32,
}
impl Reader {
    pub fn new(flags: i32) -> io::Result<Self> {
        let p = CodecParameters::video(CodecId::new("h264"));
        let inner = oxideav_h264::h264_decoder::make_decoder(&p).map_err(io::Error::other)?;
        Ok(Self { inner, flags })
    }
    pub fn decode(&mut self, frame: &Frame) -> io::Result<Option<Picture>> {
        let ten = self.flags & 2 != 0;
        let full = self.flags & 1 != 0;
        for raw in AnnexBSplitter::new(&frame.data) {
            if raw.first().is_some_and(|b| b & 31 == 7) {
                if raw.len() > 65536 {
                    return Err(invalid("oversized SPS"));
                }
                let nal = parse_nal_unit(raw).map_err(|_| invalid("bad parameter set"))?;
                let sps = Sps::parse(&nal.rbsp).map_err(|_| invalid("invalid SPS"))?;
                check_size(sps.pic_width_in_mbs() * 16, sps.frame_height_in_mbs() * 16)?;
                if sps.chroma_format_idc != if full { 3 } else { 1 }
                    || sps.bit_depth_luma_minus8 != if ten { 2 } else { 0 }
                    || sps.max_num_ref_frames > 16
                {
                    return Err(invalid("incompatible video format"));
                }
            }
        }
        let packet = Packet::new(0, TimeBase::new(1, 60), frame.data.clone())
            .with_keyframe(frame.a & (1 << 18) != 0);
        self.inner.send_packet(&packet).map_err(io::Error::other)?;
        // Each MIXR packet is a complete access unit without B pictures.
        // Drain the output queue while retaining the reference picture store.
        self.inner.flush().map_err(io::Error::other)?;
        let image = loop {
            match self.inner.receive_frame() {
                Ok(AvFrame::StreamParams(_)) => continue,
                Ok(AvFrame::Video(v)) => break v,
                Err(oxideav_core::Error::NeedMore) => return Ok(None),
                _ => return Err(invalid("invalid H.264 picture")),
            }
        };
        let params = self
            .inner
            .output_params()
            .ok_or_else(|| invalid("missing video parameters"))?;
        let (width, height) = (params.width.unwrap_or(0), params.height.unwrap_or(0));
        check_size(width, height)?;
        let planes = image.image_planes();
        if planes.len() != 3 {
            return Err(invalid("invalid video planes"));
        }
        let (w, h) = (width as usize, height as usize);
        let bytes = if ten { 2 } else { 1 };
        let mut data = Vec::with_capacity(w * h * 3 * bytes);
        for (idx, plane) in planes.iter().enumerate() {
            let sub = if idx == 0 || full { 1 } else { 2 };
            let row_size = w * bytes / sub;
            if plane.stride < row_size || plane.data.len() / plane.stride < h / sub {
                return Err(invalid("invalid video plane stride"));
            }
            for row in plane.data.chunks_exact(plane.stride).take(h / sub) {
                data.extend_from_slice(&row[..row_size]);
            }
        }
        let rgba = if ten {
            hdr::planar_rgba(&data, w, h, full)
        } else {
            let mut result = vec![255; w * h * 4];
            for i in 0..w * h {
                let j = if full {
                    i
                } else {
                    (i / w / 2) * (w / 2) + (i % w) / 2
                };
                let y = 298 * (data[i] as i32 - 16) + 128;
                let u = data[w * h + j] as i32 - 128;
                let v = data[w * h + w * h / if full { 1 } else { 4 } + j] as i32 - 128;
                let byte = |v: i32| (v >> 8).clamp(0, 255) as u8;
                result[4 * i..4 * i + 3].copy_from_slice(&[
                    byte(y + 459 * v),
                    byte(y - 55 * u - 136 * v),
                    byte(y + 541 * u),
                ]);
            }
            result
        };
        Ok(Some(Picture {
            width,
            height,
            rgba,
        }))
    }
}

pub(super) fn full_chroma(bgra: &[u8]) -> Vec<u8> {
    let n = bgra.len() / 4;
    let mut yuv = vec![0; 3 * n];
    for (i, p) in bgra.chunks_exact(4).enumerate() {
        let (r, g, b) = (p[2] as i32, p[1] as i32, p[0] as i32);
        let byte = |v: i32| ((v + 128) >> 8).clamp(0, 255) as u8;
        yuv[i] = byte(47 * r + 157 * g + 16 * b + 16 * 256);
        yuv[n + i] = byte(-26 * r - 86 * g + 112 * b + 128 * 256);
        yuv[2 * n + i] = byte(112 * r - 102 * g - 10 * b + 128 * 256);
    }
    yuv
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn high_profiles() {
        for flags in [1, 2, 3] {
            let (ten, full) = (flags & 2 != 0, flags & 1 != 0);
            let mut tx = Software::new(160, 120, 60, 4096, ten, full).unwrap();
            let mut rx = super::super::codec::Decoder::new();
            let planes = if ten {
                hdr::encode(
                    &0x3c00u16.to_le_bytes().repeat(160 * 120 * 4),
                    160,
                    120,
                    full,
                )
            } else {
                full_chroma(&[23, 144, 212, 255].repeat(160 * 120))
            };
            let mut seen = 0;
            for _ in 0..3 {
                let packet = tx.encode(&planes).unwrap();
                if let Some(pic) = rx.decode(&packet).unwrap() {
                    assert_eq!((pic.width, pic.height), (160, 120));
                    assert!(pic.rgba[0] > 195, "{}", pic.rgba[0]);
                    if !ten {
                        assert!(pic.rgba[2] < 42);
                    }
                    seen += 1;
                }
            }
            assert_eq!(seen, 3, "missing frames for flags {flags}");
        }
    }
}
