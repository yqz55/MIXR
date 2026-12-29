//! Synchronous Media Foundation transforms. COM objects remain on the owner
//! thread and are released before its apartment is uninitialized.
use super::{Apartment, optional};
use crate::{Frame, Op, invalid};
use std::{io, mem::ManuallyDrop, ptr};
use windows::{
    Win32::{
        Media::MediaFoundation::*,
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
            Variant::VARIANT,
        },
    },
    core::{GUID, Interface, Type},
};

const MAX_PIXELS: u64 = 8192 * 4320;

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub(super) fn check_size(w: u32, h: u32) -> io::Result<()> {
    if !(16..=16384).contains(&w)
        || !(16..=16384).contains(&h)
        || w as u64 * h as u64 > MAX_PIXELS
        || (w | h) & 1 != 0
    {
        return Err(invalid("invalid video dimensions"));
    }
    Ok(())
}

struct Foundation {
    _apartment: Apartment,
    api: &'static optional::MediaFoundation,
}
impl Foundation {
    fn start() -> io::Result<Self> {
        let api = optional::media().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "Windows Media Foundation 不可用，请使用 H.264 软件编解码或安装系统媒体功能。",
            )
        })?;
        let com = Apartment::init()?;
        unsafe { (api.startup)(MF_VERSION, MFSTARTUP_LITE) }
            .ok()
            .map_err(io::Error::other)?;
        Ok(Self {
            _apartment: com,
            api,
        })
    }

    fn media_type(&self, subtype: GUID) -> windows::core::Result<IMFMediaType> {
        unsafe {
            let mut raw = ptr::null_mut();
            (self.api.create_type)(&mut raw).ok()?;
            let kind = IMFMediaType::from_abi(raw)?;
            kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            kind.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
            Ok(kind)
        }
    }

    fn sample(&self, capacity: u32, alignment: u32) -> windows::core::Result<IMFSample> {
        unsafe {
            let mut raw = ptr::null_mut();
            (self.api.create_sample)(&mut raw).ok()?;
            let sample = IMFSample::from_abi(raw)?;
            let mut raw = ptr::null_mut();
            (self.api.create_buffer)(capacity, alignment.saturating_sub(1), &mut raw).ok()?;
            let buffer = IMFMediaBuffer::from_abi(raw)?;
            sample.AddBuffer(&buffer)?;
            Ok(sample)
        }
    }
}
impl Drop for Foundation {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.api.shutdown)();
        }
    }
}
fn dimensions(
    kind: &IMFMediaType,
    w: u32,
    h: u32,
    fps: u32,
    hdr: bool,
) -> windows::core::Result<()> {
    unsafe {
        kind.SetUINT64(&MF_MT_FRAME_SIZE, (w as u64) << 32 | h as u64)?;
        kind.SetUINT64(&MF_MT_FRAME_RATE, (fps as u64) << 32 | 1)?;
        kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
        kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        if hdr {
            kind.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT2020_10.0 as u32)?;
            kind.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT2020.0 as u32)?;
            kind.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_2084.0 as u32)?;
        } else {
            kind.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        }
        Ok(())
    }
}
struct Transform {
    inner: IMFTransform,
    mf: Foundation,
    duration: i64,
    time: i64,
    hdr: bool,
}

impl Transform {
    fn new(class: &GUID, fps: u32, hdr: bool) -> io::Result<Self> {
        let mf = Foundation::start()?;
        let inner: IMFTransform = unsafe { CoCreateInstance(class, None, CLSCTX_INPROC_SERVER) }
            .map_err(io::Error::other)?;
        unsafe {
            if let Ok(attrs) = inner.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            if let Ok(api) = inner.cast::<ICodecAPI>() {
                let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
            }
        }
        Ok(Self {
            inner,
            mf,
            time: 0,
            duration: 10_000_000 / i64::from(fps),
            hdr,
        })
    }
    fn start(&self) -> io::Result<()> {
        unsafe {
            self.inner
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(io::Error::other)?;
            self.inner
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(io::Error::other)?;
        }
        Ok(())
    }
    fn push(&mut self, bytes: &[u8]) -> windows::core::Result<()> {
        unsafe {
            let input = self.mf.sample(bytes.len() as u32, 32)?;
            let buffer = input.GetBufferByIndex(0)?;
            let mut p = ptr::null_mut();
            buffer.Lock(&mut p, None, None)?;
            // Capacity was allocated above from the entire source slice.
            ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes.len() as u32)?;
            input.SetSampleTime(self.time)?;
            input.SetSampleDuration(self.duration)?;
            self.time += self.duration;
            self.inner.ProcessInput(0, &input, 0)
        }
    }

    fn select_output(&self) -> io::Result<()> {
        unsafe {
            let mut nv12 = None;
            for i in 0..64 {
                let Ok(ty) = self.inner.GetOutputAvailableType(0, i) else {
                    break;
                };
                let subtype = ty.GetGUID(&MF_MT_SUBTYPE).ok();
                if subtype == Some(MFVideoFormat_NV12)
                    || (self.hdr && subtype == Some(MFVideoFormat_P010))
                {
                    let size = ty.GetUINT64(&MF_MT_FRAME_SIZE).map_err(io::Error::other)?;
                    check_size((size >> 32) as u32, size as u32)?;
                    if self.hdr && subtype == Some(MFVideoFormat_NV12) {
                        nv12 = Some(ty);
                        continue;
                    }
                    self.inner
                        .SetOutputType(0, &ty, 0)
                        .map_err(io::Error::other)?;
                    return Ok(());
                }
            }
            if let Some(ty) = nv12 {
                return self
                    .inner
                    .SetOutputType(0, &ty, 0)
                    .map_err(io::Error::other);
            }
        }
        Err(invalid("decoder does not support NV12"))
    }

    fn pull(&self, decoding: bool) -> io::Result<Option<(Vec<u8>, bool)>> {
        let max = if decoding {
            MAX_PIXELS as u32 * if self.hdr { 4 } else { 2 }
        } else {
            Op::Video.max_len() as u32
        };
        for _ in 0..3 {
            unsafe {
                let info = self
                    .inner
                    .GetOutputStreamInfo(0)
                    .map_err(io::Error::other)?;
                if info.cbSize > max {
                    return Err(invalid("oversized video sample"));
                }
                let output = if info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
                    Some(
                        self.mf
                            .sample(info.cbSize.max(1), info.cbAlignment)
                            .map_err(io::Error::other)?,
                    )
                } else {
                    None
                };
                let mut out = [MFT_OUTPUT_DATA_BUFFER {
                    pSample: ManuallyDrop::new(output),
                    ..Default::default()
                }];
                let mut status = 0;
                let result = self.inner.ProcessOutput(0, &mut out, &mut status);
                // Both fields transfer ownership to us even on format changes.
                let sample = ManuallyDrop::take(&mut out[0].pSample);
                ManuallyDrop::drop(&mut out[0].pEvents);
                match result {
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE && decoding => {
                        self.select_output()?;
                        continue;
                    }
                    Err(e) => return Err(io::Error::other(e)),
                    Ok(()) => {}
                }
                let Some(sample) = sample else {
                    return Ok(None);
                };
                let buffer = sample
                    .ConvertToContiguousBuffer()
                    .map_err(io::Error::other)?;
                let len = buffer.GetCurrentLength().map_err(io::Error::other)?;
                if len == 0 || len > max {
                    return Err(invalid("invalid output buffer size"));
                }
                let mut data = vec![0u8; len as usize];
                let mut p = ptr::null_mut();
                buffer.Lock(&mut p, None, None).map_err(io::Error::other)?;
                ptr::copy_nonoverlapping(p, data.as_mut_ptr(), data.len());
                buffer.Unlock().map_err(io::Error::other)?;
                let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
                return Ok(Some((data, key)));
            }
        }
        Err(invalid("unstable decoder format"))
    }
}

pub(super) struct Encoder {
    transform: Transform,
    width: u32,
    height: u32,
}
pub(super) enum VideoEncoder {
    System(Encoder),
    Software(super::software::Software),
}
impl VideoEncoder {
    pub fn new(w: u32, h: u32, fps: u32, kbps: u32, hdr: bool, full: bool) -> io::Result<Self> {
        if !full && let Ok(transform) = Encoder::new(w, h, fps, kbps, hdr) {
            return Ok(Self::System(transform));
        }
        Ok(Self::Software(super::software::Software::new(
            w, h, fps, kbps, hdr, full,
        )?))
    }
    pub fn encode(&mut self, data: &[u8]) -> io::Result<Option<Frame>> {
        match self {
            Self::System(codec) => codec.encode(data),
            Self::Software(codec) => codec.encode(data).map(Some),
        }
    }
}
impl Encoder {
    pub(super) fn new(w: u32, h: u32, fps: u32, kbps: u32, hdr: bool) -> io::Result<Self> {
        check_size(w, h)?;
        if !(1..=240).contains(&fps) || !(500..=500_000).contains(&kbps) {
            return Err(invalid("invalid encoder rate"));
        }
        let (class, compressed, input, profile) = if hdr {
            (
                CMSH265EncoderMFT,
                MFVideoFormat_HEVC,
                MFVideoFormat_P010,
                eAVEncH265VProfile_Main_420_10.0,
            )
        } else {
            (
                CLSID_MSH264EncoderMFT,
                MFVideoFormat_H264,
                MFVideoFormat_NV12,
                eAVEncH264VProfile_Main.0,
            )
        };
        let transform = Transform::new(&class, fps, hdr)?;
        unsafe {
            let encoded = transform
                .mf
                .media_type(compressed)
                .map_err(io::Error::other)?;
            dimensions(&encoded, w, h, fps, hdr).map_err(io::Error::other)?;
            encoded
                .SetUINT32(&MF_MT_AVG_BITRATE, kbps * 1000)
                .map_err(io::Error::other)?;
            encoded
                .SetUINT32(&MF_MT_MPEG2_PROFILE, profile as u32)
                .map_err(io::Error::other)?;
            transform
                .inner
                .SetOutputType(0, &encoded, 0)
                .map_err(io::Error::other)?;
            let raw = transform.mf.media_type(input).map_err(io::Error::other)?;
            dimensions(&raw, w, h, fps, hdr).map_err(io::Error::other)?;
            transform
                .inner
                .SetInputType(0, &raw, 0)
                .map_err(io::Error::other)?;
            if let Ok(api) = transform.inner.cast::<ICodecAPI>() {
                let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(fps * 2));
                let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));
            }
        }
        transform.start()?;
        Ok(Self {
            transform,
            width: w,
            height: h,
        })
    }
    pub(super) fn encode(&mut self, planes: &[u8]) -> io::Result<Option<Frame>> {
        let hdr = self.transform.hdr;
        if planes.len() != self.width as usize * self.height as usize * 3 / if hdr { 1 } else { 2 }
        {
            return Err(invalid("wrong input stride"));
        }
        self.transform.push(planes).map_err(io::Error::other)?;
        Ok(self.transform.pull(false)?.map(|(data, key)| {
            let idr = key
                || data.windows(4).any(|n| {
                    n[..3] == [0, 0, 1]
                        && if hdr {
                            matches!((n[3] >> 1) & 63, 16..=21)
                        } else {
                            n[3] & 31 == 5
                        }
                });
            let format = if hdr { 0x0202_0000 } else { 0x0100_0000 };
            Frame::new(Op::Video, format | ((idr as i32) << 18), 0, data)
        }))
    }
}

#[derive(Default)]
pub struct Decoder {
    inner: Option<(i32, Transform)>,
    software: Option<super::software::Reader>,
}
impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn decode(&mut self, frame: &Frame) -> io::Result<Option<Picture>> {
        let codec = frame.a >> 24;
        if frame.op != Op::Video
            || !matches!(codec, 1 | 2)
            || frame.data.is_empty()
            || frame.data.len() > Op::Video.max_len()
            || frame.a & 0x00f8_0000 != 0
        {
            return Err(invalid("invalid video data"));
        }
        let hdr = frame.a & (1 << 17) != 0;
        let flags = (frame.a >> 16) & 3;
        if codec == 1
            && (flags != 0
                || self
                    .software
                    .as_ref()
                    .is_some_and(|reader| reader.flags == flags))
        {
            self.inner = None;
            if self
                .software
                .as_ref()
                .is_none_or(|reader| reader.flags != flags)
            {
                self.software = Some(super::software::Reader::new(flags)?);
            }
            return self.software.as_mut().unwrap().decode(frame);
        }
        self.software = None;
        if self
            .inner
            .as_ref()
            .is_none_or(|(c, t)| *c != codec || hdr != t.hdr)
        {
            let (class, subtype) = if codec == 1 {
                (CLSID_MSH264DecoderMFT, MFVideoFormat_H264)
            } else {
                (CLSID_MSH265DecoderMFT, MFVideoFormat_HEVC)
            };
            let transform = match Transform::new(&class, 60, hdr) {
                Ok(transform) => transform,
                Err(_) if codec == 1 => {
                    self.inner = None;
                    self.software = Some(super::software::Reader::new(flags)?);
                    return self.software.as_mut().unwrap().decode(frame);
                }
                Err(e) => return Err(e),
            };
            let compressed = transform.mf.media_type(subtype).map_err(io::Error::other)?;
            unsafe { transform.inner.SetInputType(0, &compressed, 0) }.map_err(io::Error::other)?;
            // The decoder learns dimensions from SPS/PPS. A stream change
            // re-negotiates the output before the first decoded picture.
            transform.select_output()?;
            transform.start()?;
            self.inner = Some((codec, transform));
        }
        let (_, transform) = self.inner.as_mut().unwrap();
        transform.push(&frame.data).map_err(io::Error::other)?;
        let Some((data, _)) = transform.pull(true)? else {
            return Ok(None);
        };
        let (width, height, stride, visible, ten) = unsafe {
            let ty = transform
                .inner
                .GetOutputCurrentType(0)
                .map_err(io::Error::other)?;
            let size = ty.GetUINT64(&MF_MT_FRAME_SIZE).map_err(io::Error::other)?;
            // H.264 output is padded to whole macroblocks. MFVideoArea gives
            // the original visible rectangle, not the NV12 plane stride.
            let mut area = [0u8; 16];
            let visible = [MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_GEOMETRIC_APERTURE]
                .iter()
                .find_map(|attr| {
                    ty.GetBlob(attr, &mut area, None).ok()?;
                    let x = u16::from_le_bytes([area[2], area[3]]) as u32;
                    let y = u16::from_le_bytes([area[6], area[7]]) as u32;
                    let w = u32::from_le_bytes(area[8..12].try_into().ok()?);
                    let h = u32::from_le_bytes(area[12..].try_into().ok()?);
                    (w != 0
                        && h != 0
                        && x.checked_add(w)? <= (size >> 32) as u32
                        && y.checked_add(h)? <= size as u32)
                        .then_some((x, y, w, h))
                });
            let ten = ty.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_P010);
            let pitch = (((size >> 32) as u32 + 15) & !15) * if ten { 2 } else { 1 };
            (
                (size >> 32) as u32,
                size as u32,
                ty.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(pitch),
                visible,
                ten,
            )
        };
        check_size(width, height)?;
        let mut rgba = if hdr {
            super::hdr::rgba(&data, width as usize, height as usize, stride as usize, ten)?
        } else {
            super::pixels::rgba(&data, width as usize, height as usize, stride as usize)?
        };
        if let Some((x, y, w, h)) = visible {
            if width != w || height != h {
                for row in 0..h {
                    let start = (((row + y) * width + x) * 4) as usize;
                    rgba.copy_within(start..start + (4 * w) as usize, (row * w * 4) as usize);
                }
                rgba.truncate((w * h * 4) as usize);
                return Ok(Some(Picture {
                    width: w,
                    height: h,
                    rgba,
                }));
            }
        }
        Ok(Some(Picture {
            width,
            height,
            rgba,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn video_size_change_and_packet_validation() {
        let mut rx = Decoder::new();
        for frame in [
            Frame::control(Op::Video, 0x0104_0000, 0),
            Frame::new(Op::Audio, 0x0104_0000, 0, vec![0]),
            Frame::new(Op::Video, 0x0304_0000, 0, vec![0]),
        ] {
            assert!(rx.decode(&frame).is_err());
        }
        for (w, h) in [(640, 360), (320, 240), (360, 640)] {
            let mut tx = Encoder::new(w, h, 60, 4000, false).unwrap();
            let picture = vec![128; (w * h * 3 / 2) as usize];
            let mut visible = false;
            for _ in 0..5 {
                if let Some(encoded) = tx.encode(&picture).unwrap()
                    && let Some(image) = rx.decode(&encoded).unwrap()
                {
                    visible |= (image.width, image.height) == (w, h);
                }
            }
            assert!(visible, "decoder failed to switch to {w}x{h}");
        }
    }
    #[test]
    #[ignore = "requires installed HEVC Main10 encoder and decoder"]
    fn hevc_system_roundtrip() {
        let mut tx = Encoder::new(640, 360, 60, 4000, true).unwrap();
        let mut rx = Decoder::new();
        let picture =
            super::super::hdr::p010(&0x3c00u16.to_le_bytes().repeat(640 * 360 * 4), 640, 360);
        let mut visible = 0;
        for _ in 0..12 {
            if let Some(frame) = tx.encode(&picture).unwrap()
                && let Some(image) = rx.decode(&frame).unwrap()
            {
                assert_eq!((image.width, image.height), (640, 360));
                assert!(image.rgba[0] > 180);
                visible += 1;
            }
        }
        assert!(visible >= 8);
    }
    #[test]
    fn h264_system_roundtrip() {
        let (w, h) = (640u32, 360u32);
        let mut tx = Encoder::new(w, h, 60, 4000, false).unwrap();
        let mut rx = Decoder::new();
        let mut pixels = vec![128; w as usize * h as usize * 3 / 2];
        let mut count = 0;
        for number in 0..12 {
            pixels[..(w * h) as usize].fill(65 + number * 8);
            if let Some(frame) = tx.encode(&pixels).unwrap() {
                if number == 0 {
                    assert_ne!(frame.a & (1 << 18), 0);
                }
                if let Some(image) = rx.decode(&frame).unwrap() {
                    assert_eq!((image.width, image.height), (w, h));
                    assert_eq!(image.rgba.len(), (w * h * 4) as usize);
                    let expected = (65 + count * 8 - 16) * 255 / 219;
                    assert!((image.rgba[0] as i32 - expected).abs() < 10);
                    count += 1;
                }
            }
        }
        assert!(count >= 8, "decoded {count} samples");
    }
}
