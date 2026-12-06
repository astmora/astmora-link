#include "audio_player.h"
#include "astmora_stream_rust.h"

#include <algorithm>
#include <cstring>

#include <hilog/log.h>
#include <ohaudio/native_audiostreambuilder.h>

namespace moradesk {

namespace {
constexpr unsigned int kLogDomain = 0xD004D02;
constexpr const char *kLogTag = "MoraDeskAudio";
constexpr int32_t kSampleRate = 48000;
constexpr int32_t kChannels = 2;
constexpr size_t kBytesPerFrame = 4; // 2ch * int16
// 环形缓冲上限 120 ms，超出时主动丢旧保留最新 40 ms，避免弱网积压导致音画不同步
constexpr size_t kRingCapacity = (kSampleRate * kBytesPerFrame * 120) / 1000;
constexpr size_t kLowWaterKeep = (kSampleRate * kBytesPerFrame * 40) / 1000;
} // namespace

OhosAudioPlayer::~OhosAudioPlayer() {
    Stop();
}

void OhosAudioPlayer::Start(uint64_t viewerHandle) {
    Stop();
    if (viewerHandle == 0) {
        return;
    }

    {
        std::lock_guard<std::mutex> lock(ringMu_);
        ring_.assign(kRingCapacity, 0);
        readPos_ = 0;
        writePos_ = 0;
        buffered_ = 0;
    }

    OH_AudioStreamBuilder *builder = nullptr;
    if (OH_AudioStreamBuilder_Create(&builder, AUDIOSTREAM_TYPE_RENDERER) != AUDIOSTREAM_SUCCESS ||
        builder == nullptr) {
        OH_LOG_Print(LOG_APP, LOG_ERROR, kLogDomain, kLogTag, "OH_AudioStreamBuilder_Create failed");
        return;
    }

    OH_AudioStreamBuilder_SetSamplingRate(builder, kSampleRate);
    OH_AudioStreamBuilder_SetChannelCount(builder, kChannels);
    OH_AudioStreamBuilder_SetSampleFormat(builder, AUDIOSTREAM_SAMPLE_S16LE);
    OH_AudioStreamBuilder_SetEncodingType(builder, AUDIOSTREAM_ENCODING_TYPE_RAW);
    OH_AudioStreamBuilder_SetRendererInfo(builder, AUDIOSTREAM_USAGE_GAME);
    OH_AudioStreamBuilder_SetLatencyMode(builder, AUDIOSTREAM_LATENCY_MODE_FAST);
    OH_AudioStreamBuilder_SetRendererWriteDataCallback(builder, &OhosAudioPlayer::OnWriteData, this);

    OH_AudioRenderer *renderer = nullptr;
    OH_AudioStream_Result res = OH_AudioStreamBuilder_GenerateRenderer(builder, &renderer);
    OH_AudioStreamBuilder_Destroy(builder);
    if (res != AUDIOSTREAM_SUCCESS || renderer == nullptr) {
        OH_LOG_Print(LOG_APP, LOG_ERROR, kLogDomain, kLogTag, "GenerateRenderer failed: %d", res);
        return;
    }

    renderer_ = renderer;
    running_.store(true, std::memory_order_release);
    pullThread_ = std::thread(&OhosAudioPlayer::PullLoop, this, viewerHandle);
    if (OH_AudioRenderer_Start(renderer_) != AUDIOSTREAM_SUCCESS) {
        OH_LOG_Print(LOG_APP, LOG_ERROR, kLogDomain, kLogTag, "OH_AudioRenderer_Start failed");
        Stop();
        return;
    }
    OH_LOG_Print(LOG_APP, LOG_INFO, kLogDomain, kLogTag, "OHAudio FAST renderer started (48kHz stereo S16LE)");
}

void OhosAudioPlayer::Stop() {
    running_.store(false, std::memory_order_release);
    if (renderer_ != nullptr) {
        OH_AudioRenderer_Stop(renderer_);
        OH_AudioRenderer_Release(renderer_);
        renderer_ = nullptr;
    }
    if (pullThread_.joinable()) {
        pullThread_.join();
    }
    std::lock_guard<std::mutex> lock(ringMu_);
    readPos_ = 0;
    writePos_ = 0;
    buffered_ = 0;
}

void OhosAudioPlayer::PullLoop(uint64_t viewerHandle) {
    uint8_t buf[16384];
    while (running_.load(std::memory_order_acquire)) {
        int32_t n = md_viewer_pop_audio(viewerHandle, buf, sizeof(buf), 50);
        if (n < 0) {
            break;
        }
        if (n == 0 || muted_.load(std::memory_order_relaxed)) {
            continue;
        }
        PushPcm(buf, static_cast<size_t>(n));
    }
}

void OhosAudioPlayer::PushPcm(const uint8_t *data, size_t len) {
    std::lock_guard<std::mutex> lock(ringMu_);
    if (ring_.empty() || len == 0) {
        return;
    }
    if (len >= ring_.size()) {
        data += (len - ring_.size());
        len = ring_.size();
    }
    if (buffered_ + len > ring_.size()) {
        // 丢弃积压旧音频，维持低延迟
        size_t targetKeep = std::min(buffered_, kLowWaterKeep);
        size_t drop = buffered_ - targetKeep;
        readPos_ = (readPos_ + drop) % ring_.size();
        buffered_ -= drop;
        if (buffered_ + len > ring_.size()) {
            size_t extraDrop = (buffered_ + len) - ring_.size();
            readPos_ = (readPos_ + extraDrop) % ring_.size();
            buffered_ -= extraDrop;
        }
    }
    size_t first = std::min(len, ring_.size() - writePos_);
    std::memcpy(ring_.data() + writePos_, data, first);
    if (len > first) {
        std::memcpy(ring_.data(), data + first, len - first);
    }
    writePos_ = (writePos_ + len) % ring_.size();
    buffered_ += len;
}

size_t OhosAudioPlayer::PopPcm(uint8_t *dst, size_t len) {
    std::lock_guard<std::mutex> lock(ringMu_);
    if (ring_.empty() || buffered_ == 0 || len == 0) {
        return 0;
    }
    size_t take = std::min(len, buffered_);
    size_t first = std::min(take, ring_.size() - readPos_);
    std::memcpy(dst, ring_.data() + readPos_, first);
    if (take > first) {
        std::memcpy(dst + first, ring_.data(), take - first);
    }
    readPos_ = (readPos_ + take) % ring_.size();
    buffered_ -= take;
    return take;
}

OH_AudioData_Callback_Result OhosAudioPlayer::OnWriteData(
    OH_AudioRenderer *renderer, void *userData, void *audioData, int32_t audioDataSize) {
    (void)renderer;
    if (audioData == nullptr || audioDataSize <= 0) {
        return AUDIO_DATA_CALLBACK_RESULT_INVALID;
    }
    auto *self = static_cast<OhosAudioPlayer *>(userData);
    auto *out = static_cast<uint8_t *>(audioData);
    size_t need = static_cast<size_t>(audioDataSize);
    if (self->muted_.load(std::memory_order_relaxed)) {
        std::memset(out, 0, need);
        return AUDIO_DATA_CALLBACK_RESULT_VALID;
    }
    size_t got = self->PopPcm(out, need);
    if (got < need) {
        std::memset(out + got, 0, need - got);
    }
    return AUDIO_DATA_CALLBACK_RESULT_VALID;
}

} // namespace moradesk
