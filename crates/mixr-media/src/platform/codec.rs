//! A single Annex B codec path for both UDP and its reliable fallback.
//! One worker owns each FFmpeg context, including its hardware references.
mod ffi;
use crate::{Frame, Op, invalid};
use std::{
    ffi::CStr,
    io,
    ptr::{self, null, null_mut},
    slice,
    sync::Once,
};

const MAX_PIXELS: u64 = 8192 * 4320;
const LOW_DELAY: i32 = 1 << 19;
const SLICE_THREADS: i32 = 2;
const AGAIN: i32 = -11;
const KEY: i32 = 1 << 18;
const FAST_BILINEAR: i32 = 1;
const BT709: i32 = 1;
const BT2020: i32 = 9;
const PQ: i32 = 16;
pub(super) const PADDING: usize = 64;

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// Tightly packed RGBA8 in SDR or R10G10B10A2 with BT.2020 PQ in HDR.
    pub rgba: Vec<u8>,
    pub hdr: bool,
}

pub(super) fn size(w: u32, h: u32) -> io::Result<usize> {
    if !(16..=16384).contains(&w)
        || !(16..=16384).contains(&h)
        || u64::from(w) * u64::from(h) > MAX_PIXELS
    {
        return Err(invalid("invalid video dimensions"));
    }
    Ok((w * h * 4) as usize)
}

pub(super) fn check_size(w: u32, h: u32) -> io::Result<()> {
    size(w, h)?;
    if (w | h) & 1 != 0 {
        return Err(invalid("encoded dimensions must be even"));
    }
    Ok(())
}

fn check(result: i32, description: &'static str) -> io::Result<()> {
    if result < 0 {
        return Err(io::Error::other(format!("{description} (FFmpeg {result})")));
    }
    Ok(())
}

fn pixel(name: &CStr) -> i32 {
    unsafe { ffi::av_get_pix_fmt(name.as_ptr()) }
}

struct Codec {
    ctx: ffi::Context,
    frame: ffi::Frame,
    staging: ffi::Frame,
    packet: ffi::Packet,
    scaler: ffi::Sws,
}

impl Drop for Codec {
    fn drop(&mut self) {
        // All five FFmpeg destructors accept null on partial initialization.
        unsafe {
            ffi::sws_freeContext(self.scaler);
            ffi::av_packet_free(&mut self.packet);
            ffi::av_frame_free(&mut self.staging);
            ffi::av_frame_free(&mut self.frame);
            ffi::avcodec_free_context(&mut self.ctx);
        }
    }
}

impl Codec {
    fn new(codec: ffi::Codec) -> io::Result<Self> {
        static INIT: Once = Once::new();
        INIT.call_once(|| unsafe { ffi::av_log_set_level(-8) });
        if codec.is_null() {
            return Err(invalid("FFmpeg codec unavailable"));
        }
        let this = unsafe {
            Self {
                ctx: ffi::avcodec_alloc_context3(codec),
                frame: ffi::av_frame_alloc(),
                staging: ffi::av_frame_alloc(),
                packet: ffi::av_packet_alloc(),
                scaler: null_mut(),
            }
        };
        if this.ctx.is_null()
            || this.frame.is_null()
            || this.staging.is_null()
            || this.packet.is_null()
        {
            return Err(io::Error::other("FFmpeg resource allocation failed"));
        }
        Ok(this)
    }

    fn open(&self, codec: ffi::Codec) -> io::Result<()> {
        check(
            unsafe { ffi::avcodec_open2(self.ctx, codec, null_mut()) },
            "cannot open video codec",
        )
    }

    fn scale(
        &mut self,
        src: (i32, i32, i32),
        dst: (i32, i32, i32),
        hdr: bool,
        encode: bool,
    ) -> io::Result<()> {
        let (iw, ih, input) = src;
        let (ow, oh, output) = dst;
        if input < 0 || output < 0 {
            return Err(invalid("unsupported pixel format"));
        }
        unsafe {
            // sws_getCachedContext can release its input even on error.
            self.scaler = ffi::sws_getCachedContext(
                self.scaler,
                iw,
                ih,
                input,
                ow,
                oh,
                output,
                FAST_BILINEAR,
                null_mut(),
                null_mut(),
                null(),
            );
            if self.scaler.is_null() {
                return Err(invalid("cannot create video scaler"));
            }
            let matrix = ffi::sws_getCoefficients(if hdr { BT2020 } else { BT709 });
            if matrix.is_null() {
                return Err(invalid("invalid colour matrix"));
            }
            check(
                ffi::sws_setColorspaceDetails(
                    self.scaler,
                    matrix,
                    encode as i32,
                    matrix,
                    (!encode) as i32,
                    0,
                    1 << 16,
                    1 << 16,
                ),
                "cannot set video colour space",
            )
        }
    }
}

#[derive(Clone, Copy)]
struct Format {
    w: i32,
    h: i32,
    fps: i32,
    kbps: i32,
    hdr: bool,
    full: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Backend {
    Nvenc,
    Qsv,
    Amf,
    Software,
}
impl Backend {
    fn name(self, hdr: bool) -> &'static CStr {
        match (self, hdr) {
            (Self::Nvenc, false) => c"h264_nvenc",
            (Self::Nvenc, true) => c"hevc_nvenc",
            (Self::Qsv, false) => c"h264_qsv",
            (Self::Qsv, true) => c"hevc_qsv",
            (Self::Amf, false) => c"h264_amf",
            (Self::Amf, true) => c"hevc_amf",
            (Self::Software, false) => c"libx264",
            (Self::Software, true) => c"libx265",
        }
    }

    fn options(self, hdr: bool) -> &'static [(&'static CStr, &'static CStr)] {
        match self {
            Self::Nvenc => &[
                (c"preset", c"p2"),
                (c"tune", c"ull"),
                (c"zerolatency", c"1"),
                (c"rc", c"cbr"),
                (c"forced-idr", c"1"),
                (c"delay", c"0"),
            ],
            Self::Qsv => &[
                (c"forced_idr", c"1"),
                (c"preset", c"veryfast"),
                (c"async_depth", c"1"),
                (c"look_ahead", c"0"),
            ],
            Self::Amf => &[
                (c"forced_idr", c"1"),
                (c"usage", c"ultralowlatency"),
                (c"quality", c"speed"),
                (c"rc", c"cbr"),
            ],
            Self::Software if hdr => &[
                (c"forced-idr", c"1"),
                (c"preset", c"ultrafast"),
                (c"tune", c"zerolatency"),
                (
                    c"x265-params",
                    c"log-level=error:pools=4:frame-threads=1:repeat-headers=1",
                ),
            ],
            Self::Software => &[
                (c"forced-idr", c"1"),
                (c"preset", c"ultrafast"),
                (c"tune", c"zerolatency"),
                (
                    c"x264-params",
                    c"repeat-headers=1:scenecut=0:rc-lookahead=0",
                ),
            ],
        }
    }
}

pub(super) struct VideoEncoder {
    ff: Codec,
    cfg: Format,
    hardware: bool,
    pts: i64,
    force: bool,
    scratch: Vec<u8>,
}

impl VideoEncoder {
    pub fn new(w: u32, h: u32, fps: u32, kbps: u32, hdr: bool, full: bool) -> io::Result<Self> {
        check_size(w, h)?;
        if !(1..=240).contains(&fps) || !(500..=500_000).contains(&kbps) {
            return Err(invalid("invalid encoder rate"));
        }
        let cfg = Format {
            w: w as i32,
            h: h as i32,
            fps: fps as i32,
            kbps: kbps as i32,
            hdr,
            full,
        };
        for backend in [Backend::Nvenc, Backend::Qsv, Backend::Amf] {
            if full && backend != Backend::Nvenc {
                continue;
            }
            if let Ok(enc) = Self::open(cfg, backend) {
                return Ok(enc);
            }
        }
        Self::open(cfg, Backend::Software)
    }

    fn open(cfg: Format, backend: Backend) -> io::Result<Self> {
        let Format {
            w,
            h,
            fps,
            kbps,
            hdr,
            full,
        } = cfg;
        let hardware = backend != Backend::Software;
        let pix = pixel(match (full, hdr, hardware) {
            (true, true, _) => c"yuv444p10le",
            (true, false, _) => c"yuv444p",
            (false, true, true) => c"p010le",
            (false, true, false) => c"yuv420p10le",
            (false, false, true) => c"nv12",
            (false, false, false) => c"yuv420p",
        });
        if pix < 0 {
            return Err(invalid("unsupported encoder pixel format"));
        }
        let rate = i64::from(kbps) * 1000;
        let vbv = (rate * 3 / i64::from(fps)).max(65536) as i32;
        let space = if hdr { BT2020 } else { BT709 };
        let codec = unsafe { ffi::avcodec_find_encoder_by_name(backend.name(hdr).as_ptr()) };
        let ff = Codec::new(codec)?;
        unsafe {
            ffi::mxav_encoder(
                ff.ctx,
                w,
                h,
                pix,
                fps,
                rate,
                rate,
                vbv,
                fps * 2,
                0,
                if hardware { 1 } else { 4 },
                LOW_DELAY,
                1,
                space,
                space,
                if hdr { PQ } else { BT709 },
            );
            let target = ffi::mxav_private(ff.ctx);
            if !target.is_null() {
                for (key, value) in backend.options(hdr) {
                    // Vendor options differ between backend versions.
                    ffi::av_opt_set(target, key.as_ptr(), value.as_ptr(), 0);
                }
            }
            ff.open(codec)?;
            ffi::mxav_frame_format(ff.frame, ff.ctx);
            check(
                ffi::av_frame_get_buffer(ff.frame, 32),
                "cannot allocate encoder frame",
            )?;
        }
        Ok(Self {
            ff,
            cfg,
            hardware,
            pts: 0,
            force: true,
            scratch: vec![],
        })
    }

    pub fn force_keyframe(&mut self) {
        self.force = true;
    }

    pub fn encode(
        &mut self,
        data: &[u8],
        source_width: u32,
        source_height: u32,
    ) -> io::Result<Option<Frame>> {
        let n = size(source_width, source_height)?;
        if data.len() < n {
            return Err(invalid("truncated capture buffer"));
        }
        let send = |enc: &mut Self| enc.push(data, n, source_width as i32, source_height as i32);
        match send(self) {
            Err(_) if self.hardware => {
                *self = Self::open(self.cfg, Backend::Software)?;
                send(self)
            }
            result => result,
        }
    }

    fn push(&mut self, data: &[u8], n: usize, iw: i32, ih: i32) -> io::Result<Option<Frame>> {
        let Format {
            w, h, hdr, full, ..
        } = self.cfg;
        let input = pixel(if hdr { c"x2bgr10le" } else { c"bgra" });
        let ff = &mut self.ff;
        // FFmpeg SIMD readers can access padding following the last row.
        let pixels = if data.len() >= n + PADDING {
            data
        } else {
            self.scratch.resize(n + PADDING, 0);
            self.scratch[..n].copy_from_slice(&data[..n]);
            &self.scratch
        };
        unsafe {
            check(
                ffi::av_frame_make_writable(ff.frame),
                "cannot recycle encoder frame",
            )?;
            ff.scale(
                (iw, ih, input),
                (w, h, ffi::mxav_format(ff.frame)),
                hdr,
                true,
            )?;
            let mut src = [null(); 4];
            src[0] = pixels.as_ptr();
            let stride = [iw * 4, 0, 0, 0];
            if ffi::sws_scale(
                ff.scaler,
                src.as_ptr(),
                stride.as_ptr(),
                0,
                ih,
                ffi::mxav_planes(ff.frame),
                ffi::mxav_strides(ff.frame),
            ) != h
            {
                return Err(invalid("capture colour conversion failed"));
            }
            ffi::mxav_timing(ff.frame, self.pts, self.force as i32);
            self.pts += 1;
            self.force = false;
            ffi::av_packet_unref(ff.packet);
            check(
                ffi::avcodec_send_frame(ff.ctx, ff.frame),
                "video encoding failed",
            )?;
            let result = ffi::avcodec_receive_packet(ff.ctx, ff.packet);
            if result == AGAIN {
                return Ok(None);
            }
            check(result, "cannot read encoded packet")?;
            let n = ffi::mxav_size(ff.packet) as usize;
            let data = ffi::mxav_data(ff.packet);
            if n == 0 || n > Op::Video.max_len() || data.is_null() {
                return Err(invalid("invalid encoded video packet"));
            }
            let codec = if hdr { 2 } else { 1 };
            let descriptor = (codec << 24)
                | ((full as i32) << 16)
                | ((hdr as i32) << 17)
                | (ffi::mxav_key(ff.packet) << 18);
            Ok(Some(Frame::new(
                Op::Video,
                descriptor,
                0,
                slice::from_raw_parts(data, n).to_vec(),
            )))
        }
    }
}

// Called by FFmpeg on the decoder thread. Prefer D3D11 when the device
// exists, otherwise pick the first software format actually offered.
unsafe extern "C" fn select_format(ctx: ffi::Context, mut formats: *const i32) -> i32 {
    let d3d = pixel(c"d3d11");
    let mut cpu = -1;
    // FFmpeg terminates the list with AV_PIX_FMT_NONE.
    unsafe {
        while *formats != -1 {
            let fmt = *formats;
            if fmt == d3d && !(*ffi::mxav_device(ctx)).is_null() {
                return fmt;
            }
            if cpu < 0 && ffi::mxav_is_hardware(fmt) == 0 {
                cpu = fmt;
            }
            formats = formats.add(1);
        }
    }
    cpu
}

struct Reader {
    ff: Codec,
    format: i32,
    hardware: bool,
}

impl Reader {
    fn open(format: i32, try_gpu: bool) -> io::Result<Self> {
        let name = if format >> 24 == 2 { c"hevc" } else { c"h264" };
        let codec = unsafe { ffi::avcodec_find_decoder_by_name(name.as_ptr()) };
        let ff = Codec::new(codec)?;
        unsafe {
            ffi::mxav_decoder(
                ff.ctx,
                8192 * 4352,
                4,
                SLICE_THREADS,
                LOW_DELAY,
                select_format,
            );
            let hardware = try_gpu
                && ffi::av_hwdevice_ctx_create(
                    ffi::mxav_device(ff.ctx),
                    ffi::av_hwdevice_find_type_by_name(c"d3d11va".as_ptr()),
                    null(),
                    null_mut(),
                    0,
                ) >= 0;
            ff.open(codec)?;
            Ok(Self {
                ff,
                format,
                hardware,
            })
        }
    }

    fn pull(&mut self, data: &[u8]) -> io::Result<Option<Picture>> {
        let ff = &mut self.ff;
        let hdr = self.format & (1 << 17) != 0;
        unsafe {
            // av_new_packet pads its buffer for the H.264/HEVC bitstream reader.
            ffi::av_packet_unref(ff.packet);
            check(
                ffi::av_new_packet(ff.packet, data.len() as i32),
                "cannot allocate decoder packet",
            )?;
            ptr::copy_nonoverlapping(data.as_ptr(), ffi::mxav_data(ff.packet), data.len());
            check(
                ffi::avcodec_send_packet(ff.ctx, ff.packet),
                "video decoding failed",
            )?;
            let result = ffi::avcodec_receive_frame(ff.ctx, ff.frame);
            if result == AGAIN {
                return Ok(None);
            }
            check(result, "cannot read decoded frame")?;
            let w = ffi::mxav_width(ff.frame);
            let h = ffi::mxav_height(ff.frame);
            let len = size(w as u32, h as u32)?;
            let src = if ffi::mxav_format(ff.frame) == pixel(c"d3d11") {
                ffi::av_frame_unref(ff.staging);
                check(
                    ffi::av_hwframe_transfer_data(ff.staging, ff.frame, 0),
                    "cannot read D3D11 frame",
                )?;
                ff.staging
            } else {
                ff.frame
            };
            // Device surfaces can be macroblock-aligned. Only display the
            // actual frame rectangle; never read beyond the mapped extent.
            if ffi::mxav_width(src) < w || ffi::mxav_height(src) < h {
                return Err(invalid("truncated decoder surface"));
            }
            let pix = ffi::mxav_format(src);
            if ffi::mxav_is_hardware(pix) != 0 {
                return Err(invalid("invalid decoder surface"));
            }
            let output = pixel(if hdr { c"x2bgr10le" } else { c"rgba" });
            ff.scale((w, h, pix), (w, h, output), hdr, false)?;
            let pitch = (w * 4 + 63) & !63;
            let mut rgba = vec![0; pitch as usize * h as usize + PADDING];
            let mut dest = [null_mut(); 4];
            dest[0] = rgba.as_mut_ptr();
            let ds = [pitch, 0, 0, 0];
            if ffi::sws_scale(
                ff.scaler,
                ffi::mxav_planes(src).cast(),
                ffi::mxav_strides(src),
                0,
                h,
                dest.as_ptr(),
                ds.as_ptr(),
            ) != h
            {
                return Err(invalid("decoded colour conversion failed"));
            }
            if pitch != w * 4 {
                for y in 1..h as usize {
                    let start = y * pitch as usize;
                    let line = w as usize * 4;
                    rgba.copy_within(start..start + line, y * line);
                }
            }
            rgba.truncate(len);
            Ok(Some(Picture {
                width: w as u32,
                height: h as u32,
                rgba,
                hdr,
            }))
        }
    }
}

#[derive(Default)]
pub struct Decoder {
    reader: Option<Reader>,
    // Once a driver fails, recover at the next IDR in software.
    software: bool,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn decode(&mut self, frame: &Frame) -> io::Result<Option<Picture>> {
        if frame.op != Op::Video
            || frame.data.is_empty()
            || frame.data.len() > Op::Video.max_len()
            || !matches!(frame.a >> 24, 1 | 2)
            || frame.a & 0x00f8_ffff != 0
            || (frame.a >> 24 == 2) != (frame.a & (1 << 17) != 0)
        {
            return Err(invalid("invalid video descriptor"));
        }
        let format = frame.a & !KEY;
        let key = frame.a & KEY != 0;
        if self.reader.as_ref().is_none_or(|r| r.format != format) {
            if !key {
                return Err(invalid("expected a random access frame"));
            }
            self.reader = None;
            let gpu = !self.software && format & (1 << 16) == 0;
            self.reader = Some(match Reader::open(format, gpu) {
                Err(_) if gpu => Reader::open(format, false)?,
                r => r?,
            });
        }
        let reader = self.reader.as_mut().unwrap();
        match reader.pull(&frame.data) {
            Err(error) if reader.hardware => {
                self.software = true;
                self.reader = None;
                if !key {
                    return Err(error);
                }
                let mut cpu = Reader::open(format, false)?;
                let picture = cpu.pull(&frame.data)?;
                self.reader = Some(cpu);
                Ok(picture)
            }
            result => result,
        }
    }
}
