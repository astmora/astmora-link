#pragma once

#include <atomic>
#include <condition_variable>
#include <cstdint>
#include <deque>
#include <mutex>
#include <thread>
#include <unordered_map>

#include <multimedia/player_framework/native_avcodec_videodecoder.h>
#include <native_window/external_window.h>

namespace moradesk {

struct InputSlot {
    uint32_t index = 0;
    OH_AVBuffer *buffer = nullptr;
};

/**
 * 零拷贝硬件 H.264 解码引擎：专用 OS 线程从 Rust `md_viewer_pop_video` 拉取
 * 重组后的 Annex-B AU，经 `OH_VideoDecoder` 直接渲染至 XComponent `OHNativeWindow*`。
 */
class OhosVideoDecoder {
public:
    OhosVideoDecoder() = default;
    ~OhosVideoDecoder();

    OhosVideoDecoder(const OhosVideoDecoder &) = delete;
    OhosVideoDecoder &operator=(const OhosVideoDecoder &) = delete;

    void AttachSurface(OHNativeWindow *window);
    void DetachSurface(OHNativeWindow *window);

    void Start(uint64_t viewerHandle);
    void Stop();

    uint32_t VideoWidth() const { return curWidth_.load(std::memory_order_relaxed); }
    uint32_t VideoHeight() const { return curHeight_.load(std::memory_order_relaxed); }

private:
    void DecodeLoop(uint64_t viewerHandle);
    bool ReconfigureLocked(OHNativeWindow *window, uint16_t width, uint16_t height, uint32_t fps);
    void DestroyCodecLocked();
    bool SubmitAu(uint64_t viewerHandle, const uint8_t *data, size_t len,
                  uint32_t frameId, uint64_t ptsUs, bool isIdr, bool isCodecData);

    static void OnError(OH_AVCodec *codec, int32_t errorCode, void *userData);
    static void OnStreamChanged(OH_AVCodec *codec, OH_AVFormat *format, void *userData);
    static void OnNeedInputBuffer(OH_AVCodec *codec, uint32_t index, OH_AVBuffer *buffer, void *userData);
    static void OnNewOutputBuffer(OH_AVCodec *codec, uint32_t index, OH_AVBuffer *buffer, void *userData);

    std::mutex surfaceMu_;
    std::condition_variable surfaceCv_;
    OHNativeWindow *surface_ = nullptr;
    uint64_t surfaceGen_ = 0;

    std::mutex codecMu_;
    std::condition_variable inputCv_;
    OH_AVCodec *codec_ = nullptr;
    std::deque<InputSlot> inputQueue_;
    std::unordered_map<int64_t, std::pair<uint32_t, int64_t>> inflightPts_;
    uint64_t activeViewerHandle_ = 0;
    bool codecError_ = false;

    std::atomic<bool> running_{false};
    std::atomic<uint32_t> curWidth_{0};
    std::atomic<uint32_t> curHeight_{0};
    std::thread worker_;
};

} // namespace moradesk
