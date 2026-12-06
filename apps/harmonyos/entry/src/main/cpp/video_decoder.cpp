#include "video_decoder.h"
#include "astmora_stream_rust.h"

#include <chrono>
#include <cstring>
#include <vector>

#include <hilog/log.h>
#include <multimedia/player_framework/native_avbuffer.h>
#include <multimedia/player_framework/native_avcodec_base.h>
#include <multimedia/player_framework/native_avformat.h>

namespace moradesk {

namespace {
constexpr unsigned int kLogDomain = 0xD004D01;
constexpr const char *kLogTag = "MoraDeskVdec";

int64_t SteadyNowUs() {
    auto now = std::chrono::steady_clock::now().time_since_epoch();
    return std::chrono::duration_cast<std::chrono::microseconds>(now).count();
}
} // namespace

OhosVideoDecoder::~OhosVideoDecoder() {
    Stop();
    std::lock_guard<std::mutex> lock(surfaceMu_);
    if (surface_ != nullptr) {
        OH_NativeWindow_NativeObjectUnreference(surface_);
        surface_ = nullptr;
    }
}

void OhosVideoDecoder::AttachSurface(OHNativeWindow *window) {
    if (window == nullptr) {
        return;
    }
    OH_NativeWindow_NativeWindowSetScalingModeV2(window, OH_SCALING_MODE_SCALE_TO_WINDOW_V2);
    OH_NativeWindow_NativeObjectReference(window);
    {
        std::lock_guard<std::mutex> lock(surfaceMu_);
        if (surface_ != nullptr) {
            OH_NativeWindow_NativeObjectUnreference(surface_);
        }
        surface_ = window;
        surfaceGen_ += 1;
    }
    surfaceCv_.notify_all();
    inputCv_.notify_all();
    OH_LOG_Print(LOG_APP, LOG_INFO, kLogDomain, kLogTag, "XComponent surface attached");
}

void OhosVideoDecoder::DetachSurface(OHNativeWindow *window) {
    {
        std::lock_guard<std::mutex> lock(surfaceMu_);
        if (surface_ != nullptr && (window == nullptr || surface_ == window)) {
            OH_NativeWindow_NativeObjectUnreference(surface_);
            surface_ = nullptr;
            surfaceGen_ += 1;
        }
    }
    surfaceCv_.notify_all();
    inputCv_.notify_all();
    std::lock_guard<std::mutex> clock(codecMu_);
    DestroyCodecLocked();
    OH_LOG_Print(LOG_APP, LOG_INFO, kLogDomain, kLogTag, "XComponent surface detached");
}

void OhosVideoDecoder::Start(uint64_t viewerHandle) {
    Stop();
    if (viewerHandle == 0) {
        return;
    }
    running_.store(true, std::memory_order_release);
    {
        std::lock_guard<std::mutex> lock(codecMu_);
        activeViewerHandle_ = viewerHandle;
    }
    worker_ = std::thread(&OhosVideoDecoder::DecodeLoop, this, viewerHandle);
}

void OhosVideoDecoder::Stop() {
    running_.store(false, std::memory_order_release);
    surfaceCv_.notify_all();
    inputCv_.notify_all();
    if (worker_.joinable()) {
        worker_.join();
    }
    std::lock_guard<std::mutex> lock(codecMu_);
    DestroyCodecLocked();
    activeViewerHandle_ = 0;
}

void OhosVideoDecoder::DestroyCodecLocked() {
    inputQueue_.clear();
    inflightPts_.clear();
    codecError_ = false;
    if (codec_ != nullptr) {
        OH_VideoDecoder_Stop(codec_);
        OH_VideoDecoder_Destroy(codec_);
        codec_ = nullptr;
    }
}

bool OhosVideoDecoder::ReconfigureLocked(
    OHNativeWindow *window, uint16_t width, uint16_t height, uint32_t fps) {
    DestroyCodecLocked();
    if (window == nullptr || width < 64 || height < 64) {
        return false;
    }

    OH_AVCodec *dec = OH_VideoDecoder_CreateByMime(OH_AVCODEC_MIMETYPE_VIDEO_AVC);
    if (dec == nullptr) {
        OH_LOG_Print(LOG_APP, LOG_ERROR, kLogDomain, kLogTag, "OH_VideoDecoder_CreateByMime(AVC) failed");
        return false;
    }

    OH_AVCodecCallback cb{};
    cb.onError = &OhosVideoDecoder::OnError;
    cb.onStreamChanged = &OhosVideoDecoder::OnStreamChanged;
    cb.onNeedInputBuffer = &OhosVideoDecoder::OnNeedInputBuffer;
    cb.onNewOutputBuffer = &OhosVideoDecoder::OnNewOutputBuffer;

    if (OH_VideoDecoder_RegisterCallback(dec, cb, this) != AV_ERR_OK) {
        OH_LOG_Print(LOG_APP, LOG_ERROR, kLogDomain, kLogTag, "RegisterCallback failed");
        OH_VideoDecoder_Destroy(dec);
        return false;
    }

    OH_AVFormat *fmt = OH_AVFormat_CreateVideoFormat(OH_AVCODEC_MIMETYPE_VIDEO_AVC, width, height);
    if (fmt == nullptr) {
        OH_VideoDecoder_Destroy(dec);
        return false;
    }
    OH_AVFormat_SetDoubleValue(fmt, OH_MD_KEY_FRAME_RATE, static_cast<double>(fps > 0 ? fps : 60));
    OH_AVFormat_SetIntValue(fmt, OH_MD_KEY_COLOR_PRIMARIES, COLOR_PRIMARY_BT709);
    OH_AVFormat_SetIntValue(fmt, OH_MD_KEY_TRANSFER_CHARACTERISTICS, TRANSFER_CHARACTERISTIC_BT709);
    OH_AVFormat_SetIntValue(fmt, OH_MD_KEY_MATRIX_COEFFICIENTS, MATRIX_COEFFICIENT_BT709);
    OH_AVFormat_SetIntValue(fmt, OH_MD_KEY_RANGE_FLAG, 0);

    OH_AVErrCode err = OH_VideoDecoder_Configure(dec, fmt);
    OH_AVFormat_Destroy(fmt);
    if (err != AV_ERR_OK) {
        OH_LOG_Print(LOG_APP, LOG_ERROR, kLogDomain, kLogTag, "Configure(%ux%u) failed: %d", width, height, err);
        OH_VideoDecoder_Destroy(dec);
        return false;
    }

    OH_NativeWindow_NativeWindowSetScalingModeV2(window, OH_SCALING_MODE_SCALE_TO_WINDOW_V2);
    err = OH_VideoDecoder_SetSurface(dec, window);
    if (err != AV_ERR_OK) {
        OH_LOG_Print(LOG_APP, LOG_ERROR, kLogDomain, kLogTag, "SetSurface failed: %d", err);
        OH_VideoDecoder_Destroy(dec);
        return false;
    }

    err = OH_VideoDecoder_Prepare(dec);
    if (err != AV_ERR_OK) {
        OH_LOG_Print(LOG_APP, LOG_ERROR, kLogDomain, kLogTag, "Prepare failed: %d", err);
        OH_VideoDecoder_Destroy(dec);
        return false;
    }

    err = OH_VideoDecoder_Start(dec);
    if (err != AV_ERR_OK) {
        OH_LOG_Print(LOG_APP, LOG_ERROR, kLogDomain, kLogTag, "Start failed: %d", err);
        OH_VideoDecoder_Destroy(dec);
        return false;
    }

    codec_ = dec;
    curWidth_.store(width, std::memory_order_relaxed);
    curHeight_.store(height, std::memory_order_relaxed);
    OH_LOG_Print(LOG_APP, LOG_INFO, kLogDomain, kLogTag,
                 "OH_VideoDecoder started (%ux%u@%u, BT.709 limited, Surface zero-copy)", width, height, fps);
    return true;
}

bool OhosVideoDecoder::SubmitAu(
    uint64_t viewerHandle,
    const uint8_t *data,
    size_t len,
    uint32_t frameId,
    uint64_t ptsUs,
    bool isIdr,
    bool isCodecData) {
    std::unique_lock<std::mutex> lock(codecMu_);
    bool got = inputCv_.wait_for(lock, std::chrono::milliseconds(100), [this]() {
        return !running_.load(std::memory_order_relaxed) || codecError_ || codec_ == nullptr || !inputQueue_.empty();
    });
    if (!got || !running_.load(std::memory_order_relaxed) || codecError_ || codec_ == nullptr || inputQueue_.empty()) {
        return false;
    }

    InputSlot slot = inputQueue_.front();
    inputQueue_.pop_front();
    OH_AVCodec *dec = codec_;

    int32_t cap = OH_AVBuffer_GetCapacity(slot.buffer);
    uint8_t *dst = OH_AVBuffer_GetAddr(slot.buffer);
    if (dst == nullptr || cap <= 0 || static_cast<size_t>(cap) < len) {
        OH_LOG_Print(LOG_APP, LOG_WARN, kLogDomain, kLogTag, "Input buffer too small (%d < %zu)", cap, len);
        inputQueue_.push_front(slot);
        return false;
    }

    std::memcpy(dst, data, len);
    OH_AVCodecBufferAttr attr{};
    attr.pts = static_cast<int64_t>(ptsUs);
    attr.size = static_cast<int32_t>(len);
    attr.offset = 0;
    attr.flags = AVCODEC_BUFFER_FLAGS_NONE;
    if (isCodecData) {
        attr.flags |= AVCODEC_BUFFER_FLAGS_CODEC_DATA;
    } else if (isIdr) {
        attr.flags |= AVCODEC_BUFFER_FLAGS_SYNC_FRAME;
    }
    if (OH_AVBuffer_SetBufferAttr(slot.buffer, &attr) != AV_ERR_OK) {
        return false;
    }

    if (!isCodecData) {
        if (inflightPts_.size() > 64) {
            inflightPts_.clear();
        }
        inflightPts_[attr.pts] = {frameId, SteadyNowUs()};
    }
    OH_AVErrCode err = OH_VideoDecoder_PushInputBuffer(dec, slot.index);
    if (err != AV_ERR_OK) {
        OH_LOG_Print(LOG_APP, LOG_WARN, kLogDomain, kLogTag, "PushInputBuffer failed: %d", err);
        codecError_ = true;
        return false;
    }
    (void)viewerHandle;
    return true;
}

void OhosVideoDecoder::DecodeLoop(uint64_t viewerHandle) {
    std::vector<uint8_t> auBuf(2 * 1024 * 1024);
    uint32_t lastConfigGen = 0;
    uint16_t lastW = 0;
    uint16_t lastH = 0;
    uint64_t boundSurfaceGen = 0;
    bool needIdr = true;

    while (running_.load(std::memory_order_acquire)) {
        OHNativeWindow *win = nullptr;
        uint64_t curSurfGen = 0;
        {
            std::unique_lock<std::mutex> slock(surfaceMu_);
            surfaceCv_.wait_for(slock, std::chrono::milliseconds(50), [this]() {
                return !running_.load(std::memory_order_relaxed) || surface_ != nullptr;
            });
            if (!running_.load(std::memory_order_relaxed)) {
                break;
            }
            if (surface_ == nullptr) {
                continue;
            }
            win = surface_;
            curSurfGen = surfaceGen_;
            OH_NativeWindow_NativeObjectReference(win);
        }

        uint32_t frameId = 0;
        uint64_t ptsUs = 0;
        uint16_t w = 0;
        uint16_t h = 0;
        uint32_t cfgGen = 0;
        uint8_t isIdr = 0;
        int32_t n = md_viewer_pop_video(
            viewerHandle,
            auBuf.data(),
            auBuf.size(),
            &frameId,
            &ptsUs,
            &w,
            &h,
            &cfgGen,
            &isIdr,
            40);

        if (n == -2) {
            // Buffer too small: grow once up to 8 MB
            if (auBuf.size() < 8 * 1024 * 1024) {
                auBuf.resize(auBuf.size() * 2);
            }
            md_viewer_request_idr(viewerHandle);
            OH_NativeWindow_NativeObjectUnreference(win);
            continue;
        }
        if (n <= 0) {
            OH_NativeWindow_NativeObjectUnreference(win);
            if (n < 0) {
                break;
            }
            continue;
        }

        bool mustReconfig = false;
        {
            std::lock_guard<std::mutex> clock(codecMu_);
            mustReconfig = (codec_ == nullptr) || codecError_ || (curSurfGen != boundSurfaceGen) ||
                           (cfgGen != lastConfigGen) || (w != lastW) || (h != lastH);
            if (mustReconfig) {
                MdViewerStats st{};
                uint32_t fps = 60;
                if (md_viewer_stats(viewerHandle, &st) && st.fps > 0) {
                    fps = st.fps;
                }
                if (ReconfigureLocked(win, w, h, fps)) {
                    boundSurfaceGen = curSurfGen;
                    lastConfigGen = cfgGen;
                    lastW = w;
                    lastH = h;
                    needIdr = true;
                } else {
                    OH_NativeWindow_NativeObjectUnreference(win);
                    std::this_thread::sleep_for(std::chrono::milliseconds(100));
                    continue;
                }
            }
        }
        OH_NativeWindow_NativeObjectUnreference(win);

        if (needIdr && isIdr == 0) {
            md_viewer_request_idr(viewerHandle);
            continue;
        }
        if (isIdr != 0) {
            needIdr = false;
            uint8_t sps[512];
            uint8_t pps[512];
            size_t spsLen = 0;
            size_t ppsLen = 0;
            if (md_extract_sps_pps(auBuf.data(), static_cast<size_t>(n),
                                   sps, sizeof(sps), &spsLen, pps, sizeof(pps), &ppsLen) &&
                spsLen > 0 && ppsLen > 0) {
                std::vector<uint8_t> csd;
                csd.reserve(spsLen + ppsLen);
                csd.insert(csd.end(), sps, sps + spsLen);
                csd.insert(csd.end(), pps, pps + ppsLen);
                SubmitAu(viewerHandle, csd.data(), csd.size(), frameId, ptsUs, false, true);
            }
        }

        if (!SubmitAu(viewerHandle, auBuf.data(), static_cast<size_t>(n), frameId, ptsUs, isIdr != 0, false)) {
            needIdr = true;
            md_viewer_request_idr(viewerHandle);
        }
    }

    std::lock_guard<std::mutex> lock(codecMu_);
    DestroyCodecLocked();
}

void OhosVideoDecoder::OnError(OH_AVCodec *codec, int32_t errorCode, void *userData) {
    (void)codec;
    auto *self = static_cast<OhosVideoDecoder *>(userData);
    OH_LOG_Print(LOG_APP, LOG_ERROR, kLogDomain, kLogTag, "OH_VideoDecoder OnError: %d", errorCode);
    {
        std::lock_guard<std::mutex> lock(self->codecMu_);
        self->codecError_ = true;
    }
    self->inputCv_.notify_all();
}

void OhosVideoDecoder::OnStreamChanged(OH_AVCodec *codec, OH_AVFormat *format, void *userData) {
    (void)codec;
    auto *self = static_cast<OhosVideoDecoder *>(userData);
    int32_t w = 0;
    int32_t h = 0;
    if (format != nullptr) {
        OH_AVFormat_GetIntValue(format, OH_MD_KEY_WIDTH, &w);
        OH_AVFormat_GetIntValue(format, OH_MD_KEY_HEIGHT, &h);
    }
    if (w > 0 && h > 0) {
        self->curWidth_.store(static_cast<uint32_t>(w), std::memory_order_relaxed);
        self->curHeight_.store(static_cast<uint32_t>(h), std::memory_order_relaxed);
    }
}

void OhosVideoDecoder::OnNeedInputBuffer(
    OH_AVCodec *codec, uint32_t index, OH_AVBuffer *buffer, void *userData) {
    auto *self = static_cast<OhosVideoDecoder *>(userData);
    {
        std::lock_guard<std::mutex> lock(self->codecMu_);
        if (self->codec_ != codec) {
            return;
        }
        self->inputQueue_.push_back(InputSlot{index, buffer});
    }
    self->inputCv_.notify_one();
}

void OhosVideoDecoder::OnNewOutputBuffer(
    OH_AVCodec *codec, uint32_t index, OH_AVBuffer *buffer, void *userData) {
    auto *self = static_cast<OhosVideoDecoder *>(userData);
    OH_AVCodecBufferAttr attr{};
    bool hasAttr = (buffer != nullptr && OH_AVBuffer_GetBufferAttr(buffer, &attr) == AV_ERR_OK);

    // 立即零拷贝渲染到 XComponent Surface，降低解码→呈现延迟
    OH_VideoDecoder_RenderOutputBuffer(codec, index);

    if (hasAttr) {
        uint64_t handle = 0;
        uint32_t frameId = 0;
        uint64_t decUs = 0;
        bool matched = false;
        {
            std::lock_guard<std::mutex> lock(self->codecMu_);
            handle = self->activeViewerHandle_;
            auto it = self->inflightPts_.find(attr.pts);
            if (it != self->inflightPts_.end()) {
                frameId = it->second.first;
                int64_t delta = SteadyNowUs() - it->second.second;
                decUs = delta > 0 ? static_cast<uint64_t>(delta) : 0;
                self->inflightPts_.erase(it);
                matched = true;
            }
        }
        if (matched && handle != 0) {
            md_viewer_mark_decoded(handle, frameId, decUs);
        }
    }
}

} // namespace moradesk
