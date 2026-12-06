#include <jni.h>
#include <stdint.h>
#include <stddef.h>
#include <pthread.h>
#include <string.h>
#include "astmora_mobile.h"

extern char *astmora_verify_release_manifest(const char *manifest_json);

static pthread_mutex_t g_exit_dns_lock = PTHREAD_MUTEX_INITIALIZER;
static JavaVM *g_exit_dns_jvm = NULL;
static jclass g_exit_dns_cls = NULL;
static jmethodID g_exit_dns_exchange_mid = NULL;

static int32_t android_exit_dns_doh_exchange(
    const uint8_t *query_ptr,
    uintptr_t query_len,
    uint8_t *out_ptr,
    uintptr_t out_cap) {
    if (!query_ptr || !out_ptr || query_len < 12 || query_len > 4096 || out_cap < 12) {
        return -1;
    }
    JavaVM *jvm = g_exit_dns_jvm;
    jclass cls = g_exit_dns_cls;
    jmethodID mid = g_exit_dns_exchange_mid;
    if (!jvm || !cls || !mid) {
        return -1;
    }
    JNIEnv *env = NULL;
    int detached = 0;
    jint env_res = (*jvm)->GetEnv(jvm, (void **)&env, JNI_VERSION_1_6);
    if (env_res == JNI_EDETACHED) {
        if ((*jvm)->AttachCurrentThread(jvm, &env, NULL) != JNI_OK || !env) {
            return -1;
        }
        detached = 1;
    } else if (env_res != JNI_OK || !env) {
        return -1;
    }

    int32_t written = -1;
    jbyteArray q_arr = (*env)->NewByteArray(env, (jsize)query_len);
    if (q_arr) {
        (*env)->SetByteArrayRegion(env, q_arr, 0, (jsize)query_len, (const jbyte *)query_ptr);
        jbyteArray resp = (jbyteArray)(*env)->CallStaticObjectMethod(env, cls, mid, q_arr);
        if ((*env)->ExceptionCheck(env)) {
            (*env)->ExceptionClear(env);
        } else if (resp) {
            jsize rlen = (*env)->GetArrayLength(env, resp);
            if (rlen >= 12 && (uintptr_t)rlen <= out_cap) {
                (*env)->GetByteArrayRegion(env, resp, 0, rlen, (jbyte *)out_ptr);
                if ((*env)->ExceptionCheck(env)) {
                    (*env)->ExceptionClear(env);
                } else {
                    written = (int32_t)rlen;
                }
            }
            (*env)->DeleteLocalRef(env, resp);
        }
        (*env)->DeleteLocalRef(env, q_arr);
    } else if ((*env)->ExceptionCheck(env)) {
        (*env)->ExceptionClear(env);
    }

    if (detached) {
        (*jvm)->DetachCurrentThread(jvm);
    }
    return written;
}

static void ensure_exit_dns_doh_installed(JNIEnv *env) {
    if (!env || g_exit_dns_exchange_mid != NULL) {
        return;
    }
    pthread_mutex_lock(&g_exit_dns_lock);
    if (g_exit_dns_exchange_mid == NULL) {
        JavaVM *jvm = NULL;
        if ((*env)->GetJavaVM(env, &jvm) == JNI_OK && jvm != NULL) {
            jclass local_cls = (*env)->FindClass(env, "ai/astmora/moralink/ExitDns");
            if ((*env)->ExceptionCheck(env)) {
                (*env)->ExceptionClear(env);
                local_cls = NULL;
            }
            if (local_cls != NULL) {
                jmethodID mid = (*env)->GetStaticMethodID(env, local_cls, "exchange", "([B)[B");
                if ((*env)->ExceptionCheck(env)) {
                    (*env)->ExceptionClear(env);
                    mid = NULL;
                }
                if (mid != NULL) {
                    jclass global_cls = (jclass)(*env)->NewGlobalRef(env, local_cls);
                    if (global_cls != NULL) {
                        g_exit_dns_jvm = jvm;
                        g_exit_dns_cls = global_cls;
                        g_exit_dns_exchange_mid = mid;
                        astmora_set_exit_dns_doh_cb(android_exit_dns_doh_exchange);
                    }
                }
                (*env)->DeleteLocalRef(env, local_cls);
            }
        }
    }
    pthread_mutex_unlock(&g_exit_dns_lock);
}

static jstring cstr_to_jstring_and_free(JNIEnv *env, char *raw) {
    if (raw == NULL) {
        return (*env)->NewStringUTF(env, "{\"ok\":false,\"error\":\"null native reply\"}");
    }
    jstring out = (*env)->NewStringUTF(env, raw);
    astmora_string_free(raw);
    return out;
}

JNIEXPORT jstring JNICALL
Java_ai_astmora_moralink_NativeBridge_bundleId(JNIEnv *env, jclass clazz) {
    (void)clazz;
    return (*env)->NewStringUTF(env, astmora_bundle_id());
}

JNIEXPORT jstring JNICALL
Java_ai_astmora_moralink_NativeBridge_planRoutesJson(JNIEnv *env, jclass clazz, jstring reqJson) {
    (void)clazz;
    const char *req = reqJson ? (*env)->GetStringUTFChars(env, reqJson, NULL) : NULL;
    char *reply = astmora_plan_routes_json(req);
    if (req != NULL) {
        (*env)->ReleaseStringUTFChars(env, reqJson, req);
    }
    return cstr_to_jstring_and_free(env, reply);
}

JNIEXPORT jstring JNICALL
Java_ai_astmora_moralink_NativeBridge_verifyReleaseManifest(
    JNIEnv *env, jclass clazz, jstring manifestJson) {
    (void)clazz;
    const char *raw = manifestJson ? (*env)->GetStringUTFChars(env, manifestJson, NULL) : NULL;
    char *reply = astmora_verify_release_manifest(raw);
    if (raw != NULL) {
        (*env)->ReleaseStringUTFChars(env, manifestJson, raw);
    }
    return cstr_to_jstring_and_free(env, reply);
}

JNIEXPORT jlong JNICALL
Java_ai_astmora_moralink_NativeBridge_start(JNIEnv *env, jclass clazz, jstring cfgJson) {
    (void)clazz;
    ensure_exit_dns_doh_installed(env);
    const char *cfg = cfgJson ? (*env)->GetStringUTFChars(env, cfgJson, NULL) : NULL;
    AstmoraMobileHandle *h = astmora_start(cfg);
    if (cfg != NULL) {
        (*env)->ReleaseStringUTFChars(env, cfgJson, cfg);
    }
    return (jlong)(uintptr_t)h;
}

JNIEXPORT jstring JNICALL
Java_ai_astmora_moralink_NativeBridge_statusJson(JNIEnv *env, jclass clazz, jlong handle) {
    (void)clazz;
    const AstmoraMobileHandle *h = (const AstmoraMobileHandle *)(uintptr_t)handle;
    return cstr_to_jstring_and_free(env, astmora_status_json(h));
}

JNIEXPORT jint JNICALL
Java_ai_astmora_moralink_NativeBridge_pokeReconnect(JNIEnv *env, jclass clazz, jlong handle) {
    (void)env;
    (void)clazz;
    const AstmoraMobileHandle *h = (const AstmoraMobileHandle *)(uintptr_t)handle;
    return (jint)astmora_poke_reconnect(h);
}

JNIEXPORT jint JNICALL
Java_ai_astmora_moralink_NativeBridge_updatePolicy(
    JNIEnv *env, jclass clazz, jlong handle, jboolean allowAiAgent, jboolean agentVirtualOnly) {
    (void)env;
    (void)clazz;
    const AstmoraMobileHandle *h = (const AstmoraMobileHandle *)(uintptr_t)handle;
    return (jint)astmora_update_policy(h, allowAiAgent ? 1 : 0, agentVirtualOnly ? 1 : 0);
}

JNIEXPORT jstring JNICALL
Java_ai_astmora_moralink_NativeBridge_vpnStartFd(
    JNIEnv *env, jclass clazz, jlong handle, jint tunFd, jint mtu, jstring cfgJson) {
    (void)clazz;
    ensure_exit_dns_doh_installed(env);
    const AstmoraMobileHandle *h = (const AstmoraMobileHandle *)(uintptr_t)handle;
    const char *cfg = cfgJson ? (*env)->GetStringUTFChars(env, cfgJson, NULL) : NULL;
    char *reply = astmora_vpn_start_fd(h, (int32_t)tunFd, (uint16_t)mtu, cfg);
    if (cfg != NULL) {
        (*env)->ReleaseStringUTFChars(env, cfgJson, cfg);
    }
    return cstr_to_jstring_and_free(env, reply);
}

JNIEXPORT jint JNICALL
Java_ai_astmora_moralink_NativeBridge_vpnStop(JNIEnv *env, jclass clazz, jlong handle) {
    (void)env;
    (void)clazz;
    const AstmoraMobileHandle *h = (const AstmoraMobileHandle *)(uintptr_t)handle;
    return (jint)astmora_vpn_stop(h);
}

JNIEXPORT void JNICALL
Java_ai_astmora_moralink_NativeBridge_stop(JNIEnv *env, jclass clazz, jlong handle) {
    (void)env;
    (void)clazz;
    AstmoraMobileHandle *h = (AstmoraMobileHandle *)(uintptr_t)handle;
    astmora_stop(h);
}

JNIEXPORT jstring JNICALL
Java_ai_astmora_moralink_NativeBridge_remoteTake(JNIEnv *env, jclass clazz, jint waitMs) {
    (void)clazz;
    char *raw = astmora_remote_take((uint32_t)(waitMs < 0 ? 0 : waitMs));
    return cstr_to_jstring_and_free(env, raw);
}

JNIEXPORT jint JNICALL
Java_ai_astmora_moralink_NativeBridge_remoteComplete(
    JNIEnv *env, jclass clazz, jstring requestId, jstring resultJson) {
    (void)clazz;
    const char *id = requestId ? (*env)->GetStringUTFChars(env, requestId, NULL) : NULL;
    const char *body = resultJson ? (*env)->GetStringUTFChars(env, resultJson, NULL) : NULL;
    int32_t code = astmora_remote_complete(id, body);
    if (id != NULL) {
        (*env)->ReleaseStringUTFChars(env, requestId, id);
    }
    if (body != NULL) {
        (*env)->ReleaseStringUTFChars(env, resultJson, body);
    }
    return (jint)code;
}

/* ===== Migrated MoraLink Streaming Host/Viewer JNI Bridge ===== */
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    uint32_t config_gen;
    uint64_t received_frames;
    uint64_t decoded_frames;
    uint64_t fec_recovered_frames;
    uint64_t video_packets;
    uint64_t audio_packets;
    int32_t rtt_ms;
    uint32_t ended;
    uint32_t cursor_shape;
    uint32_t has_remote_clipboard;
} MdViewerStats;

typedef struct {
    uint32_t connected;
    uint32_t enc_width;
    uint32_t enc_height;
    uint32_t fps;
    uint64_t sent_frames;
    uint64_t sent_audio_packets;
    int32_t rtt_ms;
    uint32_t control_enabled;
    uint64_t actions_dispatched;
    uint64_t session_epoch;
} MdHostStats;

typedef struct {
    uint32_t kind;
    uint32_t x0;
    uint32_t y0;
    uint32_t x1;
    uint32_t y1;
    uint32_t duration_ms;
    uint32_t global_action;
} MdHostAction;

_Static_assert(sizeof(MdViewerStats) == 72, "MdViewerStats layout mismatch");
_Static_assert(offsetof(MdViewerStats, ended) == 60, "MdViewerStats ended offset");
_Static_assert(offsetof(MdViewerStats, cursor_shape) == 64, "MdViewerStats cursor_shape offset");
_Static_assert(offsetof(MdViewerStats, has_remote_clipboard) == 68, "MdViewerStats has_remote_clipboard offset");
_Static_assert(sizeof(MdHostStats) == 56, "MdHostStats layout mismatch");
_Static_assert(offsetof(MdHostStats, actions_dispatched) == 40, "MdHostStats actions offset");
_Static_assert(offsetof(MdHostStats, session_epoch) == 48, "MdHostStats session_epoch offset");
_Static_assert(sizeof(MdHostAction) == 28, "MdHostAction layout mismatch");
_Static_assert(offsetof(MdHostAction, global_action) == 24, "MdHostAction global offset");

extern void md_set_identity_hint(const char *seed, const char *hostname);

extern int32_t md_probe_lan(
    const char *local_ipv4_csv,
    const char *extra_targets_csv,
    uint16_t port,
    uint32_t timeout_ms,
    uint8_t *out_buf,
    size_t out_cap);

extern bool md_compute_encode_dims(
    uint32_t phys_w,
    uint32_t phys_h,
    uint32_t max_long_edge,
    uint16_t *out_w,
    uint16_t *out_h);

extern bool md_extract_sps_pps(
    const uint8_t *au,
    size_t au_len,
    uint8_t *sps_out,
    size_t sps_cap,
    size_t *sps_len_out,
    uint8_t *pps_out,
    size_t pps_cap,
    size_t *pps_len_out);

extern uint64_t md_viewer_connect_prefs(
    const char *addr,
    uint32_t fps,
    uint32_t bitrate,
    uint8_t parity,
    bool audio_enabled,
    uint32_t virtual_display_mode,
    uint16_t req_w,
    uint16_t req_h,
    uint8_t *err_buf,
    size_t err_cap);

extern uint64_t md_viewer_connect_input_only(
    const char *addr,
    uint8_t *err_buf,
    size_t err_cap);

extern int32_t md_viewer_pop_video(
    uint64_t h,
    uint8_t *out_buf,
    size_t out_cap,
    uint32_t *out_frame_id,
    uint64_t *out_pts_us,
    uint16_t *out_w,
    uint16_t *out_h,
    uint32_t *out_config_gen,
    uint8_t *out_idr,
    uint32_t timeout_ms);

extern void md_viewer_mark_decoded(uint64_t h, uint32_t frame_id, uint64_t decode_us);

extern int32_t md_viewer_pop_audio(
    uint64_t h,
    uint8_t *out_buf,
    size_t out_cap,
    uint32_t timeout_ms);

extern void md_viewer_request_idr(uint64_t h);
extern bool md_viewer_send_pointer(uint64_t h, uint16_t x, uint16_t y);
extern bool md_viewer_send_relative_pointer(uint64_t h, int32_t dx, int32_t dy);
extern bool md_viewer_send_button(uint64_t h, uint8_t button, bool pressed);
extern bool md_viewer_send_wheel(uint64_t h, int16_t delta);
extern bool md_viewer_send_key(uint64_t h, uint16_t scan_code, bool pressed);
extern bool md_viewer_send_reset(uint64_t h);
extern bool md_viewer_select_next_display(uint64_t h);
extern bool md_viewer_select_display(uint64_t h, const char *name);
extern bool md_viewer_request_resolution(uint64_t h, uint16_t w, uint16_t h_px, uint16_t scale);
extern bool md_viewer_set_audio_enabled(uint64_t h, bool enabled);
extern bool md_viewer_set_stream_params(uint64_t h, uint32_t fps, uint32_t bitrate, int32_t parity);
extern bool md_viewer_offer_clipboard(uint64_t h, const char *text);
extern bool md_viewer_paste_text(uint64_t h, const char *text);
extern int32_t md_viewer_take_clipboard(uint64_t h, uint8_t *out_buf, size_t out_cap);
extern int32_t md_viewer_displays_json(uint64_t h, uint8_t *out_buf, size_t out_cap);
extern bool md_viewer_stats(uint64_t h, MdViewerStats *out);
extern void md_viewer_stop_and_destroy(uint64_t h);

extern uint64_t md_host_start(
    const char *bind_addr,
    uint16_t enc_w,
    uint16_t enc_h,
    uint32_t phys_w,
    uint32_t phys_h,
    uint32_t fps,
    uint32_t bitrate,
    uint8_t parity,
    uint8_t *err_buf,
    size_t err_cap);

extern bool md_host_update_geometry(
    uint64_t h,
    uint16_t enc_w,
    uint16_t enc_h,
    uint32_t phys_w,
    uint32_t phys_h);

extern void md_host_reset_encoder(uint64_t h);
extern void md_host_disconnect_peer(uint64_t h);

extern bool md_host_offer_clipboard(uint64_t h, const char *text);
extern int32_t md_host_take_clipboard(uint64_t h, uint8_t *out_buf, size_t out_cap);

extern bool md_host_submit_video(
    uint64_t h,
    const uint8_t *data,
    size_t len,
    uint64_t pts_us,
    bool is_idr,
    bool is_codec_config);

extern bool md_host_submit_audio(
    uint64_t h,
    const uint8_t *pcm,
    size_t len,
    uint32_t rate,
    uint8_t channels);

extern bool md_host_take_idr_request(uint64_t h);
extern uint32_t md_host_take_bitrate_update(uint64_t h);
extern uint32_t md_host_take_fps_update(uint64_t h);
extern void md_host_set_control_enabled(uint64_t h, bool enabled);
extern bool md_host_pop_action(uint64_t h, MdHostAction *out, uint32_t timeout_ms);
extern bool md_host_stats(uint64_t h, MdHostStats *out);
extern bool md_host_wants_audio(uint64_t h);
extern bool md_host_enable_file_drop(uint64_t h, const char *dir);
extern int32_t md_host_take_received_file(uint64_t h, uint8_t *out_buf, size_t out_cap);
extern uint16_t md_host_local_port(uint64_t h);
extern void md_host_stop_and_destroy(uint64_t h);

#define JNI_FN(ret, name) JNIEXPORT ret JNICALL Java_ai_astmora_moralink_NativeBridge_##name

static void set_first_string(JNIEnv *env, jobjectArray arr, const char *msg) {
    if (!arr || !msg) {
        return;
    }
    if ((*env)->GetArrayLength(env, arr) > 0) {
        jstring s = (*env)->NewStringUTF(env, msg);
        if (s) {
            (*env)->SetObjectArrayElement(env, arr, 0, s);
            (*env)->DeleteLocalRef(env, s);
        }
    }
}

static jstring read_utf8_via_buf(
    JNIEnv *env,
    int32_t (*fn)(uint64_t, uint8_t *, size_t),
    uint64_t h,
    size_t cap,
    bool null_when_empty) {
    if (h == 0) {
        return NULL;
    }
    char *buf = (char *)malloc(cap + 1);
    if (!buf) {
        return NULL;
    }
    int32_t n = fn(h, (uint8_t *)buf, cap);
    if (n <= 0) {
        free(buf);
        return null_when_empty ? NULL : (*env)->NewStringUTF(env, "");
    }
    buf[(size_t)n] = '\0';
    jstring res = (*env)->NewStringUTF(env, buf);
    free(buf);
    return res;
}

JNI_FN(void, nativeSetIdentityHint)(
    JNIEnv *env,
    jclass cls,
    jstring seed,
    jstring hostname) {
    (void)cls;
    const char *seed_c = seed ? (*env)->GetStringUTFChars(env, seed, NULL) : NULL;
    const char *host_c = hostname ? (*env)->GetStringUTFChars(env, hostname, NULL) : NULL;
    md_set_identity_hint(seed_c ? seed_c : "", host_c ? host_c : "");
    if (seed && seed_c) {
        (*env)->ReleaseStringUTFChars(env, seed, seed_c);
    }
    if (hostname && host_c) {
        (*env)->ReleaseStringUTFChars(env, hostname, host_c);
    }
}

JNI_FN(jstring, nativeProbeLan)(
    JNIEnv *env,
    jclass cls,
    jstring localIpv4Csv,
    jstring extraTargetsCsv,
    jint port,
    jint timeoutMs) {
    (void)cls;
    const char *local_str = localIpv4Csv ? (*env)->GetStringUTFChars(env, localIpv4Csv, NULL) : "";
    const char *extra_str = extraTargetsCsv ? (*env)->GetStringUTFChars(env, extraTargetsCsv, NULL) : "";

    size_t cap = 65536;
    char *buf = (char *)malloc(cap);
    if (!buf) {
        if (localIpv4Csv && local_str) (*env)->ReleaseStringUTFChars(env, localIpv4Csv, local_str);
        if (extraTargetsCsv && extra_str) (*env)->ReleaseStringUTFChars(env, extraTargetsCsv, extra_str);
        return (*env)->NewStringUTF(env, "[]");
    }

    int32_t n = md_probe_lan(
        local_str ? local_str : "",
        extra_str ? extra_str : "",
        (uint16_t)(port > 0 && port <= 65535 ? port : 16890),
        (uint32_t)(timeoutMs > 0 ? timeoutMs : 450),
        (uint8_t *)buf,
        cap - 1);

    if (localIpv4Csv && local_str) (*env)->ReleaseStringUTFChars(env, localIpv4Csv, local_str);
    if (extraTargetsCsv && extra_str) (*env)->ReleaseStringUTFChars(env, extraTargetsCsv, extra_str);

    if (n <= 0) {
        free(buf);
        return (*env)->NewStringUTF(env, "[]");
    }
    buf[(size_t)n] = '\0';
    jstring res = (*env)->NewStringUTF(env, buf);
    free(buf);
    return res ? res : (*env)->NewStringUTF(env, "[]");
}

JNI_FN(jintArray, nativeComputeEncodeDims)(
    JNIEnv *env,
    jclass cls,
    jint physW,
    jint physH,
    jint maxLongEdge) {
    (void)cls;
    uint16_t w = 0;
    uint16_t h = 0;
    if (physW <= 0 || physH <= 0 || maxLongEdge <= 0) {
        return NULL;
    }
    if (!md_compute_encode_dims((uint32_t)physW, (uint32_t)physH, (uint32_t)maxLongEdge, &w, &h)) {
        return NULL;
    }
    jintArray out = (*env)->NewIntArray(env, 2);
    if (!out) {
        return NULL;
    }
    jint vals[2] = {(jint)w, (jint)h};
    (*env)->SetIntArrayRegion(env, out, 0, 2, vals);
    return out;
}

JNI_FN(jobjectArray, nativeExtractSpsPps)(
    JNIEnv *env,
    jclass cls,
    jbyteArray au) {
    (void)cls;
    if (!au) {
        return NULL;
    }
    jsize len = (*env)->GetArrayLength(env, au);
    if (len <= 0) {
        return NULL;
    }
    jbyte *bytes = (*env)->GetByteArrayElements(env, au, NULL);
    if (!bytes) {
        return NULL;
    }

    uint8_t sps[512];
    uint8_t pps[512];
    size_t sps_len = 0;
    size_t pps_len = 0;
    bool ok = md_extract_sps_pps(
        (const uint8_t *)bytes,
        (size_t)len,
        sps,
        sizeof(sps),
        &sps_len,
        pps,
        sizeof(pps),
        &pps_len);
    (*env)->ReleaseByteArrayElements(env, au, bytes, JNI_ABORT);

    if (!ok || sps_len == 0 || pps_len == 0) {
        return NULL;
    }

    jclass byte_arr_cls = (*env)->FindClass(env, "[B");
    if (!byte_arr_cls) {
        return NULL;
    }
    jobjectArray result = (*env)->NewObjectArray(env, 2, byte_arr_cls, NULL);
    if (!result) {
        return NULL;
    }
    jbyteArray sps_arr = (*env)->NewByteArray(env, (jsize)sps_len);
    jbyteArray pps_arr = (*env)->NewByteArray(env, (jsize)pps_len);
    if (!sps_arr || !pps_arr) {
        return NULL;
    }
    (*env)->SetByteArrayRegion(env, sps_arr, 0, (jsize)sps_len, (const jbyte *)sps);
    (*env)->SetByteArrayRegion(env, pps_arr, 0, (jsize)pps_len, (const jbyte *)pps);
    (*env)->SetObjectArrayElement(env, result, 0, sps_arr);
    (*env)->SetObjectArrayElement(env, result, 1, pps_arr);
    (*env)->DeleteLocalRef(env, sps_arr);
    (*env)->DeleteLocalRef(env, pps_arr);
    return result;
}

JNI_FN(jlong, nativeViewerConnectPrefs)(
    JNIEnv *env,
    jclass cls,
    jstring addr,
    jint fps,
    jint bitrate,
    jint parity,
    jboolean audioEnabled,
    jint virtualDisplayMode,
    jint reqW,
    jint reqH,
    jobjectArray errOut) {
    (void)cls;
    if (!addr) {
        set_first_string(env, errOut, "连接地址不能为空");
        return 0;
    }
    const char *addr_c = (*env)->GetStringUTFChars(env, addr, NULL);
    if (!addr_c) {
        set_first_string(env, errOut, "内存不足");
        return 0;
    }
    uint8_t err_buf[512];
    memset(err_buf, 0, sizeof(err_buf));
    uint64_t v = md_viewer_connect_prefs(
        addr_c,
        (uint32_t)(fps > 0 ? fps : 60),
        (uint32_t)(bitrate > 0 ? bitrate : 16000000),
        (uint8_t)(parity >= 0 && parity <= 32 ? parity : 8),
        audioEnabled == JNI_TRUE,
        (uint32_t)(virtualDisplayMode >= 0 ? virtualDisplayMode : 0),
        (uint16_t)(reqW > 0 && reqW <= 65535 ? reqW : 0),
        (uint16_t)(reqH > 0 && reqH <= 65535 ? reqH : 0),
        err_buf,
        sizeof(err_buf));
    (*env)->ReleaseStringUTFChars(env, addr, addr_c);
    if (v == 0) {
        set_first_string(env, errOut, (const char *)err_buf);
        return 0;
    }
    return (jlong)v;
}

JNI_FN(jlong, nativeViewerConnectInputOnly)(
    JNIEnv *env,
    jclass cls,
    jstring addr,
    jobjectArray errOut) {
    (void)cls;
    if (!addr) {
        set_first_string(env, errOut, "连接地址不能为空");
        return 0;
    }
    const char *addr_c = (*env)->GetStringUTFChars(env, addr, NULL);
    if (!addr_c) {
        set_first_string(env, errOut, "内存不足");
        return 0;
    }
    uint8_t err_buf[512];
    memset(err_buf, 0, sizeof(err_buf));
    uint64_t v = md_viewer_connect_input_only(addr_c, err_buf, sizeof(err_buf));
    (*env)->ReleaseStringUTFChars(env, addr, addr_c);
    if (v == 0) {
        set_first_string(env, errOut, (const char *)err_buf);
        return 0;
    }
    return (jlong)v;
}

JNI_FN(jlong, nativeViewerConnect)(
    JNIEnv *env,
    jclass cls,
    jstring addr,
    jint fps,
    jint bitrate,
    jint parity,
    jboolean audioEnabled,
    jobjectArray errOut) {
    return Java_ai_astmora_moralink_NativeBridge_nativeViewerConnectPrefs(
        env, cls, addr, fps, bitrate, parity, audioEnabled, 0, 0, 0, errOut);
}

JNI_FN(jint, nativeViewerPopVideo)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jobject directBuf,
    jlongArray metaOut,
    jint timeoutMs) {
    (void)cls;
    if (handle == 0 || !directBuf || !metaOut) {
        return -1;
    }
    void *buf = (*env)->GetDirectBufferAddress(env, directBuf);
    jlong cap = (*env)->GetDirectBufferCapacity(env, directBuf);
    if (!buf || cap <= 0) {
        return -1;
    }
    if ((*env)->GetArrayLength(env, metaOut) < 6) {
        return -1;
    }

    uint32_t frame_id = 0;
    uint64_t pts_us = 0;
    uint16_t w = 0;
    uint16_t h = 0;
    uint32_t config_gen = 0;
    uint8_t idr = 0;

    int32_t res = md_viewer_pop_video(
        (uint64_t)handle,
        (uint8_t *)buf,
        (size_t)cap,
        &frame_id,
        &pts_us,
        &w,
        &h,
        &config_gen,
        &idr,
        (uint32_t)(timeoutMs >= 0 ? timeoutMs : 0));

    if (res > 0) {
        jlong vals[6] = {
            (jlong)frame_id,
            (jlong)pts_us,
            (jlong)w,
            (jlong)h,
            (jlong)config_gen,
            (jlong)idr,
        };
        (*env)->SetLongArrayRegion(env, metaOut, 0, 6, vals);
    }
    return (jint)res;
}

JNI_FN(void, nativeViewerMarkDecoded)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jint frameId,
    jlong decodeUs) {
    (void)env;
    (void)cls;
    if (handle != 0) {
        md_viewer_mark_decoded(
            (uint64_t)handle,
            (uint32_t)frameId,
            decodeUs >= 0 ? (uint64_t)decodeUs : 0);
    }
}

JNI_FN(jint, nativeViewerPopAudio)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jbyteArray pcmOut,
    jint timeoutMs) {
    (void)cls;
    if (handle == 0 || !pcmOut) {
        return -1;
    }
    jsize cap = (*env)->GetArrayLength(env, pcmOut);
    if (cap <= 0) {
        return -1;
    }
    uint8_t tmp[4096];
    size_t req = (size_t)cap < sizeof(tmp) ? (size_t)cap : sizeof(tmp);
    int32_t n = md_viewer_pop_audio(
        (uint64_t)handle,
        tmp,
        req,
        (uint32_t)(timeoutMs >= 0 ? timeoutMs : 0));
    if (n > 0) {
        (*env)->SetByteArrayRegion(env, pcmOut, 0, (jsize)n, (const jbyte *)tmp);
    }
    return (jint)n;
}

JNI_FN(void, nativeViewerRequestIdr)(JNIEnv *env, jclass cls, jlong handle) {
    (void)env;
    (void)cls;
    if (handle != 0) {
        md_viewer_request_idr((uint64_t)handle);
    }
}

JNI_FN(jboolean, nativeViewerSendPointer)(JNIEnv *env, jclass cls, jlong handle, jint x, jint y) {
    (void)env;
    (void)cls;
    if (handle == 0 || x < 0 || x > 65535 || y < 0 || y > 65535) {
        return JNI_FALSE;
    }
    return md_viewer_send_pointer((uint64_t)handle, (uint16_t)x, (uint16_t)y)
        ? JNI_TRUE
        : JNI_FALSE;
}

JNI_FN(jboolean, nativeViewerSendRelativePointer)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jint dx,
    jint dy) {
    (void)env;
    (void)cls;
    if (handle == 0) {
        return JNI_FALSE;
    }
    return md_viewer_send_relative_pointer((uint64_t)handle, (int32_t)dx, (int32_t)dy)
        ? JNI_TRUE
        : JNI_FALSE;
}

JNI_FN(jboolean, nativeViewerSendButton)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jint button,
    jboolean pressed) {
    (void)env;
    (void)cls;
    if (handle == 0 || button < 1 || button > 5) {
        return JNI_FALSE;
    }
    return md_viewer_send_button((uint64_t)handle, (uint8_t)button, pressed == JNI_TRUE)
        ? JNI_TRUE
        : JNI_FALSE;
}

JNI_FN(jboolean, nativeViewerSendWheel)(JNIEnv *env, jclass cls, jlong handle, jint delta) {
    (void)env;
    (void)cls;
    if (handle == 0) {
        return JNI_FALSE;
    }
    int32_t clamped = delta < -32768 ? -32768 : (delta > 32767 ? 32767 : delta);
    return md_viewer_send_wheel((uint64_t)handle, (int16_t)clamped)
        ? JNI_TRUE
        : JNI_FALSE;
}

JNI_FN(jboolean, nativeViewerSendKey)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jint scanCode,
    jboolean pressed) {
    (void)env;
    (void)cls;
    if (handle == 0 || scanCode <= 0 || scanCode > 0xffff) {
        return JNI_FALSE;
    }
    return md_viewer_send_key((uint64_t)handle, (uint16_t)scanCode, pressed == JNI_TRUE)
        ? JNI_TRUE
        : JNI_FALSE;
}

JNI_FN(jboolean, nativeViewerSendReset)(JNIEnv *env, jclass cls, jlong handle) {
    (void)env;
    (void)cls;
    if (handle == 0) {
        return JNI_FALSE;
    }
    return md_viewer_send_reset((uint64_t)handle) ? JNI_TRUE : JNI_FALSE;
}

JNI_FN(jboolean, nativeViewerSelectNextDisplay)(JNIEnv *env, jclass cls, jlong handle) {
    (void)env;
    (void)cls;
    if (handle == 0) {
        return JNI_FALSE;
    }
    return md_viewer_select_next_display((uint64_t)handle) ? JNI_TRUE : JNI_FALSE;
}

JNI_FN(jboolean, nativeViewerSelectDisplay)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jstring name) {
    (void)cls;
    if (handle == 0 || !name) {
        return JNI_FALSE;
    }
    const char *name_c = (*env)->GetStringUTFChars(env, name, NULL);
    if (!name_c) {
        return JNI_FALSE;
    }
    bool ok = md_viewer_select_display((uint64_t)handle, name_c);
    (*env)->ReleaseStringUTFChars(env, name, name_c);
    return ok ? JNI_TRUE : JNI_FALSE;
}

JNI_FN(jboolean, nativeViewerRequestResolution)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jint w,
    jint hPx,
    jint scale) {
    (void)env;
    (void)cls;
    if (handle == 0 || w <= 0 || hPx <= 0 || w > 65535 || hPx > 65535) {
        return JNI_FALSE;
    }
    return md_viewer_request_resolution(
        (uint64_t)handle,
        (uint16_t)w,
        (uint16_t)hPx,
        (uint16_t)(scale > 0 && scale <= 65535 ? scale : 0))
        ? JNI_TRUE
        : JNI_FALSE;
}

JNI_FN(jboolean, nativeViewerSetAudioEnabled)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jboolean enabled) {
    (void)env;
    (void)cls;
    if (handle == 0) {
        return JNI_FALSE;
    }
    return md_viewer_set_audio_enabled((uint64_t)handle, enabled == JNI_TRUE)
        ? JNI_TRUE
        : JNI_FALSE;
}

JNI_FN(jboolean, nativeViewerSetStreamParams)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jint fps,
    jint bitrate,
    jint parity) {
    (void)env;
    (void)cls;
    if (handle == 0) {
        return JNI_FALSE;
    }
    uint32_t f = fps > 0 ? (uint32_t)fps : 0;
    uint32_t b = bitrate > 0 ? (uint32_t)bitrate : 0;
    return md_viewer_set_stream_params((uint64_t)handle, f, b, (int32_t)parity)
        ? JNI_TRUE
        : JNI_FALSE;
}

JNI_FN(jboolean, nativeViewerOfferClipboard)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jstring text) {
    (void)cls;
    if (handle == 0 || !text) {
        return JNI_FALSE;
    }
    const char *text_c = (*env)->GetStringUTFChars(env, text, NULL);
    if (!text_c) {
        return JNI_FALSE;
    }
    bool ok = md_viewer_offer_clipboard((uint64_t)handle, text_c);
    (*env)->ReleaseStringUTFChars(env, text, text_c);
    return ok ? JNI_TRUE : JNI_FALSE;
}

JNI_FN(jboolean, nativeViewerPasteText)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jstring text) {
    (void)cls;
    if (handle == 0 || !text) {
        return JNI_FALSE;
    }
    const char *text_c = (*env)->GetStringUTFChars(env, text, NULL);
    if (!text_c) {
        return JNI_FALSE;
    }
    bool ok = md_viewer_paste_text((uint64_t)handle, text_c);
    (*env)->ReleaseStringUTFChars(env, text, text_c);
    return ok ? JNI_TRUE : JNI_FALSE;
}

JNI_FN(jstring, nativeViewerTakeClipboard)(JNIEnv *env, jclass cls, jlong handle) {
    (void)cls;
    return read_utf8_via_buf(env, md_viewer_take_clipboard, (uint64_t)handle, 65536, true);
}

JNI_FN(jstring, nativeViewerDisplaysJson)(JNIEnv *env, jclass cls, jlong handle) {
    (void)cls;
    return read_utf8_via_buf(env, md_viewer_displays_json, (uint64_t)handle, 16384, false);
}

JNI_FN(jboolean, nativeViewerStats)(JNIEnv *env, jclass cls, jlong handle, jlongArray out) {
    (void)cls;
    if (handle == 0 || !out || (*env)->GetArrayLength(env, out) < 13) {
        return JNI_FALSE;
    }
    MdViewerStats s;
    memset(&s, 0, sizeof(s));
    if (!md_viewer_stats((uint64_t)handle, &s)) {
        return JNI_FALSE;
    }
    jlong vals[13] = {
        (jlong)s.width,
        (jlong)s.height,
        (jlong)s.fps,
        (jlong)s.config_gen,
        (jlong)s.received_frames,
        (jlong)s.decoded_frames,
        (jlong)s.fec_recovered_frames,
        (jlong)s.video_packets,
        (jlong)s.audio_packets,
        (jlong)s.rtt_ms,
        (jlong)s.ended,
        (jlong)s.cursor_shape,
        (jlong)s.has_remote_clipboard,
    };
    (*env)->SetLongArrayRegion(env, out, 0, 13, vals);
    return JNI_TRUE;
}

JNI_FN(void, nativeViewerDestroy)(JNIEnv *env, jclass cls, jlong handle) {
    (void)env;
    (void)cls;
    if (handle != 0) {
        md_viewer_stop_and_destroy((uint64_t)handle);
    }
}

JNI_FN(jlong, nativeHostStart)(
    JNIEnv *env,
    jclass cls,
    jstring bindAddr,
    jint encW,
    jint encH,
    jint physW,
    jint physH,
    jint fps,
    jint bitrate,
    jint parity,
    jobjectArray errOut) {
    (void)cls;
    const char *bind_c = bindAddr ? (*env)->GetStringUTFChars(env, bindAddr, NULL) : "0.0.0.0:16890";
    uint8_t err_buf[512];
    memset(err_buf, 0, sizeof(err_buf));
    uint64_t h = md_host_start(
        bind_c ? bind_c : "0.0.0.0:16890",
        (uint16_t)encW,
        (uint16_t)encH,
        (uint32_t)(physW > 0 ? physW : 1),
        (uint32_t)(physH > 0 ? physH : 1),
        (uint32_t)(fps > 0 ? fps : 60),
        (uint32_t)(bitrate > 0 ? bitrate : 20000000),
        (uint8_t)(parity >= 0 && parity <= 32 ? parity : 8),
        err_buf,
        sizeof(err_buf));
    if (bindAddr && bind_c) {
        (*env)->ReleaseStringUTFChars(env, bindAddr, bind_c);
    }
    if (h == 0) {
        set_first_string(env, errOut, (const char *)err_buf);
        return 0;
    }
    return (jlong)h;
}

JNI_FN(jboolean, nativeHostUpdateGeometry)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jint encW,
    jint encH,
    jint physW,
    jint physH) {
    (void)env;
    (void)cls;
    if (handle == 0 || encW <= 0 || encH <= 0 || physW <= 0 || physH <= 0) {
        return JNI_FALSE;
    }
    return md_host_update_geometry(
        (uint64_t)handle,
        (uint16_t)encW,
        (uint16_t)encH,
        (uint32_t)physW,
        (uint32_t)physH)
        ? JNI_TRUE
        : JNI_FALSE;
}

JNI_FN(void, nativeHostResetEncoder)(JNIEnv *env, jclass cls, jlong handle) {
    (void)env;
    (void)cls;
    if (handle != 0) {
        md_host_reset_encoder((uint64_t)handle);
    }
}

JNI_FN(void, nativeHostDisconnectPeer)(JNIEnv *env, jclass cls, jlong handle) {
    (void)env;
    (void)cls;
    if (handle != 0) {
        md_host_disconnect_peer((uint64_t)handle);
    }
}

JNI_FN(jboolean, nativeHostOfferClipboard)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jstring text) {
    (void)cls;
    if (handle == 0 || !text) {
        return JNI_FALSE;
    }
    const char *text_c = (*env)->GetStringUTFChars(env, text, NULL);
    if (!text_c) {
        return JNI_FALSE;
    }
    bool ok = md_host_offer_clipboard((uint64_t)handle, text_c);
    (*env)->ReleaseStringUTFChars(env, text, text_c);
    return ok ? JNI_TRUE : JNI_FALSE;
}

JNI_FN(jstring, nativeHostTakeClipboard)(JNIEnv *env, jclass cls, jlong handle) {
    (void)cls;
    return read_utf8_via_buf(env, md_host_take_clipboard, (uint64_t)handle, 65536, true);
}

JNI_FN(jboolean, nativeHostSubmitVideoDirect)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jobject directBuf,
    jint offset,
    jint len,
    jlong ptsUs,
    jboolean isIdr,
    jboolean isCodecConfig) {
    (void)cls;
    if (handle == 0 || !directBuf || offset < 0 || len <= 0) {
        return JNI_FALSE;
    }
    const uint8_t *base = (const uint8_t *)(*env)->GetDirectBufferAddress(env, directBuf);
    jlong cap = (*env)->GetDirectBufferCapacity(env, directBuf);
    if (!base || (jlong)offset + (jlong)len > cap) {
        return JNI_FALSE;
    }
    return md_host_submit_video(
        (uint64_t)handle,
        base + offset,
        (size_t)len,
        ptsUs >= 0 ? (uint64_t)ptsUs : 0,
        isIdr == JNI_TRUE,
        isCodecConfig == JNI_TRUE)
        ? JNI_TRUE
        : JNI_FALSE;
}

JNI_FN(jboolean, nativeHostSubmitVideoBytes)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jbyteArray data,
    jint len,
    jlong ptsUs,
    jboolean isIdr,
    jboolean isCodecConfig) {
    (void)cls;
    if (handle == 0 || !data || len <= 0) {
        return JNI_FALSE;
    }
    jsize arr_len = (*env)->GetArrayLength(env, data);
    if (len > arr_len) {
        return JNI_FALSE;
    }
    jbyte *bytes = (*env)->GetByteArrayElements(env, data, NULL);
    if (!bytes) {
        return JNI_FALSE;
    }
    bool ok = md_host_submit_video(
        (uint64_t)handle,
        (const uint8_t *)bytes,
        (size_t)len,
        ptsUs >= 0 ? (uint64_t)ptsUs : 0,
        isIdr == JNI_TRUE,
        isCodecConfig == JNI_TRUE);
    (*env)->ReleaseByteArrayElements(env, data, bytes, JNI_ABORT);
    return ok ? JNI_TRUE : JNI_FALSE;
}

JNI_FN(jboolean, nativeHostSubmitAudio)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jbyteArray pcm,
    jint len,
    jint rate,
    jint channels) {
    (void)cls;
    if (handle == 0 || !pcm || len <= 0 || rate <= 0 || channels <= 0) {
        return JNI_FALSE;
    }
    jsize arr_len = (*env)->GetArrayLength(env, pcm);
    if (len > arr_len) {
        return JNI_FALSE;
    }
    jbyte *bytes = (*env)->GetByteArrayElements(env, pcm, NULL);
    if (!bytes) {
        return JNI_FALSE;
    }
    bool ok = md_host_submit_audio(
        (uint64_t)handle,
        (const uint8_t *)bytes,
        (size_t)len,
        (uint32_t)rate,
        (uint8_t)channels);
    (*env)->ReleaseByteArrayElements(env, pcm, bytes, JNI_ABORT);
    return ok ? JNI_TRUE : JNI_FALSE;
}

JNI_FN(jboolean, nativeHostTakeIdrRequest)(JNIEnv *env, jclass cls, jlong handle) {
    (void)env;
    (void)cls;
    if (handle == 0) {
        return JNI_FALSE;
    }
    return md_host_take_idr_request((uint64_t)handle) ? JNI_TRUE : JNI_FALSE;
}

JNI_FN(jint, nativeHostTakeBitrateUpdate)(JNIEnv *env, jclass cls, jlong handle) {
    (void)env;
    (void)cls;
    if (handle == 0) {
        return 0;
    }
    return (jint)md_host_take_bitrate_update((uint64_t)handle);
}

JNI_FN(jint, nativeHostTakeFpsUpdate)(JNIEnv *env, jclass cls, jlong handle) {
    (void)env;
    (void)cls;
    if (handle == 0) {
        return 0;
    }
    return (jint)md_host_take_fps_update((uint64_t)handle);
}

JNI_FN(void, nativeHostSetControlEnabled)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jboolean enabled) {
    (void)env;
    (void)cls;
    if (handle != 0) {
        md_host_set_control_enabled((uint64_t)handle, enabled == JNI_TRUE);
    }
}

JNI_FN(jboolean, nativeHostPopAction)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jintArray out,
    jint timeoutMs) {
    (void)cls;
    if (handle == 0 || !out || (*env)->GetArrayLength(env, out) < 7) {
        return JNI_FALSE;
    }
    MdHostAction act;
    memset(&act, 0, sizeof(act));
    if (!md_host_pop_action(
            (uint64_t)handle,
            &act,
            (uint32_t)(timeoutMs >= 0 ? timeoutMs : 0))) {
        return JNI_FALSE;
    }
    jint vals[7] = {
        (jint)act.kind,
        (jint)act.x0,
        (jint)act.y0,
        (jint)act.x1,
        (jint)act.y1,
        (jint)act.duration_ms,
        (jint)act.global_action,
    };
    (*env)->SetIntArrayRegion(env, out, 0, 7, vals);
    return JNI_TRUE;
}

JNI_FN(jboolean, nativeHostStats)(JNIEnv *env, jclass cls, jlong handle, jlongArray out) {
    (void)cls;
    if (handle == 0 || !out) {
        return JNI_FALSE;
    }
    jsize len = (*env)->GetArrayLength(env, out);
    if (len < 9) {
        return JNI_FALSE;
    }
    MdHostStats s;
    memset(&s, 0, sizeof(s));
    if (!md_host_stats((uint64_t)handle, &s)) {
        return JNI_FALSE;
    }
    jlong vals[10] = {
        (jlong)s.connected,
        (jlong)s.enc_width,
        (jlong)s.enc_height,
        (jlong)s.fps,
        (jlong)s.sent_frames,
        (jlong)s.sent_audio_packets,
        (jlong)s.rtt_ms,
        (jlong)s.control_enabled,
        (jlong)s.actions_dispatched,
        (jlong)s.session_epoch,
    };
    jsize write_n = len >= 10 ? 10 : 9;
    (*env)->SetLongArrayRegion(env, out, 0, write_n, vals);
    return JNI_TRUE;
}

JNI_FN(jboolean, nativeHostWantsAudio)(JNIEnv *env, jclass cls, jlong handle) {
    (void)env;
    (void)cls;
    if (handle == 0) {
        return JNI_FALSE;
    }
    return md_host_wants_audio((uint64_t)handle) ? JNI_TRUE : JNI_FALSE;
}

JNI_FN(jboolean, nativeHostEnableFileDrop)(
    JNIEnv *env,
    jclass cls,
    jlong handle,
    jstring dir) {
    (void)cls;
    if (handle == 0 || !dir) {
        return JNI_FALSE;
    }
    const char *dir_c = (*env)->GetStringUTFChars(env, dir, NULL);
    if (!dir_c) {
        return JNI_FALSE;
    }
    bool ok = md_host_enable_file_drop((uint64_t)handle, dir_c);
    (*env)->ReleaseStringUTFChars(env, dir, dir_c);
    return ok ? JNI_TRUE : JNI_FALSE;
}

JNI_FN(jstring, nativeHostTakeReceivedFile)(JNIEnv *env, jclass cls, jlong handle) {
    (void)cls;
    return read_utf8_via_buf(env, md_host_take_received_file, (uint64_t)handle, 4096, true);
}

JNI_FN(jint, nativeHostLocalPort)(JNIEnv *env, jclass cls, jlong handle) {
    (void)env;
    (void)cls;
    if (handle == 0) {
        return 0;
    }
    return (jint)md_host_local_port((uint64_t)handle);
}

JNI_FN(void, nativeHostDestroy)(JNIEnv *env, jclass cls, jlong handle) {
    (void)env;
    (void)cls;
    if (handle != 0) {
        md_host_stop_and_destroy((uint64_t)handle);
    }
}
