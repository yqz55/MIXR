//! Subset of FFmpeg 9.0.3 used by MIXR. All FFmpeg structs remain opaque.
//! The small field accessors in tools/ffmpeg/fields.c are compiled with
//! the matching headers so Rust never relies on internal field offsets.
#![allow(non_snake_case)]
use std::ffi::{c_char, c_void};

pub type Codec = *const c_void;
pub type Context = *mut c_void;
pub type Frame = *mut c_void;
pub type Packet = *mut c_void;
pub type Sws = *mut c_void;
pub type Pick = unsafe extern "C" fn(Context, *const i32) -> i32;

#[link(name = "MIXRCodecs", kind = "dylib")]
unsafe extern "C" {
    pub fn av_log_set_level(level: i32);
    pub fn av_get_pix_fmt(name: *const c_char) -> i32;
    pub fn av_opt_set(
        obj: *mut c_void,
        key: *const c_char,
        value: *const c_char,
        flags: i32,
    ) -> i32;
    pub fn avcodec_find_encoder_by_name(name: *const c_char) -> Codec;
    pub fn avcodec_find_decoder_by_name(name: *const c_char) -> Codec;
    pub fn avcodec_alloc_context3(codec: Codec) -> Context;
    pub fn avcodec_free_context(c: *mut Context);
    pub fn avcodec_open2(c: Context, codec: Codec, options: *mut *mut c_void) -> i32;
    pub fn avcodec_send_frame(c: Context, f: Frame) -> i32;
    pub fn avcodec_send_packet(c: Context, p: Packet) -> i32;
    pub fn avcodec_receive_packet(c: Context, p: Packet) -> i32;
    pub fn avcodec_receive_frame(c: Context, f: Frame) -> i32;
    pub fn av_frame_alloc() -> Frame;
    pub fn av_frame_free(f: *mut Frame);
    pub fn av_frame_get_buffer(f: Frame, align: i32) -> i32;
    pub fn av_frame_make_writable(f: Frame) -> i32;
    pub fn av_frame_unref(f: Frame);
    pub fn av_packet_alloc() -> Packet;
    pub fn av_packet_free(p: *mut Packet);
    pub fn av_packet_unref(p: Packet);
    pub fn av_new_packet(p: Packet, length: i32) -> i32;
    pub fn av_hwdevice_find_type_by_name(name: *const c_char) -> i32;
    pub fn av_hwdevice_ctx_create(
        device: *mut *mut c_void,
        kind: i32,
        name: *const c_char,
        options: *mut c_void,
        flags: i32,
    ) -> i32;
    pub fn av_hwframe_transfer_data(dest: Frame, source: Frame, flags: i32) -> i32;
    pub fn sws_getCachedContext(
        old: Sws,
        iw: i32,
        ih: i32,
        src: i32,
        ow: i32,
        oh: i32,
        dst: i32,
        flags: i32,
        in_filter: *mut c_void,
        out_filter: *mut c_void,
        params: *const f64,
    ) -> Sws;
    pub fn sws_setColorspaceDetails(
        scaler: Sws,
        matrix_in: *const i32,
        full_in: i32,
        matrix_out: *const i32,
        full_out: i32,
        brightness: i32,
        contrast: i32,
        saturation: i32,
    ) -> i32;
    pub fn sws_getCoefficients(space: i32) -> *const i32;
    pub fn sws_scale(
        scaler: Sws,
        src: *const *const u8,
        src_stride: *const i32,
        first_row: i32,
        rows: i32,
        dest: *const *mut u8,
        dst_stride: *const i32,
    ) -> i32;
    pub fn sws_freeContext(scaler: Sws);

    pub fn mxav_private(c: Context) -> *mut c_void;
    pub fn mxav_encoder(
        c: Context,
        w: i32,
        h: i32,
        format: i32,
        fps: i32,
        rate: i64,
        max_rate: i64,
        buffer: i32,
        gop: i32,
        bframes: i32,
        threads: i32,
        flags: i32,
        range: i32,
        space: i32,
        primaries: i32,
        transfer: i32,
    );
    pub fn mxav_frame_format(f: Frame, c: Context);
    pub fn mxav_timing(f: Frame, pts: i64, picture_type: i32);
    pub fn mxav_decoder(
        c: Context,
        max_pixels: i64,
        threads: i32,
        thread_type: i32,
        flags: i32,
        pick: Pick,
    );
    pub fn mxav_device(c: Context) -> *mut *mut c_void;
    pub fn mxav_is_hardware(pixel: i32) -> i32;
    pub fn mxav_width(f: Frame) -> i32;
    pub fn mxav_height(f: Frame) -> i32;
    pub fn mxav_format(f: Frame) -> i32;
    pub fn mxav_planes(f: Frame) -> *mut *mut u8;
    pub fn mxav_strides(f: Frame) -> *const i32;
    pub fn mxav_data(p: Packet) -> *mut u8;
    pub fn mxav_size(p: Packet) -> i32;
    pub fn mxav_key(p: Packet) -> i32;
}
