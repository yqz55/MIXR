// Field accessors for the pinned C ABI. Rust owns object lifetimes,
// encoder selection, options, colour spaces, formats, and all packet I/O.
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#include <libavutil/pixdesc.h>
#include <libswscale/swscale.h>
#include <libavcodec/version.h>
#if LIBAVCODEC_VERSION_MAJOR != 63
#error "Use the FFmpeg 9 headers supplied with these libraries"
#endif

void *mxav_private(AVCodecContext *c) { return c->priv_data; }

void mxav_encoder(AVCodecContext *c, int w, int h, int format, int fps,
                  int64_t bitrate, int64_t max_rate, int buffer_size, int gop,
                  int b_frames, int threads, int flags, int range, int space,
                  int primaries, int transfer) {
    c->width = w;
    c->height = h;
    c->pix_fmt = format;
    c->framerate = (AVRational){ fps, 1 };
    c->time_base = (AVRational){ 1, fps };
    c->bit_rate = bitrate;
    c->rc_max_rate = max_rate;
    c->rc_buffer_size = buffer_size;
    c->gop_size = gop;
    c->max_b_frames = b_frames;
    c->thread_count = threads;
    c->flags |= flags;
    c->color_range = range;
    c->colorspace = space;
    c->color_primaries = primaries;
    c->color_trc = transfer;
}

void mxav_frame_format(AVFrame *f, const AVCodecContext *c) {
    f->width = c->width;
    f->height = c->height;
    f->format = c->pix_fmt;
    f->color_range = c->color_range;
    f->colorspace = c->colorspace;
    f->color_primaries = c->color_primaries;
    f->color_trc = c->color_trc;
}

void mxav_timing(AVFrame *f, int64_t pts, int picture_type) {
    f->pts = pts;
    f->pict_type = picture_type;
}

void mxav_decoder(AVCodecContext *c, int64_t max_pixels, int threads,
                  int thread_type, int flags,
                  enum AVPixelFormat (*pick)(AVCodecContext *, const enum AVPixelFormat *)) {
    c->max_pixels = max_pixels;
    c->thread_count = threads;
    c->thread_type = thread_type;
    c->flags |= flags;
    c->get_format = pick;
}

AVBufferRef **mxav_device(AVCodecContext *c) { return &c->hw_device_ctx; }
int mxav_is_hardware(int pixel) {
    const AVPixFmtDescriptor *p = av_pix_fmt_desc_get(pixel);
    return p ? !!(p->flags & AV_PIX_FMT_FLAG_HWACCEL) : -1;
}

int mxav_width(const AVFrame *f) { return f->width; }
int mxav_height(const AVFrame *f) { return f->height; }
int mxav_format(const AVFrame *f) { return f->format; }
uint8_t **mxav_planes(AVFrame *f) { return f->data; }
const int *mxav_strides(const AVFrame *f) { return f->linesize; }

uint8_t *mxav_data(AVPacket *p) { return p->data; }
int mxav_size(const AVPacket *p) { return p->size; }
int mxav_key(const AVPacket *p) { return !!(p->flags & AV_PKT_FLAG_KEY); }

_Static_assert(AVERROR(EAGAIN) == -11 && AV_CODEC_FLAG_LOW_DELAY == (1 << 19)
    && FF_THREAD_SLICE == 2 && AV_PICTURE_TYPE_I == 1 && AV_PICTURE_TYPE_NONE == 0
    && AVCOL_RANGE_MPEG == 1 && AVCOL_PRI_BT709 == 1 && AVCOL_PRI_BT2020 == 9
    && AVCOL_TRC_BT709 == 1 && AVCOL_TRC_SMPTE2084 == 16
    && AVCOL_SPC_BT709 == 1 && AVCOL_SPC_BT2020_NCL == 9
    && SWS_FAST_BILINEAR == 1 && SWS_CS_ITU709 == 1 && SWS_CS_BT2020 == 9
    && AV_INPUT_BUFFER_PADDING_SIZE <= 64 && AV_PIX_FMT_NONE == -1,
    "Update the associated constants in codec.rs");
