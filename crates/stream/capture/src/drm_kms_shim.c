#define _GNU_SOURCE
#include <dirent.h>
#include <dlfcn.h>
#include <drm.h>
#include <drm_fourcc.h>
#include <drm_mode.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/dma-buf.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>
#include <va/va.h>
#include <va/va_drm.h>
#include <va/va_drmcommon.h>
#include <va/va_vpp.h>
#include <xf86drm.h>
#include <xf86drmMode.h>

#ifndef MLC_DRM_PLANE_TYPE_PRIMARY
#define MLC_DRM_PLANE_TYPE_PRIMARY 1
#endif
#ifndef MLC_DRM_PLANE_TYPE_CURSOR
#define MLC_DRM_PLANE_TYPE_CURSOR 2
#endif

/* Self-contained Khronos EGL / GLES3 / GBM ABI types & constants for dlopen(). */
typedef void *MlcEglDisplay;
typedef void *MlcEglContext;
typedef void *MlcEglSurface;
typedef void *MlcEglConfig;
typedef void *MlcEglImage;
typedef void *MlcEglDeviceEXT;
typedef unsigned int MlcEglBool;
typedef unsigned int MlcEglEnum;
typedef int32_t MlcEglInt;
typedef intptr_t MlcEglAttrib;
typedef void (*MlcVoidFn)(void);

typedef unsigned int MlcGlUint;
typedef unsigned int MlcGlEnum;
typedef int MlcGlInt;
typedef int MlcGlSizei;
typedef char MlcGlChar;

#define MLC_EGL_NO_DISPLAY ((MlcEglDisplay)0)
#define MLC_EGL_NO_CONTEXT ((MlcEglContext)0)
#define MLC_EGL_NO_SURFACE ((MlcEglSurface)0)
#define MLC_EGL_NO_IMAGE ((MlcEglImage)0)
#define MLC_EGL_SUCCESS 0x3000
#define MLC_EGL_NONE 0x3038
#define MLC_EGL_EXTENSIONS 0x3055
#define MLC_EGL_HEIGHT 0x3056
#define MLC_EGL_WIDTH 0x3057
#define MLC_EGL_CONTEXT_CLIENT_VERSION 0x3098
#define MLC_EGL_OPENGL_ES_API 0x30A0
#define MLC_EGL_PLATFORM_GBM_KHR 0x31D7
#define MLC_EGL_PLATFORM_DEVICE_EXT 0x313F
#define MLC_EGL_DRM_RENDER_NODE_FILE_EXT 0x3377
#define MLC_EGL_LINUX_DMA_BUF_EXT 0x3270
#define MLC_EGL_LINUX_DRM_FOURCC_EXT 0x3271
#define MLC_EGL_DMA_BUF_PLANE0_FD_EXT 0x3272
#define MLC_EGL_DMA_BUF_PLANE0_OFFSET_EXT 0x3273
#define MLC_EGL_DMA_BUF_PLANE0_PITCH_EXT 0x3274
#define MLC_EGL_DMA_BUF_PLANE1_FD_EXT 0x3275
#define MLC_EGL_DMA_BUF_PLANE1_OFFSET_EXT 0x3276
#define MLC_EGL_DMA_BUF_PLANE1_PITCH_EXT 0x3277
#define MLC_EGL_DMA_BUF_PLANE2_FD_EXT 0x3278
#define MLC_EGL_DMA_BUF_PLANE2_OFFSET_EXT 0x3279
#define MLC_EGL_DMA_BUF_PLANE2_PITCH_EXT 0x327A
#define MLC_EGL_DMA_BUF_PLANE3_FD_EXT 0x3440
#define MLC_EGL_DMA_BUF_PLANE3_OFFSET_EXT 0x3441
#define MLC_EGL_DMA_BUF_PLANE3_PITCH_EXT 0x3442
#define MLC_EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT 0x3443
#define MLC_EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT 0x3444
#define MLC_EGL_DMA_BUF_PLANE1_MODIFIER_LO_EXT 0x3445
#define MLC_EGL_DMA_BUF_PLANE1_MODIFIER_HI_EXT 0x3446
#define MLC_EGL_DMA_BUF_PLANE2_MODIFIER_LO_EXT 0x3447
#define MLC_EGL_DMA_BUF_PLANE2_MODIFIER_HI_EXT 0x3448
#define MLC_EGL_DMA_BUF_PLANE3_MODIFIER_LO_EXT 0x3449
#define MLC_EGL_DMA_BUF_PLANE3_MODIFIER_HI_EXT 0x344A

#define MLC_GL_TEXTURE_2D 0x0DE1
#define MLC_GL_TEXTURE_EXTERNAL_OES 0x8D65
#define MLC_GL_TEXTURE0 0x84C0
#define MLC_GL_TEXTURE_MAG_FILTER 0x2800
#define MLC_GL_TEXTURE_MIN_FILTER 0x2801
#define MLC_GL_TEXTURE_WRAP_S 0x2802
#define MLC_GL_TEXTURE_WRAP_T 0x2803
#define MLC_GL_NEAREST 0x2600
#define MLC_GL_LINEAR 0x2601
#define MLC_GL_CLAMP_TO_EDGE 0x812F
#define MLC_GL_FRAMEBUFFER 0x8D40
#define MLC_GL_COLOR_ATTACHMENT0 0x8CE0
#define MLC_GL_FRAMEBUFFER_COMPLETE 0x8CD5
#define MLC_GL_R8 0x8229
#define MLC_GL_RED 0x1903
#define MLC_GL_RG8 0x822B
#define MLC_GL_RG 0x8227
#define MLC_GL_UNSIGNED_BYTE 0x1401
#define MLC_GL_VERTEX_SHADER 0x8B31
#define MLC_GL_FRAGMENT_SHADER 0x8B30
#define MLC_GL_COMPILE_STATUS 0x8B81
#define MLC_GL_LINK_STATUS 0x8B82
#define MLC_GL_TRIANGLES 0x0004
#define MLC_GL_PACK_ALIGNMENT 0x0D05
#define MLC_GL_PACK_ROW_LENGTH 0x0D02
#define MLC_GL_RENDERER 0x1F01
#define MLC_GL_VERSION 0x1F02
#define MLC_GL_NO_ERROR 0

typedef struct {
    char name[64];
    char card_path[64];
    uint32_t conn_id;
    uint32_t crtc_id;
    uint32_t width;
    uint32_t height;
    uint32_t hz;
    int connected;
    int enabled;
} MlcDrmOutput;

typedef struct {
    int card_fd;
    char card_path[64];
    char display_name[64];
    uint32_t conn_id;
    uint32_t crtc_id;
    uint32_t crtc_mask;
    uint32_t primary_plane_id;
    uint32_t cursor_plane_id;
    uint32_t cursor_prop_crtc_x;
    uint32_t cursor_prop_crtc_y;
    int width;
    int height;

    int va_fd;
    VADisplay va_dpy;
    VAConfigID vpp_cfg;
    VAContextID vpp_ctx;
    VASurfaceID dst_surf;
    VAImage nv12_img;
    VAImageFormat nv12_fmt;
    int va_initialized;
    int va_targets_ready;
    int va_target_w;
    int va_target_h;
    int use_vaapi;
    uint64_t prime2_failed_mod;
    int has_prime2_failed_mod;

    /* Headless EGL/GBM + GLES3 DMA-BUF modifier import state (dlopen). */
    void *egl_lib;
    void *gles_lib;
    void *gbm_lib;
    int egl_drm_fd;
    void *gbm_dev;
    MlcEglDisplay egl_dpy;
    MlcEglContext egl_ctx;
    int egl_initialized;
    int egl_has_dmabuf_mod;
    int use_egl;
    int egl_targets_ready;
    int egl_target_w;
    int egl_target_h;
    MlcGlUint ext_tex;
    MlcGlUint prog_y;
    MlcGlUint prog_uv;
    MlcGlUint fbo_y;
    MlcGlUint tex_y;
    MlcGlUint fbo_uv;
    MlcGlUint tex_uv;

    void *(*gbm_create_device)(int fd);
    void (*gbm_device_destroy)(void *gbm);

    MlcVoidFn (*eglGetProcAddress)(const char *procname);
    MlcEglDisplay (*eglGetPlatformDisplay)(MlcEglEnum platform, void *native_display,
                                           const MlcEglAttrib *attrib_list);
    MlcEglDisplay (*eglGetPlatformDisplayEXT)(MlcEglEnum platform, void *native_display,
                                              const MlcEglInt *attrib_list);
    MlcEglBool (*eglQueryDevicesEXT)(MlcEglInt max_devices, MlcEglDeviceEXT *devices,
                                     MlcEglInt *num_devices);
    const char *(*eglQueryDeviceStringEXT)(MlcEglDeviceEXT device, MlcEglInt name);
    MlcEglBool (*eglInitialize)(MlcEglDisplay dpy, MlcEglInt *major, MlcEglInt *minor);
    MlcEglBool (*eglTerminate)(MlcEglDisplay dpy);
    const char *(*eglQueryString)(MlcEglDisplay dpy, MlcEglInt name);
    MlcEglBool (*eglBindAPI)(MlcEglEnum api);
    MlcEglContext (*eglCreateContext)(MlcEglDisplay dpy, MlcEglConfig config,
                                      MlcEglContext share_context, const MlcEglInt *attrib_list);
    MlcEglBool (*eglDestroyContext)(MlcEglDisplay dpy, MlcEglContext ctx);
    MlcEglBool (*eglMakeCurrent)(MlcEglDisplay dpy, MlcEglSurface draw, MlcEglSurface read,
                                 MlcEglContext ctx);
    MlcEglInt (*eglGetError)(void);
    MlcEglImage (*eglCreateImageKHR)(MlcEglDisplay dpy, MlcEglContext ctx, MlcEglEnum target,
                                     void *buffer, const MlcEglInt *attrib_list);
    MlcEglBool (*eglDestroyImageKHR)(MlcEglDisplay dpy, MlcEglImage image);

    const unsigned char *(*glGetString)(MlcGlEnum name);
    MlcGlEnum (*glGetError)(void);
    void (*glGenTextures)(MlcGlSizei n, MlcGlUint *textures);
    void (*glDeleteTextures)(MlcGlSizei n, const MlcGlUint *textures);
    void (*glBindTexture)(MlcGlEnum target, MlcGlUint texture);
    void (*glTexParameteri)(MlcGlEnum target, MlcGlEnum pname, MlcGlInt param);
    void (*glTexImage2D)(MlcGlEnum target, MlcGlInt level, MlcGlInt internalformat, MlcGlSizei w,
                         MlcGlSizei h, MlcGlInt border, MlcGlEnum format, MlcGlEnum type,
                         const void *pixels);
    void (*glEGLImageTargetTexture2DOES)(MlcGlEnum target, MlcEglImage image);
    void (*glGenFramebuffers)(MlcGlSizei n, MlcGlUint *framebuffers);
    void (*glDeleteFramebuffers)(MlcGlSizei n, const MlcGlUint *framebuffers);
    void (*glBindFramebuffer)(MlcGlEnum target, MlcGlUint framebuffer);
    void (*glFramebufferTexture2D)(MlcGlEnum target, MlcGlEnum attachment, MlcGlEnum textarget,
                                   MlcGlUint texture, MlcGlInt level);
    MlcGlEnum (*glCheckFramebufferStatus)(MlcGlEnum target);
    MlcGlUint (*glCreateShader)(MlcGlEnum type);
    void (*glDeleteShader)(MlcGlUint shader);
    void (*glShaderSource)(MlcGlUint shader, MlcGlSizei count, const MlcGlChar *const *string,
                           const MlcGlInt *length);
    void (*glCompileShader)(MlcGlUint shader);
    void (*glGetShaderiv)(MlcGlUint shader, MlcGlEnum pname, MlcGlInt *params);
    void (*glGetShaderInfoLog)(MlcGlUint shader, MlcGlSizei bufSize, MlcGlSizei *length,
                               MlcGlChar *infoLog);
    MlcGlUint (*glCreateProgram)(void);
    void (*glDeleteProgram)(MlcGlUint program);
    void (*glAttachShader)(MlcGlUint program, MlcGlUint shader);
    void (*glLinkProgram)(MlcGlUint program);
    void (*glGetProgramiv)(MlcGlUint program, MlcGlEnum pname, MlcGlInt *params);
    void (*glGetProgramInfoLog)(MlcGlUint program, MlcGlSizei bufSize, MlcGlSizei *length,
                                MlcGlChar *infoLog);
    void (*glUseProgram)(MlcGlUint program);
    MlcGlInt (*glGetUniformLocation)(MlcGlUint program, const MlcGlChar *name);
    void (*glUniform1i)(MlcGlInt location, MlcGlInt v0);
    void (*glActiveTexture)(MlcGlEnum texture);
    void (*glViewport)(MlcGlInt x, MlcGlInt y, MlcGlSizei width, MlcGlSizei height);
    void (*glDrawArrays)(MlcGlEnum mode, MlcGlInt first, MlcGlSizei count);
    void (*glPixelStorei)(MlcGlEnum pname, MlcGlInt param);
    void (*glReadPixels)(MlcGlInt x, MlcGlInt y, MlcGlSizei width, MlcGlSizei height,
                         MlcGlEnum format, MlcGlEnum type, void *pixels);
} MlcDrmCtx;

typedef struct {
    uint32_t width;
    uint32_t height;
    uint32_t drm_fourcc;
    uint64_t modifier;
    uint32_t num_planes;
    uint32_t num_objects;
    uint32_t plane_obj_idx[4];
    uint32_t pitches[4];
    uint32_t offsets[4];
    int prime_fds[4];
    uint64_t obj_sizes[4];
} MlcExportedFb;

static void close_gem_handle(int card_fd, uint32_t handle) {
    if (card_fd < 0 || handle == 0) return;
    struct drm_gem_close arg;
    memset(&arg, 0, sizeof(arg));
    arg.handle = handle;
    drmIoctl(card_fd, DRM_IOCTL_GEM_CLOSE, &arg);
}

static void close_exported_fb(MlcExportedFb *fb) {
    if (!fb) return;
    for (int i = 0; i < 4; i++) {
        if (fb->prime_fds[i] >= 0) {
            close(fb->prime_fds[i]);
            fb->prime_fds[i] = -1;
        }
    }
}

static uint8_t clamp_u8(double v, double lo, double hi) {
    if (v < lo) return (uint8_t)lo;
    if (v > hi) return (uint8_t)hi;
    return (uint8_t)(v + 0.5);
}

static void rgb_to_ycbcr_bt709_limited(uint8_t r, uint8_t g, uint8_t b,
                                       uint8_t *oy, uint8_t *ocb, uint8_t *ocr) {
    double rf = (double)r / 255.0;
    double gf = (double)g / 255.0;
    double bf = (double)b / 255.0;
    double y = 0.2126 * rf + 0.7152 * gf + 0.0722 * bf;
    double cb = -0.1146 * rf - 0.3854 * gf + 0.5000 * bf;
    double cr = 0.5000 * rf - 0.4542 * gf - 0.0458 * bf;
    *oy = clamp_u8(16.0 + 219.0 * y, 16.0, 235.0);
    *ocb = clamp_u8(128.0 + 224.0 * cb, 16.0, 240.0);
    *ocr = clamp_u8(128.0 + 224.0 * cr, 16.0, 240.0);
}

static int map_drm_fourcc(uint32_t drm_fourcc, uint32_t *va_fourcc, uint32_t *rt_format,
                          int *is_bgr, int *is_10bit) {
    *is_bgr = 1;
    *is_10bit = 0;
    switch (drm_fourcc) {
        case DRM_FORMAT_XRGB8888:
            *va_fourcc = VA_FOURCC_BGRX;
            *rt_format = VA_RT_FORMAT_RGB32;
            return 1;
        case DRM_FORMAT_ARGB8888:
            *va_fourcc = VA_FOURCC_BGRA;
            *rt_format = VA_RT_FORMAT_RGB32;
            return 1;
        case DRM_FORMAT_XBGR8888:
            *va_fourcc = VA_FOURCC_RGBX;
            *rt_format = VA_RT_FORMAT_RGB32;
            *is_bgr = 0;
            return 1;
        case DRM_FORMAT_ABGR8888:
            *va_fourcc = VA_FOURCC_RGBA;
            *rt_format = VA_RT_FORMAT_RGB32;
            *is_bgr = 0;
            return 1;
        case DRM_FORMAT_XRGB2101010:
            *va_fourcc = VA_FOURCC_X2R10G10B10;
            *rt_format = VA_RT_FORMAT_RGB32_10;
            *is_bgr = 1;
            *is_10bit = 1;
            return 1;
        case DRM_FORMAT_ARGB2101010:
            *va_fourcc = VA_FOURCC_A2R10G10B10;
            *rt_format = VA_RT_FORMAT_RGB32_10;
            *is_bgr = 1;
            *is_10bit = 1;
            return 1;
#ifdef DRM_FORMAT_XBGR2101010
        case DRM_FORMAT_XBGR2101010:
#ifdef VA_FOURCC_X2B10G10R10
            *va_fourcc = VA_FOURCC_X2B10G10R10;
#else
            *va_fourcc = VA_FOURCC('X', 'B', '3', '0');
#endif
            *rt_format = VA_RT_FORMAT_RGB32_10;
            *is_bgr = 0;
            *is_10bit = 1;
            return 1;
#endif
#ifdef DRM_FORMAT_ABGR2101010
        case DRM_FORMAT_ABGR2101010:
#ifdef VA_FOURCC_A2B10G10R10
            *va_fourcc = VA_FOURCC_A2B10G10R10;
#else
            *va_fourcc = VA_FOURCC('A', 'B', '3', '0');
#endif
            *rt_format = VA_RT_FORMAT_RGB32_10;
            *is_bgr = 0;
            *is_10bit = 1;
            return 1;
#endif
        default:
            return 0;
    }
}

static void format_connector_name(const drmModeConnector *conn, char *buf, size_t cap) {
    const char *tname = drmModeGetConnectorTypeName(conn->connector_type);
    snprintf(buf, cap, "%s-%u", tname ? tname : "Unknown", conn->connector_type_id);
}

static uint32_t crtc_index_from_id(const drmModeRes *res, uint32_t crtc_id) {
    if (!res || crtc_id == 0) return UINT32_MAX;
    for (int i = 0; i < res->count_crtcs; i++) {
        if (res->crtcs[i] == crtc_id) return (uint32_t)i;
    }
    return UINT32_MAX;
}

static void inspect_plane_props(int card_fd, uint32_t plane_id, int *out_type,
                                uint32_t *out_prop_x, uint32_t *out_prop_y) {
    if (out_type) *out_type = -1;
    if (out_prop_x) *out_prop_x = 0;
    if (out_prop_y) *out_prop_y = 0;

    drmModeObjectPropertiesPtr props =
        drmModeObjectGetProperties(card_fd, plane_id, DRM_MODE_OBJECT_PLANE);
    if (!props) return;

    for (uint32_t i = 0; i < props->count_props; i++) {
        drmModePropertyPtr prop = drmModeGetProperty(card_fd, props->props[i]);
        if (!prop) continue;
        if (out_type && strcmp(prop->name, "type") == 0) {
            *out_type = (int)props->prop_values[i];
        } else if (out_prop_x && strcmp(prop->name, "CRTC_X") == 0) {
            *out_prop_x = prop->prop_id;
        } else if (out_prop_y && strcmp(prop->name, "CRTC_Y") == 0) {
            *out_prop_y = prop->prop_id;
        }
        drmModeFreeProperty(prop);
    }
    drmModeFreeObjectProperties(props);
}

static void read_cursor_xy(int card_fd, uint32_t plane_id, uint32_t prop_x, uint32_t prop_y,
                           int32_t *out_x, int32_t *out_y) {
    *out_x = 0;
    *out_y = 0;
    drmModeObjectPropertiesPtr props =
        drmModeObjectGetProperties(card_fd, plane_id, DRM_MODE_OBJECT_PLANE);
    if (!props) return;

    for (uint32_t i = 0; i < props->count_props; i++) {
        if (prop_x && props->props[i] == prop_x) {
            *out_x = (int32_t)(int64_t)props->prop_values[i];
        } else if (prop_y && props->props[i] == prop_y) {
            *out_y = (int32_t)(int64_t)props->prop_values[i];
        }
    }
    drmModeFreeObjectProperties(props);
}

static int find_planes_for_crtc(int card_fd, uint32_t crtc_id, uint32_t crtc_mask,
                                uint32_t *out_primary_plane, uint32_t *out_primary_fb,
                                uint32_t *out_cursor_plane,
                                uint32_t *out_prop_x, uint32_t *out_prop_y) {
    *out_primary_plane = 0;
    *out_primary_fb = 0;
    if (out_cursor_plane) *out_cursor_plane = 0;
    if (out_prop_x) *out_prop_x = 0;
    if (out_prop_y) *out_prop_y = 0;

    drmModePlaneResPtr pres = drmModeGetPlaneResources(card_fd);
    if (!pres) return -1;

    uint32_t fallback_cursor = 0;
    uint32_t fb_prop_x = 0, fb_prop_y = 0;

    for (uint32_t i = 0; i < pres->count_planes; i++) {
        drmModePlanePtr p = drmModeGetPlane(card_fd, pres->planes[i]);
        if (!p) continue;

        int ptype = -1;
        uint32_t px = 0, py = 0;
        inspect_plane_props(card_fd, p->plane_id, &ptype, &px, &py);

        if (ptype == MLC_DRM_PLANE_TYPE_PRIMARY) {
            if (p->crtc_id == crtc_id && p->fb_id != 0) {
                *out_primary_plane = p->plane_id;
                *out_primary_fb = p->fb_id;
            }
        } else if (ptype == MLC_DRM_PLANE_TYPE_CURSOR && out_cursor_plane) {
            if (p->crtc_id == crtc_id) {
                *out_cursor_plane = p->plane_id;
                if (out_prop_x) *out_prop_x = px;
                if (out_prop_y) *out_prop_y = py;
            } else if (fallback_cursor == 0 && (p->possible_crtcs & crtc_mask) != 0) {
                fallback_cursor = p->plane_id;
                fb_prop_x = px;
                fb_prop_y = py;
            }
        }
        drmModeFreePlane(p);
    }
    drmModeFreePlaneResources(pres);

    if (out_cursor_plane && *out_cursor_plane == 0 && fallback_cursor != 0) {
        *out_cursor_plane = fallback_cursor;
        if (out_prop_x) *out_prop_x = fb_prop_x;
        if (out_prop_y) *out_prop_y = fb_prop_y;
    }
    return (*out_primary_plane != 0 && *out_primary_fb != 0) ? 0 : -1;
}

static int export_fb_primes(int card_fd, uint32_t fb_id, MlcExportedFb *out, int *out_errno) {
    memset(out, 0, sizeof(*out));
    for (int i = 0; i < 4; i++) out->prime_fds[i] = -1;
    if (out_errno) *out_errno = 0;

    uint32_t raw_handles[4] = {0, 0, 0, 0};

    drmModeFB2Ptr fb2 = drmModeGetFB2(card_fd, fb_id);
    if (fb2) {
        if (fb2->handles[0] == 0) {
            for (int i = 0; i < 4; i++) close_gem_handle(card_fd, fb2->handles[i]);
            drmModeFreeFB2(fb2);
            if (out_errno) *out_errno = EACCES;
            return -1;
        }
        out->width = fb2->width;
        out->height = fb2->height;
        out->drm_fourcc = fb2->pixel_format;
        out->modifier = (fb2->flags & DRM_MODE_FB_MODIFIERS)
                            ? fb2->modifier
                            : DRM_FORMAT_MOD_INVALID;
        for (int i = 0; i < 4; i++) {
            if (fb2->handles[i] == 0) break;
            raw_handles[i] = fb2->handles[i];
            out->pitches[i] = fb2->pitches[i];
            out->offsets[i] = fb2->offsets[i];
            out->num_planes++;
        }
        drmModeFreeFB2(fb2);
    } else {
        int err = errno;
        if (err == EACCES || err == EPERM) {
            if (out_errno) *out_errno = EACCES;
            return -1;
        }
        drmModeFBPtr fb = drmModeGetFB(card_fd, fb_id);
        if (!fb) {
            if (out_errno) *out_errno = errno ? errno : EIO;
            return -1;
        }
        if (fb->handle == 0) {
            drmModeFreeFB(fb);
            if (out_errno) *out_errno = EACCES;
            return -1;
        }
        out->width = fb->width;
        out->height = fb->height;
        out->drm_fourcc = (fb->depth == 32) ? DRM_FORMAT_ARGB8888 : DRM_FORMAT_XRGB8888;
        out->modifier = DRM_FORMAT_MOD_INVALID;
        raw_handles[0] = fb->handle;
        out->pitches[0] = fb->pitch;
        out->offsets[0] = 0;
        out->num_planes = 1;
        drmModeFreeFB(fb);
    }

    if (out->num_planes == 0) {
        if (out_errno) *out_errno = EINVAL;
        return -1;
    }

    uint32_t uniq_handles[4] = {0, 0, 0, 0};
    for (uint32_t p = 0; p < out->num_planes; p++) {
        uint32_t h = raw_handles[p];
        uint32_t found = UINT32_MAX;
        for (uint32_t k = 0; k < out->num_objects; k++) {
            if (uniq_handles[k] == h) {
                found = k;
                break;
            }
        }
        if (found == UINT32_MAX) {
            found = out->num_objects++;
            uniq_handles[found] = h;
        }
        out->plane_obj_idx[p] = found;
    }

    int export_err = 0;
    for (uint32_t k = 0; k < out->num_objects; k++) {
        int fd = -1;
        if (drmPrimeHandleToFD(card_fd, uniq_handles[k], DRM_CLOEXEC, &fd) != 0 ||
            fd < 0) {
            export_err = errno ? errno : EIO;
            break;
        }
        off_t sz = lseek(fd, 0, SEEK_END);
        if (sz > 0) {
            lseek(fd, 0, SEEK_SET);
            out->obj_sizes[k] = (uint64_t)sz;
        } else {
            out->obj_sizes[k] = (uint64_t)out->pitches[0] * (uint64_t)out->height;
        }
        out->prime_fds[k] = fd;
    }

    // Always release GEM handle references owned by our open DRM fd.
    for (uint32_t k = 0; k < out->num_objects; k++) {
        close_gem_handle(card_fd, uniq_handles[k]);
    }

    if (export_err != 0) {
        close_exported_fb(out);
        if (out_errno) *out_errno = export_err;
        return -1;
    }
    return 0;
}

static void destroy_vaapi_targets(MlcDrmCtx *ctx) {
    if (!ctx || !ctx->va_initialized) return;
    if (ctx->va_targets_ready) {
        if (ctx->nv12_img.image_id != VA_INVALID_ID) {
            vaDestroyImage(ctx->va_dpy, ctx->nv12_img.image_id);
            memset(&ctx->nv12_img, 0, sizeof(ctx->nv12_img));
            ctx->nv12_img.image_id = VA_INVALID_ID;
        }
        if (ctx->vpp_ctx != VA_INVALID_ID) {
            vaDestroyContext(ctx->va_dpy, ctx->vpp_ctx);
            ctx->vpp_ctx = VA_INVALID_ID;
        }
        if (ctx->dst_surf != VA_INVALID_SURFACE) {
            vaDestroySurfaces(ctx->va_dpy, &ctx->dst_surf, 1);
            ctx->dst_surf = VA_INVALID_SURFACE;
        }
        ctx->va_targets_ready = 0;
    }
}

static void cleanup_vaapi(MlcDrmCtx *ctx) {
    if (!ctx) return;
    destroy_vaapi_targets(ctx);
    if (ctx->va_initialized) {
        if (ctx->vpp_cfg != VA_INVALID_ID) {
            vaDestroyConfig(ctx->va_dpy, ctx->vpp_cfg);
            ctx->vpp_cfg = VA_INVALID_ID;
        }
        vaTerminate(ctx->va_dpy);
        ctx->va_dpy = NULL;
        ctx->va_initialized = 0;
    }
    if (ctx->va_fd >= 0) {
        close(ctx->va_fd);
        ctx->va_fd = -1;
    }
    ctx->use_vaapi = 0;
}

static int create_vaapi_targets(MlcDrmCtx *ctx, int w, int h) {
    destroy_vaapi_targets(ctx);
    if (w < 2 || h < 2) return -1;

    VASurfaceAttrib attr;
    memset(&attr, 0, sizeof(attr));
    attr.type = VASurfaceAttribPixelFormat;
    attr.flags = VA_SURFACE_ATTRIB_SETTABLE;
    attr.value.type = VAGenericValueTypeInteger;
    attr.value.value.i = VA_FOURCC_NV12;

    if (vaCreateSurfaces(ctx->va_dpy, VA_RT_FORMAT_YUV420, (unsigned int)w, (unsigned int)h,
                         &ctx->dst_surf, 1, &attr, 1) != VA_STATUS_SUCCESS) {
        ctx->dst_surf = VA_INVALID_SURFACE;
        return -1;
    }

    if (vaCreateContext(ctx->va_dpy, ctx->vpp_cfg, w, h, VA_PROGRESSIVE,
                        &ctx->dst_surf, 1, &ctx->vpp_ctx) != VA_STATUS_SUCCESS) {
        ctx->vpp_ctx = VA_INVALID_ID;
        vaDestroySurfaces(ctx->va_dpy, &ctx->dst_surf, 1);
        ctx->dst_surf = VA_INVALID_SURFACE;
        return -1;
    }

    if (vaCreateImage(ctx->va_dpy, &ctx->nv12_fmt, w, h, &ctx->nv12_img) != VA_STATUS_SUCCESS) {
        ctx->nv12_img.image_id = VA_INVALID_ID;
        vaDestroyContext(ctx->va_dpy, ctx->vpp_ctx);
        ctx->vpp_ctx = VA_INVALID_ID;
        vaDestroySurfaces(ctx->va_dpy, &ctx->dst_surf, 1);
        ctx->dst_surf = VA_INVALID_SURFACE;
        return -1;
    }

    ctx->va_targets_ready = 1;
    ctx->va_target_w = w;
    ctx->va_target_h = h;
    return 0;
}

static int resolve_matching_render_path(const char *card_path, char *out_path, size_t cap) {
    if (!card_path || !out_path || cap == 0) return -1;
    const char *base = strrchr(card_path, '/');
    base = base ? base + 1 : card_path;

    char sys_drm[160];
    snprintf(sys_drm, sizeof(sys_drm), "/sys/class/drm/%s/device/drm", base);
    DIR *dir = opendir(sys_drm);
    if (dir) {
        struct dirent *ent;
        while ((ent = readdir(dir)) != NULL) {
            if (strncmp(ent->d_name, "renderD", 7) == 0) {
                snprintf(out_path, cap, "/dev/dri/%s", ent->d_name);
                closedir(dir);
                return 0;
            }
        }
        closedir(dir);
    }
    return -1;
}

static int open_matching_render_fd(const char *card_path) {
    char rpath[300];
    if (resolve_matching_render_path(card_path, rpath, sizeof(rpath)) == 0) {
        int rfd = open(rpath, O_RDWR | O_CLOEXEC);
        if (rfd >= 0) return rfd;
    }
    return open(card_path, O_RDWR | O_CLOEXEC);
}

static int mlc_has_egl_ext(const char *exts, const char *name) {
    if (!exts || !name) return 0;
    size_t len = strlen(name);
    const char *p = exts;
    while (*p) {
        while (*p == ' ') p++;
        if (!*p) break;
        const char *end = p;
        while (*end && *end != ' ') end++;
        if ((size_t)(end - p) == len && memcmp(p, name, len) == 0) return 1;
        p = end;
    }
    return 0;
}

static void *mlc_dlsym_req(void *lib, const char *name) {
    return lib ? dlsym(lib, name) : NULL;
}

static MlcVoidFn mlc_egl_proc(MlcDrmCtx *ctx, const char *name) {
    MlcVoidFn fn = ctx->eglGetProcAddress ? ctx->eglGetProcAddress(name) : NULL;
    if (!fn && ctx->egl_lib) {
        *(void **)(&fn) = dlsym(ctx->egl_lib, name);
    }
    return fn;
}

static void *mlc_gles_proc(MlcDrmCtx *ctx, const char *name) {
    void *fn = ctx->gles_lib ? dlsym(ctx->gles_lib, name) : NULL;
    if (!fn && ctx->eglGetProcAddress) {
        fn = (void *)ctx->eglGetProcAddress(name);
    }
    return fn;
}

static void destroy_egl_targets(MlcDrmCtx *ctx) {
    if (!ctx) return;
    if (ctx->fbo_y && ctx->glDeleteFramebuffers) {
        ctx->glDeleteFramebuffers(1, &ctx->fbo_y);
        ctx->fbo_y = 0;
    }
    if (ctx->tex_y && ctx->glDeleteTextures) {
        ctx->glDeleteTextures(1, &ctx->tex_y);
        ctx->tex_y = 0;
    }
    if (ctx->fbo_uv && ctx->glDeleteFramebuffers) {
        ctx->glDeleteFramebuffers(1, &ctx->fbo_uv);
        ctx->fbo_uv = 0;
    }
    if (ctx->tex_uv && ctx->glDeleteTextures) {
        ctx->glDeleteTextures(1, &ctx->tex_uv);
        ctx->tex_uv = 0;
    }
    ctx->egl_targets_ready = 0;
    ctx->egl_target_w = 0;
    ctx->egl_target_h = 0;
}

static int create_egl_fbo(MlcDrmCtx *ctx, int w, int h, MlcGlInt internal_fmt, MlcGlEnum fmt,
                          MlcGlUint *out_fbo, MlcGlUint *out_tex) {
    MlcGlUint tex = 0, fbo = 0;
    ctx->glGenTextures(1, &tex);
    ctx->glBindTexture(MLC_GL_TEXTURE_2D, tex);
    ctx->glTexParameteri(MLC_GL_TEXTURE_2D, MLC_GL_TEXTURE_MIN_FILTER, MLC_GL_NEAREST);
    ctx->glTexParameteri(MLC_GL_TEXTURE_2D, MLC_GL_TEXTURE_MAG_FILTER, MLC_GL_NEAREST);
    ctx->glTexParameteri(MLC_GL_TEXTURE_2D, MLC_GL_TEXTURE_WRAP_S, MLC_GL_CLAMP_TO_EDGE);
    ctx->glTexParameteri(MLC_GL_TEXTURE_2D, MLC_GL_TEXTURE_WRAP_T, MLC_GL_CLAMP_TO_EDGE);
    ctx->glTexImage2D(MLC_GL_TEXTURE_2D, 0, internal_fmt, w, h, 0, fmt, MLC_GL_UNSIGNED_BYTE, NULL);

    ctx->glGenFramebuffers(1, &fbo);
    ctx->glBindFramebuffer(MLC_GL_FRAMEBUFFER, fbo);
    ctx->glFramebufferTexture2D(MLC_GL_FRAMEBUFFER, MLC_GL_COLOR_ATTACHMENT0, MLC_GL_TEXTURE_2D,
                                tex, 0);
    MlcGlEnum status = ctx->glCheckFramebufferStatus(MLC_GL_FRAMEBUFFER);
    if (status != MLC_GL_FRAMEBUFFER_COMPLETE) {
        ctx->glBindFramebuffer(MLC_GL_FRAMEBUFFER, 0);
        ctx->glDeleteFramebuffers(1, &fbo);
        ctx->glDeleteTextures(1, &tex);
        return -1;
    }
    *out_fbo = fbo;
    *out_tex = tex;
    return 0;
}

static int create_egl_targets(MlcDrmCtx *ctx, int w, int h) {
    destroy_egl_targets(ctx);
    if (w < 2 || h < 2) return -1;
    if (create_egl_fbo(ctx, w, h, MLC_GL_R8, MLC_GL_RED, &ctx->fbo_y, &ctx->tex_y) != 0) {
        destroy_egl_targets(ctx);
        return -1;
    }
    if (create_egl_fbo(ctx, w / 2, h / 2, MLC_GL_RG8, MLC_GL_RG, &ctx->fbo_uv, &ctx->tex_uv) !=
        0) {
        destroy_egl_targets(ctx);
        return -1;
    }
    ctx->glBindFramebuffer(MLC_GL_FRAMEBUFFER, 0);
    ctx->glBindTexture(MLC_GL_TEXTURE_2D, 0);
    ctx->egl_targets_ready = 1;
    ctx->egl_target_w = w;
    ctx->egl_target_h = h;
    return 0;
}

static MlcGlUint compile_gl_shader(MlcDrmCtx *ctx, MlcGlEnum type, const char *src) {
    MlcGlUint sh = ctx->glCreateShader(type);
    if (!sh) return 0;
    const MlcGlChar *srcs[1] = {src};
    ctx->glShaderSource(sh, 1, srcs, NULL);
    ctx->glCompileShader(sh);
    MlcGlInt ok = 0;
    ctx->glGetShaderiv(sh, MLC_GL_COMPILE_STATUS, &ok);
    if (!ok) {
        char log[512] = {0};
        ctx->glGetShaderInfoLog(sh, (MlcGlSizei)sizeof(log), NULL, log);
        fprintf(stderr, "[capture/drm] EGL shader 编译失败: %s\n", log);
        ctx->glDeleteShader(sh);
        return 0;
    }
    return sh;
}

static MlcGlUint link_gl_program(MlcDrmCtx *ctx, const char *vs_src, const char *fs_src) {
    MlcGlUint vs = compile_gl_shader(ctx, MLC_GL_VERTEX_SHADER, vs_src);
    MlcGlUint fs = compile_gl_shader(ctx, MLC_GL_FRAGMENT_SHADER, fs_src);
    if (!vs || !fs) {
        if (vs) ctx->glDeleteShader(vs);
        if (fs) ctx->glDeleteShader(fs);
        return 0;
    }
    MlcGlUint prog = ctx->glCreateProgram();
    if (!prog) {
        ctx->glDeleteShader(vs);
        ctx->glDeleteShader(fs);
        return 0;
    }
    ctx->glAttachShader(prog, vs);
    ctx->glAttachShader(prog, fs);
    ctx->glLinkProgram(prog);
    ctx->glDeleteShader(vs);
    ctx->glDeleteShader(fs);
    MlcGlInt ok = 0;
    ctx->glGetProgramiv(prog, MLC_GL_LINK_STATUS, &ok);
    if (!ok) {
        char log[512] = {0};
        ctx->glGetProgramInfoLog(prog, (MlcGlSizei)sizeof(log), NULL, log);
        fprintf(stderr, "[capture/drm] EGL program 链接失败: %s\n", log);
        ctx->glDeleteProgram(prog);
        return 0;
    }
    ctx->glUseProgram(prog);
    MlcGlInt loc = ctx->glGetUniformLocation(prog, "tex");
    if (loc >= 0) ctx->glUniform1i(loc, 0);
    ctx->glUseProgram(0);
    return prog;
}

static void cleanup_egl(MlcDrmCtx *ctx) {
    if (!ctx) return;
    if (ctx->egl_dpy != MLC_EGL_NO_DISPLAY && ctx->egl_ctx != MLC_EGL_NO_CONTEXT &&
        ctx->eglMakeCurrent) {
        if (ctx->eglMakeCurrent(ctx->egl_dpy, MLC_EGL_NO_SURFACE, MLC_EGL_NO_SURFACE,
                                ctx->egl_ctx)) {
            destroy_egl_targets(ctx);
            if (ctx->ext_tex && ctx->glDeleteTextures) {
                ctx->glDeleteTextures(1, &ctx->ext_tex);
                ctx->ext_tex = 0;
            }
            if (ctx->prog_y && ctx->glDeleteProgram) {
                ctx->glDeleteProgram(ctx->prog_y);
                ctx->prog_y = 0;
            }
            if (ctx->prog_uv && ctx->glDeleteProgram) {
                ctx->glDeleteProgram(ctx->prog_uv);
                ctx->prog_uv = 0;
            }
        }
        ctx->eglMakeCurrent(ctx->egl_dpy, MLC_EGL_NO_SURFACE, MLC_EGL_NO_SURFACE,
                            MLC_EGL_NO_CONTEXT);
    }
    if (ctx->egl_dpy != MLC_EGL_NO_DISPLAY && ctx->egl_ctx != MLC_EGL_NO_CONTEXT &&
        ctx->eglDestroyContext) {
        ctx->eglDestroyContext(ctx->egl_dpy, ctx->egl_ctx);
        ctx->egl_ctx = MLC_EGL_NO_CONTEXT;
    }
    if (ctx->egl_initialized && ctx->egl_dpy != MLC_EGL_NO_DISPLAY && ctx->eglTerminate) {
        ctx->eglTerminate(ctx->egl_dpy);
    }
    ctx->egl_dpy = MLC_EGL_NO_DISPLAY;
    ctx->egl_initialized = 0;
    ctx->use_egl = 0;

    if (ctx->gbm_dev && ctx->gbm_device_destroy) {
        ctx->gbm_device_destroy(ctx->gbm_dev);
        ctx->gbm_dev = NULL;
    }
    if (ctx->egl_drm_fd >= 0) {
        close(ctx->egl_drm_fd);
        ctx->egl_drm_fd = -1;
    }
    if (ctx->gbm_lib) {
        dlclose(ctx->gbm_lib);
        ctx->gbm_lib = NULL;
    }
    if (ctx->gles_lib) {
        dlclose(ctx->gles_lib);
        ctx->gles_lib = NULL;
    }
    if (ctx->egl_lib) {
        dlclose(ctx->egl_lib);
        ctx->egl_lib = NULL;
    }
}

static int init_egl(MlcDrmCtx *ctx, int w, int h) {
    ctx->egl_drm_fd = -1;
    ctx->egl_dpy = MLC_EGL_NO_DISPLAY;
    ctx->egl_ctx = MLC_EGL_NO_CONTEXT;

    ctx->egl_lib = dlopen("libEGL.so.1", RTLD_LAZY | RTLD_LOCAL);
    ctx->gles_lib = dlopen("libGLESv2.so.2", RTLD_LAZY | RTLD_LOCAL);
    if (!ctx->egl_lib || !ctx->gles_lib) {
        cleanup_egl(ctx);
        return -1;
    }

    *(void **)(&ctx->eglGetProcAddress) = mlc_dlsym_req(ctx->egl_lib, "eglGetProcAddress");
    *(void **)(&ctx->eglGetPlatformDisplay) = mlc_dlsym_req(ctx->egl_lib, "eglGetPlatformDisplay");
    *(void **)(&ctx->eglInitialize) = mlc_dlsym_req(ctx->egl_lib, "eglInitialize");
    *(void **)(&ctx->eglTerminate) = mlc_dlsym_req(ctx->egl_lib, "eglTerminate");
    *(void **)(&ctx->eglQueryString) = mlc_dlsym_req(ctx->egl_lib, "eglQueryString");
    *(void **)(&ctx->eglBindAPI) = mlc_dlsym_req(ctx->egl_lib, "eglBindAPI");
    *(void **)(&ctx->eglCreateContext) = mlc_dlsym_req(ctx->egl_lib, "eglCreateContext");
    *(void **)(&ctx->eglDestroyContext) = mlc_dlsym_req(ctx->egl_lib, "eglDestroyContext");
    *(void **)(&ctx->eglMakeCurrent) = mlc_dlsym_req(ctx->egl_lib, "eglMakeCurrent");
    *(void **)(&ctx->eglGetError) = mlc_dlsym_req(ctx->egl_lib, "eglGetError");

    *(void **)(&ctx->eglGetPlatformDisplayEXT) = mlc_egl_proc(ctx, "eglGetPlatformDisplayEXT");
    *(void **)(&ctx->eglQueryDevicesEXT) = mlc_egl_proc(ctx, "eglQueryDevicesEXT");
    *(void **)(&ctx->eglQueryDeviceStringEXT) = mlc_egl_proc(ctx, "eglQueryDeviceStringEXT");
    *(void **)(&ctx->eglCreateImageKHR) = mlc_egl_proc(ctx, "eglCreateImageKHR");
    *(void **)(&ctx->eglDestroyImageKHR) = mlc_egl_proc(ctx, "eglDestroyImageKHR");

    *(void **)(&ctx->glGetString) = mlc_gles_proc(ctx, "glGetString");
    *(void **)(&ctx->glGetError) = mlc_gles_proc(ctx, "glGetError");
    *(void **)(&ctx->glGenTextures) = mlc_gles_proc(ctx, "glGenTextures");
    *(void **)(&ctx->glDeleteTextures) = mlc_gles_proc(ctx, "glDeleteTextures");
    *(void **)(&ctx->glBindTexture) = mlc_gles_proc(ctx, "glBindTexture");
    *(void **)(&ctx->glTexParameteri) = mlc_gles_proc(ctx, "glTexParameteri");
    *(void **)(&ctx->glTexImage2D) = mlc_gles_proc(ctx, "glTexImage2D");
    *(void **)(&ctx->glEGLImageTargetTexture2DOES) =
        mlc_gles_proc(ctx, "glEGLImageTargetTexture2DOES");
    *(void **)(&ctx->glGenFramebuffers) = mlc_gles_proc(ctx, "glGenFramebuffers");
    *(void **)(&ctx->glDeleteFramebuffers) = mlc_gles_proc(ctx, "glDeleteFramebuffers");
    *(void **)(&ctx->glBindFramebuffer) = mlc_gles_proc(ctx, "glBindFramebuffer");
    *(void **)(&ctx->glFramebufferTexture2D) = mlc_gles_proc(ctx, "glFramebufferTexture2D");
    *(void **)(&ctx->glCheckFramebufferStatus) = mlc_gles_proc(ctx, "glCheckFramebufferStatus");
    *(void **)(&ctx->glCreateShader) = mlc_gles_proc(ctx, "glCreateShader");
    *(void **)(&ctx->glDeleteShader) = mlc_gles_proc(ctx, "glDeleteShader");
    *(void **)(&ctx->glShaderSource) = mlc_gles_proc(ctx, "glShaderSource");
    *(void **)(&ctx->glCompileShader) = mlc_gles_proc(ctx, "glCompileShader");
    *(void **)(&ctx->glGetShaderiv) = mlc_gles_proc(ctx, "glGetShaderiv");
    *(void **)(&ctx->glGetShaderInfoLog) = mlc_gles_proc(ctx, "glGetShaderInfoLog");
    *(void **)(&ctx->glCreateProgram) = mlc_gles_proc(ctx, "glCreateProgram");
    *(void **)(&ctx->glDeleteProgram) = mlc_gles_proc(ctx, "glDeleteProgram");
    *(void **)(&ctx->glAttachShader) = mlc_gles_proc(ctx, "glAttachShader");
    *(void **)(&ctx->glLinkProgram) = mlc_gles_proc(ctx, "glLinkProgram");
    *(void **)(&ctx->glGetProgramiv) = mlc_gles_proc(ctx, "glGetProgramiv");
    *(void **)(&ctx->glGetProgramInfoLog) = mlc_gles_proc(ctx, "glGetProgramInfoLog");
    *(void **)(&ctx->glUseProgram) = mlc_gles_proc(ctx, "glUseProgram");
    *(void **)(&ctx->glGetUniformLocation) = mlc_gles_proc(ctx, "glGetUniformLocation");
    *(void **)(&ctx->glUniform1i) = mlc_gles_proc(ctx, "glUniform1i");
    *(void **)(&ctx->glActiveTexture) = mlc_gles_proc(ctx, "glActiveTexture");
    *(void **)(&ctx->glViewport) = mlc_gles_proc(ctx, "glViewport");
    *(void **)(&ctx->glDrawArrays) = mlc_gles_proc(ctx, "glDrawArrays");
    *(void **)(&ctx->glPixelStorei) = mlc_gles_proc(ctx, "glPixelStorei");
    *(void **)(&ctx->glReadPixels) = mlc_gles_proc(ctx, "glReadPixels");

    if (!ctx->eglInitialize || !ctx->eglTerminate || !ctx->eglQueryString || !ctx->eglBindAPI ||
        !ctx->eglCreateContext || !ctx->eglDestroyContext || !ctx->eglMakeCurrent ||
        !ctx->eglCreateImageKHR || !ctx->eglDestroyImageKHR || !ctx->glGenTextures ||
        !ctx->glDeleteTextures || !ctx->glBindTexture || !ctx->glTexParameteri ||
        !ctx->glTexImage2D || !ctx->glEGLImageTargetTexture2DOES || !ctx->glGenFramebuffers ||
        !ctx->glDeleteFramebuffers || !ctx->glBindFramebuffer || !ctx->glFramebufferTexture2D ||
        !ctx->glCheckFramebufferStatus || !ctx->glCreateShader || !ctx->glDeleteShader ||
        !ctx->glShaderSource || !ctx->glCompileShader || !ctx->glGetShaderiv ||
        !ctx->glGetShaderInfoLog || !ctx->glCreateProgram || !ctx->glDeleteProgram ||
        !ctx->glAttachShader || !ctx->glLinkProgram || !ctx->glGetProgramiv ||
        !ctx->glGetProgramInfoLog || !ctx->glUseProgram || !ctx->glGetUniformLocation ||
        !ctx->glUniform1i || !ctx->glActiveTexture || !ctx->glViewport || !ctx->glDrawArrays ||
        !ctx->glPixelStorei || !ctx->glReadPixels || !ctx->glGetError) {
        cleanup_egl(ctx);
        return -1;
    }

    char render_path[300];
    if (resolve_matching_render_path(ctx->card_path, render_path, sizeof(render_path)) != 0) {
        snprintf(render_path, sizeof(render_path), "%s", ctx->card_path);
    }

    ctx->gbm_lib = dlopen("libgbm.so.1", RTLD_LAZY | RTLD_LOCAL);
    if (ctx->gbm_lib) {
        *(void **)(&ctx->gbm_create_device) = mlc_dlsym_req(ctx->gbm_lib, "gbm_create_device");
        *(void **)(&ctx->gbm_device_destroy) = mlc_dlsym_req(ctx->gbm_lib, "gbm_device_destroy");
        if (ctx->gbm_create_device && ctx->gbm_device_destroy) {
            ctx->egl_drm_fd = open(render_path, O_RDWR | O_CLOEXEC);
            if (ctx->egl_drm_fd >= 0) {
                ctx->gbm_dev = ctx->gbm_create_device(ctx->egl_drm_fd);
                if (ctx->gbm_dev) {
                    if (ctx->eglGetPlatformDisplayEXT) {
                        ctx->egl_dpy = ctx->eglGetPlatformDisplayEXT(MLC_EGL_PLATFORM_GBM_KHR,
                                                                     ctx->gbm_dev, NULL);
                    } else if (ctx->eglGetPlatformDisplay) {
                        ctx->egl_dpy = ctx->eglGetPlatformDisplay(MLC_EGL_PLATFORM_GBM_KHR,
                                                                  ctx->gbm_dev, NULL);
                    }
                }
            }
        }
        if (ctx->egl_dpy == MLC_EGL_NO_DISPLAY) {
            if (ctx->gbm_dev && ctx->gbm_device_destroy) {
                ctx->gbm_device_destroy(ctx->gbm_dev);
                ctx->gbm_dev = NULL;
            }
            if (ctx->egl_drm_fd >= 0) {
                close(ctx->egl_drm_fd);
                ctx->egl_drm_fd = -1;
            }
        }
    }

    if (ctx->egl_dpy == MLC_EGL_NO_DISPLAY && ctx->eglQueryDevicesEXT &&
        ctx->eglQueryDeviceStringEXT && ctx->eglGetPlatformDisplayEXT) {
        MlcEglDeviceEXT devs[16];
        MlcEglInt ndevs = 0;
        if (ctx->eglQueryDevicesEXT(16, devs, &ndevs) && ndevs > 0) {
            for (MlcEglInt i = 0; i < ndevs; i++) {
                const char *rnode =
                    ctx->eglQueryDeviceStringEXT(devs[i], MLC_EGL_DRM_RENDER_NODE_FILE_EXT);
                if (rnode && strcmp(rnode, render_path) == 0) {
                    ctx->egl_dpy = ctx->eglGetPlatformDisplayEXT(MLC_EGL_PLATFORM_DEVICE_EXT,
                                                                 devs[i], NULL);
                    if (ctx->egl_dpy != MLC_EGL_NO_DISPLAY) break;
                }
            }
        }
    }

    if (ctx->egl_dpy == MLC_EGL_NO_DISPLAY) {
        cleanup_egl(ctx);
        return -1;
    }

    MlcEglInt maj = 0, min = 0;
    if (!ctx->eglInitialize(ctx->egl_dpy, &maj, &min)) {
        cleanup_egl(ctx);
        return -1;
    }
    ctx->egl_initialized = 1;

    const char *exts = ctx->eglQueryString(ctx->egl_dpy, MLC_EGL_EXTENSIONS);
    if (!mlc_has_egl_ext(exts, "EGL_EXT_image_dma_buf_import") ||
        !mlc_has_egl_ext(exts, "EGL_KHR_surfaceless_context")) {
        cleanup_egl(ctx);
        return -1;
    }
    ctx->egl_has_dmabuf_mod = mlc_has_egl_ext(exts, "EGL_EXT_image_dma_buf_import_modifiers");

    if (!ctx->eglBindAPI(MLC_EGL_OPENGL_ES_API)) {
        cleanup_egl(ctx);
        return -1;
    }

    MlcEglInt ctx_attrs[3] = {MLC_EGL_CONTEXT_CLIENT_VERSION, 3, MLC_EGL_NONE};
    ctx->egl_ctx =
        ctx->eglCreateContext(ctx->egl_dpy, NULL, MLC_EGL_NO_CONTEXT, ctx_attrs);
    if (ctx->egl_ctx == MLC_EGL_NO_CONTEXT) {
        cleanup_egl(ctx);
        return -1;
    }

    if (!ctx->eglMakeCurrent(ctx->egl_dpy, MLC_EGL_NO_SURFACE, MLC_EGL_NO_SURFACE,
                             ctx->egl_ctx)) {
        cleanup_egl(ctx);
        return -1;
    }

    static const char *VS_SRC =
        "#version 300 es\n"
        "out vec2 uv;\n"
        "void main() {\n"
        "  vec2 p = vec2((gl_VertexID == 1) ? 3.0 : -1.0, (gl_VertexID == 2) ? 3.0 : -1.0);\n"
        "  uv = p * 0.5 + 0.5;\n"
        "  gl_Position = vec4(p, 0.0, 1.0);\n"
        "}\n";
    static const char *FS_Y_SRC =
        "#version 300 es\n"
        "#extension GL_OES_EGL_image_external_essl3 : require\n"
        "precision highp float;\n"
        "uniform samplerExternalOES tex;\n"
        "in vec2 uv;\n"
        "out float outY;\n"
        "void main() {\n"
        "  vec3 c = texture(tex, uv).rgb;\n"
        "  outY = clamp((16.0 + 219.0 * dot(c, vec3(0.2126, 0.7152, 0.0722))) / 255.0,\n"
        "               16.0 / 255.0, 235.0 / 255.0);\n"
        "}\n";
    static const char *FS_UV_SRC =
        "#version 300 es\n"
        "#extension GL_OES_EGL_image_external_essl3 : require\n"
        "precision highp float;\n"
        "uniform samplerExternalOES tex;\n"
        "in vec2 uv;\n"
        "out vec2 outUV;\n"
        "void main() {\n"
        "  vec3 c = texture(tex, uv).rgb;\n"
        "  float cb = clamp((128.0 + 224.0 * dot(c, vec3(-0.114572, -0.385428, 0.500000))) / 255.0,\n"
        "                   16.0 / 255.0, 240.0 / 255.0);\n"
        "  float cr = clamp((128.0 + 224.0 * dot(c, vec3(0.500000, -0.454153, -0.045847))) / 255.0,\n"
        "                   16.0 / 255.0, 240.0 / 255.0);\n"
        "  outUV = vec2(cb, cr);\n"
        "}\n";

    ctx->prog_y = link_gl_program(ctx, VS_SRC, FS_Y_SRC);
    ctx->prog_uv = link_gl_program(ctx, VS_SRC, FS_UV_SRC);
    if (!ctx->prog_y || !ctx->prog_uv) {
        cleanup_egl(ctx);
        return -1;
    }

    ctx->glGenTextures(1, &ctx->ext_tex);
    if (!ctx->ext_tex || create_egl_targets(ctx, w, h) != 0) {
        cleanup_egl(ctx);
        return -1;
    }

    const char *renderer = ctx->glGetString ? (const char *)ctx->glGetString(MLC_GL_RENDERER) : NULL;
    fprintf(stderr, "[capture/drm] EGL/GLES3 DMA-BUF 采集就绪: renderer=\"%s\" modifiers=%s\n",
            renderer ? renderer : "unknown", ctx->egl_has_dmabuf_mod ? "true" : "false");

    ctx->eglMakeCurrent(ctx->egl_dpy, MLC_EGL_NO_SURFACE, MLC_EGL_NO_SURFACE,
                        MLC_EGL_NO_CONTEXT);
    ctx->use_egl = 1;
    return 0;
}

static int capture_via_egl(MlcDrmCtx *ctx, const MlcExportedFb *fb, int cap_w, int cap_h,
                           uint8_t *nv12_out) {
    if (!ctx || !ctx->use_egl || !fb || fb->num_planes == 0) return -1;
    if (!ctx->eglMakeCurrent(ctx->egl_dpy, MLC_EGL_NO_SURFACE, MLC_EGL_NO_SURFACE,
                             ctx->egl_ctx)) {
        return -1;
    }

    if (!ctx->egl_targets_ready || ctx->egl_target_w != cap_w || ctx->egl_target_h != cap_h) {
        if (create_egl_targets(ctx, cap_w, cap_h) != 0) {
            ctx->eglMakeCurrent(ctx->egl_dpy, MLC_EGL_NO_SURFACE, MLC_EGL_NO_SURFACE,
                                MLC_EGL_NO_CONTEXT);
            return -1;
        }
    }

    static const MlcEglInt plane_fd[4] = {
        MLC_EGL_DMA_BUF_PLANE0_FD_EXT,
        MLC_EGL_DMA_BUF_PLANE1_FD_EXT,
        MLC_EGL_DMA_BUF_PLANE2_FD_EXT,
        MLC_EGL_DMA_BUF_PLANE3_FD_EXT,
    };
    static const MlcEglInt plane_off[4] = {
        MLC_EGL_DMA_BUF_PLANE0_OFFSET_EXT,
        MLC_EGL_DMA_BUF_PLANE1_OFFSET_EXT,
        MLC_EGL_DMA_BUF_PLANE2_OFFSET_EXT,
        MLC_EGL_DMA_BUF_PLANE3_OFFSET_EXT,
    };
    static const MlcEglInt plane_pitch[4] = {
        MLC_EGL_DMA_BUF_PLANE0_PITCH_EXT,
        MLC_EGL_DMA_BUF_PLANE1_PITCH_EXT,
        MLC_EGL_DMA_BUF_PLANE2_PITCH_EXT,
        MLC_EGL_DMA_BUF_PLANE3_PITCH_EXT,
    };
    static const MlcEglInt plane_mod_lo[4] = {
        MLC_EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT,
        MLC_EGL_DMA_BUF_PLANE1_MODIFIER_LO_EXT,
        MLC_EGL_DMA_BUF_PLANE2_MODIFIER_LO_EXT,
        MLC_EGL_DMA_BUF_PLANE3_MODIFIER_LO_EXT,
    };
    static const MlcEglInt plane_mod_hi[4] = {
        MLC_EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT,
        MLC_EGL_DMA_BUF_PLANE1_MODIFIER_HI_EXT,
        MLC_EGL_DMA_BUF_PLANE2_MODIFIER_HI_EXT,
        MLC_EGL_DMA_BUF_PLANE3_MODIFIER_HI_EXT,
    };

    MlcEglInt attrs[64];
    size_t n = 0;
    attrs[n++] = MLC_EGL_WIDTH;
    attrs[n++] = (MlcEglInt)fb->width;
    attrs[n++] = MLC_EGL_HEIGHT;
    attrs[n++] = (MlcEglInt)fb->height;
    attrs[n++] = MLC_EGL_LINUX_DRM_FOURCC_EXT;
    attrs[n++] = (MlcEglInt)fb->drm_fourcc;

    int use_mod = (fb->modifier != DRM_FORMAT_MOD_INVALID) && ctx->egl_has_dmabuf_mod;
    for (uint32_t p = 0; p < fb->num_planes && p < 4; p++) {
        uint32_t oi = fb->plane_obj_idx[p];
        if (oi >= fb->num_objects || fb->prime_fds[oi] < 0) {
            ctx->eglMakeCurrent(ctx->egl_dpy, MLC_EGL_NO_SURFACE, MLC_EGL_NO_SURFACE,
                                MLC_EGL_NO_CONTEXT);
            return -1;
        }
        attrs[n++] = plane_fd[p];
        attrs[n++] = (MlcEglInt)fb->prime_fds[oi];
        attrs[n++] = plane_off[p];
        attrs[n++] = (MlcEglInt)fb->offsets[p];
        attrs[n++] = plane_pitch[p];
        attrs[n++] = (MlcEglInt)fb->pitches[p];
        if (use_mod) {
            attrs[n++] = plane_mod_lo[p];
            attrs[n++] = (MlcEglInt)(fb->modifier & 0xffffffffu);
            attrs[n++] = plane_mod_hi[p];
            attrs[n++] = (MlcEglInt)((fb->modifier >> 32) & 0xffffffffu);
        }
    }
    attrs[n++] = MLC_EGL_NONE;

    MlcEglImage img =
        ctx->eglCreateImageKHR(ctx->egl_dpy, MLC_EGL_NO_CONTEXT, MLC_EGL_LINUX_DMA_BUF_EXT, NULL,
                               attrs);
    if (img == MLC_EGL_NO_IMAGE) {
        ctx->eglMakeCurrent(ctx->egl_dpy, MLC_EGL_NO_SURFACE, MLC_EGL_NO_SURFACE,
                            MLC_EGL_NO_CONTEXT);
        return -1;
    }

    while (ctx->glGetError() != MLC_GL_NO_ERROR) {}

    ctx->glActiveTexture(MLC_GL_TEXTURE0);
    ctx->glBindTexture(MLC_GL_TEXTURE_EXTERNAL_OES, ctx->ext_tex);
    ctx->glTexParameteri(MLC_GL_TEXTURE_EXTERNAL_OES, MLC_GL_TEXTURE_WRAP_S, MLC_GL_CLAMP_TO_EDGE);
    ctx->glTexParameteri(MLC_GL_TEXTURE_EXTERNAL_OES, MLC_GL_TEXTURE_WRAP_T, MLC_GL_CLAMP_TO_EDGE);
    ctx->glEGLImageTargetTexture2DOES(MLC_GL_TEXTURE_EXTERNAL_OES, img);

    ctx->glPixelStorei(MLC_GL_PACK_ALIGNMENT, 1);
    ctx->glPixelStorei(MLC_GL_PACK_ROW_LENGTH, 0);

    /* Pass 1: Y plane with nearest texel sampling for sharp desktop text. */
    ctx->glTexParameteri(MLC_GL_TEXTURE_EXTERNAL_OES, MLC_GL_TEXTURE_MIN_FILTER, MLC_GL_NEAREST);
    ctx->glTexParameteri(MLC_GL_TEXTURE_EXTERNAL_OES, MLC_GL_TEXTURE_MAG_FILTER, MLC_GL_NEAREST);
    ctx->glBindFramebuffer(MLC_GL_FRAMEBUFFER, ctx->fbo_y);
    ctx->glViewport(0, 0, cap_w, cap_h);
    ctx->glUseProgram(ctx->prog_y);
    ctx->glDrawArrays(MLC_GL_TRIANGLES, 0, 3);
    ctx->glReadPixels(0, 0, cap_w, cap_h, MLC_GL_RED, MLC_GL_UNSIGNED_BYTE, nv12_out);

    /* Pass 2: UV plane with 2x2 box average via bilinear filtering at half-res texel centers. */
    ctx->glTexParameteri(MLC_GL_TEXTURE_EXTERNAL_OES, MLC_GL_TEXTURE_MIN_FILTER, MLC_GL_LINEAR);
    ctx->glTexParameteri(MLC_GL_TEXTURE_EXTERNAL_OES, MLC_GL_TEXTURE_MAG_FILTER, MLC_GL_LINEAR);
    ctx->glBindFramebuffer(MLC_GL_FRAMEBUFFER, ctx->fbo_uv);
    ctx->glViewport(0, 0, cap_w / 2, cap_h / 2);
    ctx->glUseProgram(ctx->prog_uv);
    ctx->glDrawArrays(MLC_GL_TRIANGLES, 0, 3);
    ctx->glReadPixels(0, 0, cap_w / 2, cap_h / 2, MLC_GL_RG, MLC_GL_UNSIGNED_BYTE,
                      nv12_out + (size_t)cap_w * (size_t)cap_h);

    ctx->glUseProgram(0);
    ctx->glBindFramebuffer(MLC_GL_FRAMEBUFFER, 0);
    ctx->glBindTexture(MLC_GL_TEXTURE_EXTERNAL_OES, 0);
    MlcGlEnum gl_err = ctx->glGetError();
    ctx->eglDestroyImageKHR(ctx->egl_dpy, img);
    ctx->eglMakeCurrent(ctx->egl_dpy, MLC_EGL_NO_SURFACE, MLC_EGL_NO_SURFACE,
                        MLC_EGL_NO_CONTEXT);
    return (gl_err == MLC_GL_NO_ERROR) ? 0 : -1;
}

static int init_vaapi(MlcDrmCtx *ctx, int w, int h) {
    ctx->va_fd = -1;
    ctx->vpp_cfg = VA_INVALID_ID;
    ctx->vpp_ctx = VA_INVALID_ID;
    ctx->dst_surf = VA_INVALID_SURFACE;
    ctx->nv12_img.image_id = VA_INVALID_ID;

    ctx->va_fd = open_matching_render_fd(ctx->card_path);
    if (ctx->va_fd < 0) return -1;

    ctx->va_dpy = vaGetDisplayDRM(ctx->va_fd);
    if (!ctx->va_dpy) {
        cleanup_vaapi(ctx);
        return -1;
    }

    int maj = 0, min = 0;
    if (vaInitialize(ctx->va_dpy, &maj, &min) != VA_STATUS_SUCCESS) {
        ctx->va_dpy = NULL;
        cleanup_vaapi(ctx);
        return -1;
    }
    ctx->va_initialized = 1;

    int max_eps = vaMaxNumEntrypoints(ctx->va_dpy);
    if (max_eps <= 0) {
        cleanup_vaapi(ctx);
        return -1;
    }
    VAEntrypoint *eps = calloc((size_t)max_eps, sizeof(VAEntrypoint));
    if (!eps) {
        cleanup_vaapi(ctx);
        return -1;
    }
    int num_eps = 0;
    int has_vpp = 0;
    if (vaQueryConfigEntrypoints(ctx->va_dpy, VAProfileNone, eps, &num_eps) == VA_STATUS_SUCCESS) {
        for (int i = 0; i < num_eps; i++) {
            if (eps[i] == VAEntrypointVideoProc) {
                has_vpp = 1;
                break;
            }
        }
    }
    free(eps);
    if (!has_vpp) {
        cleanup_vaapi(ctx);
        return -1;
    }

    if (vaCreateConfig(ctx->va_dpy, VAProfileNone, VAEntrypointVideoProc, NULL, 0, &ctx->vpp_cfg) !=
        VA_STATUS_SUCCESS) {
        ctx->vpp_cfg = VA_INVALID_ID;
        cleanup_vaapi(ctx);
        return -1;
    }

    int max_fmts = vaMaxNumImageFormats(ctx->va_dpy);
    if (max_fmts <= 0) {
        cleanup_vaapi(ctx);
        return -1;
    }
    VAImageFormat *fmts = calloc((size_t)max_fmts, sizeof(VAImageFormat));
    if (!fmts) {
        cleanup_vaapi(ctx);
        return -1;
    }
    int num_fmts = 0;
    int found_nv12 = 0;
    if (vaQueryImageFormats(ctx->va_dpy, fmts, &num_fmts) == VA_STATUS_SUCCESS) {
        for (int i = 0; i < num_fmts; i++) {
            if (fmts[i].fourcc == VA_FOURCC_NV12) {
                ctx->nv12_fmt = fmts[i];
                found_nv12 = 1;
                break;
            }
        }
    }
    free(fmts);
    if (!found_nv12) {
        cleanup_vaapi(ctx);
        return -1;
    }

    if (create_vaapi_targets(ctx, w, h) != 0) {
        cleanup_vaapi(ctx);
        return -1;
    }

    ctx->use_vaapi = 1;
    return 0;
}

static void linear_rgb32_to_nv12(const uint8_t *src, uint32_t stride, int w, int h,
                                 int is_bgr, int is_10bit, uint8_t *nv12_out) {
    uint8_t *y_plane = nv12_out;
    uint8_t *uv_plane = nv12_out + (size_t)w * (size_t)h;

    for (int row = 0; row < h; row++) {
        const uint8_t *line = src + (size_t)row * stride;
        uint8_t *yrow = y_plane + (size_t)row * (size_t)w;
        for (int col = 0; col < w; col++) {
            uint8_t r, g, b;
            if (is_10bit) {
                uint32_t px;
                memcpy(&px, line + (size_t)col * 4, 4);
                if (is_bgr) {
                    r = (uint8_t)((px >> 22) & 0xff);
                    g = (uint8_t)((px >> 12) & 0xff);
                    b = (uint8_t)((px >> 2) & 0xff);
                } else {
                    b = (uint8_t)((px >> 22) & 0xff);
                    g = (uint8_t)((px >> 12) & 0xff);
                    r = (uint8_t)((px >> 2) & 0xff);
                }
            } else {
                const uint8_t *p = line + (size_t)col * 4;
                if (is_bgr) {
                    b = p[0];
                    g = p[1];
                    r = p[2];
                } else {
                    r = p[0];
                    g = p[1];
                    b = p[2];
                }
            }
            uint8_t y, cb, cr;
            rgb_to_ycbcr_bt709_limited(r, g, b, &y, &cb, &cr);
            yrow[col] = y;
        }
    }

    for (int row = 0; row < h / 2; row++) {
        const uint8_t *l0 = src + (size_t)(row * 2) * stride;
        const uint8_t *l1 = src + (size_t)(row * 2 + 1) * stride;
        uint8_t *uvrow = uv_plane + (size_t)row * (size_t)w;
        for (int col = 0; col < w / 2; col++) {
            int cb_sum = 0, cr_sum = 0;
            const uint8_t *rows[2] = {l0, l1};
            for (int dy = 0; dy < 2; dy++) {
                for (int dx = 0; dx < 2; dx++) {
                    int cx = col * 2 + dx;
                    uint8_t r, g, b;
                    if (is_10bit) {
                        uint32_t px;
                        memcpy(&px, rows[dy] + (size_t)cx * 4, 4);
                        if (is_bgr) {
                            r = (uint8_t)((px >> 22) & 0xff);
                            g = (uint8_t)((px >> 12) & 0xff);
                            b = (uint8_t)((px >> 2) & 0xff);
                        } else {
                            b = (uint8_t)((px >> 22) & 0xff);
                            g = (uint8_t)((px >> 12) & 0xff);
                            r = (uint8_t)((px >> 2) & 0xff);
                        }
                    } else {
                        const uint8_t *p = rows[dy] + (size_t)cx * 4;
                        if (is_bgr) {
                            b = p[0];
                            g = p[1];
                            r = p[2];
                        } else {
                            r = p[0];
                            g = p[1];
                            b = p[2];
                        }
                    }
                    uint8_t y, cb, cr;
                    rgb_to_ycbcr_bt709_limited(r, g, b, &y, &cb, &cr);
                    cb_sum += cb;
                    cr_sum += cr;
                }
            }
            uvrow[col * 2] = (uint8_t)(cb_sum / 4);
            uvrow[col * 2 + 1] = (uint8_t)(cr_sum / 4);
        }
    }
}

static void dma_sync(int fd, uint64_t flags) {
#ifdef DMA_BUF_IOCTL_SYNC
    struct dma_buf_sync sync;
    memset(&sync, 0, sizeof(sync));
    sync.flags = flags;
    ioctl(fd, DMA_BUF_IOCTL_SYNC, &sync);
#else
    (void)fd;
    (void)flags;
#endif
}

static void composite_cursor_on_nv12(MlcDrmCtx *ctx, int w, int h, uint8_t *nv12_out) {
    if (ctx->cursor_plane_id == 0) return;

    drmModePlanePtr cp = drmModeGetPlane(ctx->card_fd, ctx->cursor_plane_id);
    if (!cp) return;
    if (cp->crtc_id != ctx->crtc_id || cp->fb_id == 0) {
        drmModeFreePlane(cp);
        return;
    }
    uint32_t fb_id = cp->fb_id;
    drmModeFreePlane(cp);

    int32_t cx = 0, cy = 0;
    read_cursor_xy(ctx->card_fd, ctx->cursor_plane_id,
                   ctx->cursor_prop_crtc_x, ctx->cursor_prop_crtc_y, &cx, &cy);

    MlcExportedFb cfb;
    int err = 0;
    if (export_fb_primes(ctx->card_fd, fb_id, &cfb, &err) != 0) return;

    int linear = (cfb.modifier == 0 || cfb.modifier == DRM_FORMAT_MOD_INVALID);
    if (!linear || (cfb.drm_fourcc != DRM_FORMAT_ARGB8888 && cfb.drm_fourcc != DRM_FORMAT_ABGR8888) ||
        cfb.prime_fds[0] < 0) {
        close_exported_fb(&cfb);
        return;
    }

    size_t need_bytes = (size_t)cfb.offsets[0] + (size_t)cfb.pitches[0] * (size_t)cfb.height;
    size_t map_len = (cfb.obj_sizes[0] > need_bytes) ? (size_t)cfb.obj_sizes[0] : need_bytes;
    void *mapped = mmap(NULL, map_len, PROT_READ, MAP_SHARED, cfb.prime_fds[0], 0);
    if (mapped == MAP_FAILED) {
        close_exported_fb(&cfb);
        return;
    }
#ifdef DMA_BUF_SYNC_START
    dma_sync(cfb.prime_fds[0], DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ);
#endif

    const uint8_t *pixels = (const uint8_t *)mapped + cfb.offsets[0];
    int bgr = (cfb.drm_fourcc == DRM_FORMAT_ARGB8888);
    uint8_t *y_plane = nv12_out;
    uint8_t *uv_plane = nv12_out + (size_t)w * (size_t)h;

    for (uint32_t sy = 0; sy < cfb.height; sy++) {
        int dy = (int)cy + (int)sy;
        if (dy < 0 || dy >= h) continue;
        const uint8_t *srow = pixels + (size_t)sy * cfb.pitches[0];
        for (uint32_t sx = 0; sx < cfb.width; sx++) {
            int dx = (int)cx + (int)sx;
            if (dx < 0 || dx >= w) continue;
            const uint8_t *p = srow + (size_t)sx * 4;
            uint8_t a = p[3];
            if (a == 0) continue;
            uint8_t r = bgr ? p[2] : p[0];
            uint8_t g = p[1];
            uint8_t b = bgr ? p[0] : p[2];
            uint8_t cy_val, ccb_val, ccr_val;
            rgb_to_ycbcr_bt709_limited(r, g, b, &cy_val, &ccb_val, &ccr_val);
            uint32_t alpha = a;
            uint32_t inv = 255 - alpha;
            size_t yi = (size_t)dy * (size_t)w + (size_t)dx;
            y_plane[yi] = (uint8_t)((alpha * cy_val + inv * y_plane[yi] + 127) / 255);
            if ((dx & 1) == 0 && (dy & 1) == 0) {
                size_t uvi = (size_t)(dy / 2) * (size_t)w + (size_t)dx;
                uv_plane[uvi] = (uint8_t)((alpha * ccb_val + inv * uv_plane[uvi] + 127) / 255);
                uv_plane[uvi + 1] = (uint8_t)((alpha * ccr_val + inv * uv_plane[uvi + 1] + 127) / 255);
            }
        }
    }

#ifdef DMA_BUF_SYNC_END
    dma_sync(cfb.prime_fds[0], DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ);
#endif
    munmap(mapped, map_len);
    close_exported_fb(&cfb);
}

int mlc_drm_list_outputs(MlcDrmOutput *out, int max_out) {
    if (!out || max_out <= 0) return 0;
    int count = 0;

    for (int card = 0; card < 8 && count < max_out; card++) {
        char path[64];
        snprintf(path, sizeof(path), "/dev/dri/card%d", card);
        int fd = open(path, O_RDONLY | O_CLOEXEC);
        if (fd < 0) continue;
        if (!drmIsKMS(fd)) {
            close(fd);
            continue;
        }
        drmModeResPtr res = drmModeGetResources(fd);
        if (!res) {
            close(fd);
            continue;
        }
        for (int i = 0; i < res->count_connectors && count < max_out; i++) {
            drmModeConnectorPtr conn = drmModeGetConnectorCurrent(fd, res->connectors[i]);
            if (!conn) continue;

            MlcDrmOutput item;
            memset(&item, 0, sizeof(item));
            format_connector_name(conn, item.name, sizeof(item.name));
            snprintf(item.card_path, sizeof(item.card_path), "%s", path);
            item.conn_id = conn->connector_id;
            item.connected = (conn->connection == DRM_MODE_CONNECTED) ? 1 : 0;

            uint32_t crtc_id = 0;
            if (conn->encoder_id != 0) {
                drmModeEncoderPtr enc = drmModeGetEncoder(fd, conn->encoder_id);
                if (enc) {
                    crtc_id = enc->crtc_id;
                    drmModeFreeEncoder(enc);
                }
            }
            if (crtc_id != 0) {
                drmModeCrtcPtr crtc = drmModeGetCrtc(fd, crtc_id);
                if (crtc) {
                    if (crtc->mode_valid && crtc->width > 0 && crtc->height > 0) {
                        item.crtc_id = crtc_id;
                        item.width = crtc->width;
                        item.height = crtc->height;
                        item.hz = crtc->mode.vrefresh;
                        item.enabled = 1;
                    }
                    drmModeFreeCrtc(crtc);
                }
            }
            if (!item.enabled && item.connected && conn->count_modes > 0) {
                item.width = conn->modes[0].hdisplay;
                item.height = conn->modes[0].vdisplay;
                item.hz = conn->modes[0].vrefresh;
            }
            if (item.connected) {
                out[count++] = item;
            }
            drmModeFreeConnector(conn);
        }
        drmModeFreeResources(res);
        close(fd);
    }
    return count;
}

MlcDrmCtx *mlc_drm_open(const char *display_name, char *chosen_name, size_t chosen_cap,
                        int *out_width, int *out_height, int *out_errno) {
    if (out_errno) *out_errno = 0;
    if (out_width) *out_width = 0;
    if (out_height) *out_height = 0;

    int best_fd = -1;
    char best_card[64] = {0};
    char best_name[64] = {0};
    uint32_t best_conn = 0;
    uint32_t best_crtc = 0;
    uint32_t best_crtc_mask = 0;
    uint32_t best_primary_plane = 0;
    uint32_t best_primary_fb = 0;
    uint32_t best_cursor_plane = 0;
    uint32_t best_prop_x = 0;
    uint32_t best_prop_y = 0;
    int best_w = 0, best_h = 0;
    uint64_t best_area = 0;
    int saw_perm_err = 0;
    int saw_connected = 0;

    for (int card = 0; card < 8; card++) {
        char path[64];
        snprintf(path, sizeof(path), "/dev/dri/card%d", card);
        int fd = open(path, O_RDONLY | O_CLOEXEC);
        if (fd < 0) continue;
        if (!drmIsKMS(fd) || drmSetClientCap(fd, DRM_CLIENT_CAP_UNIVERSAL_PLANES, 1) != 0) {
            close(fd);
            continue;
        }
        drmModeResPtr res = drmModeGetResources(fd);
        if (!res) {
            close(fd);
            continue;
        }

        int used_fd = 0;
        for (int i = 0; i < res->count_connectors; i++) {
            drmModeConnectorPtr conn = drmModeGetConnectorCurrent(fd, res->connectors[i]);
            if (!conn) continue;
            if (conn->connection != DRM_MODE_CONNECTED) {
                drmModeFreeConnector(conn);
                continue;
            }
            saw_connected = 1;
            char cname[64];
            format_connector_name(conn, cname, sizeof(cname));

            if (display_name && display_name[0] && strcasecmp(cname, display_name) != 0) {
                drmModeFreeConnector(conn);
                continue;
            }

            uint32_t crtc_id = 0;
            if (conn->encoder_id != 0) {
                drmModeEncoderPtr enc = drmModeGetEncoder(fd, conn->encoder_id);
                if (enc) {
                    crtc_id = enc->crtc_id;
                    drmModeFreeEncoder(enc);
                }
            }
            if (crtc_id == 0) {
                drmModeFreeConnector(conn);
                continue;
            }

            drmModeCrtcPtr crtc = drmModeGetCrtc(fd, crtc_id);
            if (!crtc || !crtc->mode_valid || crtc->width < 2 || crtc->height < 2) {
                if (crtc) drmModeFreeCrtc(crtc);
                drmModeFreeConnector(conn);
                continue;
            }
            int w = (int)(crtc->width & ~1u);
            int h = (int)(crtc->height & ~1u);
            drmModeFreeCrtc(crtc);

            uint32_t cidx = crtc_index_from_id(res, crtc_id);
            uint32_t cmask = (cidx < 32) ? (1u << cidx) : 0xffffffffu;
            uint32_t pplane = 0, pfb = 0, cplane = 0, px = 0, py = 0;
            if (find_planes_for_crtc(fd, crtc_id, cmask, &pplane, &pfb, &cplane, &px, &py) != 0) {
                drmModeFreeConnector(conn);
                continue;
            }

            MlcExportedFb probe_fb;
            int probe_err = 0;
            if (export_fb_primes(fd, pfb, &probe_fb, &probe_err) != 0) {
                if (probe_err == EACCES || probe_err == EPERM) saw_perm_err = 1;
                drmModeFreeConnector(conn);
                continue;
            }
            close_exported_fb(&probe_fb);

            uint64_t area = (uint64_t)w * (uint64_t)h;
            if (best_fd < 0 || area > best_area) {
                if (best_fd >= 0 && best_fd != fd) close(best_fd);
                best_fd = fd;
                used_fd = 1;
                snprintf(best_card, sizeof(best_card), "%s", path);
                snprintf(best_name, sizeof(best_name), "%s", cname);
                best_conn = conn->connector_id;
                best_crtc = crtc_id;
                best_crtc_mask = cmask;
                best_primary_plane = pplane;
                best_primary_fb = pfb;
                best_cursor_plane = cplane;
                best_prop_x = px;
                best_prop_y = py;
                best_w = w;
                best_h = h;
                best_area = area;
            }
            drmModeFreeConnector(conn);
        }
        drmModeFreeResources(res);
        if (!used_fd) close(fd);
    }

    if (best_fd < 0) {
        if (out_errno) {
            *out_errno = saw_perm_err ? EACCES : (saw_connected ? ENOENT : ENODEV);
        }
        return NULL;
    }

    MlcDrmCtx *ctx = calloc(1, sizeof(*ctx));
    if (!ctx) {
        close(best_fd);
        if (out_errno) *out_errno = ENOMEM;
        return NULL;
    }
    ctx->card_fd = best_fd;
    snprintf(ctx->card_path, sizeof(ctx->card_path), "%s", best_card);
    snprintf(ctx->display_name, sizeof(ctx->display_name), "%s", best_name);
    ctx->conn_id = best_conn;
    ctx->crtc_id = best_crtc;
    ctx->crtc_mask = best_crtc_mask;
    ctx->primary_plane_id = best_primary_plane;
    ctx->cursor_plane_id = best_cursor_plane;
    ctx->cursor_prop_crtc_x = best_prop_x;
    ctx->cursor_prop_crtc_y = best_prop_y;
    ctx->width = best_w;
    ctx->height = best_h;
    ctx->va_fd = -1;
    ctx->vpp_cfg = VA_INVALID_ID;
    ctx->vpp_ctx = VA_INVALID_ID;
    ctx->dst_surf = VA_INVALID_SURFACE;
    ctx->nv12_img.image_id = VA_INVALID_ID;
    ctx->egl_drm_fd = -1;

    (void)best_primary_fb;
    if (init_egl(ctx, ctx->width, ctx->height) != 0) {
        (void)init_vaapi(ctx, ctx->width, ctx->height);
    }

    if (chosen_name && chosen_cap > 0) {
        snprintf(chosen_name, chosen_cap, "%s", ctx->display_name);
    }
    if (out_width) *out_width = ctx->width;
    if (out_height) *out_height = ctx->height;
    return ctx;
}

static int refresh_active_primary(MlcDrmCtx *ctx, uint32_t *out_fb_id) {
    *out_fb_id = 0;
    drmModeConnectorPtr conn = drmModeGetConnectorCurrent(ctx->card_fd, ctx->conn_id);
    if (conn) {
        if (conn->connection == DRM_MODE_CONNECTED && conn->encoder_id != 0) {
            drmModeEncoderPtr enc = drmModeGetEncoder(ctx->card_fd, conn->encoder_id);
            if (enc) {
                if (enc->crtc_id != 0) ctx->crtc_id = enc->crtc_id;
                drmModeFreeEncoder(enc);
            }
        }
        drmModeFreeConnector(conn);
    }

    drmModeResPtr res = drmModeGetResources(ctx->card_fd);
    if (res) {
        uint32_t cidx = crtc_index_from_id(res, ctx->crtc_id);
        if (cidx < 32) ctx->crtc_mask = (1u << cidx);
        drmModeFreeResources(res);
    }

    uint32_t pplane = 0, pfb = 0, cplane = 0, px = 0, py = 0;
    if (find_planes_for_crtc(ctx->card_fd, ctx->crtc_id, ctx->crtc_mask,
                             &pplane, &pfb, &cplane, &px, &py) != 0) {
        return -1;
    }
    ctx->primary_plane_id = pplane;
    if (cplane != 0) {
        ctx->cursor_plane_id = cplane;
        ctx->cursor_prop_crtc_x = px;
        ctx->cursor_prop_crtc_y = py;
    }
    *out_fb_id = pfb;
    return 0;
}

int mlc_drm_capture_nv12(MlcDrmCtx *ctx, uint8_t *nv12_out, size_t cap,
                         int *out_w, int *out_h, int capture_cursor, int *out_errno) {
    if (out_errno) *out_errno = 0;
    if (!ctx || !nv12_out || !out_w || !out_h) {
        if (out_errno) *out_errno = EINVAL;
        return -1;
    }

    uint32_t fb_id = 0;
    drmModePlanePtr plane = drmModeGetPlane(ctx->card_fd, ctx->primary_plane_id);
    if (plane) {
        if (plane->crtc_id == ctx->crtc_id && plane->fb_id != 0) {
            fb_id = plane->fb_id;
        }
        drmModeFreePlane(plane);
    }
    if (fb_id == 0 && refresh_active_primary(ctx, &fb_id) != 0) {
        if (out_errno) *out_errno = ENOENT;
        return -1;
    }

    MlcExportedFb fb;
    int ferr = 0;
    if (export_fb_primes(ctx->card_fd, fb_id, &fb, &ferr) != 0) {
        if (out_errno) *out_errno = ferr;
        return -1;
    }

    int cap_w = (int)(fb.width & ~1u);
    int cap_h = (int)(fb.height & ~1u);
    *out_w = cap_w;
    *out_h = cap_h;
    if (cap_w < 2 || cap_h < 2 || cap < (size_t)cap_w * (size_t)cap_h * 3 / 2) {
        close_exported_fb(&fb);
        if (out_errno) *out_errno = ENOBUFS;
        return -1;
    }

    if (cap_w != ctx->width || cap_h != ctx->height) {
        ctx->width = cap_w;
        ctx->height = cap_h;
    }

    int done = 0;
    if (ctx->use_egl && capture_via_egl(ctx, &fb, cap_w, cap_h, nv12_out) == 0) {
        close_exported_fb(&fb);
        done = 1;
    }

    if (!done) {
        uint32_t va_fourcc = 0, rt_format = 0;
        int is_bgr = 1, is_10bit = 0;
        if (!map_drm_fourcc(fb.drm_fourcc, &va_fourcc, &rt_format, &is_bgr, &is_10bit)) {
            close_exported_fb(&fb);
            if (out_errno) *out_errno = ENOTSUP;
            return -1;
        }

        if (!ctx->va_initialized) {
            (void)init_vaapi(ctx, cap_w, cap_h);
        } else if (!ctx->va_targets_ready || ctx->va_target_w != cap_w ||
                   ctx->va_target_h != cap_h) {
            ctx->use_vaapi = (create_vaapi_targets(ctx, cap_w, cap_h) == 0) ? 1 : 0;
        }

        if (ctx->use_vaapi) {
            VADRMPRIMESurfaceDescriptor desc;
            memset(&desc, 0, sizeof(desc));
            desc.fourcc = va_fourcc;
            desc.width = fb.width;
            desc.height = fb.height;
            desc.num_objects = fb.num_objects;
            for (uint32_t k = 0; k < fb.num_objects; k++) {
                desc.objects[k].fd = fb.prime_fds[k];
                desc.objects[k].size =
                    (uint32_t)(fb.obj_sizes[k] > UINT32_MAX ? UINT32_MAX : fb.obj_sizes[k]);
                desc.objects[k].drm_format_modifier = fb.modifier;
            }
            desc.num_layers = 1;
            desc.layers[0].drm_format = fb.drm_fourcc;
            desc.layers[0].num_planes = fb.num_planes;
            for (uint32_t p = 0; p < fb.num_planes; p++) {
                desc.layers[0].object_index[p] = fb.plane_obj_idx[p];
                desc.layers[0].offset[p] = fb.offsets[p];
                desc.layers[0].pitch[p] = fb.pitches[p];
            }

            VASurfaceAttrib attrs[3];
            memset(attrs, 0, sizeof(attrs));
            attrs[0].type = VASurfaceAttribMemoryType;
            attrs[0].flags = VA_SURFACE_ATTRIB_SETTABLE;
            attrs[0].value.type = VAGenericValueTypeInteger;
            attrs[0].value.value.i = VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2;

            attrs[1].type = VASurfaceAttribExternalBufferDescriptor;
            attrs[1].flags = VA_SURFACE_ATTRIB_SETTABLE;
            attrs[1].value.type = VAGenericValueTypePointer;
            attrs[1].value.value.p = &desc;

            attrs[2].type = VASurfaceAttribPixelFormat;
            attrs[2].flags = VA_SURFACE_ATTRIB_SETTABLE;
            attrs[2].value.type = VAGenericValueTypeInteger;
            attrs[2].value.value.i = (int32_t)va_fourcc;

            VASurfaceID src_surf = VA_INVALID_SURFACE;
            VAStatus st = VA_STATUS_ERROR_UNIMPLEMENTED;
            int try_prime2 = (fb.modifier != DRM_FORMAT_MOD_INVALID) &&
                             !(ctx->has_prime2_failed_mod && ctx->prime2_failed_mod == fb.modifier);
            if (try_prime2) {
                st = vaCreateSurfaces(ctx->va_dpy, rt_format, fb.width, fb.height,
                                      &src_surf, 1, attrs, 2);
                if (st != VA_STATUS_SUCCESS || src_surf == VA_INVALID_SURFACE) {
                    ctx->has_prime2_failed_mod = 1;
                    ctx->prime2_failed_mod = fb.modifier;
                    src_surf = VA_INVALID_SURFACE;
                }
            }
            /* Only allow modifier-less DRM_PRIME for uncompressed single-plane buffers. */
            int allow_prime1 = (fb.num_planes == 1) &&
                               (fb.modifier == DRM_FORMAT_MOD_INVALID ||
                                fb.modifier == 0 /* DRM_FORMAT_MOD_LINEAR */ ||
                                fb.modifier == 0x0100000000000001ULL /* X_TILED */ ||
                                fb.modifier == 0x0100000000000002ULL /* Y_TILED */);
            if ((src_surf == VA_INVALID_SURFACE) && allow_prime1 && fb.num_objects >= 1 &&
                fb.prime_fds[0] >= 0) {
                uintptr_t buffer_handle = (uintptr_t)fb.prime_fds[0];
                VASurfaceAttribExternalBuffers ext;
                memset(&ext, 0, sizeof(ext));
                ext.pixel_format = va_fourcc;
                ext.width = fb.width;
                ext.height = fb.height;
                ext.data_size =
                    (uint32_t)(fb.obj_sizes[0] > UINT32_MAX ? UINT32_MAX : fb.obj_sizes[0]);
                ext.buffers = &buffer_handle;
                ext.num_buffers = 1;
                ext.flags = 0;
                ext.num_planes = fb.num_planes;
                for (uint32_t p = 0; p < fb.num_planes && p < 4; p++) {
                    ext.pitches[p] = fb.pitches[p];
                    ext.offsets[p] = fb.offsets[p];
                }
                VASurfaceAttrib p1_attrs[2];
                memset(p1_attrs, 0, sizeof(p1_attrs));
                p1_attrs[0].type = VASurfaceAttribMemoryType;
                p1_attrs[0].flags = VA_SURFACE_ATTRIB_SETTABLE;
                p1_attrs[0].value.type = VAGenericValueTypeInteger;
                p1_attrs[0].value.value.i = VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME;
                p1_attrs[1].type = VASurfaceAttribExternalBufferDescriptor;
                p1_attrs[1].flags = VA_SURFACE_ATTRIB_SETTABLE;
                p1_attrs[1].value.type = VAGenericValueTypePointer;
                p1_attrs[1].value.value.p = &ext;
                st = vaCreateSurfaces(ctx->va_dpy, rt_format, fb.width, fb.height,
                                      &src_surf, 1, p1_attrs, 2);
            }
            if (st != VA_STATUS_SUCCESS || src_surf == VA_INVALID_SURFACE) {
                fprintf(stderr,
                        "[capture/drm] vaCreateSurfaces(DRM_PRIME_2/DRM_PRIME) 失败: st=0x%x fourcc=0x%x mod=0x%llx planes=%u %ux%u\n",
                        (unsigned)st, fb.drm_fourcc, (unsigned long long)fb.modifier, fb.num_planes,
                        fb.width, fb.height);
            } else {
                VARectangle region = {0, 0, (uint16_t)cap_w, (uint16_t)cap_h};
                VAProcPipelineParameterBuffer vpp;
                memset(&vpp, 0, sizeof(vpp));
                vpp.surface = src_surf;
                vpp.surface_region = &region;
                vpp.output_region = &region;
                vpp.surface_color_standard = VAProcColorStandardNone;
                vpp.output_background_color = 0xff000000u;
                vpp.output_color_standard = VAProcColorStandardBT709;
                vpp.output_color_properties.color_range = VA_SOURCE_RANGE_REDUCED;

                VABufferID param_buf = VA_INVALID_ID;
                st = vaCreateBuffer(ctx->va_dpy, ctx->vpp_ctx, VAProcPipelineParameterBufferType,
                                    sizeof(vpp), 1, &vpp, &param_buf);
                if (st == VA_STATUS_SUCCESS) {
                    st = vaBeginPicture(ctx->va_dpy, ctx->vpp_ctx, ctx->dst_surf);
                    if (st == VA_STATUS_SUCCESS) {
                        st = vaRenderPicture(ctx->va_dpy, ctx->vpp_ctx, &param_buf, 1);
                        if (st == VA_STATUS_SUCCESS) {
                            st = vaEndPicture(ctx->va_dpy, ctx->vpp_ctx);
                        } else {
                            vaEndPicture(ctx->va_dpy, ctx->vpp_ctx);
                        }
                    }
                    vaDestroyBuffer(ctx->va_dpy, param_buf);
                }
                if (st == VA_STATUS_SUCCESS) {
                    st = vaSyncSurface(ctx->va_dpy, ctx->dst_surf);
                }
                if (st != VA_STATUS_SUCCESS) {
                    fprintf(stderr, "[capture/drm] VAAPI VPP 处理失败: st=0x%x\n", (unsigned)st);
                }
                vaDestroySurfaces(ctx->va_dpy, &src_surf, 1);
                // Close PRIME fds promptly once imported VA surface is destroyed.
                close_exported_fb(&fb);

                if (st == VA_STATUS_SUCCESS &&
                    vaGetImage(ctx->va_dpy, ctx->dst_surf, 0, 0, (unsigned int)cap_w,
                               (unsigned int)cap_h, ctx->nv12_img.image_id) == VA_STATUS_SUCCESS) {
                    void *mapped = NULL;
                    if (vaMapBuffer(ctx->va_dpy, ctx->nv12_img.buf, &mapped) == VA_STATUS_SUCCESS &&
                        mapped != NULL) {
                        const uint8_t *base = (const uint8_t *)mapped;
                        const uint8_t *src_y = base + ctx->nv12_img.offsets[0];
                        uint32_t sy_pitch = ctx->nv12_img.pitches[0];
                        uint8_t *dst_y = nv12_out;
                        for (int row = 0; row < cap_h; row++) {
                            memcpy(dst_y + (size_t)row * (size_t)cap_w,
                                   src_y + (size_t)row * sy_pitch, (size_t)cap_w);
                        }
                        const uint8_t *src_uv = base + ctx->nv12_img.offsets[1];
                        uint32_t suv_pitch = ctx->nv12_img.pitches[1];
                        uint8_t *dst_uv = nv12_out + (size_t)cap_w * (size_t)cap_h;
                        for (int row = 0; row < cap_h / 2; row++) {
                            memcpy(dst_uv + (size_t)row * (size_t)cap_w,
                                   src_uv + (size_t)row * suv_pitch, (size_t)cap_w);
                        }
                        vaUnmapBuffer(ctx->va_dpy, ctx->nv12_img.buf);
                        done = 1;
                    }
                }
            }
        }

        if (!done) {
            int linear = (fb.modifier == 0 || fb.modifier == DRM_FORMAT_MOD_INVALID);
            if (linear && fb.prime_fds[0] >= 0) {
                size_t need_bytes = (size_t)fb.offsets[0] + (size_t)fb.pitches[0] * (size_t)fb.height;
                size_t map_len = (fb.obj_sizes[0] > need_bytes) ? (size_t)fb.obj_sizes[0] : need_bytes;
                void *mapped = mmap(NULL, map_len, PROT_READ, MAP_SHARED, fb.prime_fds[0], 0);
                if (mapped != MAP_FAILED) {
#ifdef DMA_BUF_SYNC_START
                    dma_sync(fb.prime_fds[0], DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ);
#endif
                    const uint8_t *pixels = (const uint8_t *)mapped + fb.offsets[0];
                    linear_rgb32_to_nv12(pixels, fb.pitches[0], cap_w, cap_h,
                                         is_bgr, is_10bit, nv12_out);
#ifdef DMA_BUF_SYNC_END
                    dma_sync(fb.prime_fds[0], DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ);
#endif
                    munmap(mapped, map_len);
                    done = 1;
                }
            }
            close_exported_fb(&fb);
        }
    }

    if (!done) {
        if (out_errno) *out_errno = EIO;
        return -1;
    }

    if (capture_cursor && ctx->cursor_plane_id != 0) {
        composite_cursor_on_nv12(ctx, cap_w, cap_h, nv12_out);
    }

    *out_w = cap_w;
    *out_h = cap_h;
    return 0;
}

void mlc_drm_close(MlcDrmCtx *ctx) {
    if (!ctx) return;
    cleanup_egl(ctx);
    cleanup_vaapi(ctx);
    if (ctx->card_fd >= 0) {
        close(ctx->card_fd);
        ctx->card_fd = -1;
    }
    free(ctx);
}
