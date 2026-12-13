#include <new>
#include <memory>
#include "api/audio/audio_processing.h"

struct GuideAec {
    rtc::scoped_refptr<webrtc::AudioProcessing> processing;
    webrtc::StreamConfig format{48000, 1};
};

extern "C" __declspec(dllexport) void* guide_aec_create() noexcept {
    try {
        auto state = std::make_unique<GuideAec>();
        webrtc::AudioProcessing::Config config;
        config.echo_canceller.enabled = true;
        config.echo_canceller.mobile_mode = false;
        state->processing = webrtc::AudioProcessingBuilder().SetConfig(config).Create();
        if (!state->processing || state->processing->Initialize() != 0) {
            return nullptr;
        }
        return state.release();
    } catch (...) { return nullptr; }
}

extern "C" __declspec(dllexport) void guide_aec_destroy(void* handle) noexcept {
    delete static_cast<GuideAec*>(handle);
}

extern "C" __declspec(dllexport) int guide_aec_render(void* handle, float* samples) noexcept {
    if (!handle || !samples) return -1;
    auto* state = static_cast<GuideAec*>(handle);
    const float* input[] = {samples};
    float* output[] = {samples};
    return state->processing->ProcessReverseStream(input, state->format, state->format, output);
}

extern "C" __declspec(dllexport) int guide_aec_capture(void* handle, float* samples, int delay_ms) noexcept {
    if (!handle || !samples || delay_ms < 0 || delay_ms > 500) return -1;
    auto* state = static_cast<GuideAec*>(handle);
    const int result = state->processing->set_stream_delay_ms(delay_ms);
    if (result != 0) return result;
    const float* input[] = {samples};
    float* output[] = {samples};
    return state->processing->ProcessStream(input, state->format, state->format, output);
}
