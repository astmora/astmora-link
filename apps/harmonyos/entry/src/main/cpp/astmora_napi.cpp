#include "astmora_mobile.h"
#include "astmora_stream_rust.h"
#include "audio_player.h"
#include "video_decoder.h"

#include <atomic>
#include <cstring>
#include <cstdint>
#include <fcntl.h>
#include <mutex>
#include <string>
#include <unistd.h>

#include <ace/xcomponent/native_interface_xcomponent.h>
#include <hilog/log.h>
#include <napi/native_api.h>

namespace {

constexpr unsigned int kLogDomain = 0xD004D01;
constexpr const char *kLogTag = "MoraLinkOHOS";

std::mutex gViewerMu;
uint64_t gViewerHandle = 0;
std::atomic<uint64_t> gConnectGen{0};
moradesk::OhosVideoDecoder gVideoDecoder;
moradesk::OhosAudioPlayer gAudioPlayer;
OH_NativeXComponent_Callback gXCompCallback{};

std::string napi_to_string(napi_env env, napi_value val) {
    size_t len = 0;
    if (napi_get_value_string_utf8(env, val, nullptr, 0, &len) != napi_ok || len == 0) {
        return {};
    }
    std::string out(len, '\0');
    size_t copied = 0;
    napi_get_value_string_utf8(env, val, &out[0], len + 1, &copied);
    out.resize(copied);
    return out;
}

int64_t napi_to_int64(napi_env env, napi_value val, int64_t fallback = 0) {
    int64_t out = fallback;
    if (napi_get_value_int64(env, val, &out) != napi_ok) {
        return fallback;
    }
    return out;
}

bool napi_to_bool(napi_env env, napi_value val, bool fallback = false) {
    bool out = fallback;
    if (napi_get_value_bool(env, val, &out) != napi_ok) {
        return fallback;
    }
    return out;
}

napi_value make_bool(napi_env env, bool v) {
    napi_value out = nullptr;
    napi_get_boolean(env, v, &out);
    return out;
}

napi_value make_string(napi_env env, const std::string &s) {
    napi_value out = nullptr;
    napi_create_string_utf8(env, s.c_str(), s.size(), &out);
    return out;
}

void set_prop_bool(napi_env env, napi_value obj, const char *name, bool v) {
    napi_set_named_property(env, obj, name, make_bool(env, v));
}

void set_prop_int64(napi_env env, napi_value obj, const char *name, int64_t v) {
    napi_value nv = nullptr;
    napi_create_int64(env, v, &nv);
    napi_set_named_property(env, obj, name, nv);
}

void set_prop_string(napi_env env, napi_value obj, const char *name, const std::string &v) {
    napi_set_named_property(env, obj, name, make_string(env, v));
}

napi_value make_connect_result(napi_env env, bool ok, const std::string &err) {
    napi_value obj = nullptr;
    napi_create_object(env, &obj);
    set_prop_bool(env, obj, "ok", ok);
    set_prop_string(env, obj, "error", err);
    return obj;
}

napi_value cstr_to_napi_and_free(napi_env env, char *raw) {
    napi_value res = nullptr;
    if (!raw) {
        napi_create_string_utf8(env, "{\"ok\":false,\"error\":\"null native reply\"}", NAPI_AUTO_LENGTH, &res);
        return res;
    }
    napi_create_string_utf8(env, raw, NAPI_AUTO_LENGTH, &res);
    astmora_string_free(raw);
    return res;
}

uint64_t current_viewer_handle() {
    std::lock_guard<std::mutex> lock(gViewerMu);
    return gViewerHandle;
}

// === XComponent Surface callbacks bound directly to OH_VideoDecoder ===
void OnSurfaceCreatedCB(OH_NativeXComponent *component, void *window) {
    (void)component;
    gVideoDecoder.AttachSurface(static_cast<OHNativeWindow *>(window));
}

void OnSurfaceChangedCB(OH_NativeXComponent *component, void *window) {
    (void)component;
    gVideoDecoder.AttachSurface(static_cast<OHNativeWindow *>(window));
}

void OnSurfaceDestroyedCB(OH_NativeXComponent *component, void *window) {
    (void)component;
    gVideoDecoder.DetachSurface(static_cast<OHNativeWindow *>(window));
}

void OnDispatchTouchCB(OH_NativeXComponent *component, void *window) {
    (void)component;
    (void)window;
}

// === MoraLink Core & VPN N-API ===
napi_value NapiBundleId(napi_env env, napi_callback_info) {
    napi_value res = nullptr;
    napi_create_string_utf8(env, astmora_bundle_id(), NAPI_AUTO_LENGTH, &res);
    return res;
}

napi_value NapiPlanRoutesJson(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value args[1];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    std::string req = argc >= 1 ? napi_to_string(env, args[0]) : "";
    return cstr_to_napi_and_free(env, astmora_plan_routes_json(req.c_str()));
}

napi_value NapiStart(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value args[1];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    std::string cfg = argc >= 1 ? napi_to_string(env, args[0]) : "";
    auto *h = astmora_start(cfg.c_str());
    napi_value out = nullptr;
    napi_create_bigint_uint64(env, reinterpret_cast<uint64_t>(h), &out);
    return out;
}

napi_value NapiStatusJson(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value args[1];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    uint64_t raw = 0;
    bool lossless = false;
    if (argc >= 1) {
        napi_get_value_bigint_uint64(env, args[0], &raw, &lossless);
    }
    const auto *h = reinterpret_cast<const AstmoraMobileHandle *>(raw);
    return cstr_to_napi_and_free(env, astmora_status_json(h));
}

napi_value NapiPokeReconnect(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value args[1];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    uint64_t raw = 0;
    bool lossless = false;
    if (argc >= 1) {
        napi_get_value_bigint_uint64(env, args[0], &raw, &lossless);
    }
    const auto *h = reinterpret_cast<const AstmoraMobileHandle *>(raw);
    napi_value res = nullptr;
    napi_create_int32(env, astmora_poke_reconnect(h), &res);
    return res;
}

napi_value NapiVpnStartFd(napi_env env, napi_callback_info info) {
    size_t argc = 4;
    napi_value args[4];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    uint64_t raw = 0;
    bool lossless = false;
    int32_t fd = -1;
    int32_t mtu = 1280;
    std::string cfg;
    if (argc >= 4) {
        napi_get_value_bigint_uint64(env, args[0], &raw, &lossless);
        napi_get_value_int32(env, args[1], &fd);
        napi_get_value_int32(env, args[2], &mtu);
        cfg = napi_to_string(env, args[3]);
    }
    int dup_fd = fd >= 0 ? fcntl(fd, F_DUPFD_CLOEXEC, 0) : -1;
    const auto *h = reinterpret_cast<const AstmoraMobileHandle *>(raw);
    return cstr_to_napi_and_free(
        env, astmora_vpn_start_fd(h, dup_fd, static_cast<uint16_t>(mtu), cfg.c_str()));
}

napi_value NapiVpnStop(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value args[1];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    uint64_t raw = 0;
    bool lossless = false;
    if (argc >= 1) {
        napi_get_value_bigint_uint64(env, args[0], &raw, &lossless);
    }
    const auto *h = reinterpret_cast<const AstmoraMobileHandle *>(raw);
    napi_value res = nullptr;
    napi_create_int32(env, astmora_vpn_stop(h), &res);
    return res;
}

napi_value NapiCloseFd(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value args[1];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    int32_t fd = -1;
    if (argc >= 1) {
        napi_get_value_int32(env, args[0], &fd);
    }
    if (fd >= 0) {
        ::close(fd);
    }
    napi_value undef = nullptr;
    napi_get_undefined(env, &undef);
    return undef;
}

napi_value NapiRemoteTake(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value args[1];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    int32_t wait_ms = 0;
    if (argc >= 1) {
        napi_get_value_int32(env, args[0], &wait_ms);
    }
    if (wait_ms < 0) {
        wait_ms = 0;
    }
    return cstr_to_napi_and_free(env, astmora_remote_take(static_cast<uint32_t>(wait_ms)));
}

napi_value NapiRemoteComplete(napi_env env, napi_callback_info info) {
    size_t argc = 2;
    napi_value args[2];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    std::string id = argc >= 1 ? napi_to_string(env, args[0]) : "";
    std::string body = argc >= 2 ? napi_to_string(env, args[1]) : "";
    napi_value res = nullptr;
    napi_create_int32(env, astmora_remote_complete(id.c_str(), body.c_str()), &res);
    return res;
}

napi_value NapiStop(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value args[1];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    uint64_t raw = 0;
    bool lossless = false;
    if (argc >= 1) {
        napi_get_value_bigint_uint64(env, args[0], &raw, &lossless);
    }
    astmora_stop(reinterpret_cast<AstmoraMobileHandle *>(raw));
    napi_value undef = nullptr;
    napi_get_undefined(env, &undef);
    return undef;
}

// === Native 60fps Hardware Viewer N-API ===
napi_value NapiSetIdentityHint(napi_env env, napi_callback_info info) {
    size_t argc = 2;
    napi_value args[2];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    std::string seed = argc >= 1 ? napi_to_string(env, args[0]) : "";
    std::string host = argc >= 2 ? napi_to_string(env, args[1]) : "";
    md_set_identity_hint(seed.c_str(), host.c_str());
    md_set_platform_hint("harmonyos");
    return nullptr;
}

struct ConnectAsyncCtx {
    napi_async_work work = nullptr;
    napi_deferred deferred = nullptr;
    uint64_t gen = 0;
    std::string addr;
    uint32_t fps = 60;
    uint32_t bitrate = 14000000;
    uint8_t parity = 8;
    bool audioEnabled = true;
    uint32_t vmode = 0;
    uint16_t reqW = 0;
    uint16_t reqH = 0;
    bool ok = false;
    std::string error;
};

void ExecuteViewerConnect(napi_env /*env*/, void *raw) {
    auto *ctx = static_cast<ConnectAsyncCtx *>(raw);
    if (gConnectGen.load(std::memory_order_acquire) != ctx->gen) {
        ctx->ok = false;
        ctx->error = "连接已取消";
        return;
    }

    gVideoDecoder.Stop();
    gAudioPlayer.Stop();
    {
        std::lock_guard<std::mutex> lock(gViewerMu);
        if (gViewerHandle != 0) {
            md_viewer_stop_and_destroy(gViewerHandle);
            gViewerHandle = 0;
        }
    }

    uint8_t errBuf[512];
    std::memset(errBuf, 0, sizeof(errBuf));
    uint64_t h = md_viewer_connect_prefs(
        ctx->addr.c_str(),
        ctx->fps,
        ctx->bitrate,
        ctx->parity,
        ctx->audioEnabled,
        ctx->vmode,
        ctx->reqW,
        ctx->reqH,
        errBuf,
        sizeof(errBuf));
    if (h == 0) {
        std::string err = reinterpret_cast<const char *>(errBuf);
        if (err.empty()) {
            err = "连接失败";
        }
        ctx->ok = false;
        ctx->error = err;
        return;
    }

    if (gConnectGen.load(std::memory_order_acquire) != ctx->gen) {
        md_viewer_stop_and_destroy(h);
        ctx->ok = false;
        ctx->error = "连接已取消";
        return;
    }

    {
        std::lock_guard<std::mutex> lock(gViewerMu);
        gViewerHandle = h;
    }
    gVideoDecoder.Start(h);
    gAudioPlayer.SetMuted(!ctx->audioEnabled);
    gAudioPlayer.Start(h);
    OH_LOG_Print(LOG_APP, LOG_INFO, kLogDomain, kLogTag,
                 "Native 60fps viewer connected to %s (fps=%u, bps=%u)",
                 ctx->addr.c_str(), ctx->fps, ctx->bitrate);
    ctx->ok = true;
}

void CompleteViewerConnect(napi_env env, napi_status status, void *raw) {
    auto *ctx = static_cast<ConnectAsyncCtx *>(raw);
    napi_value result = nullptr;
    if (status != napi_ok) {
        result = make_connect_result(env, false, "异步连接任务失败");
    } else {
        result = make_connect_result(env, ctx->ok, ctx->error);
    }
    napi_resolve_deferred(env, ctx->deferred, result);
    if (ctx->work != nullptr) {
        napi_delete_async_work(env, ctx->work);
    }
    delete ctx;
}

napi_value NapiViewerConnect(napi_env env, napi_callback_info info) {
    size_t argc = 8;
    napi_value args[8];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);

    napi_deferred deferred = nullptr;
    napi_value promise = nullptr;
    napi_create_promise(env, &deferred, &promise);

    if (argc < 1) {
        napi_resolve_deferred(env, deferred, make_connect_result(env, false, "连接地址不能为空"));
        return promise;
    }

    auto *ctx = new ConnectAsyncCtx();
    ctx->deferred = deferred;
    ctx->gen = gConnectGen.fetch_add(1, std::memory_order_acq_rel) + 1;
    ctx->addr = napi_to_string(env, args[0]);
    ctx->fps = static_cast<uint32_t>(argc >= 2 ? napi_to_int64(env, args[1], 60) : 60);
    ctx->bitrate = static_cast<uint32_t>(argc >= 3 ? napi_to_int64(env, args[2], 14000000) : 14000000);
    ctx->parity = static_cast<uint8_t>(argc >= 4 ? napi_to_int64(env, args[3], 8) : 8);
    ctx->audioEnabled = argc >= 5 ? napi_to_bool(env, args[4], true) : true;
    ctx->vmode = static_cast<uint32_t>(argc >= 6 ? napi_to_int64(env, args[5], 0) : 0);
    ctx->reqW = static_cast<uint16_t>(argc >= 7 ? napi_to_int64(env, args[6], 0) : 0);
    ctx->reqH = static_cast<uint16_t>(argc >= 8 ? napi_to_int64(env, args[7], 0) : 0);

    napi_value workName = nullptr;
    napi_create_string_utf8(env, "MoraLinkViewerConnect", NAPI_AUTO_LENGTH, &workName);
    if (napi_create_async_work(
            env,
            nullptr,
            workName,
            ExecuteViewerConnect,
            CompleteViewerConnect,
            ctx,
            &ctx->work) != napi_ok ||
        napi_queue_async_work(env, ctx->work) != napi_ok) {
        if (ctx->work != nullptr) {
            napi_delete_async_work(env, ctx->work);
        }
        delete ctx;
        napi_resolve_deferred(env, deferred, make_connect_result(env, false, "无法调度连接任务"));
    }
    return promise;
}

napi_value NapiViewerDisconnect(napi_env env, napi_callback_info info) {
    (void)env;
    (void)info;
    gConnectGen.fetch_add(1, std::memory_order_acq_rel);
    gVideoDecoder.Stop();
    gAudioPlayer.Stop();
    uint64_t h = 0;
    {
        std::lock_guard<std::mutex> lock(gViewerMu);
        h = gViewerHandle;
        gViewerHandle = 0;
    }
    if (h != 0) {
        md_viewer_stop_and_destroy(h);
    }
    return nullptr;
}

napi_value NapiViewerGetStats(napi_env env, napi_callback_info info) {
    (void)info;
    MdViewerStats st{};
    uint64_t h = current_viewer_handle();
    bool ok = (h != 0 && md_viewer_stats(h, &st));
    napi_value obj = nullptr;
    napi_create_object(env, &obj);
    set_prop_int64(env, obj, "width", ok ? st.width : 0);
    set_prop_int64(env, obj, "height", ok ? st.height : 0);
    set_prop_int64(env, obj, "fps", ok ? st.fps : 0);
    set_prop_int64(env, obj, "configGen", ok ? st.config_gen : 0);
    set_prop_int64(env, obj, "receivedFrames", ok ? static_cast<int64_t>(st.received_frames) : 0);
    set_prop_int64(env, obj, "decodedFrames", ok ? static_cast<int64_t>(st.decoded_frames) : 0);
    set_prop_int64(env, obj, "fecRecoveredFrames", ok ? static_cast<int64_t>(st.fec_recovered_frames) : 0);
    set_prop_int64(env, obj, "videoPackets", ok ? static_cast<int64_t>(st.video_packets) : 0);
    set_prop_int64(env, obj, "audioPackets", ok ? static_cast<int64_t>(st.audio_packets) : 0);
    set_prop_int64(env, obj, "rttMs", ok ? st.rtt_ms : -1);
    set_prop_bool(env, obj, "ended", !ok || st.ended != 0);
    set_prop_int64(env, obj, "cursorShape", ok ? st.cursor_shape : 0);
    set_prop_bool(env, obj, "hasRemoteClipboard", ok && st.has_remote_clipboard != 0);
    return obj;
}

napi_value NapiViewerSetAudioEnabled(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value args[1];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    bool en = argc >= 1 ? napi_to_bool(env, args[0], true) : true;
    gAudioPlayer.SetMuted(!en);
    uint64_t h = current_viewer_handle();
    return make_bool(env, h != 0 && md_viewer_set_audio_enabled(h, en));
}

napi_value NapiViewerRequestIdr(napi_env env, napi_callback_info info) {
    (void)env;
    (void)info;
    uint64_t h = current_viewer_handle();
    if (h != 0) {
        md_viewer_request_idr(h);
    }
    return nullptr;
}

napi_value NapiViewerSendPointer(napi_env env, napi_callback_info info) {
    size_t argc = 2;
    napi_value args[2];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    uint64_t h = current_viewer_handle();
    if (h == 0 || argc < 2) return make_bool(env, false);
    int64_t x = napi_to_int64(env, args[0]);
    int64_t y = napi_to_int64(env, args[1]);
    return make_bool(env, md_viewer_send_pointer(
        h,
        static_cast<uint16_t>(x < 0 ? 0 : (x > 65535 ? 65535 : x)),
        static_cast<uint16_t>(y < 0 ? 0 : (y > 65535 ? 65535 : y))));
}

napi_value NapiViewerSendRelativePointer(napi_env env, napi_callback_info info) {
    size_t argc = 2;
    napi_value args[2];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    uint64_t h = current_viewer_handle();
    if (h == 0 || argc < 2) return make_bool(env, false);
    return make_bool(env, md_viewer_send_relative_pointer(
        h,
        static_cast<int32_t>(napi_to_int64(env, args[0])),
        static_cast<int32_t>(napi_to_int64(env, args[1]))));
}

napi_value NapiViewerSendButton(napi_env env, napi_callback_info info) {
    size_t argc = 2;
    napi_value args[2];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    uint64_t h = current_viewer_handle();
    if (h == 0 || argc < 2) return make_bool(env, false);
    return make_bool(env, md_viewer_send_button(
        h, static_cast<uint8_t>(napi_to_int64(env, args[0])), napi_to_bool(env, args[1])));
}

napi_value NapiViewerSendWheel(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value args[1];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    uint64_t h = current_viewer_handle();
    if (h == 0 || argc < 1) return make_bool(env, false);
    int64_t d = napi_to_int64(env, args[0]);
    if (d > 32767) d = 32767;
    if (d < -32768) d = -32768;
    return make_bool(env, md_viewer_send_wheel(h, static_cast<int16_t>(d)));
}

napi_value NapiViewerSendKey(napi_env env, napi_callback_info info) {
    size_t argc = 2;
    napi_value args[2];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    uint64_t h = current_viewer_handle();
    if (h == 0 || argc < 2) return make_bool(env, false);
    return make_bool(env, md_viewer_send_key(
        h, static_cast<uint16_t>(napi_to_int64(env, args[0])), napi_to_bool(env, args[1])));
}

napi_value NapiViewerSendReset(napi_env env, napi_callback_info info) {
    (void)info;
    uint64_t h = current_viewer_handle();
    return make_bool(env, h != 0 && md_viewer_send_reset(h));
}

napi_value NapiViewerSelectNextDisplay(napi_env env, napi_callback_info info) {
    (void)info;
    uint64_t h = current_viewer_handle();
    return make_bool(env, h != 0 && md_viewer_select_next_display(h));
}

napi_value NapiViewerSelectDisplay(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value args[1];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    uint64_t h = current_viewer_handle();
    if (h == 0 || argc < 1) return make_bool(env, false);
    std::string name = napi_to_string(env, args[0]);
    return make_bool(env, md_viewer_select_display(h, name.c_str()));
}

napi_value NapiViewerRequestResolution(napi_env env, napi_callback_info info) {
    size_t argc = 3;
    napi_value args[3];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    uint64_t h = current_viewer_handle();
    if (h == 0 || argc < 2) return make_bool(env, false);
    uint16_t w = static_cast<uint16_t>(napi_to_int64(env, args[0]));
    uint16_t hh = static_cast<uint16_t>(napi_to_int64(env, args[1]));
    uint16_t scale = static_cast<uint16_t>(argc >= 3 ? napi_to_int64(env, args[2], 0) : 0);
    return make_bool(env, md_viewer_request_resolution(h, w, hh, scale));
}

napi_value NapiViewerOfferClipboard(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value args[1];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    uint64_t h = current_viewer_handle();
    if (h == 0 || argc < 1) return make_bool(env, false);
    std::string text = napi_to_string(env, args[0]);
    return make_bool(env, md_viewer_offer_clipboard(h, text.c_str()));
}

napi_value NapiViewerPasteText(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value args[1];
    napi_get_cb_info(env, info, &argc, args, nullptr, nullptr);
    uint64_t h = current_viewer_handle();
    if (h == 0 || argc < 1) return make_bool(env, false);
    std::string text = napi_to_string(env, args[0]);
    return make_bool(env, md_viewer_paste_text(h, text.c_str()));
}

napi_value NapiViewerTakeClipboard(napi_env env, napi_callback_info info) {
    (void)info;
    uint64_t h = current_viewer_handle();
    if (h == 0) return make_string(env, "");
    std::string buf(65536, '\0');
    int32_t n = md_viewer_take_clipboard(h, reinterpret_cast<uint8_t *>(&buf[0]), buf.size());
    if (n <= 0) return make_string(env, "");
    buf.resize(static_cast<size_t>(n));
    return make_string(env, buf);
}

napi_value NapiViewerGetDisplaysJson(napi_env env, napi_callback_info info) {
    (void)info;
    uint64_t h = current_viewer_handle();
    if (h == 0) return make_string(env, "");
    std::string buf(16384, '\0');
    int32_t n = md_viewer_displays_json(h, reinterpret_cast<uint8_t *>(&buf[0]), buf.size());
    if (n <= 0) return make_string(env, "");
    buf.resize(static_cast<size_t>(n));
    return make_string(env, buf);
}

void BindNativeXComponentIfPresent(napi_env env, napi_value exports) {
    napi_value exportInstance = nullptr;
    if (napi_get_named_property(env, exports, OH_NATIVE_XCOMPONENT_OBJ, &exportInstance) != napi_ok ||
        exportInstance == nullptr) {
        return;
    }
    OH_NativeXComponent *nativeXComp = nullptr;
    if (napi_unwrap(env, exportInstance, reinterpret_cast<void **>(&nativeXComp)) != napi_ok ||
        nativeXComp == nullptr) {
        return;
    }
    gXCompCallback.OnSurfaceCreated = OnSurfaceCreatedCB;
    gXCompCallback.OnSurfaceChanged = OnSurfaceChangedCB;
    gXCompCallback.OnSurfaceDestroyed = OnSurfaceDestroyedCB;
    gXCompCallback.DispatchTouchEvent = OnDispatchTouchCB;
    OH_NativeXComponent_RegisterCallback(nativeXComp, &gXCompCallback);
    OH_LOG_Print(LOG_APP, LOG_INFO, kLogDomain, kLogTag, "Registered OH_NativeXComponent surface callbacks");
}

napi_value Init(napi_env env, napi_value exports) {
    napi_property_descriptor desc[] = {
        {"bundleId", nullptr, NapiBundleId, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"planRoutesJson", nullptr, NapiPlanRoutesJson, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"start", nullptr, NapiStart, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"statusJson", nullptr, NapiStatusJson, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"pokeReconnect", nullptr, NapiPokeReconnect, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"vpnStartFd", nullptr, NapiVpnStartFd, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"vpnStop", nullptr, NapiVpnStop, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"closeFd", nullptr, NapiCloseFd, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"stop", nullptr, NapiStop, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"remoteTake", nullptr, NapiRemoteTake, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"remoteComplete", nullptr, NapiRemoteComplete, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"setIdentityHint", nullptr, NapiSetIdentityHint, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerConnect", nullptr, NapiViewerConnect, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerDisconnect", nullptr, NapiViewerDisconnect, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerGetStats", nullptr, NapiViewerGetStats, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerSetAudioEnabled", nullptr, NapiViewerSetAudioEnabled, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerRequestIdr", nullptr, NapiViewerRequestIdr, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerSendPointer", nullptr, NapiViewerSendPointer, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerSendRelativePointer", nullptr, NapiViewerSendRelativePointer, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerSendButton", nullptr, NapiViewerSendButton, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerSendWheel", nullptr, NapiViewerSendWheel, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerSendKey", nullptr, NapiViewerSendKey, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerSendReset", nullptr, NapiViewerSendReset, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerSelectNextDisplay", nullptr, NapiViewerSelectNextDisplay, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerSelectDisplay", nullptr, NapiViewerSelectDisplay, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerRequestResolution", nullptr, NapiViewerRequestResolution, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerOfferClipboard", nullptr, NapiViewerOfferClipboard, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerPasteText", nullptr, NapiViewerPasteText, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerTakeClipboard", nullptr, NapiViewerTakeClipboard, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"viewerGetDisplaysJson", nullptr, NapiViewerGetDisplaysJson, nullptr, nullptr, nullptr, napi_default, nullptr},
    };
    napi_define_properties(env, exports, sizeof(desc) / sizeof(desc[0]), desc);
    BindNativeXComponentIfPresent(env, exports);
    return exports;
}

napi_module astmoraModule = {
    .nm_version = 1,
    .nm_flags = 0,
    .nm_filename = nullptr,
    .nm_register_func = Init,
    .nm_modname = "astmora_ohos",
    .nm_priv = nullptr,
    .reserved = {0},
};

} // namespace

extern "C" __attribute__((constructor)) void RegisterAstmoraModule(void) {
    napi_module_register(&astmoraModule);
}
