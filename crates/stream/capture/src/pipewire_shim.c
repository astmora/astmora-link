#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define MLC_PW_FMT_UNKNOWN 0
#define MLC_PW_FMT_BGRX    1
#define MLC_PW_FMT_RGBX    2
#define MLC_PW_FMT_NV12    3

#if MLC_HAS_PIPEWIRE_HEADERS

#include <dlfcn.h>
#include <pipewire/pipewire.h>
#include <spa/param/buffers.h>
#include <spa/param/video/format-utils.h>
#include <spa/param/video/raw-utils.h>
#include <spa/pod/builder.h>
#include <sys/mman.h>

typedef void (*fn_pw_init)(int *argc, char **argv[]);
typedef struct pw_thread_loop *(*fn_pw_thread_loop_new)(const char *name, const struct spa_dict *props);
typedef void (*fn_pw_thread_loop_destroy)(struct pw_thread_loop *loop);
typedef struct pw_loop *(*fn_pw_thread_loop_get_loop)(struct pw_thread_loop *loop);
typedef int (*fn_pw_thread_loop_start)(struct pw_thread_loop *loop);
typedef void (*fn_pw_thread_loop_stop)(struct pw_thread_loop *loop);
typedef void (*fn_pw_thread_loop_lock)(struct pw_thread_loop *loop);
typedef void (*fn_pw_thread_loop_unlock)(struct pw_thread_loop *loop);
typedef struct pw_context *(*fn_pw_context_new)(struct pw_loop *main_loop, struct pw_properties *props, size_t user_data_size);
typedef void (*fn_pw_context_destroy)(struct pw_context *context);
typedef struct pw_core *(*fn_pw_context_connect_fd)(struct pw_context *context, int fd, struct pw_properties *properties, size_t user_data_size);
typedef int (*fn_pw_core_disconnect)(struct pw_core *core);
typedef struct pw_properties *(*fn_pw_properties_new)(const char *key, ...);
typedef struct pw_stream *(*fn_pw_stream_new)(struct pw_core *core, const char *name, struct pw_properties *props);
typedef void (*fn_pw_stream_destroy)(struct pw_stream *stream);
typedef void (*fn_pw_stream_add_listener)(struct pw_stream *stream, struct spa_hook *listener, const struct pw_stream_events *events, void *data);
typedef int (*fn_pw_stream_connect)(struct pw_stream *stream, enum pw_direction direction, uint32_t target_id, enum pw_stream_flags flags, const struct spa_pod **params, uint32_t n_params);
typedef int (*fn_pw_stream_update_params)(struct pw_stream *stream, const struct spa_pod **params, uint32_t n_params);
typedef struct pw_buffer *(*fn_pw_stream_dequeue_buffer)(struct pw_stream *stream);
typedef int (*fn_pw_stream_queue_buffer)(struct pw_stream *stream, struct pw_buffer *buffer);

typedef struct {
    void *handle;
    int initialized;
    fn_pw_init pw_init;
    fn_pw_thread_loop_new thread_loop_new;
    fn_pw_thread_loop_destroy thread_loop_destroy;
    fn_pw_thread_loop_get_loop thread_loop_get_loop;
    fn_pw_thread_loop_start thread_loop_start;
    fn_pw_thread_loop_stop thread_loop_stop;
    fn_pw_thread_loop_lock thread_loop_lock;
    fn_pw_thread_loop_unlock thread_loop_unlock;
    fn_pw_context_new context_new;
    fn_pw_context_destroy context_destroy;
    fn_pw_context_connect_fd context_connect_fd;
    fn_pw_core_disconnect core_disconnect;
    fn_pw_properties_new properties_new;
    fn_pw_stream_new stream_new;
    fn_pw_stream_destroy stream_destroy;
    fn_pw_stream_add_listener stream_add_listener;
    fn_pw_stream_connect stream_connect;
    fn_pw_stream_update_params stream_update_params;
    fn_pw_stream_dequeue_buffer stream_dequeue_buffer;
    fn_pw_stream_queue_buffer stream_queue_buffer;
} PwApi;

static pthread_mutex_t g_api_mu = PTHREAD_MUTEX_INITIALIZER;
static PwApi g_api;

static int load_pw_api(void) {
    pthread_mutex_lock(&g_api_mu);
    if (g_api.initialized) {
        pthread_mutex_unlock(&g_api_mu);
        return 0;
    }
    void *h = dlopen("libpipewire-0.3.so.0", RTLD_LAZY | RTLD_LOCAL);
    if (!h) {
        pthread_mutex_unlock(&g_api_mu);
        return -ENOENT;
    }
#define LOAD_SYM(field, sym)                                    \
    do {                                                        \
        g_api.field = dlsym(h, sym);                            \
        if (!g_api.field) {                                     \
            dlclose(h);                                         \
            memset(&g_api, 0, sizeof(g_api));                   \
            pthread_mutex_unlock(&g_api_mu);                    \
            return -ENOSYS;                                     \
        }                                                       \
    } while (0)

    LOAD_SYM(pw_init, "pw_init");
    LOAD_SYM(thread_loop_new, "pw_thread_loop_new");
    LOAD_SYM(thread_loop_destroy, "pw_thread_loop_destroy");
    LOAD_SYM(thread_loop_get_loop, "pw_thread_loop_get_loop");
    LOAD_SYM(thread_loop_start, "pw_thread_loop_start");
    LOAD_SYM(thread_loop_stop, "pw_thread_loop_stop");
    LOAD_SYM(thread_loop_lock, "pw_thread_loop_lock");
    LOAD_SYM(thread_loop_unlock, "pw_thread_loop_unlock");
    LOAD_SYM(context_new, "pw_context_new");
    LOAD_SYM(context_destroy, "pw_context_destroy");
    LOAD_SYM(context_connect_fd, "pw_context_connect_fd");
    LOAD_SYM(core_disconnect, "pw_core_disconnect");
    LOAD_SYM(properties_new, "pw_properties_new");
    LOAD_SYM(stream_new, "pw_stream_new");
    LOAD_SYM(stream_destroy, "pw_stream_destroy");
    LOAD_SYM(stream_add_listener, "pw_stream_add_listener");
    LOAD_SYM(stream_connect, "pw_stream_connect");
    LOAD_SYM(stream_update_params, "pw_stream_update_params");
    LOAD_SYM(stream_dequeue_buffer, "pw_stream_dequeue_buffer");
    LOAD_SYM(stream_queue_buffer, "pw_stream_queue_buffer");
#undef LOAD_SYM

    g_api.handle = h;
    g_api.pw_init(NULL, NULL);
    g_api.initialized = 1;
    pthread_mutex_unlock(&g_api_mu);
    return 0;
}

typedef struct {
    struct pw_thread_loop *loop;
    struct pw_context *context;
    struct pw_core *core;
    struct pw_stream *stream;
    struct spa_hook listener;

    pthread_mutex_t mu;
    pthread_cond_t cv;
    struct spa_video_info_raw video_info;
    int negotiated_fmt;
    int closed;
    int err_code;

    uint8_t *frame_buf;
    size_t frame_cap;
    size_t frame_len;
    uint32_t frame_w;
    uint32_t frame_h;
    uint32_t frame_stride;
    int frame_fmt;
    uint64_t frame_seq;
    uint64_t read_seq;
} MlcPwCtx;

static int map_spa_fmt(uint32_t spa_fmt) {
    switch (spa_fmt) {
        case SPA_VIDEO_FORMAT_BGRx:
        case SPA_VIDEO_FORMAT_BGRA:
            return MLC_PW_FMT_BGRX;
        case SPA_VIDEO_FORMAT_RGBx:
        case SPA_VIDEO_FORMAT_RGBA:
            return MLC_PW_FMT_RGBX;
        case SPA_VIDEO_FORMAT_NV12:
            return MLC_PW_FMT_NV12;
        default:
            return MLC_PW_FMT_UNKNOWN;
    }
}

static void on_state_changed(void *data, enum pw_stream_state old,
                             enum pw_stream_state state, const char *error) {
    (void)old;
    MlcPwCtx *ctx = (MlcPwCtx *)data;
    if (state == PW_STREAM_STATE_ERROR) {
        fprintf(stderr, "[capture/pipewire] stream error: %s\n", error ? error : "unknown");
        pthread_mutex_lock(&ctx->mu);
        ctx->err_code = EIO;
        ctx->closed = 1;
        pthread_cond_broadcast(&ctx->cv);
        pthread_mutex_unlock(&ctx->mu);
    } else if (state == PW_STREAM_STATE_UNCONNECTED) {
        pthread_mutex_lock(&ctx->mu);
        ctx->err_code = EPIPE;
        ctx->closed = 1;
        pthread_cond_broadcast(&ctx->cv);
        pthread_mutex_unlock(&ctx->mu);
    }
}

static void on_param_changed(void *data, uint32_t id, const struct spa_pod *param) {
    MlcPwCtx *ctx = (MlcPwCtx *)data;
    if (!param || id != SPA_PARAM_Format) return;

    struct spa_video_info_raw info;
    memset(&info, 0, sizeof(info));
    if (spa_format_video_raw_parse(param, &info) < 0) return;

    int fmt = map_spa_fmt(info.format);
    if (fmt == MLC_PW_FMT_UNKNOWN || info.size.width < 2 || info.size.height < 2) return;

    pthread_mutex_lock(&ctx->mu);
    ctx->video_info = info;
    ctx->negotiated_fmt = fmt;
    pthread_mutex_unlock(&ctx->mu);

    uint8_t pod_buf[512];
    struct spa_pod_builder b;
    spa_pod_builder_init(&b, pod_buf, sizeof(pod_buf));
    struct spa_pod_frame obj_f;
    spa_pod_builder_push_object(&b, &obj_f, SPA_TYPE_OBJECT_ParamBuffers, SPA_PARAM_Buffers);
    spa_pod_builder_prop(&b, SPA_PARAM_BUFFERS_dataType, 0);
    spa_pod_builder_int(&b, (1 << SPA_DATA_MemPtr) | (1 << SPA_DATA_MemFd));
    const struct spa_pod *buf_pod = (const struct spa_pod *)spa_pod_builder_pop(&b, &obj_f);
    g_api.stream_update_params(ctx->stream, &buf_pod, 1);
}

static void on_process(void *data) {
    MlcPwCtx *ctx = (MlcPwCtx *)data;
    struct pw_buffer *latest = NULL;
    struct pw_buffer *b = NULL;
    while ((b = g_api.stream_dequeue_buffer(ctx->stream)) != NULL) {
        if (latest) g_api.stream_queue_buffer(ctx->stream, latest);
        latest = b;
    }
    if (!latest) return;

    struct spa_buffer *sbuf = latest->buffer;
    if (!sbuf || sbuf->n_datas < 1) {
        g_api.stream_queue_buffer(ctx->stream, latest);
        return;
    }

    int fmt;
    uint32_t w, h;
    pthread_mutex_lock(&ctx->mu);
    fmt = ctx->negotiated_fmt;
    w = ctx->video_info.size.width;
    h = ctx->video_info.size.height;
    pthread_mutex_unlock(&ctx->mu);

    if (fmt == MLC_PW_FMT_UNKNOWN || w < 2 || h < 2) {
        g_api.stream_queue_buffer(ctx->stream, latest);
        return;
    }

    struct spa_data *d = &sbuf->datas[0];
    void *need_munmap = NULL;
    size_t munmap_len = 0;
    const uint8_t *base = NULL;
    size_t avail = 0;

    if (d->data != NULL) {
        base = (const uint8_t *)d->data;
        avail = d->maxsize;
    } else if (d->type == SPA_DATA_MemFd && d->fd >= 0 && d->maxsize > 0) {
        void *m = mmap(NULL, d->maxsize, PROT_READ, MAP_SHARED, (int)d->fd, 0);
        if (m != MAP_FAILED) {
            base = (const uint8_t *)m;
            avail = d->maxsize;
            need_munmap = m;
            munmap_len = d->maxsize;
        }
    }

    if (base != NULL && d->chunk != NULL) {
        uint32_t offset = d->chunk->offset;
        uint32_t min_stride = (fmt == MLC_PW_FMT_NV12) ? w : (w * 4);
        uint32_t stride = d->chunk->stride > 0 ? (uint32_t)d->chunk->stride : min_stride;
        size_t need = (fmt == MLC_PW_FMT_NV12)
                          ? ((size_t)stride * (size_t)h * 3 / 2)
                          : ((size_t)stride * (size_t)h);

        if (stride >= min_stride && (avail == 0 || ((size_t)offset + need <= avail))) {
            pthread_mutex_lock(&ctx->mu);
            if (ctx->frame_cap < need) {
                uint8_t *nb = realloc(ctx->frame_buf, need);
                if (nb) {
                    ctx->frame_buf = nb;
                    ctx->frame_cap = need;
                }
            }
            if (ctx->frame_buf && ctx->frame_cap >= need) {
                memcpy(ctx->frame_buf, base + offset, need);
                ctx->frame_len = need;
                ctx->frame_w = w & ~1u;
                ctx->frame_h = h & ~1u;
                ctx->frame_stride = stride;
                ctx->frame_fmt = fmt;
                ctx->frame_seq++;
                pthread_cond_broadcast(&ctx->cv);
            }
            pthread_mutex_unlock(&ctx->mu);
        }
    }

    if (need_munmap) munmap(need_munmap, munmap_len);
    g_api.stream_queue_buffer(ctx->stream, latest);
}

static const struct pw_stream_events g_stream_events = {
    .version = PW_VERSION_STREAM_EVENTS,
    .state_changed = on_state_changed,
    .param_changed = on_param_changed,
    .process = on_process,
};

MlcPwCtx *mlc_pw_open(int pw_fd, uint32_t node_id, uint32_t fps, int *out_errno) {
    if (out_errno) *out_errno = 0;
    int lerr = load_pw_api();
    if (lerr != 0) {
        if (pw_fd >= 0) close(pw_fd);
        if (out_errno) *out_errno = -lerr;
        return NULL;
    }

    MlcPwCtx *ctx = calloc(1, sizeof(*ctx));
    if (!ctx) {
        if (pw_fd >= 0) close(pw_fd);
        if (out_errno) *out_errno = ENOMEM;
        return NULL;
    }
    pthread_mutex_init(&ctx->mu, NULL);
    pthread_cond_init(&ctx->cv, NULL);

    ctx->loop = g_api.thread_loop_new("moralink-pw-capture", NULL);
    if (!ctx->loop) goto fail_no_loop;

    g_api.thread_loop_lock(ctx->loop);
    ctx->context = g_api.context_new(g_api.thread_loop_get_loop(ctx->loop), NULL, 0);
    if (!ctx->context) {
        g_api.thread_loop_unlock(ctx->loop);
        goto fail;
    }
    ctx->core = g_api.context_connect_fd(ctx->context, pw_fd, NULL, 0);
    pw_fd = -1; // owned by core regardless of outcome or closed on failure
    if (!ctx->core) {
        g_api.thread_loop_unlock(ctx->loop);
        goto fail;
    }

    struct pw_properties *props = g_api.properties_new(
        PW_KEY_MEDIA_TYPE, "Video",
        PW_KEY_MEDIA_CATEGORY, "Capture",
        PW_KEY_MEDIA_ROLE, "Screen",
        NULL);
    ctx->stream = g_api.stream_new(ctx->core, "moralink-screen", props);
    if (!ctx->stream) {
        g_api.thread_loop_unlock(ctx->loop);
        goto fail;
    }

    g_api.stream_add_listener(ctx->stream, &ctx->listener, &g_stream_events, ctx);

    uint8_t pod_buf[1024];
    struct spa_pod_builder b;
    spa_pod_builder_init(&b, pod_buf, sizeof(pod_buf));
    struct spa_pod_frame obj_f, choice_f;
    spa_pod_builder_push_object(&b, &obj_f, SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat);
    spa_pod_builder_prop(&b, SPA_FORMAT_mediaType, 0);
    spa_pod_builder_id(&b, SPA_MEDIA_TYPE_video);
    spa_pod_builder_prop(&b, SPA_FORMAT_mediaSubtype, 0);
    spa_pod_builder_id(&b, SPA_MEDIA_SUBTYPE_raw);

    spa_pod_builder_prop(&b, SPA_FORMAT_VIDEO_format, 0);
    spa_pod_builder_push_choice(&b, &choice_f, SPA_CHOICE_Enum, 0);
    spa_pod_builder_id(&b, SPA_VIDEO_FORMAT_BGRx);
    spa_pod_builder_id(&b, SPA_VIDEO_FORMAT_BGRx);
    spa_pod_builder_id(&b, SPA_VIDEO_FORMAT_BGRA);
    spa_pod_builder_id(&b, SPA_VIDEO_FORMAT_RGBx);
    spa_pod_builder_id(&b, SPA_VIDEO_FORMAT_RGBA);
    spa_pod_builder_id(&b, SPA_VIDEO_FORMAT_NV12);
    spa_pod_builder_pop(&b, &choice_f);

    spa_pod_builder_prop(&b, SPA_FORMAT_VIDEO_size, 0);
    spa_pod_builder_push_choice(&b, &choice_f, SPA_CHOICE_Range, 0);
    spa_pod_builder_rectangle(&b, 1920, 1080);
    spa_pod_builder_rectangle(&b, 2, 2);
    spa_pod_builder_rectangle(&b, 8192, 8192);
    spa_pod_builder_pop(&b, &choice_f);

    uint32_t target_fps = fps > 0 ? fps : 60;
    spa_pod_builder_prop(&b, SPA_FORMAT_VIDEO_framerate, 0);
    spa_pod_builder_push_choice(&b, &choice_f, SPA_CHOICE_Range, 0);
    spa_pod_builder_fraction(&b, target_fps, 1);
    spa_pod_builder_fraction(&b, 0, 1);
    spa_pod_builder_fraction(&b, 240, 1);
    spa_pod_builder_pop(&b, &choice_f);

    const struct spa_pod *param = (const struct spa_pod *)spa_pod_builder_pop(&b, &obj_f);
    enum pw_stream_flags flags =
        (enum pw_stream_flags)(PW_STREAM_FLAG_AUTOCONNECT | PW_STREAM_FLAG_MAP_BUFFERS);
    int rc = g_api.stream_connect(ctx->stream, PW_DIRECTION_INPUT, node_id, flags, &param, 1);
    g_api.thread_loop_unlock(ctx->loop);
    if (rc < 0) {
        if (out_errno) *out_errno = -rc;
        goto fail;
    }

    if (g_api.thread_loop_start(ctx->loop) != 0) {
        if (out_errno) *out_errno = EIO;
        goto fail;
    }
    return ctx;

fail:
    if (ctx->loop) g_api.thread_loop_stop(ctx->loop);
    if (ctx->stream) {
        g_api.thread_loop_lock(ctx->loop);
        g_api.stream_destroy(ctx->stream);
        g_api.thread_loop_unlock(ctx->loop);
    }
    if (ctx->core) {
        g_api.thread_loop_lock(ctx->loop);
        g_api.core_disconnect(ctx->core);
        g_api.thread_loop_unlock(ctx->loop);
    }
    if (ctx->context) {
        g_api.thread_loop_lock(ctx->loop);
        g_api.context_destroy(ctx->context);
        g_api.thread_loop_unlock(ctx->loop);
    }
    if (ctx->loop) g_api.thread_loop_destroy(ctx->loop);
fail_no_loop:
    if (pw_fd >= 0) close(pw_fd);
    pthread_mutex_destroy(&ctx->mu);
    pthread_cond_destroy(&ctx->cv);
    free(ctx->frame_buf);
    free(ctx);
    if (out_errno && *out_errno == 0) *out_errno = EIO;
    return NULL;
}

int mlc_pw_read_frame(MlcPwCtx *ctx, uint8_t *out_buf, size_t cap,
                      size_t *out_len, uint32_t *out_w, uint32_t *out_h,
                      uint32_t *out_stride, int *out_fmt,
                      uint32_t timeout_ms, int *out_errno) {
    if (out_errno) *out_errno = 0;
    if (!ctx || !out_buf || !out_len || !out_w || !out_h || !out_stride || !out_fmt) {
        if (out_errno) *out_errno = EINVAL;
        return -1;
    }

    pthread_mutex_lock(&ctx->mu);
    if (ctx->frame_seq == 0 && !ctx->closed && timeout_ms > 0) {
        struct timespec ts;
        clock_gettime(CLOCK_REALTIME, &ts);
        ts.tv_sec += timeout_ms / 1000;
        ts.tv_nsec += (long)(timeout_ms % 1000) * 1000000L;
        if (ts.tv_nsec >= 1000000000L) {
            ts.tv_sec += 1;
            ts.tv_nsec -= 1000000000L;
        }
        while (ctx->frame_seq == 0 && !ctx->closed) {
            int wrc = pthread_cond_timedwait(&ctx->cv, &ctx->mu, &ts);
            if (wrc == ETIMEDOUT) break;
        }
    }

    if (ctx->frame_seq == 0) {
        int err = ctx->err_code ? ctx->err_code : (ctx->closed ? EPIPE : EAGAIN);
        pthread_mutex_unlock(&ctx->mu);
        if (out_errno) *out_errno = err;
        return -1;
    }
    if (ctx->closed && ctx->frame_seq == ctx->read_seq) {
        int err = ctx->err_code ? ctx->err_code : EPIPE;
        pthread_mutex_unlock(&ctx->mu);
        if (out_errno) *out_errno = err;
        return -1;
    }

    size_t len = ctx->frame_len;
    *out_len = len;
    *out_w = ctx->frame_w;
    *out_h = ctx->frame_h;
    *out_stride = ctx->frame_stride;
    *out_fmt = ctx->frame_fmt;
    if (cap < len) {
        pthread_mutex_unlock(&ctx->mu);
        if (out_errno) *out_errno = ENOBUFS;
        return -1;
    }

    memcpy(out_buf, ctx->frame_buf, len);
    ctx->read_seq = ctx->frame_seq;
    pthread_mutex_unlock(&ctx->mu);
    return 0;
}

void mlc_pw_close(MlcPwCtx *ctx) {
    if (!ctx) return;
    pthread_mutex_lock(&ctx->mu);
    ctx->closed = 1;
    pthread_cond_broadcast(&ctx->cv);
    pthread_mutex_unlock(&ctx->mu);

    if (ctx->loop) g_api.thread_loop_stop(ctx->loop);
    if (ctx->stream) {
        g_api.thread_loop_lock(ctx->loop);
        g_api.stream_destroy(ctx->stream);
        g_api.thread_loop_unlock(ctx->loop);
        ctx->stream = NULL;
    }
    if (ctx->core) {
        g_api.thread_loop_lock(ctx->loop);
        g_api.core_disconnect(ctx->core);
        g_api.thread_loop_unlock(ctx->loop);
        ctx->core = NULL;
    }
    if (ctx->context) {
        g_api.thread_loop_lock(ctx->loop);
        g_api.context_destroy(ctx->context);
        g_api.thread_loop_unlock(ctx->loop);
        ctx->context = NULL;
    }
    if (ctx->loop) {
        g_api.thread_loop_destroy(ctx->loop);
        ctx->loop = NULL;
    }
    pthread_mutex_destroy(&ctx->mu);
    pthread_cond_destroy(&ctx->cv);
    free(ctx->frame_buf);
    free(ctx);
}

#else

typedef struct {
    int unused;
} MlcPwCtx;

MlcPwCtx *mlc_pw_open(int pw_fd, uint32_t node_id, uint32_t fps, int *out_errno) {
    (void)node_id;
    (void)fps;
    if (pw_fd >= 0) close(pw_fd);
    if (out_errno) *out_errno = ENOTSUP;
    return NULL;
}

int mlc_pw_read_frame(MlcPwCtx *ctx, uint8_t *out_buf, size_t cap,
                      size_t *out_len, uint32_t *out_w, uint32_t *out_h,
                      uint32_t *out_stride, int *out_fmt,
                      uint32_t timeout_ms, int *out_errno) {
    (void)ctx;
    (void)out_buf;
    (void)cap;
    (void)out_len;
    (void)out_w;
    (void)out_h;
    (void)out_stride;
    (void)out_fmt;
    (void)timeout_ms;
    if (out_errno) *out_errno = ENOTSUP;
    return -1;
}

void mlc_pw_close(MlcPwCtx *ctx) {
    (void)ctx;
}

#endif
