// Private pipe helper. The only supported input is one BGRA image or one
// Annex B H.264 access unit, never a container, URL or device supplied by a peer.
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#include <libavutil/opt.h>
#include <libswscale/swscale.h>
#include <arpa/inet.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static int width, height;
static AVCodecContext *codec;
static struct SwsContext *scale;
static enum AVPixelFormat hw_format = AV_PIX_FMT_NONE;

static enum AVPixelFormat choose_format(AVCodecContext *ctx, const enum AVPixelFormat *formats) {
    for (const enum AVPixelFormat *fmt = formats; *fmt != AV_PIX_FMT_NONE; fmt++)
        if (*fmt == hw_format) return *fmt;
    return avcodec_default_get_format(ctx, formats);
}

static int configure(int encode, const char *name, enum AVHWDeviceType device) {
    const AVCodec *impl =
        encode ? avcodec_find_encoder_by_name(name) : avcodec_find_decoder(AV_CODEC_ID_H264);
    if (!impl || !(codec = avcodec_alloc_context3(impl))) return 0;
    codec->width = width;
    codec->height = height;
    codec->max_pixels = 2048 * 1152;
    codec->thread_count = 2;
    codec->flags |= AV_CODEC_FLAG_LOW_DELAY;
    codec->thread_type = FF_THREAD_SLICE;
    if (device != AV_HWDEVICE_TYPE_NONE) {
        if (av_hwdevice_ctx_create(&codec->hw_device_ctx, device, NULL, NULL, 0) < 0) return 0;
        hw_format = device == AV_HWDEVICE_TYPE_CUDA ? AV_PIX_FMT_CUDA : AV_PIX_FMT_VAAPI;
        if (!encode) codec->get_format = choose_format;
    }
    if (encode) {
        codec->time_base = (AVRational){1, 60};
        codec->framerate = (AVRational){60, 1};
        codec->max_b_frames = 0;
        codec->gop_size = 120;
        codec->pix_fmt = AV_PIX_FMT_YUV420P;
        if (device == AV_HWDEVICE_TYPE_CUDA) {
            av_opt_set(codec->priv_data, "tune", "ull", 0);
            av_opt_set(codec->priv_data, "zerolatency", "1", 0);
            av_opt_set(codec->priv_data, "delay", "0", 0);
            av_opt_set(codec->priv_data, "qp", "19", 0);
        } else if (device == AV_HWDEVICE_TYPE_VAAPI) {
            codec->pix_fmt = AV_PIX_FMT_VAAPI;
            codec->hw_frames_ctx = av_hwframe_ctx_alloc(codec->hw_device_ctx);
            if (!codec->hw_frames_ctx) return 0;
            AVHWFramesContext *frames = (AVHWFramesContext *)codec->hw_frames_ctx->data;
            frames->format = codec->pix_fmt;
            frames->sw_format = AV_PIX_FMT_NV12;
            frames->width = width;
            frames->height = height;
            frames->initial_pool_size = 8;
            if (av_hwframe_ctx_init(codec->hw_frames_ctx) < 0) return 0;
            av_opt_set(codec->priv_data, "async_depth", "1", 0);
            codec->global_quality = 19;
        } else {
            av_opt_set(codec->priv_data, "preset", "veryfast", 0);
            av_opt_set(codec->priv_data, "tune", "zerolatency", 0);
            av_opt_set(codec->priv_data, "crf", "18", 0);
        }
    }
    if (avcodec_open2(codec, impl, NULL) < 0) return 0;
    fprintf(stderr, "browser video: %s (%s)\n", impl->name,
            device == AV_HWDEVICE_TYPE_NONE ? "software" : av_hwdevice_get_type_name(device));
    return 1;
}

static int start(int encode) {
    if (access("/dev/nvidia0", R_OK | W_OK) == 0 &&
        configure(encode, "h264_nvenc", AV_HWDEVICE_TYPE_CUDA))
        return 1;
    avcodec_free_context(&codec);
    if (access("/dev/dri/renderD128", R_OK | W_OK) == 0 &&
        configure(encode, "h264_vaapi", AV_HWDEVICE_TYPE_VAAPI))
        return 1;
    avcodec_free_context(&codec);
    return configure(encode, "libx264", AV_HWDEVICE_TYPE_NONE);
}

static int output(const void *data, uint32_t size) {
    uint32_t header = htonl(size);
    return fwrite(&header, 4, 1, stdout) == 1 && fwrite(data, size, 1, stdout) == 1 && !fflush(stdout);
}

static int convert(AVFrame *src, AVFrame *dst) {
    scale = sws_getCachedContext(scale, width, height, src->format, width, height, dst->format,
                                 SWS_BILINEAR, NULL, NULL, NULL);
    return scale && sws_scale(scale, (const uint8_t *const *)src->data, src->linesize, 0, height,
                              dst->data, dst->linesize) == height;
}

static int compress_frame(AVFrame *rgb, AVFrame *yuv, AVFrame *gpu, AVPacket *packet, int64_t pts) {
    yuv->width = width;
    yuv->height = height;
    yuv->format = codec->hw_frames_ctx ? AV_PIX_FMT_NV12 : AV_PIX_FMT_YUV420P;
    if (av_frame_get_buffer(yuv, 32) < 0 || !convert(rgb, yuv)) return 0;
    if (codec->hw_frames_ctx) {
        if (av_hwframe_get_buffer(codec->hw_frames_ctx, gpu, 0) < 0 ||
            av_hwframe_transfer_data(gpu, yuv, 0) < 0)
            return 0;
        yuv = gpu;
    }
    yuv->pts = pts;
    return avcodec_send_frame(codec, yuv) >= 0 && avcodec_receive_packet(codec, packet) >= 0 &&
           packet->size <= 3 * 1024 * 1024 && output(packet->data, packet->size);
}

static int decompress_frame(AVFrame *rgb, AVFrame *yuv, AVFrame *gpu, AVPacket *packet) {
    if (avcodec_send_packet(codec, packet) < 0 || avcodec_receive_frame(codec, gpu) < 0 ||
        gpu->width != width || gpu->height != height)
        return 0;
    if (gpu->hw_frames_ctx) {
        if (av_hwframe_transfer_data(yuv, gpu, 0) < 0) return 0;
    } else
        yuv = gpu;
    return convert(yuv, rgb) && output(rgb->data[0], width * height * 4);
}

int main(int argc, char **argv) {
    if (argc != 4) return 1;
    int encode = !strcmp(argv[1], "encode");
    width = atoi(argv[2]);
    height = atoi(argv[3]);
    av_log_set_level(AV_LOG_ERROR);
    if (width < 2 || width > 1920 || height < 2 || height > 1080 || ((width | height) & 1) ||
        !start(encode))
        return 1;
    AVFrame *rgb = av_frame_alloc(), *yuv = av_frame_alloc(), *gpu = av_frame_alloc();
    AVPacket *packet = av_packet_alloc();
    if (!rgb || !yuv || !gpu || !packet) return 1;
    rgb->format = AV_PIX_FMT_BGRA;
    rgb->width = width;
    rgb->height = height;
    if (av_frame_get_buffer(rgb, 1) < 0 || rgb->linesize[0] != width * 4) return 1;
    uint32_t header;
    for (int64_t pts = 0; fread(&header, 4, 1, stdin) == 1; pts++) {
        uint32_t len = ntohl(header);
        if (encode) {
            if (len != (uint32_t)(width * height * 4) || fread(rgb->data[0], len, 1, stdin) != 1 ||
                !compress_frame(rgb, yuv, gpu, packet, pts))
                return 1;
        } else {
            if (!len || len > 3 * 1024 * 1024 || av_new_packet(packet, len) < 0 ||
                fread(packet->data, len, 1, stdin) != 1 || !decompress_frame(rgb, yuv, gpu, packet))
                return 1;
        }
        av_packet_unref(packet);
        av_frame_unref(yuv);
        av_frame_unref(gpu);
    }
    av_frame_free(&rgb);
    av_frame_free(&gpu);
    av_frame_free(&yuv);
    av_packet_free(&packet);
    sws_freeContext(scale);
    avcodec_free_context(&codec);
    return 0;
}
