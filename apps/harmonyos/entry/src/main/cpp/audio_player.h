#pragma once

#include <atomic>
#include <cstdint>
#include <mutex>
#include <thread>
#include <vector>

#include <ohaudio/native_audiorenderer.h>
#include <ohaudio/native_audiostream_base.h>

namespace moradesk {

/**
 * 鸿蒙低延迟 OHAudio 播放器（48 kHz 立体声 S16LE，FAST 通道）。
 * 专用拉取线程将 `md_viewer_pop_audio` 写入有界环形缓冲区，回调线程零分配消费。
 */
class OhosAudioPlayer {
public:
    OhosAudioPlayer() = default;
    ~OhosAudioPlayer();

    OhosAudioPlayer(const OhosAudioPlayer &) = delete;
    OhosAudioPlayer &operator=(const OhosAudioPlayer &) = delete;

    void Start(uint64_t viewerHandle);
    void Stop();
    void SetMuted(bool muted) { muted_.store(muted, std::memory_order_relaxed); }

private:
    void PullLoop(uint64_t viewerHandle);
    void PushPcm(const uint8_t *data, size_t len);
    size_t PopPcm(uint8_t *dst, size_t len);

    static OH_AudioData_Callback_Result OnWriteData(
        OH_AudioRenderer *renderer, void *userData, void *audioData, int32_t audioDataSize);

    OH_AudioRenderer *renderer_ = nullptr;
    std::atomic<bool> running_{false};
    std::atomic<bool> muted_{false};
    std::thread pullThread_;

    std::mutex ringMu_;
    std::vector<uint8_t> ring_;
    size_t readPos_ = 0;
    size_t writePos_ = 0;
    size_t buffered_ = 0;
};

} // namespace moradesk
