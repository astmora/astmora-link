/* MoraDesk VAAPI 编解码 shim。
 * 移植自 v1 astmora-desk/crates/video/src/{linux_codec.c, linux_decoder.c}
 * （该机器系上实测的参数集），差异：
 *  - 色彩标签统一 BT.709 limited（v1 为 SMPTE170M/BT.601，与 Windows 端混用）
 *  - 移除 h264_nvenc 分支（首批硬件仅 Intel/AMD → VAAPI）
 *  - 移除审批检查点回调（会话层在帧边界检查）
 * CPU NV12 上传/下载为显式过渡路径，Linux 观看支持 dmabuf 直通。 */
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_vaapi.h>
#include <va/va_drmcommon.h>
#include <libavutil/opt.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <unistd.h>

typedef struct {
    AVCodecContext *ctx;
    AVBufferRef *device;
    AVFrame *cpu;
    AVFrame *gpu;
    AVPacket *packet;
    int width, height, hardware;
} MlvEncoder;

void mlv_encoder_free(MlvEncoder *e) {
    if (!e) return;
    av_packet_free(&e->packet);
    av_frame_free(&e->gpu);
    av_frame_free(&e->cpu);
    avcodec_free_context(&e->ctx);
    av_buffer_unref(&e->device);
    free(e);
}

MlvEncoder *mlv_encoder_new(const char *name, const char *device, int width, int height,
                            int fps, int bitrate, int max_qp, int *error) {
    *error = AVERROR(EINVAL);
    if (width < 2 || width > 4096 || height < 2 || height > 4096 || (width & 1) || (height & 1)
        || fps < 1 || fps > 240 || bitrate < 100000 || bitrate > 200000000
        || (max_qp != 28 && max_qp != 51)) return NULL;
    if (strcmp(name, "h264_vaapi") && strcmp(name, "hevc_vaapi") && strcmp(name, "libx264")) return NULL;
    const AVCodec *codec = avcodec_find_encoder_by_name(name);
    if (!codec) { *error = AVERROR_ENCODER_NOT_FOUND; return NULL; }
    MlvEncoder *e = calloc(1, sizeof(*e));
    if (!e) { *error = AVERROR(ENOMEM); return NULL; }
    e->width = width; e->height = height;
    int is_hevc = !strcmp(name, "hevc_vaapi");
    e->hardware = !strcmp(name, "h264_vaapi") || is_hevc;
    e->ctx = avcodec_alloc_context3(codec);
    e->cpu = av_frame_alloc();
    e->packet = av_packet_alloc();
    if (!e->ctx || !e->cpu || !e->packet) { *error = AVERROR(ENOMEM); goto fail; }
    e->ctx->width = width; e->ctx->height = height;
    e->ctx->time_base = (AVRational){1, fps};
    e->ctx->framerate = (AVRational){fps, 1};
    e->ctx->bit_rate = bitrate;
    e->ctx->rc_max_rate = bitrate;
    /* 四帧 VBV；高码率关键帧减少 QP 剧烈波动 */
    e->ctx->rc_buffer_size = (int)((int64_t)bitrate * 4 / fps);
    /* 恢复路径 100ms 内 IDR 即可：安全 GOP 有界，不做每秒大 I 帧 */
    e->ctx->gop_size = fps * 10;
    e->ctx->max_b_frames = 0;
    e->ctx->thread_count = 1;
    e->ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
    e->ctx->pix_fmt = e->hardware ? AV_PIX_FMT_VAAPI : AV_PIX_FMT_NV12;
    e->ctx->color_range = AVCOL_RANGE_MPEG;
    e->ctx->colorspace = AVCOL_SPC_BT709;
    e->ctx->color_primaries = AVCOL_PRI_BT709;
    e->ctx->color_trc = AVCOL_TRC_BT709;
    if (e->hardware) {
        *error = av_hwdevice_ctx_create(&e->device, AV_HWDEVICE_TYPE_VAAPI, device, NULL, 0);
        if (*error < 0) goto fail;
        e->ctx->hw_frames_ctx = av_hwframe_ctx_alloc(e->device);
        if (!e->ctx->hw_frames_ctx) { *error = AVERROR(ENOMEM); goto fail; }
        AVHWFramesContext *frames = (AVHWFramesContext *)e->ctx->hw_frames_ctx->data;
        frames->format = AV_PIX_FMT_VAAPI;
        frames->sw_format = AV_PIX_FMT_NV12;
        frames->width = width; frames->height = height;
        frames->initial_pool_size = 4;
        *error = av_hwframe_ctx_init(e->ctx->hw_frames_ctx);
        if (*error < 0) goto fail;
        if ((*error = av_opt_set_int(e->ctx->priv_data, "async_depth", 1, 0)) < 0) goto fail;
        /* Default preserves the v1 grey-ramp guard; bitrate priority is explicit.
         * Even max_qp=51 is a target, not a hard bandwidth cap. */
        e->ctx->qmax = max_qp;
        if (is_hevc) {
#ifdef AV_PROFILE_HEVC_MAIN
            e->ctx->profile = AV_PROFILE_HEVC_MAIN;
#elif defined(FF_PROFILE_HEVC_MAIN)
            e->ctx->profile = FF_PROFILE_HEVC_MAIN;
#else
            e->ctx->profile = 1;
#endif
        } else {
#ifdef AV_PROFILE_H264_HIGH
            e->ctx->profile = AV_PROFILE_H264_HIGH;
#elif defined(FF_PROFILE_H264_HIGH)
            e->ctx->profile = FF_PROFILE_H264_HIGH;
#else
            e->ctx->profile = 100;
#endif
        }
    } else {
        /* libx264：显式软件回退（--sw-fallback），非静默降级 */
        if ((*error = av_opt_set(e->ctx->priv_data, "preset", "ultrafast", 0)) < 0) goto fail;
        if ((*error = av_opt_set(e->ctx->priv_data, "tune", "zerolatency", 0)) < 0) goto fail;
        if ((*error = av_opt_set(e->ctx->priv_data, "x264-params", "repeat-headers=1:scenecut=0:rc-lookahead=0", 0)) < 0) goto fail;
    }
    *error = avcodec_open2(e->ctx, codec, NULL);
    if (*error < 0) goto fail;
    e->cpu->format = AV_PIX_FMT_NV12;
    e->cpu->width = width; e->cpu->height = height;
    e->cpu->color_range = e->ctx->color_range;
    e->cpu->colorspace = e->ctx->colorspace;
    e->cpu->color_primaries = e->ctx->color_primaries;
    e->cpu->color_trc = e->ctx->color_trc;
    *error = av_frame_get_buffer(e->cpu, 32);
    if (*error < 0) goto fail;
    if (e->hardware) {
        e->gpu = av_frame_alloc();
        if (!e->gpu) { *error = AVERROR(ENOMEM); goto fail; }
    }
    *error = 0;
    return e;
fail:
    mlv_encoder_free(e);
    return NULL;
}

/* 0 接受；1 先排水（输入未消费）；负数失败 */
int mlv_encoder_send(MlvEncoder *e, const unsigned char *nv12, size_t len, int64_t pts, int idr) {
    if (!e || !nv12 || len != (size_t)e->width * e->height * 3 / 2) return AVERROR(EINVAL);
    int r = av_frame_make_writable(e->cpu);
    if (r < 0) return r;
    for (int y = 0; y < e->height; y++)
        memcpy(e->cpu->data[0] + (size_t)y * e->cpu->linesize[0], nv12 + (size_t)y * e->width, e->width);
    const unsigned char *uv = nv12 + (size_t)e->width * e->height;
    for (int y = 0; y < e->height / 2; y++)
        memcpy(e->cpu->data[1] + (size_t)y * e->cpu->linesize[1], uv + (size_t)y * e->width, e->width);
    e->cpu->pts = pts;
    e->cpu->pict_type = idr ? AV_PICTURE_TYPE_I : AV_PICTURE_TYPE_NONE;
    AVFrame *input = e->cpu;
    if (e->hardware) {
        av_frame_unref(e->gpu);
        r = av_hwframe_get_buffer(e->ctx->hw_frames_ctx, e->gpu, 0);
        if (r < 0) return r;
        r = av_hwframe_transfer_data(e->gpu, e->cpu, 0);
        if (r < 0) return r;
        r = av_frame_copy_props(e->gpu, e->cpu);
        if (r < 0) return r;
        input = e->gpu;
    }
    r = avcodec_send_frame(e->ctx, input);
    return r == AVERROR(EAGAIN) ? 1 : r;
}

/* 0 需输入；1 有包；2 已排空；负数失败。数据借用至下一次 receive/free */
int mlv_encoder_receive(MlvEncoder *e, const unsigned char **data, size_t *len, int64_t *pts, int *key) {
    av_packet_unref(e->packet);
    int r = avcodec_receive_packet(e->ctx, e->packet);
    if (r == AVERROR(EAGAIN)) return 0;
    if (r == AVERROR_EOF) return 2;
    if (r < 0) return r;
    *data = e->packet->data; *len = e->packet->size;
    *pts = e->packet->pts; *key = !!(e->packet->flags & AV_PKT_FLAG_KEY);
    return 1;
}

/* ---------------- 解码器 ---------------- */

typedef struct {
    AVCodecContext *ctx;
    AVFrame *frame;
    AVFrame *download;
    AVPacket *packet;
    int width, height, output_ready;
    int hardware, gpu_output, is_hevc;
    int download_width, download_height;
    size_t download_allocations;
} MlvDecoder;

/* Explicit mode; hardware failure never falls back to CPU download. */
int mlv_decoder_gpu_output(MlvDecoder *d) {
    if (!d || !d->hardware) return AVERROR(EINVAL);
    d->gpu_output = 1;
    return 0;
}

/* Internal read-only diagnostic: allocation dimensions, never pixel data. */
int mlv_decoder_download_state(const MlvDecoder *d, int *width, int *height,
                               size_t *allocations) {
    if (!d || !width || !height || !allocations) return AVERROR(EINVAL);
    *width = d->download_width;
    *height = d->download_height;
    *allocations = d->download_allocations;
    return !!d->download->buf[0];
}

static enum AVPixelFormat bounded_hw_format(AVCodecContext *ctx, const enum AVPixelFormat *formats) {
    MlvDecoder *d = ctx->opaque;
    int align = d->is_hevc ? 64 : 16;
    if (ctx->coded_width < d->width || ctx->coded_height < d->height ||
        ctx->coded_width > ((d->width + align - 1) / align) * align ||
        ctx->coded_height > ((d->height + align - 1) / align) * align) {
        fprintf(stderr, "[vaapi] bounded_hw_format rejected coded=%dx%d expected=%dx%d align=%d\n",
                ctx->coded_width, ctx->coded_height, d->width, d->height, align);
        return AV_PIX_FMT_NONE;
    }
    for (; *formats != AV_PIX_FMT_NONE; formats++) {
        if (*formats != AV_PIX_FMT_VAAPI) continue;
        AVBufferRef *frames = NULL;
        int r = avcodec_get_hw_frames_parameters(ctx, ctx->hw_device_ctx, *formats, &frames);
        if (r < 0) {
            fprintf(stderr, "[vaapi] avcodec_get_hw_frames_parameters failed: %d\n", r);
            return AV_PIX_FMT_NONE;
        }
        AVHWFramesContext *hw = (AVHWFramesContext *)frames->data;
        /* 分配前检查：仅 8bit 4:2:0 有界对齐表面 */
        if (hw->sw_format != AV_PIX_FMT_NV12 || hw->width < d->width || hw->height < d->height ||
            hw->width > ((d->width + 63) / 64) * 64 ||
            hw->height > ((d->height + 63) / 64) * 64 ||
            hw->initial_pool_size < 0 || hw->initial_pool_size > 32) {
            fprintf(stderr, "[vaapi] bounded_hw_format rejected hw_frames: sw_fmt=%d size=%dx%d pool=%d expected=%dx%d\n",
                    (int)hw->sw_format, hw->width, hw->height, hw->initial_pool_size, d->width, d->height);
            av_buffer_unref(&frames);
            return AV_PIX_FMT_NONE;
        }
        /* H.264/HEVC ≤16 参考帧 + 当前/输出表面，单线程解码：池容量固定 32 */
        hw->initial_pool_size = 32;
        r = av_hwframe_ctx_init(frames);
        if (r < 0) { av_buffer_unref(&frames); return AV_PIX_FMT_NONE; }
        ctx->hw_frames_ctx = frames;
        return *formats;
    }
    return AV_PIX_FMT_NONE;
}

static int bounded_buffer(AVCodecContext *ctx, AVFrame *f, int flags) {
    MlvDecoder *d = ctx->opaque;
    int align = d->is_hevc ? 64 : 16;
    if (f->width < d->width || f->height < d->height ||
        f->width > ((d->width + align - 1) / align) * align ||
        f->height > ((d->height + align - 1) / align) * align ||
        (d->hardware ? f->format != AV_PIX_FMT_VAAPI :
        (f->format != AV_PIX_FMT_YUV420P && f->format != AV_PIX_FMT_YUVJ420P)))
        return AVERROR_INVALIDDATA;
    return avcodec_default_get_buffer2(ctx, f, flags);
}

void mlv_decoder_free(MlvDecoder *d) {
    if (!d) return;
    avcodec_free_context(&d->ctx);
    av_frame_free(&d->frame);
    av_frame_free(&d->download);
    av_packet_free(&d->packet);
    free(d);
}

/* codec_name: "h264" 或 "hevc"；hardware = 1 → VAAPI 硬解（显式，不静默回退软件）；0 → 软件解码 */
MlvDecoder *mlv_decoder_new_codec(const char *codec_name, int width, int height,
                                  const char *device, int hardware, int *error) {
    *error = AVERROR(EINVAL);
    if (width < 2 || height < 2 || width > 4096 || height > 4096 || (width & 1) || (height & 1)) return NULL;
    int is_hevc = codec_name && !strcmp(codec_name, "hevc");
    if (codec_name && strcmp(codec_name, "h264") && !is_hevc) return NULL;
    const AVCodec *codec = avcodec_find_decoder(is_hevc ? AV_CODEC_ID_HEVC : AV_CODEC_ID_H264);
    if (!codec) { *error = AVERROR_DECODER_NOT_FOUND; return NULL; }
    MlvDecoder *d = calloc(1, sizeof(*d));
    if (!d) { *error = AVERROR(ENOMEM); return NULL; }
    d->width = width; d->height = height;
    d->hardware = hardware;
    d->is_hevc = is_hevc;
    d->ctx = avcodec_alloc_context3(codec);
    d->frame = av_frame_alloc(); d->packet = av_packet_alloc();
    d->download = av_frame_alloc();
    if (!d->ctx || !d->frame || !d->download || !d->packet) { *error = AVERROR(ENOMEM); goto fail; }
    d->ctx->opaque = d;
    d->ctx->get_buffer2 = bounded_buffer;
    /* max_pixels 同时约束默认分配器的对齐/边缘填充（v1 注释保留） */
    d->ctx->max_pixels = (int64_t)((width + 127) / 128 * 128) * (((height + 63) / 64 * 64) + 64);
    d->ctx->thread_count = 1;
    d->ctx->thread_type = 0;
    d->ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
    d->ctx->err_recognition = AV_EF_EXPLODE | AV_EF_BITSTREAM | AV_EF_BUFFER;
    if (d->hardware) {
        *error = av_hwdevice_ctx_create(&d->ctx->hw_device_ctx, AV_HWDEVICE_TYPE_VAAPI, device, NULL, 0);
        if (*error < 0) goto fail;
        d->ctx->get_format = bounded_hw_format;
    }
    *error = avcodec_open2(d->ctx, codec, NULL);
    if (*error < 0) goto fail;
    return d;
fail:
    mlv_decoder_free(d);
    return NULL;
}

MlvDecoder *mlv_decoder_new(int width, int height, const char *device, int hardware, int *error) {
    return mlv_decoder_new_codec("h264", width, height, device, hardware, error);
}

/* 0 接受；1 先排水（调用方保留未消费包） */
int mlv_decoder_send(MlvDecoder *d, const unsigned char *data, size_t len, int64_t pts) {
    if (!d || !data || len < 4 || len > 8 * 1024 * 1024) return AVERROR(EINVAL);
    av_packet_unref(d->packet);
    int r = av_new_packet(d->packet, (int)len);
    if (r < 0) return r;
    memcpy(d->packet->data, data, len);
    d->packet->pts = pts; d->packet->dts = pts;
    r = avcodec_send_packet(d->ctx, d->packet);
    av_packet_unref(d->packet);
    return r == AVERROR(EAGAIN) ? 1 : r;
}

static void clear_decoder_download(MlvDecoder *d) {
    av_frame_unref(d->download);
    d->download_width = d->download_height = 0;
}

static int download_nv12(MlvDecoder *d, const AVFrame *source) {
    const AVHWFramesContext *hw = (const AVHWFramesContext *)source->hw_frames_ctx->data;
    /* Transfer storage must cover the FULL allocation, not just the display
     * rectangle (e.g. 1080 visible rows in a 1088-row hardware surface). */
    if (hw->format != AV_PIX_FMT_VAAPI || hw->sw_format != AV_PIX_FMT_NV12 ||
        hw->width < d->width || hw->height < d->height ||
        hw->width > ((d->width + 63) / 64) * 64 ||
        hw->height > ((d->height + 63) / 64) * 64 ||
        (hw->width & 1) || (hw->height & 1)) {
        clear_decoder_download(d);
        return AVERROR_INVALIDDATA;
    }
    if (!d->download->buf[0] || d->download_width != hw->width ||
        d->download_height != hw->height) {
        clear_decoder_download(d);
        d->download->format = AV_PIX_FMT_NV12;
        d->download->width = hw->width;
        d->download->height = hw->height;
        int r = av_frame_get_buffer(d->download, 32);
        if (r < 0) { clear_decoder_download(d); return r; }
        d->download_width = hw->width;
        d->download_height = hw->height;
        d->download_allocations++;
    }
    /* No AVBufferRef or plane pointer escapes the shim. Reuse is exclusive;
     * an unexpected shared buffer is an error, never a silent copy/fallback. */
    if (!av_frame_is_writable(d->download)) {
        clear_decoder_download(d);
        return AVERROR_INVALIDDATA;
    }
    d->download->width = source->width;
    d->download->height = source->height;
    int r = av_hwframe_transfer_data(d->download, source, 0);
    if (r < 0) clear_decoder_download(d);
    return r;
}

/* 0 需输入；1 有已校验的帧，可 copy_nv12 到调用方独占缓冲；负数失败。 */
int mlv_decoder_receive(MlvDecoder *d, int64_t *pts, int *key) {
    if (!d || !pts || !key) return AVERROR(EINVAL);
    d->output_ready = 0;
    av_frame_unref(d->frame);
    int r = avcodec_receive_frame(d->ctx, d->frame);
    if (r == AVERROR(EAGAIN)) return 0;
    if (r < 0) {
        fprintf(stderr, "[vaapi] avcodec_receive_frame failed: %d (codec=%s)\n",
                r, d->is_hevc ? "hevc" : "h264");
        return r;
    }
    AVFrame *f = d->frame;
    /* HEVC low-delay hardware encoders (e.g. Intel QSV/Arc H265 MFT) emit zero-reorder GPB
     * (Generalized P/B) slices that FFmpeg tags AV_PICTURE_TYPE_B even with BPictureCount=0.
     * Keep the strict no-B-frame guard for H.264 while allowing HEVC GPB frames. */
    if (f->width != d->width || f->height != d->height || f->decode_error_flags ||
        (f->flags & AV_FRAME_FLAG_CORRUPT) || (!d->is_hevc && f->pict_type == AV_PICTURE_TYPE_B)) {
        fprintf(stderr, "[vaapi] mlv_decoder_receive rejected frame: size=%dx%d expected=%dx%d err_flags=%d flags=%d pict_type=%d\n",
                f->width, f->height, d->width, d->height, f->decode_error_flags, f->flags, (int)f->pict_type);
        return AVERROR_INVALIDDATA;
    }
    if (d->hardware) {
        if (f->format != AV_PIX_FMT_VAAPI || !f->hw_frames_ctx) return AVERROR_INVALIDDATA;
        if (d->gpu_output) {
            const AVHWFramesContext *hw = (const AVHWFramesContext *)f->hw_frames_ctx->data;
            if (hw->sw_format != AV_PIX_FMT_NV12 || hw->width < d->width || hw->height < d->height ||
                hw->width > ((d->width + 63) / 64) * 64 ||
                hw->height > ((d->height + 63) / 64) * 64) return AVERROR_INVALIDDATA;
            *pts = f->pts;
            *key = !!(f->flags & AV_FRAME_FLAG_KEY);
            d->output_ready = 1;
            return 1;
        }
        r = download_nv12(d, f);
        if (r < 0) return r;
        f = d->download;
        if (f->format != AV_PIX_FMT_NV12 || f->width != d->width || f->height != d->height)
            return AVERROR_INVALIDDATA;
    } else if (f->format != AV_PIX_FMT_YUV420P && f->format != AV_PIX_FMT_YUVJ420P) {
        return AVERROR_INVALIDDATA;
    }
    if (!f->data[0] || !f->data[1] || f->linesize[0] < d->width ||
        (d->hardware ? f->linesize[1] < d->width :
        (!f->data[2] || f->linesize[1] < d->width / 2 || f->linesize[2] < d->width / 2)))
        return AVERROR_INVALIDDATA;
    *pts = d->frame->pts;
    *key = !!(d->frame->flags & AV_FRAME_FLAG_KEY);
    d->output_ready = 1;
    return 1;
}

/* 直接压紧/转换到调用方独占的紧凑 NV12；错误时不发布输出。 */
int mlv_decoder_copy_nv12(MlvDecoder *d, unsigned char *bytes, size_t len) {
    if (!d || !bytes || !d->output_ready || d->gpu_output || len != (size_t)d->width * d->height * 3 / 2)
        return AVERROR(EINVAL);
    AVFrame *f = d->hardware ? d->download : d->frame;
    for (int y = 0; y < d->height; y++)
        memcpy(bytes + (size_t)y * d->width, f->data[0] + (size_t)y * f->linesize[0], d->width);
    unsigned char *uv = bytes + (size_t)d->width * d->height;
    if (d->hardware) {
        for (int y = 0; y < d->height / 2; y++)
            memcpy(uv + (size_t)y * d->width, f->data[1] + (size_t)y * f->linesize[1], d->width);
    } else {
        for (int y = 0; y < d->height / 2; y++)
            for (int x = 0; x < d->width / 2; x++) {
                uv[(size_t)y * d->width + 2*x] = f->data[1][(size_t)y * f->linesize[1] + x];
                uv[(size_t)y * d->width + 2*x+1] = f->data[2][(size_t)y * f->linesize[2] + x];
            }
    }
    d->output_ready = 0;
    return 0;
}

/* Flat FFI record: successful export transfers FDs and AVFrame lease to Rust. */
typedef struct {
    int fds[4];
    uint32_t sizes[4];
    uint64_t modifiers[4];
    uint32_t num_objects, width, height, fourcc;
    uint32_t object_index[2], offsets[2], pitches[2], formats[2];
    AVFrame *lease;
} MlvDmabuf;

void mlv_dmabuf_release(AVFrame *lease) { av_frame_free(&lease); }

int mlv_decoder_export(MlvDecoder *d, MlvDmabuf *out) {
    if (!d || !out || !d->gpu_output || !d->output_ready) return AVERROR(EINVAL);
    AVFrame *lease = av_frame_clone(d->frame);
    if (!lease) return AVERROR(ENOMEM);
    AVHWFramesContext *hw = (AVHWFramesContext *)lease->hw_frames_ctx->data;
    AVVAAPIDeviceContext *dev = (AVVAAPIDeviceContext *)hw->device_ctx->hwctx;
    VASurfaceID surface = (VASurfaceID)(uintptr_t)lease->data[3];
    VADRMPRIMESurfaceDescriptor desc = {0};
    for (int i = 0; i < 4; i++) desc.objects[i].fd = -1;
    int r = AVERROR(EIO);
    /* Export does NOT synchronize. Complete producer work before publication. */
    if (vaSyncSurface(dev->display, surface) != VA_STATUS_SUCCESS) goto fail;
    if (vaExportSurfaceHandle(dev->display, surface, VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2,
        VA_EXPORT_SURFACE_READ_ONLY | VA_EXPORT_SURFACE_SEPARATE_LAYERS, &desc) != VA_STATUS_SUCCESS) goto fail;
    r = AVERROR_INVALIDDATA;
    if (desc.fourcc != VA_FOURCC_NV12 || desc.num_objects < 1 || desc.num_objects > 4 ||
        desc.num_layers != 2 || desc.width < (uint32_t)d->width || desc.height < (uint32_t)d->height ||
        desc.width > (uint32_t)hw->width || desc.height > (uint32_t)hw->height ||
        (desc.width & 1) || (desc.height & 1)) goto fail;
    for (uint32_t i = 0; i < desc.num_objects; i++)
        if (desc.objects[i].fd < 0 || !desc.objects[i].size) goto fail;
    for (int p = 0; p < 2; p++) {
        if (desc.layers[p].num_planes != 1 || desc.layers[p].object_index[0] >= desc.num_objects ||
            desc.layers[p].pitch[0] < desc.width ||
            desc.layers[p].offset[0] >= desc.objects[desc.layers[p].object_index[0]].size) goto fail;
    }
    memset(out, 0, sizeof(*out));
    for (int i = 0; i < 4; i++) out->fds[i] = -1;
    out->num_objects = desc.num_objects;
    out->width = desc.width; out->height = desc.height; out->fourcc = desc.fourcc;
    for (uint32_t i = 0; i < desc.num_objects; i++) {
        out->fds[i] = desc.objects[i].fd;
        out->sizes[i] = desc.objects[i].size;
        out->modifiers[i] = desc.objects[i].drm_format_modifier;
    }
    for (int p = 0; p < 2; p++) {
        out->object_index[p] = desc.layers[p].object_index[0];
        out->offsets[p] = desc.layers[p].offset[0];
        out->pitches[p] = desc.layers[p].pitch[0];
        out->formats[p] = desc.layers[p].drm_format;
    }
    out->lease = lease;
    d->output_ready = 0;
    return 0;
fail:
    for (int i = 0; i < 4; i++) if (desc.objects[i].fd >= 0) close(desc.objects[i].fd);
    av_frame_free(&lease);
    return r;
}
