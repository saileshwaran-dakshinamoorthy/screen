// Fixed C ABI around FFmpeg's libx264 encoder. FFmpeg owns its public structs;
// Rust sees only an opaque context and bounded plane/packet buffers.
#include <cstdint>
#include <cstring>
#include <memory>
extern "C" {
#include <libavcodec/avcodec.h>
#include <libavutil/opt.h>
}

struct InputPlanes { uint8_t* y; uint8_t* uv; uint32_t y_stride, uv_stride, width, height; };
struct Encoder {
    AVCodecContext* codec = nullptr;
    AVFrame* frame = nullptr;
    AVPacket* packet = nullptr;
    int64_t pts = 0;
    bool prepared = false;
    ~Encoder() { av_packet_free(&packet); av_frame_free(&frame); avcodec_free_context(&codec); }
};
static bool rate(Encoder* encoder, uint32_t bitrate) {
    if (!encoder || bitrate < 300000 || bitrate > 20000000) return false;
    encoder->codec->bit_rate = bitrate;
    encoder->codec->rc_max_rate = bitrate;
    const int fps = encoder->codec->framerate.num;
    encoder->codec->rc_buffer_size = ((bitrate + fps * 1000 - 1) / (fps * 1000)) * 1000;
    encoder->codec->rc_initial_buffer_occupancy = encoder->codec->rc_buffer_size;
    return true;
}
extern "C" __declspec(dllexport) uint32_t guide_x264_abi() { return 1; }
extern "C" __declspec(dllexport) void* guide_x264_create(uint32_t width, uint32_t height, uint32_t fps, uint32_t bitrate) {
    try {
        if (avcodec_version() >> 16 != LIBAVCODEC_VERSION_MAJOR || avutil_version() >> 16 != LIBAVUTIL_VERSION_MAJOR
            || width != 1280 || height != 720 || fps != 30) return nullptr;
        av_log_set_level(AV_LOG_ERROR);
        const AVCodec* codec = avcodec_find_encoder_by_name("libx264");
        if (!codec) return nullptr;
        auto encoder = std::make_unique<Encoder>();
        encoder->codec = avcodec_alloc_context3(codec);
        if (!encoder->codec) return nullptr;
        auto* context = encoder->codec;
        context->width = width; context->height = height;
        context->pix_fmt = AV_PIX_FMT_NV12;
        context->time_base = AVRational{1, static_cast<int>(fps)};
        context->framerate = AVRational{static_cast<int>(fps), 1};
        context->max_b_frames = 0; context->gop_size = fps;
        context->thread_count = 1; context->flags |= AV_CODEC_FLAG_LOW_DELAY;
        context->color_range = AVCOL_RANGE_MPEG;
        if (!rate(encoder.get(), bitrate)
            || av_opt_set(context->priv_data, "preset", "ultrafast", 0) < 0
            || av_opt_set(context->priv_data, "tune", "zerolatency", 0) < 0
            || av_opt_set(context->priv_data, "forced-idr", "1", 0) < 0
            || av_opt_set(context->priv_data, "x264-params", "bframes=0:rc-lookahead=0:sync-lookahead=0:ref=1:repeat-headers=1:annexb=1:intra-refresh=1:filler=1", 0) < 0
            || avcodec_open2(context, codec, nullptr) < 0) return nullptr;
        encoder->frame = av_frame_alloc(); encoder->packet = av_packet_alloc();
        if (!encoder->frame || !encoder->packet) return nullptr;
        encoder->frame->format = AV_PIX_FMT_NV12;
        encoder->frame->width = width; encoder->frame->height = height;
        if (av_frame_get_buffer(encoder->frame, 32) < 0) return nullptr;
        return encoder.release();
    } catch (...) { return nullptr; }
}
extern "C" __declspec(dllexport) int guide_x264_input(void* opaque, InputPlanes* planes) {
    auto* encoder = static_cast<Encoder*>(opaque);
    if (!encoder || !planes || av_frame_make_writable(encoder->frame) < 0) return -1;
    auto* frame = encoder->frame;
    if (!frame->data[0] || !frame->data[1] || frame->linesize[0] < frame->width || frame->linesize[1] < frame->width) return -1;
    *planes = {frame->data[0], frame->data[1], static_cast<uint32_t>(frame->linesize[0]), static_cast<uint32_t>(frame->linesize[1]), static_cast<uint32_t>(frame->width), static_cast<uint32_t>(frame->height)};
    encoder->prepared = true;
    return 0;
}
extern "C" __declspec(dllexport) int guide_x264_encode(void* opaque, int force_idr, uint8_t* output, uint32_t capacity, int* keyframe) {
    auto* encoder = static_cast<Encoder*>(opaque);
    if (!encoder || !encoder->prepared || !output || !keyframe) return -1;
    encoder->prepared = false;
    encoder->frame->pts = encoder->pts++;
    encoder->frame->pict_type = force_idr ? AV_PICTURE_TYPE_I : AV_PICTURE_TYPE_NONE;
    if (avcodec_send_frame(encoder->codec, encoder->frame) < 0) return -1;
    const int result = avcodec_receive_packet(encoder->codec, encoder->packet);
    if (result < 0) return -1; // A look-ahead encoder cannot meet this contract.
    const int size = encoder->packet->size;
    if (size <= 0 || static_cast<uint32_t>(size) > capacity) { av_packet_unref(encoder->packet); return -1; }
    std::memcpy(output, encoder->packet->data, size);
    *keyframe = (encoder->packet->flags & AV_PKT_FLAG_KEY) != 0;
    av_packet_unref(encoder->packet);
    return size;
}
extern "C" __declspec(dllexport) int guide_x264_bitrate(void* opaque, uint32_t bitrate) { return rate(static_cast<Encoder*>(opaque), bitrate) ? 0 : -1; }
extern "C" __declspec(dllexport) void guide_x264_destroy(void* opaque) { delete static_cast<Encoder*>(opaque); }
