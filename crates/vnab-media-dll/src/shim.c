/* vnab_media.dll 的 FFmpeg 封装：统一承载视频解码、全容器/全流/章节/字典探测与 FFmpeg 内存音频解码。
 *
 * 数据由调用方的回调提供（read / seek），可以边解密封包成员边解码，不必整份读进内存。
 * 视频帧转成 RGBA；音频重采样成调用方指定的采样率、声道数的 f32 交错样本。
 *
 * 两种用法：严格（解出来存文件、核对）——坏包、有缺损的帧、解不了的音轨都是错误；
 * 播放——坏包跳过并计数（vm_bad），音轨解不了时只放画面并留下原因（vm_audio_error）。 */

#include <limits.h>
#include <math.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/audio_fifo.h>
#include <libavutil/channel_layout.h>
#include <libavutil/dict.h>
#include <libavutil/imgutils.h>
#include <libavutil/mathematics.h>
#include <libavutil/opt.h>
#include <libavutil/pixdesc.h>
#include <libavutil/samplefmt.h>
#include <libswresample/swresample.h>
#include <libswscale/swscale.h>

typedef int (*vm_read_fn)(void *user, uint8_t *buf, int size);
typedef int (*vm_write_fn)(void *user, const uint8_t *buf, int size);
typedef int64_t (*vm_seek_fn)(void *user, int64_t offset, int whence);
typedef int (*vm_progress_fn)(void *user, double done_sec, double total_sec);

typedef struct MediaStream {
    void *user;
    vm_read_fn read;
    vm_seek_fn seek;
    AVIOContext *io;
    AVFormatContext *fmt;
    /* ai：解的音轨；has_audio：容器里有没有音轨（解不了也算有）。 */
    int vi, ai, has_audio;
    AVCodecContext *vdec, *adec;
    struct SwsContext *sws;
    int sws_format;
    SwrContext *swr;
    /* 重采样器现在按什么输入设的。 */
    int swr_rate, swr_format, swr_flushed;
    AVChannelLayout swr_layout;
    AVPacket *pkt;
    AVFrame *frame;
    uint8_t *rgba;
    int width, height;
    float *pcm;
    int pcm_cap, pcm_frames;
    int out_rate, out_channels;
    int strict;
    int64_t bad;
    int draining;
    /* 跳转以后：画面从关键帧的包开始送（之前的包引用跳转点之前的帧，解出来必然是坏的）。 */
    int wait_key;
    /* 跳转以后、各路解出第一帧好的之前：跳转点切在半个包、半个参考链上解坏的不算损坏。 */
    int settle_v, settle_a;
    /* 没有时间戳的帧接着上一帧算；还没有依据时是 NAN。 */
    double next_vpts, next_apts;
    /* 播放时解不了的音轨：原因。 */
    char audio_err[256];
} MediaStream;

/* --- 轻量动态 JSON 拼装缓冲 --- */

typedef struct JsonBuf {
    char *data;
    size_t len;
    size_t cap;
    int oom;
} JsonBuf;

static void jb_reserve(JsonBuf *b, size_t extra) {
    if (b->oom) return;
    if (b->len + extra + 1 <= b->cap) return;
    size_t ncap = b->cap ? b->cap * 2 : 1024;
    while (ncap < b->len + extra + 1) ncap *= 2;
    char *p = av_realloc(b->data, ncap);
    if (!p) { b->oom = 1; return; }
    b->data = p;
    b->cap = ncap;
}

static void jb_raw(JsonBuf *b, const char *s) {
    if (!s || b->oom) return;
    size_t n = strlen(s);
    jb_reserve(b, n);
    if (b->oom) return;
    memcpy(b->data + b->len, s, n);
    b->len += n;
    b->data[b->len] = '\0';
}

static void jb_printf(JsonBuf *b, const char *fmt, ...) {
    if (b->oom) return;
    char tmp[256];
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(tmp, sizeof tmp, fmt, ap);
    va_end(ap);
    if (n <= 0) return;
    size_t len = (size_t)n < sizeof tmp ? (size_t)n : sizeof tmp - 1;
    jb_reserve(b, len);
    if (b->oom) return;
    memcpy(b->data + b->len, tmp, len);
    b->len += len;
    b->data[b->len] = '\0';
}

static void jb_str(JsonBuf *b, const char *s) {
    jb_raw(b, "\"");
    if (s) {
        for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
            unsigned char c = *p;
            if (c == '"') jb_raw(b, "\\\"");
            else if (c == '\\') jb_raw(b, "\\\\");
            else if (c == '\n') jb_raw(b, "\\n");
            else if (c == '\r') jb_raw(b, "\\r");
            else if (c == '\t') jb_raw(b, "\\t");
            else if (c < 0x20) jb_printf(b, "\\u%04x", c);
            else {
                jb_reserve(b, 1);
                if (!b->oom) {
                    b->data[b->len++] = (char)c;
                    b->data[b->len] = '\0';
                }
            }
        }
    }
    jb_raw(b, "\"");
}

static const char *field_order_name(enum AVFieldOrder fo) {
    switch (fo) {
        case AV_FIELD_PROGRESSIVE: return "progressive";
        case AV_FIELD_TT: return "top-field-first (interlaced)";
        case AV_FIELD_BB: return "bottom-field-first (interlaced)";
        case AV_FIELD_TB: return "top-coded / bottom-displayed";
        case AV_FIELD_BT: return "bottom-coded / top-displayed";
        default: return "";
    }
}

static const char *media_type_name(enum AVMediaType t) {
    switch (t) {
        case AVMEDIA_TYPE_VIDEO: return "video";
        case AVMEDIA_TYPE_AUDIO: return "audio";
        case AVMEDIA_TYPE_SUBTITLE: return "subtitle";
        case AVMEDIA_TYPE_DATA: return "data";
        case AVMEDIA_TYPE_ATTACHMENT: return "attachment";
        default: return "other";
    }
}

static void append_dict_tags(JsonBuf *b, AVDictionary *dict, const char *prefix, int *first) {
    if (!dict) return;
    const AVDictionaryEntry *e = NULL;
    while ((e = av_dict_get(dict, "", e, AV_DICT_IGNORE_SUFFIX)) != NULL) {
        if (!e->key || !e->value) continue;
        if (!*first) jb_raw(b, ",");
        *first = 0;
        jb_raw(b, "[");
        if (prefix && prefix[0]) {
            char keybuf[256];
            snprintf(keybuf, sizeof keybuf, "%s.%s", prefix, e->key);
            jb_str(b, keybuf);
        } else {
            jb_str(b, e->key);
        }
        jb_raw(b, ",");
        jb_str(b, e->value);
        jb_raw(b, "]");
    }
}

static int io_read(void *opaque, uint8_t *buf, int size) {
    MediaStream *v = opaque;
    int n = v->read(v->user, buf, size);
    if (n < 0) return AVERROR(EIO);
    return n == 0 ? AVERROR_EOF : n;
}

static int64_t io_seek(void *opaque, int64_t offset, int whence) {
    MediaStream *v = opaque;
    int64_t r = v->seek(v->user, offset, whence & ~AVSEEK_FORCE);
    return r < 0 ? AVERROR(EIO) : r;
}

static void set_err(char *err, int len, const char *what, int code) {
    if (!err || len <= 0) return;
    char msg[128] = {0};
    if (code) av_strerror(code, msg, sizeof msg);
    snprintf(err, (size_t)len, "%s%s%s", what, code ? ": " : "", msg);
}

static AVCodecContext *open_decoder(AVStream *st, int *code) {
    const AVCodec *c = avcodec_find_decoder(st->codecpar->codec_id);
    if (!c) { *code = AVERROR_DECODER_NOT_FOUND; return NULL; }
    AVCodecContext *ctx = avcodec_alloc_context3(c);
    if (!ctx) { *code = AVERROR(ENOMEM); return NULL; }
    if ((*code = avcodec_parameters_to_context(ctx, st->codecpar)) < 0) {
        avcodec_free_context(&ctx);
        return NULL;
    }
    ctx->thread_count = 0;
    if ((*code = avcodec_open2(ctx, c, NULL)) < 0) {
        avcodec_free_context(&ctx);
        return NULL;
    }
    ctx->pkt_timebase = st->time_base;
    return ctx;
}

static int set_swr(MediaStream *v, const AVChannelLayout *layout, int format, int rate) {
    if (v->swr && v->swr_rate == rate && v->swr_format == format && av_channel_layout_compare(&v->swr_layout, layout) == 0) return 0;
    if (rate <= 0 || layout->nb_channels <= 0 || format < 0) return AVERROR(EINVAL);
    AVChannelLayout out;
    av_channel_layout_default(&out, v->out_channels);
    swr_free(&v->swr);
    int r = swr_alloc_set_opts2(&v->swr, &out, AV_SAMPLE_FMT_FLT, v->out_rate, layout, format, rate, 0, NULL);
    if (r >= 0) r = swr_init(v->swr);
    if (r >= 0) {
        av_channel_layout_uninit(&v->swr_layout);
        r = av_channel_layout_copy(&v->swr_layout, layout);
    }
    if (r < 0) {
        swr_free(&v->swr);
        return r;
    }
    v->swr_rate = rate;
    v->swr_format = format;
    return 0;
}

static int rgba_size(int w, int h, size_t *out) {
    if (w <= 0 || h <= 0 || w > INT_MAX / 4) return AVERROR_INVALIDDATA;
    size_t sw = (size_t)w;
    size_t sh = (size_t)h;
    if (sh > SIZE_MAX / 4 || sw > (SIZE_MAX / 4) / sh) return AVERROR(ENOMEM);
    *out = sw * sh * 4;
    return 0;
}

void vm_close(MediaStream *v);

MediaStream *vm_open(void *user, vm_read_fn read, vm_seek_fn seek, int out_rate, int out_channels, int audio_stream, int strict, char *err, int err_len) {
    if (out_rate <= 0 || out_channels <= 0) { set_err(err, err_len, "output format", AVERROR(EINVAL)); return NULL; }
    MediaStream *v = av_mallocz(sizeof *v);
    av_log_set_level(AV_LOG_ERROR);
    if (!v) { set_err(err, err_len, "alloc", AVERROR(ENOMEM)); return NULL; }
    v->user = user; v->read = read; v->seek = seek;
    v->vi = v->ai = -1;
    v->sws_format = AV_PIX_FMT_NONE;
    v->out_rate = out_rate;
    v->out_channels = out_channels;
    v->strict = strict;
    v->next_vpts = v->next_apts = 0.0;
    int code = 0;
    const int buf_size = 1 << 16;
    uint8_t *buf = av_malloc(buf_size);
    v->io = buf ? avio_alloc_context(buf, buf_size, 0, v, io_read, NULL, io_seek) : NULL;
    if (!v->io) { av_free(buf); set_err(err, err_len, "avio_alloc_context", AVERROR(ENOMEM)); vm_close(v); return NULL; }
    v->fmt = avformat_alloc_context();
    if (!v->fmt) { set_err(err, err_len, "avformat_alloc_context", AVERROR(ENOMEM)); vm_close(v); return NULL; }
    v->fmt->pb = v->io;
    if ((code = avformat_open_input(&v->fmt, NULL, NULL, NULL)) < 0) { v->fmt = NULL; set_err(err, err_len, "open", code); vm_close(v); return NULL; }
    if ((code = avformat_find_stream_info(v->fmt, NULL)) < 0) { set_err(err, err_len, "find_stream_info", code); vm_close(v); return NULL; }
    for (unsigned i = 0; i < v->fmt->nb_streams; i++)
        if (v->fmt->streams[i]->codecpar->codec_type == AVMEDIA_TYPE_AUDIO) v->has_audio = 1;
    v->vi = av_find_best_stream(v->fmt, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
    if (v->vi < 0) v->vi = -1;
    if (audio_stream >= 0 && (unsigned)audio_stream < v->fmt->nb_streams &&
        v->fmt->streams[audio_stream]->codecpar->codec_type == AVMEDIA_TYPE_AUDIO) {
        v->ai = audio_stream;
    } else {
        v->ai = av_find_best_stream(v->fmt, AVMEDIA_TYPE_AUDIO, -1, v->vi, NULL, 0);
    }
    if (v->ai < 0) {
        if (v->has_audio) set_err(v->audio_err, sizeof v->audio_err, "audio stream", v->ai);
        v->ai = -1;
    }
    if (v->vi < 0 && !v->has_audio) { set_err(err, err_len, "no video or audio stream", 0); vm_close(v); return NULL; }
    if (v->vi >= 0 && !(v->vdec = open_decoder(v->fmt->streams[v->vi], &code))) { set_err(err, err_len, "video decoder", code); vm_close(v); return NULL; }
    if (v->ai >= 0 && !(v->adec = open_decoder(v->fmt->streams[v->ai], &code))) set_err(v->audio_err, sizeof v->audio_err, "audio decoder", code);
    /* Some codecs finalize their output format in the first decoded frame.
       take_audio initializes/reconfigures the resampler from that frame. */
    if (v->audio_err[0] && (strict || v->vi < 0)) { set_err(err, err_len, v->audio_err, 0); vm_close(v); return NULL; }
    if (!v->adec) v->ai = -1;
    for (unsigned i = 0; i < v->fmt->nb_streams; i++)
        if ((int)i != v->vi && (int)i != v->ai) v->fmt->streams[i]->discard = AVDISCARD_ALL;
    if (v->vdec) {
        size_t bytes = 0;
        int sr = rgba_size(v->vdec->width, v->vdec->height, &bytes);
        if (sr < 0) { set_err(err, err_len, "video size", sr); vm_close(v); return NULL; }
        v->width = v->vdec->width;
        v->height = v->vdec->height;
        v->rgba = av_malloc(bytes);
    }
    v->pkt = av_packet_alloc();
    v->frame = av_frame_alloc();
    if (!v->pkt || !v->frame || (v->vdec && !v->rgba)) { set_err(err, err_len, "alloc", AVERROR(ENOMEM)); vm_close(v); return NULL; }
    return v;
}

void vm_info(MediaStream *v, int *w, int *h, double *fps, double *duration, int *has_audio) {
    *w = v->width;
    *h = v->height;
    *fps = 0.0;
    if (v->vdec) {
        AVRational r = v->fmt->streams[v->vi]->avg_frame_rate;
        if (r.num > 0 && r.den > 0) *fps = av_q2d(r);
    }
    int known = v->fmt->duration > 0 && v->fmt->duration_estimation_method != AVFMT_DURATION_FROM_BITRATE;
    *duration = known ? (double)v->fmt->duration / AV_TIME_BASE : 0.0;
    *has_audio = v->has_audio;
}

/* 导出容器、所有流（视频/音频/字幕/数据/附件）、章节与 AVDictionary 元数据 JSON。调用方需用 vm_free_buf 释放。 */
int vm_probe_meta(MediaStream *v, char **out_json, int *out_len) {
    if (!v || !v->fmt || !out_json || !out_len) return AVERROR(EINVAL);
    *out_json = NULL;
    *out_len = 0;
    JsonBuf b = {0};
    AVFormatContext *fmt = v->fmt;
    jb_raw(&b, "{");
    jb_raw(&b, "\"container\":");
    jb_str(&b, fmt->iformat && fmt->iformat->long_name ? fmt->iformat->long_name : (fmt->iformat && fmt->iformat->name ? fmt->iformat->name : ""));
    jb_printf(&b, ",\"bitrate\":%lld", fmt->bit_rate > 0 ? (long long)fmt->bit_rate : 0LL);
    double start_sec = fmt->start_time != AV_NOPTS_VALUE ? (double)fmt->start_time / AV_TIME_BASE : 0.0;
    jb_printf(&b, ",\"start_sec\":%.6f", isfinite(start_sec) ? start_sec : 0.0);

    const char *vcodec = "", *vprof = "", *pix = "", *cspace = "", *cprim = "", *ctrans = "", *crange = "", *forder = "";
    int sar_n = 0, sar_d = 0;
    double r_fps = 0.0;
    long long nb_frames = 0;
    if (v->vi >= 0) {
        AVStream *vs = fmt->streams[v->vi];
        AVCodecParameters *cp = vs->codecpar;
        const AVCodecDescriptor *desc = avcodec_descriptor_get(cp->codec_id);
        if (desc && desc->name) vcodec = desc->name;
        const char *pn = avcodec_profile_name(cp->codec_id, cp->profile);
        if (pn) vprof = pn;
        const char *pf = av_get_pix_fmt_name((enum AVPixelFormat)cp->format);
        if (pf) pix = pf;
        const char *cs = av_color_space_name(cp->color_space);
        if (cs) cspace = cs;
        const char *pr = av_color_primaries_name(cp->color_primaries);
        if (pr) cprim = pr;
        const char *tr = av_color_transfer_name(cp->color_trc);
        if (tr) ctrans = tr;
        const char *cr = av_color_range_name(cp->color_range);
        if (cr) crange = cr;
        forder = field_order_name(cp->field_order);
        AVRational sar = av_guess_sample_aspect_ratio(fmt, vs, NULL);
        if (sar.num > 0 && sar.den > 0) { sar_n = sar.num; sar_d = sar.den; }
        if (vs->r_frame_rate.num > 0 && vs->r_frame_rate.den > 0) r_fps = av_q2d(vs->r_frame_rate);
        if (vs->nb_frames > 0) nb_frames = (long long)vs->nb_frames;
    }
    jb_raw(&b, ",\"video_codec\":"); jb_str(&b, vcodec);
    jb_raw(&b, ",\"video_profile\":"); jb_str(&b, vprof);
    jb_raw(&b, ",\"pix_fmt\":"); jb_str(&b, pix);
    jb_raw(&b, ",\"color_space\":"); jb_str(&b, cspace);
    jb_raw(&b, ",\"color_primaries\":"); jb_str(&b, cprim);
    jb_raw(&b, ",\"color_transfer\":"); jb_str(&b, ctrans);
    jb_raw(&b, ",\"color_range\":"); jb_str(&b, crange);
    jb_raw(&b, ",\"field_order\":"); jb_str(&b, forder);
    jb_printf(&b, ",\"sar_num\":%d,\"sar_den\":%d,\"r_fps\":%.6f,\"nb_frames\":%lld", sar_n, sar_d, isfinite(r_fps) ? r_fps : 0.0, nb_frames);

    const char *acodec = "", *asfmt = "";
    char alayout[128] = {0};
    int arate = 0, ach = 0;
    long long abitrate = 0;
    int aidx = v->ai;
    if (aidx < 0) {
        for (unsigned i = 0; i < fmt->nb_streams; i++) {
            if (fmt->streams[i]->codecpar->codec_type == AVMEDIA_TYPE_AUDIO) { aidx = (int)i; break; }
        }
    }
    if (aidx >= 0) {
        AVCodecParameters *cp = fmt->streams[aidx]->codecpar;
        const AVCodecDescriptor *desc = avcodec_descriptor_get(cp->codec_id);
        if (desc && desc->name) acodec = desc->name;
        arate = cp->sample_rate;
        ach = cp->ch_layout.nb_channels;
        av_channel_layout_describe(&cp->ch_layout, alayout, sizeof alayout);
        const char *sf = av_get_sample_fmt_name((enum AVSampleFormat)cp->format);
        if (sf) asfmt = sf;
        if (cp->bit_rate > 0) abitrate = (long long)cp->bit_rate;
    }
    jb_raw(&b, ",\"audio_codec\":"); jb_str(&b, acodec);
    jb_printf(&b, ",\"audio_rate\":%d,\"audio_channels\":%d", arate > 0 ? arate : 0, ach > 0 ? ach : 0);
    jb_raw(&b, ",\"audio_layout\":"); jb_str(&b, alayout);
    jb_raw(&b, ",\"audio_sample_fmt\":"); jb_str(&b, asfmt);
    jb_printf(&b, ",\"audio_bitrate\":%lld", abitrate);

    jb_raw(&b, ",\"streams\":[");
    for (unsigned i = 0; i < fmt->nb_streams; i++) {
        AVStream *st = fmt->streams[i];
        AVCodecParameters *cp = st->codecpar;
        const AVCodecDescriptor *desc = avcodec_descriptor_get(cp->codec_id);
        const char *cn = (desc && desc->name) ? desc->name : "";
        const char *pn = avcodec_profile_name(cp->codec_id, cp->profile);
        char detail[256] = {0};
        if (cp->codec_type == AVMEDIA_TYPE_VIDEO) {
            const char *pf = av_get_pix_fmt_name((enum AVPixelFormat)cp->format);
            double sfps = (st->avg_frame_rate.num > 0 && st->avg_frame_rate.den > 0) ? av_q2d(st->avg_frame_rate) : 0.0;
            snprintf(detail, sizeof detail, "%dx%d%s%s%s%.2f fps", cp->width, cp->height, pf ? " " : "", pf ? pf : "", sfps > 0 ? " " : "", sfps > 0 ? sfps : 0.0);
            if (sfps <= 0.0) snprintf(detail, sizeof detail, "%dx%d%s%s", cp->width, cp->height, pf ? " " : "", pf ? pf : "");
        } else if (cp->codec_type == AVMEDIA_TYPE_AUDIO) {
            char lay[64] = {0};
            av_channel_layout_describe(&cp->ch_layout, lay, sizeof lay);
            snprintf(detail, sizeof detail, "%d Hz %d ch%s%s", cp->sample_rate, cp->ch_layout.nb_channels, lay[0] ? " (" : "", lay[0] ? lay : "");
            if (lay[0]) strncat(detail, ")", sizeof detail - strlen(detail) - 1);
        } else if (cp->codec_type == AVMEDIA_TYPE_ATTACHMENT) {
            const AVDictionaryEntry *fn = av_dict_get(st->metadata, "filename", NULL, 0);
            const AVDictionaryEntry *mt = av_dict_get(st->metadata, "mimetype", NULL, 0);
            snprintf(detail, sizeof detail, "%s%s%s", fn && fn->value ? fn->value : "", (fn && mt) ? " / " : "", mt && mt->value ? mt->value : "");
        }
        const AVDictionaryEntry *lang = av_dict_get(st->metadata, "language", NULL, 0);
        const AVDictionaryEntry *title = av_dict_get(st->metadata, "title", NULL, 0);
        if (i > 0) jb_raw(&b, ",");
        jb_printf(&b, "{\"index\":%u,\"kind\":", i);
        jb_str(&b, media_type_name(cp->codec_type));
        jb_raw(&b, ",\"codec\":"); jb_str(&b, cn);
        jb_raw(&b, ",\"profile\":"); jb_str(&b, pn ? pn : "");
        jb_raw(&b, ",\"detail\":"); jb_str(&b, detail);
        jb_raw(&b, ",\"language\":"); jb_str(&b, lang && lang->value ? lang->value : "");
        jb_raw(&b, ",\"title\":"); jb_str(&b, title && title->value ? title->value : "");
        jb_printf(&b, ",\"bitrate\":%lld}", cp->bit_rate > 0 ? (long long)cp->bit_rate : 0LL);
    }
    jb_raw(&b, "]");

    jb_raw(&b, ",\"chapters\":[");
    for (unsigned i = 0; i < fmt->nb_chapters; i++) {
        AVChapter *ch = fmt->chapters[i];
        double tb = av_q2d(ch->time_base);
        double s0 = ch->start * tb;
        double s1 = ch->end * tb;
        const AVDictionaryEntry *t = av_dict_get(ch->metadata, "title", NULL, 0);
        if (i > 0) jb_raw(&b, ",");
        jb_raw(&b, "{\"title\":");
        jb_str(&b, t && t->value ? t->value : "");
        jb_printf(&b, ",\"start_sec\":%.6f,\"end_sec\":%.6f}", isfinite(s0) ? s0 : 0.0, isfinite(s1) ? s1 : 0.0);
    }
    jb_raw(&b, "]");

    jb_raw(&b, ",\"tags\":[");
    int first_tag = 1;
    append_dict_tags(&b, fmt->metadata, "", &first_tag);
    for (unsigned i = 0; i < fmt->nb_streams; i++) {
        char pfx[32];
        snprintf(pfx, sizeof pfx, "stream#%u", i);
        append_dict_tags(&b, fmt->streams[i]->metadata, pfx, &first_tag);
    }
    jb_raw(&b, "]}");

    if (b.oom || !b.data) {
        av_free(b.data);
        return AVERROR(ENOMEM);
    }
    *out_json = b.data;
    *out_len = (int)b.len;
    return 0;
}

void vm_free_buf(void *p) {
    av_free(p);
}

/* --- 内存音频解码（MS-ADPCM / IMA-ADPCM WAV、MP3、AAC、WMA、AC3、Opus 等通用解码 + 元数据） --- */

typedef struct MemReader {
    const uint8_t *data;
    int len;
    int pos;
} MemReader;

static int mem_read(void *opaque, uint8_t *buf, int size) {
    MemReader *m = opaque;
    int rem = m->len - m->pos;
    if (rem <= 0) return AVERROR_EOF;
    int take = size < rem ? size : rem;
    memcpy(buf, m->data + m->pos, (size_t)take);
    m->pos += take;
    return take;
}

static int64_t mem_seek(void *opaque, int64_t offset, int whence) {
    MemReader *m = opaque;
    int w = whence & ~AVSEEK_FORCE;
    if (w == AVSEEK_SIZE) return (int64_t)m->len;
    int64_t next = w == SEEK_SET ? offset : w == SEEK_CUR ? (int64_t)m->pos + offset : w == SEEK_END ? (int64_t)m->len + offset : -1;
    if (next < 0 || next > (int64_t)m->len) return AVERROR(EINVAL);
    m->pos = (int)next;
    return next;
}

int vm_decode_audio_mem(
    const uint8_t *data, int len, uint64_t hca_key, uint32_t hca_subkey,
    int *out_rate, int *out_channels, float **out_pcm, int *out_frames,
    char **out_meta_json, int *out_meta_len, char *err, int err_len
) {
    if (!data || len <= 0 || !out_rate || !out_channels || !out_pcm || !out_frames) {
        set_err(err, err_len, "invalid audio buffer", AVERROR(EINVAL));
        return AVERROR(EINVAL);
    }
    *out_rate = 0; *out_channels = 0; *out_pcm = NULL; *out_frames = 0;
    if (out_meta_json) *out_meta_json = NULL;
    if (out_meta_len) *out_meta_len = 0;
    (void)hca_key; (void)hca_subkey; /* ABI compatibility; HCA is decoded in Rust. */
    av_log_set_level(AV_LOG_ERROR);

    MemReader mr = { data, len, 0 };
    const int buf_size = 1 << 15;
    uint8_t *iobuf = av_malloc(buf_size);
    AVIOContext *io = iobuf ? avio_alloc_context(iobuf, buf_size, 0, &mr, mem_read, NULL, mem_seek) : NULL;
    if (!io) { av_free(iobuf); set_err(err, err_len, "avio_alloc_context", AVERROR(ENOMEM)); return AVERROR(ENOMEM); }
    AVFormatContext *fmt = avformat_alloc_context();
    if (!fmt) { av_freep(&io->buffer); avio_context_free(&io); set_err(err, err_len, "avformat_alloc_context", AVERROR(ENOMEM)); return AVERROR(ENOMEM); }
    fmt->pb = io;

    int code = 0;
    AVCodecContext *dec = NULL;
    SwrContext *swr = NULL;
    AVPacket *pkt = NULL;
    AVFrame *frame = NULL;
    float *pcm = NULL;
    size_t pcm_frames = 0, pcm_cap = 0;
    JsonBuf meta = {0};

    code = avformat_open_input(&fmt, NULL, NULL, NULL);
    if (code < 0) { fmt = NULL; set_err(err, err_len, "open audio", code); goto fail; }
    if ((code = avformat_find_stream_info(fmt, NULL)) < 0) { set_err(err, err_len, "find audio stream", code); goto fail; }
    int ai = av_find_best_stream(fmt, AVMEDIA_TYPE_AUDIO, -1, -1, NULL, 0);
    if (ai < 0) { code = ai; set_err(err, err_len, "no audio stream", code); goto fail; }
    AVStream *st = fmt->streams[ai];
    dec = open_decoder(st, &code);
    if (!dec) { set_err(err, err_len, "audio decoder", code); goto fail; }

    int rate = dec->sample_rate > 0 ? dec->sample_rate : st->codecpar->sample_rate;
    int ch = dec->ch_layout.nb_channels > 0 ? dec->ch_layout.nb_channels : st->codecpar->ch_layout.nb_channels;
    if (rate <= 0 || ch <= 0) { code = AVERROR_INVALIDDATA; set_err(err, err_len, "invalid audio rate/channels", code); goto fail; }

    /* 导出编码与元数据 JSON */
    if (out_meta_json && out_meta_len) {
        const AVCodecDescriptor *desc = avcodec_descriptor_get(st->codecpar->codec_id);
        const char *pn = avcodec_profile_name(st->codecpar->codec_id, st->codecpar->profile);
        const char *sf = av_get_sample_fmt_name((enum AVSampleFormat)dec->sample_fmt);
        char lay[128] = {0};
        av_channel_layout_describe(&dec->ch_layout, lay, sizeof lay);
        long long br = st->codecpar->bit_rate > 0 ? (long long)st->codecpar->bit_rate : (fmt->bit_rate > 0 ? (long long)fmt->bit_rate : 0LL);
        jb_raw(&meta, "{\"container\":");
        jb_str(&meta, fmt->iformat && fmt->iformat->long_name ? fmt->iformat->long_name : (fmt->iformat && fmt->iformat->name ? fmt->iformat->name : ""));
        jb_raw(&meta, ",\"codec\":"); jb_str(&meta, desc && desc->name ? desc->name : "");
        jb_raw(&meta, ",\"profile\":"); jb_str(&meta, pn ? pn : "");
        jb_raw(&meta, ",\"sample_fmt\":"); jb_str(&meta, sf ? sf : "");
        jb_raw(&meta, ",\"layout\":"); jb_str(&meta, lay);
        jb_printf(&meta, ",\"bitrate\":%lld,\"tags\":[", br);
        int first = 1;
        append_dict_tags(&meta, fmt->metadata, "", &first);
        append_dict_tags(&meta, st->metadata, "", &first);
        jb_raw(&meta, "]}");
    }

    AVChannelLayout out_lay;
    av_channel_layout_default(&out_lay, ch);
    if ((code = swr_alloc_set_opts2(&swr, &out_lay, AV_SAMPLE_FMT_FLT, rate, &dec->ch_layout, dec->sample_fmt, rate, 0, NULL)) < 0 ||
        (code = swr_init(swr)) < 0) {
        set_err(err, err_len, "audio resampler", code);
        goto fail;
    }

    pkt = av_packet_alloc();
    frame = av_frame_alloc();
    if (!pkt || !frame) { code = AVERROR(ENOMEM); set_err(err, err_len, "alloc", code); goto fail; }

    int eof_sent = 0;
    int saw_invalid = 0;
    for (;;) {
        if (!eof_sent) {
            int r = av_read_frame(fmt, pkt);
            if (r == AVERROR_EOF) {
                avcodec_send_packet(dec, NULL);
                eof_sent = 1;
            } else if (r < 0) {
                code = r; set_err(err, err_len, "read audio packet", code); goto fail;
            } else {
                if (pkt->stream_index == ai) {
                    int sr = avcodec_send_packet(dec, pkt);
                    if (sr == AVERROR_INVALIDDATA) {
                        saw_invalid = 1;
                    } else if (sr < 0 && sr != AVERROR(EAGAIN)) {
                        av_packet_unref(pkt);
                        code = sr; set_err(err, err_len, "decode audio packet", code); goto fail;
                    }
                }
                av_packet_unref(pkt);
            }
        }
        for (;;) {
            int r = avcodec_receive_frame(dec, frame);
            if (r == AVERROR(EAGAIN)) break;
            if (r == AVERROR_EOF) goto done_decode;
            if (r < 0) {
                if (r == AVERROR_INVALIDDATA) { saw_invalid = 1; continue; }
                code = r; set_err(err, err_len, "receive audio frame", code); goto fail;
            }
            int want = swr_get_out_samples(swr, frame->nb_samples);
            if (want > 0) {
                if (pcm_frames + (size_t)want > pcm_cap) {
                    size_t ncap = pcm_cap ? pcm_cap * 2 : 65536;
                    while (ncap < pcm_frames + (size_t)want) ncap *= 2;
                    if (ncap > SIZE_MAX / sizeof(float) / (size_t)ch) { code = AVERROR(ENOMEM); set_err(err, err_len, "audio too large", code); goto fail; }
                    float *np = av_realloc(pcm, ncap * (size_t)ch * sizeof(float));
                    if (!np) { code = AVERROR(ENOMEM); set_err(err, err_len, "alloc pcm", code); goto fail; }
                    pcm = np; pcm_cap = ncap;
                }
                uint8_t *dst[1] = { (uint8_t *)(pcm + pcm_frames * (size_t)ch) };
                int got = swr_convert(swr, dst, want, (const uint8_t *const *)frame->extended_data, frame->nb_samples);
                if (got > 0) pcm_frames += (size_t)got;
            }
            av_frame_unref(frame);
        }
        if (eof_sent) break;
    }

done_decode:
    /* flush swr */
    {
        int want = swr_get_out_samples(swr, 0);
        if (want > 0) {
            if (pcm_frames + (size_t)want > pcm_cap) {
                size_t ncap = pcm_frames + (size_t)want;
                float *np = av_realloc(pcm, ncap * (size_t)ch * sizeof(float));
                if (np) { pcm = np; pcm_cap = ncap; }
            }
            if (pcm && pcm_frames + (size_t)want <= pcm_cap) {
                uint8_t *dst[1] = { (uint8_t *)(pcm + pcm_frames * (size_t)ch) };
                int got = swr_convert(swr, dst, want, NULL, 0);
                if (got > 0) pcm_frames += (size_t)got;
            }
        }
    }
    if (pcm_frames == 0 && saw_invalid) {
        code = AVERROR_INVALIDDATA;
        set_err(err, err_len, "no valid audio frames decoded", code);
        goto fail;
    }
    if (pcm_frames > (size_t)INT_MAX) { code = AVERROR(ENOMEM); set_err(err, err_len, "audio frame count overflow", code); goto fail; }
    *out_rate = rate;
    *out_channels = ch;
    *out_pcm = pcm;
    *out_frames = (int)pcm_frames;
    if (out_meta_json && out_meta_len && !meta.oom && meta.data) {
        *out_meta_json = meta.data;
        *out_meta_len = (int)meta.len;
        meta.data = NULL;
    }
    code = 0;
    goto cleanup;

fail:
    av_free(pcm);
    av_free(meta.data);
cleanup:
    av_packet_free(&pkt);
    av_frame_free(&frame);
    swr_free(&swr);
    avcodec_free_context(&dec);
    if (fmt) avformat_close_input(&fmt);
    if (io) {
        av_freep(&io->buffer);
        avio_context_free(&io);
    }
    return code;
}

const char *vm_audio_error(MediaStream *v) {
    return v->audio_err;
}

int64_t vm_bad(MediaStream *v) {
    return v->bad;
}

static int damaged(MediaStream *v, int code) {
    if (v->strict) return code;
    v->bad++;
    return 0;
}

static double frame_seconds(MediaStream *v, int stream, AVFrame *f) {
    int64_t ts = f->best_effort_timestamp;
    if (ts == AV_NOPTS_VALUE) ts = f->pts;
    if (ts == AV_NOPTS_VALUE) return NAN;
    AVStream *st = v->fmt->streams[stream];
    double t = ts * av_q2d(st->time_base);
    if (v->fmt->start_time != AV_NOPTS_VALUE) t -= (double)v->fmt->start_time / AV_TIME_BASE;
    return t;
}

static int take_video(MediaStream *v, double *pts) {
    AVFrame *f = v->frame;
    size_t bytes = 0;
    int sr = rgba_size(f->width, f->height, &bytes);
    if (sr < 0) { av_frame_unref(f); return sr; }
    if (!v->sws || f->width != v->width || f->height != v->height || f->format != v->sws_format) {
        sws_freeContext(v->sws);
        v->sws = NULL;
        v->sws_format = AV_PIX_FMT_NONE;
        if (f->width != v->width || f->height != v->height) {
            uint8_t *p = av_realloc(v->rgba, bytes);
            if (!p) { av_frame_unref(f); return AVERROR(ENOMEM); }
            v->rgba = p;
            v->width = f->width;
            v->height = f->height;
        }
        v->sws = sws_getContext(f->width, f->height, f->format, f->width, f->height, AV_PIX_FMT_RGBA, SWS_BILINEAR, NULL, NULL, NULL);
        if (!v->sws) { av_frame_unref(f); return AVERROR(EINVAL); }
        v->sws_format = f->format;
    }
    uint8_t *dst[4] = {v->rgba};
    int stride[4] = {v->width * 4};
    int rows = sws_scale(v->sws, (const uint8_t *const *)f->data, f->linesize, 0, f->height, dst, stride);
    if (rows != f->height) { av_frame_unref(f); return rows < 0 ? rows : AVERROR_EXTERNAL; }
    double t = frame_seconds(v, v->vi, f);
    if (isnan(t)) t = v->next_vpts;
    AVStream *st = v->fmt->streams[v->vi];
    AVRational r = st->avg_frame_rate;
    double step = f->duration > 0 ? f->duration * av_q2d(st->time_base) : (r.num > 0 && r.den > 0) ? av_q2d(av_inv_q(r)) : NAN;
    v->next_vpts = t + step;
    *pts = t;
    av_frame_unref(f);
    return 1;
}

static int reserve_pcm(MediaStream *v, int want) {
    if (want <= 0 || want <= v->pcm_cap) return 0;
    size_t ch = (size_t)v->out_channels;
    if ((size_t)want > SIZE_MAX / sizeof(float) / ch) return AVERROR(ENOMEM);
    float *p = av_realloc(v->pcm, (size_t)want * ch * sizeof(float));
    if (!p) return AVERROR(ENOMEM);
    v->pcm = p;
    v->pcm_cap = want;
    return 0;
}

static int take_audio(MediaStream *v, double *pts) {
    AVFrame *f = v->frame;
    int r = set_swr(v, &f->ch_layout, f->format, f->sample_rate);
    if (r < 0) { av_frame_unref(f); return r; }
    int want = swr_get_out_samples(v->swr, f->nb_samples);
    if (want < 0) { av_frame_unref(f); return want; }
    if ((r = reserve_pcm(v, want)) < 0) { av_frame_unref(f); return r; }
    uint8_t *out[1] = {(uint8_t *)v->pcm};
    int n = swr_convert(v->swr, out, v->pcm_cap, (const uint8_t *const *)f->extended_data, f->nb_samples);
    if (n < 0) { av_frame_unref(f); return n; }
    v->pcm_frames = n;
    double t = frame_seconds(v, v->ai, f);
    if (isnan(t)) t = v->next_apts;
    *pts = t;
    v->next_apts = t + (double)n / v->out_rate;
    av_frame_unref(f);
    return 2;
}

static int flush_audio(MediaStream *v, double *pts) {
    v->swr_flushed = 1;
    if (!v->swr) return 0;
    int want = swr_get_out_samples(v->swr, 0);
    if (want <= 0) return want;
    int r = reserve_pcm(v, want);
    if (r < 0) return r;
    uint8_t *out[1] = {(uint8_t *)v->pcm};
    int n = swr_convert(v->swr, out, v->pcm_cap, NULL, 0);
    if (n <= 0) return n;
    v->pcm_frames = n;
    *pts = v->next_apts;
    v->next_apts += (double)n / v->out_rate;
    return 2;
}

static int *settling(MediaStream *v, AVCodecContext *dec) {
    return dec == v->vdec ? &v->settle_v : &v->settle_a;
}

static int receive(MediaStream *v, AVCodecContext *dec, int *code) {
    *code = 0;
    int *settle = settling(v, dec);
    for (;;) {
        int r = avcodec_receive_frame(dec, v->frame);
        if (r == AVERROR(EAGAIN)) return 0;
        if (r == AVERROR_EOF) return -1;
        if (r < 0) {
            if (r != AVERROR_INVALIDDATA || (!*settle && damaged(v, r) < 0)) {
                *code = r;
                return -1;
            }
            if (v->draining) continue;
            return 0;
        }
        if ((v->frame->flags & AV_FRAME_FLAG_CORRUPT) || v->frame->decode_error_flags) {
            if (*settle) {
                av_frame_unref(v->frame);
                continue;
            }
            if ((*code = damaged(v, AVERROR_INVALIDDATA)) < 0) {
                av_frame_unref(v->frame);
                return -1;
            }
        }
        *settle = 0;
        return 1;
    }
}

int vm_next(MediaStream *v, double *pts) {
    for (;;) {
        int code = 0, video = -1, audio = -1;
        if (v->vdec) {
            video = receive(v, v->vdec, &code);
            if (code < 0) return code;
            if (video > 0) return take_video(v, pts);
        }
        if (v->adec) {
            audio = receive(v, v->adec, &code);
            if (code < 0) return code;
            if (audio > 0) return take_audio(v, pts);
        }
        if (v->draining) {
            if (video == 0 || audio == 0) continue;
            if (v->adec && !v->swr_flushed) {
                int r = flush_audio(v, pts);
                if (r != 0) return r;
            }
            return 0;
        }
        int r = av_read_frame(v->fmt, v->pkt);
        if (r == AVERROR_EOF) {
            if (v->io->error < 0 && v->io->error != AVERROR_EOF) return v->io->error;
            v->draining = 1;
            if (v->vdec && (r = avcodec_send_packet(v->vdec, NULL)) < 0 && r != AVERROR_EOF) return r;
            if (v->adec && (r = avcodec_send_packet(v->adec, NULL)) < 0 && r != AVERROR_EOF) return r;
            continue;
        }
        if (r < 0) return r;
        AVCodecContext *dec = v->pkt->stream_index == v->vi ? v->vdec : v->pkt->stream_index == v->ai ? v->adec : NULL;
        /* Theora's zero-byte data packets repeat the previous picture. They
           are not an end-of-stream flush packet (which is sent only below
           av_read_frame EOF). FFmpeg's send API rejects empty non-null packets.
           Keep the previous picture until the next container timestamp. */
        if (dec && dec->codec_id == AV_CODEC_ID_THEORA && v->pkt->size == 0 && v->pkt->side_data_elems == 0) {
            av_packet_unref(v->pkt);
            continue;
        }
        if (dec == v->vdec && v->wait_key) {
            if (!(v->pkt->flags & AV_PKT_FLAG_KEY)) dec = NULL;
            else v->wait_key = 0;
        }
        r = 0;
        if (dec) {
            int settle = *settling(v, dec);
            int counted = 0;
            if ((v->pkt->flags & AV_PKT_FLAG_CORRUPT) && !settle) {
                r = damaged(v, AVERROR_INVALIDDATA);
                counted = 1;
            }
            if (r >= 0) {
                /* WMA Pro can emit frames without a timestamp after a seek.
                   Seed the fallback clock from the first submitted packet. */
                double *next_pts = dec == v->adec ? &v->next_apts : &v->next_vpts;
                if (isnan(*next_pts)) {
                    int64_t ts = v->pkt->pts != AV_NOPTS_VALUE ? v->pkt->pts : v->pkt->dts;
                    if (ts != AV_NOPTS_VALUE) {
                        *next_pts = ts * av_q2d(v->fmt->streams[v->pkt->stream_index]->time_base);
                        if (v->fmt->start_time != AV_NOPTS_VALUE)
                            *next_pts -= (double)v->fmt->start_time / AV_TIME_BASE;
                    }
                }
                r = avcodec_send_packet(dec, v->pkt);
            }
            if (r == AVERROR_INVALIDDATA) r = (settle || counted) ? 0 : damaged(v, r);
        }
        av_packet_unref(v->pkt);
        if (r < 0) return r;
    }
}

const uint8_t *vm_video_rgba(MediaStream *v, int *w, int *h) {
    *w = v->width;
    *h = v->height;
    return v->rgba;
}

const float *vm_audio(MediaStream *v, int *frames) {
    *frames = v->pcm_frames;
    return v->pcm;
}

static int after_seek(MediaStream *v) {
    if (v->vdec) avcodec_flush_buffers(v->vdec);
    if (v->adec) avcodec_flush_buffers(v->adec);
    v->draining = v->swr_flushed = 0;
    v->next_vpts = v->next_apts = NAN;
    v->wait_key = v->vdec != NULL;
    v->settle_v = v->vdec != NULL;
    v->settle_a = v->adec != NULL;
    return v->swr ? swr_init(v->swr) : 0;
}

int vm_seek_bytes(MediaStream *v, int64_t pos) {
    int r = av_seek_frame(v->fmt, -1, pos, AVSEEK_FLAG_BYTE);
    if (r < 0) {
        int64_t at = avio_seek(v->fmt->pb, pos, SEEK_SET);
        if (at < 0) return (int)at;
        if ((r = avformat_flush(v->fmt)) < 0) return r;
    }
    return after_seek(v);
}

int vm_seek(MediaStream *v, double seconds) {
    int64_t ts = (int64_t)(seconds * AV_TIME_BASE);
    if (v->fmt->start_time != AV_NOPTS_VALUE) ts += v->fmt->start_time;
    int r = avformat_seek_file(v->fmt, -1, INT64_MIN, ts, ts, AVSEEK_FLAG_BACKWARD);
    if (r < 0) r = avformat_seek_file(v->fmt, -1, ts, ts, INT64_MAX, 0);
    if (r < 0) return r;
    return after_seek(v);
}

void vm_close(MediaStream *v) {
    if (!v) return;
    sws_freeContext(v->sws);
    swr_free(&v->swr);
    av_channel_layout_uninit(&v->swr_layout);
    avcodec_free_context(&v->vdec);
    avcodec_free_context(&v->adec);
    av_packet_free(&v->pkt);
    av_frame_free(&v->frame);
    if (v->fmt) avformat_close_input(&v->fmt);
    if (v->io) {
        av_freep(&v->io->buffer);
        avio_context_free(&v->io);
    }
    av_free(v->rgba);
    av_free(v->pcm);
    av_free(v);
}

/* ============================================================================
 * 纯 LGPL 音视频转码与封装（音频：FLAC / MP3 / M4A / OGG / WAV；视频：MP4 / MKV）
 * ============================================================================ */

typedef struct InIo {
    void *user;
    vm_read_fn read;
    vm_seek_fn seek;
} InIo;

typedef struct OutIo {
    void *user;
    vm_write_fn write;
    vm_seek_fn seek;
} OutIo;

static int in_io_read(void *opaque, uint8_t *buf, int size) {
    InIo *io = opaque;
    int n = io->read(io->user, buf, size);
    if (n < 0) return AVERROR(EIO);
    return n == 0 ? AVERROR_EOF : n;
}

static int64_t in_io_seek(void *opaque, int64_t offset, int whence) {
    InIo *io = opaque;
    int64_t r = io->seek(io->user, offset, whence & ~AVSEEK_FORCE);
    return r < 0 ? AVERROR(EIO) : r;
}

static int out_io_write(void *opaque, const uint8_t *buf, int size) {
    OutIo *io = opaque;
    int n = io->write(io->user, buf, size);
    return n < 0 ? AVERROR(EIO) : n;
}

static int64_t out_io_seek(void *opaque, int64_t offset, int whence) {
    OutIo *io = opaque;
    int64_t r = io->seek(io->user, offset, whence & ~AVSEEK_FORCE);
    return r < 0 ? AVERROR(EIO) : r;
}

static int drain_encoder_packets(AVCodecContext *enc, AVFormatContext *ofmt, AVStream *ost, AVPacket *pkt, char *err, int err_len) {
    for (;;) {
        int r = avcodec_receive_packet(enc, pkt);
        if (r == AVERROR(EAGAIN) || r == AVERROR_EOF) return 0;
        if (r < 0) {
            set_err(err, err_len, "encode packet", r);
            return r;
        }
        av_packet_rescale_ts(pkt, enc->time_base, ost->time_base);
        pkt->stream_index = ost->index;
        r = av_interleaved_write_frame(ofmt, pkt);
        av_packet_unref(pkt);
        if (r < 0) {
            set_err(err, err_len, "write packet", r);
            return r;
        }
    }
}

static int pick_nearest_rate(int rate, const int *allowed, int count, int fallback) {
    if (rate <= 0) return fallback;
    int best = allowed[0];
    int best_diff = abs(rate - best);
    for (int i = 1; i < count; i++) {
        int d = abs(rate - allowed[i]);
        if (d < best_diff) {
            best = allowed[i];
            best_diff = d;
        }
    }
    return best;
}

static int pick_aac_rate(int rate) {
    static const int RATES[] = {96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000};
    return pick_nearest_rate(rate, RATES, (int)(sizeof RATES / sizeof RATES[0]), 48000);
}

static int pick_mp3_rate(int rate) {
    if (rate == 44100 || rate == 48000 || rate == 32000) return rate;
    if (rate > 0 && rate < 44100) return 44100;
    return 48000;
}

static const char *audio_muxer_name(const char *fmt) {
    if (!fmt) return NULL;
    if (strcmp(fmt, "flac") == 0) return "flac";
    if (strcmp(fmt, "mp3") == 0) return "mp3";
    if (strcmp(fmt, "m4a") == 0) return "ipod";
    if (strcmp(fmt, "ogg") == 0) return "ogg";
    if (strcmp(fmt, "wav") == 0) return "wav";
    return NULL;
}

static int open_audio_encoder_for(const char *fmt, int in_rate, int in_ch, int global_header, AVCodecContext **out_enc, char *err, int err_len) {
    *out_enc = NULL;
    if (in_rate <= 0 || in_ch <= 0) {
        set_err(err, err_len, "invalid source audio sample rate or channel count", AVERROR(EINVAL));
        return AVERROR(EINVAL);
    }
    const AVCodec *codec = NULL;
    enum AVSampleFormat sfmt = AV_SAMPLE_FMT_FLTP;
    int out_rate = in_rate;
    int out_ch = in_ch;
    int64_t bitrate = 0;
    int bits_raw = 0;
    int experimental = 0;

    if (strcmp(fmt, "flac") == 0) {
        codec = avcodec_find_encoder_by_name("flac");
        sfmt = AV_SAMPLE_FMT_S32;
        bits_raw = 24;
        if (out_ch > 8) {
            set_err(err, err_len, "FLAC encoder supports at most 8 channels", AVERROR(EINVAL));
            return AVERROR(EINVAL);
        }
        if (out_rate < 8000 || out_rate > 192000) {
            set_err(err, err_len, "FLAC sample rate must be 8000..192000 Hz", AVERROR(EINVAL));
            return AVERROR(EINVAL);
        }
    } else if (strcmp(fmt, "mp3") == 0) {
        codec = avcodec_find_encoder_by_name("mp3_mf");
        sfmt = AV_SAMPLE_FMT_S16;
        if (out_ch > 2) {
            set_err(err, err_len, "MP3 encoder supports at most 2 channels", AVERROR(EINVAL));
            return AVERROR(EINVAL);
        }
        out_rate = pick_mp3_rate(out_rate);
        bitrate = out_ch == 1 ? 128000 : 192000;
    } else if (strcmp(fmt, "m4a") == 0 || strcmp(fmt, "aac") == 0) {
        codec = avcodec_find_encoder_by_name("aac");
        sfmt = AV_SAMPLE_FMT_FLTP;
        if (out_ch > 6) {
            set_err(err, err_len, "AAC encoder supports at most 6 channels", AVERROR(EINVAL));
            return AVERROR(EINVAL);
        }
        out_rate = pick_aac_rate(out_rate);
        bitrate = out_ch == 1 ? 128000 : 192000;
    } else if (strcmp(fmt, "ogg") == 0) {
        codec = avcodec_find_encoder_by_name("opus");
        sfmt = AV_SAMPLE_FMT_FLTP;
        if (out_ch > 2) {
            set_err(err, err_len, "Opus encoder supports at most 2 channels", AVERROR(EINVAL));
            return AVERROR(EINVAL);
        }
        out_rate = 48000;
        bitrate = out_ch == 1 ? 96000 : 128000;
        experimental = 1;
    } else if (strcmp(fmt, "wav") == 0) {
        codec = avcodec_find_encoder(AV_CODEC_ID_PCM_F32LE);
        sfmt = AV_SAMPLE_FMT_FLT;
        if (out_ch > 8) {
            set_err(err, err_len, "WAV encoder supports at most 8 channels", AVERROR(EINVAL));
            return AVERROR(EINVAL);
        }
    } else {
        set_err(err, err_len, "unsupported audio format", AVERROR(EINVAL));
        return AVERROR(EINVAL);
    }

    if (!codec) {
        set_err(err, err_len, "audio encoder not found", AVERROR_ENCODER_NOT_FOUND);
        return AVERROR_ENCODER_NOT_FOUND;
    }
    AVCodecContext *enc = avcodec_alloc_context3(codec);
    if (!enc) {
        set_err(err, err_len, "alloc audio encoder", AVERROR(ENOMEM));
        return AVERROR(ENOMEM);
    }
    enc->sample_fmt = sfmt;
    enc->sample_rate = out_rate;
    av_channel_layout_default(&enc->ch_layout, out_ch);
    enc->time_base = (AVRational){1, out_rate};
    if (bitrate > 0) enc->bit_rate = bitrate;
    if (bits_raw > 0) enc->bits_per_raw_sample = bits_raw;
    if (experimental) enc->strict_std_compliance = FF_COMPLIANCE_EXPERIMENTAL;
    if (global_header) enc->flags |= AV_CODEC_FLAG_GLOBAL_HEADER;

    int code = avcodec_open2(enc, codec, NULL);
    if (code < 0) {
        avcodec_free_context(&enc);
        set_err(err, err_len, "open audio encoder", code);
        return code;
    }
    *out_enc = enc;
    return 0;
}

typedef struct AudioPipe {
    SwrContext *swr;
    AVAudioFifo *fifo;
    AVFrame *enc_frame;
    int frame_size;
    int64_t next_pts;
    int swr_rate;
    int swr_fmt;
    AVChannelLayout swr_layout;
} AudioPipe;

static void ap_free(AudioPipe *ap) {
    if (!ap) return;
    swr_free(&ap->swr);
    av_channel_layout_uninit(&ap->swr_layout);
    if (ap->fifo) {
        av_audio_fifo_free(ap->fifo);
        ap->fifo = NULL;
    }
    av_frame_free(&ap->enc_frame);
}

static int ap_init(AudioPipe *ap, AVCodecContext *aenc, char *err, int err_len) {
    memset(ap, 0, sizeof *ap);
    ap->swr_fmt = AV_SAMPLE_FMT_NONE;
    ap->frame_size = aenc->frame_size > 0 ? aenc->frame_size : 1024;
    ap->fifo = av_audio_fifo_alloc(aenc->sample_fmt, aenc->ch_layout.nb_channels, ap->frame_size * 2);
    if (!ap->fifo) {
        set_err(err, err_len, "alloc audio fifo", AVERROR(ENOMEM));
        return AVERROR(ENOMEM);
    }
    ap->enc_frame = av_frame_alloc();
    if (!ap->enc_frame) {
        set_err(err, err_len, "alloc audio frame", AVERROR(ENOMEM));
        return AVERROR(ENOMEM);
    }
    ap->enc_frame->nb_samples = ap->frame_size;
    ap->enc_frame->format = aenc->sample_fmt;
    ap->enc_frame->sample_rate = aenc->sample_rate;
    int r = av_channel_layout_copy(&ap->enc_frame->ch_layout, &aenc->ch_layout);
    if (r >= 0) r = av_frame_get_buffer(ap->enc_frame, 0);
    if (r < 0) {
        set_err(err, err_len, "alloc audio frame buffer", r);
        return r;
    }
    return 0;
}

static int ap_ensure_swr(AudioPipe *ap, AVCodecContext *aenc, const AVChannelLayout *in_layout, enum AVSampleFormat in_fmt, int in_rate, char *err, int err_len) {
    if (ap->swr && ap->swr_rate == in_rate && ap->swr_fmt == (int)in_fmt && av_channel_layout_compare(&ap->swr_layout, in_layout) == 0) {
        return 0;
    }
    swr_free(&ap->swr);
    int r = swr_alloc_set_opts2(&ap->swr, &aenc->ch_layout, aenc->sample_fmt, aenc->sample_rate, in_layout, in_fmt, in_rate, 0, NULL);
    if (r >= 0) r = swr_init(ap->swr);
    if (r >= 0) {
        av_channel_layout_uninit(&ap->swr_layout);
        r = av_channel_layout_copy(&ap->swr_layout, in_layout);
    }
    if (r < 0) {
        swr_free(&ap->swr);
        set_err(err, err_len, "init audio resampler", r);
        return r;
    }
    ap->swr_rate = in_rate;
    ap->swr_fmt = (int)in_fmt;
    return 0;
}

static int ap_drain_full_frames(AudioPipe *ap, AVCodecContext *aenc, AVFormatContext *ofmt, AVStream *ast, AVPacket *pkt, char *err, int err_len) {
    while (av_audio_fifo_size(ap->fifo) >= ap->frame_size) {
        int r = av_frame_make_writable(ap->enc_frame);
        if (r < 0) { set_err(err, err_len, "audio frame writable", r); return r; }
        int got = av_audio_fifo_read(ap->fifo, (void **)ap->enc_frame->data, ap->frame_size);
        if (got < ap->frame_size) { set_err(err, err_len, "read audio fifo", got < 0 ? got : AVERROR_EXTERNAL); return got < 0 ? got : AVERROR_EXTERNAL; }
        ap->enc_frame->nb_samples = ap->frame_size;
        ap->enc_frame->pts = ap->next_pts;
        ap->next_pts += ap->frame_size;
        r = avcodec_send_frame(aenc, ap->enc_frame);
        if (r < 0) { set_err(err, err_len, "send audio frame", r); return r; }
        r = drain_encoder_packets(aenc, ofmt, ast, pkt, err, err_len);
        if (r < 0) return r;
    }
    return 0;
}

static int ap_push_data(
    AudioPipe *ap, AVCodecContext *aenc, AVFormatContext *ofmt, AVStream *ast, AVPacket *pkt,
    const uint8_t *const *src_data, int nb_samples, char *err, int err_len
) {
    int out_cap = swr_get_out_samples(ap->swr, nb_samples);
    if (out_cap <= 0) return 0;
    uint8_t **tmp = NULL;
    int tmp_ls = 0;
    int r = av_samples_alloc_array_and_samples(&tmp, &tmp_ls, aenc->ch_layout.nb_channels, out_cap, aenc->sample_fmt, 0);
    if (r < 0) { set_err(err, err_len, "alloc resample buffer", r); return r; }
    int got = swr_convert(ap->swr, tmp, out_cap, src_data, nb_samples);
    if (got < 0) {
        av_freep(&tmp[0]); av_freep(&tmp);
        set_err(err, err_len, "resample audio", got);
        return got;
    }
    if (got > 0) {
        int wr = av_audio_fifo_write(ap->fifo, (void **)tmp, got);
        if (wr < got) {
            av_freep(&tmp[0]); av_freep(&tmp);
            set_err(err, err_len, "write audio fifo", wr < 0 ? wr : AVERROR(ENOMEM));
            return wr < 0 ? wr : AVERROR(ENOMEM);
        }
    }
    av_freep(&tmp[0]);
    av_freep(&tmp);
    return ap_drain_full_frames(ap, aenc, ofmt, ast, pkt, err, err_len);
}

static int ap_flush(AudioPipe *ap, AVCodecContext *aenc, AVFormatContext *ofmt, AVStream *ast, AVPacket *pkt, char *err, int err_len) {
    int r = 0;
    if (ap->swr) {
        r = ap_push_data(ap, aenc, ofmt, ast, pkt, NULL, 0, err, err_len);
        if (r < 0) return r;
    }
    int rem = av_audio_fifo_size(ap->fifo);
    if (rem > 0) {
        r = av_frame_make_writable(ap->enc_frame);
        if (r < 0) { set_err(err, err_len, "audio frame writable", r); return r; }
        int got = av_audio_fifo_read(ap->fifo, (void **)ap->enc_frame->data, rem);
        if (got < rem) { set_err(err, err_len, "read tail audio fifo", got < 0 ? got : AVERROR_EXTERNAL); return got < 0 ? got : AVERROR_EXTERNAL; }
        int can_small = (aenc->codec->capabilities & (AV_CODEC_CAP_SMALL_LAST_FRAME | AV_CODEC_CAP_VARIABLE_FRAME_SIZE)) != 0;
        if (!can_small && rem < ap->frame_size) {
            av_samples_set_silence(ap->enc_frame->data, rem, ap->frame_size - rem, aenc->ch_layout.nb_channels, aenc->sample_fmt);
            ap->enc_frame->nb_samples = ap->frame_size;
        } else {
            ap->enc_frame->nb_samples = rem;
        }
        ap->enc_frame->pts = ap->next_pts;
        ap->next_pts += ap->enc_frame->nb_samples;
        r = avcodec_send_frame(aenc, ap->enc_frame);
        if (r < 0) { set_err(err, err_len, "send final audio frame", r); return r; }
        r = drain_encoder_packets(aenc, ofmt, ast, pkt, err, err_len);
        if (r < 0) return r;
    }
    r = avcodec_send_frame(aenc, NULL);
    if (r < 0 && r != AVERROR_EOF) { set_err(err, err_len, "flush audio encoder", r); return r; }
    return drain_encoder_packets(aenc, ofmt, ast, pkt, err, err_len);
}

int vm_encode_audio(
    const float *pcm, int frames, int sample_rate, int channels, const char *format,
    void *out_user, vm_write_fn out_write, vm_seek_fn out_seek,
    void *prog_user, vm_progress_fn progress,
    char *err, int err_len
) {
    if (frames < 0 || sample_rate <= 0 || channels <= 0 || !format || !out_write || !out_seek || (frames > 0 && !pcm)) {
        set_err(err, err_len, "invalid encode_audio arguments", AVERROR(EINVAL));
        return AVERROR(EINVAL);
    }
    av_log_set_level(AV_LOG_ERROR);
    const char *mux_name = audio_muxer_name(format);
    if (!mux_name) {
        set_err(err, err_len, "unsupported audio format", AVERROR(EINVAL));
        return AVERROR(EINVAL);
    }

    int code = 0;
    OutIo out_wrap = { out_user, out_write, out_seek };
    AVIOContext *out_io = NULL;
    AVFormatContext *ofmt = NULL;
    AVCodecContext *aenc = NULL;
    AVPacket *pkt = NULL;
    AudioPipe ap;
    memset(&ap, 0, sizeof ap);
    ap.swr_fmt = AV_SAMPLE_FMT_NONE;
    int header_written = 0;

    const int buf_size = 1 << 16;
    uint8_t *iobuf = av_malloc(buf_size);
    out_io = iobuf ? avio_alloc_context(iobuf, buf_size, 1, &out_wrap, NULL, out_io_write, out_io_seek) : NULL;
    if (!out_io) { av_free(iobuf); code = AVERROR(ENOMEM); set_err(err, err_len, "alloc output io", code); goto cleanup; }

    code = avformat_alloc_output_context2(&ofmt, NULL, mux_name, NULL);
    if (code < 0 || !ofmt) { set_err(err, err_len, "alloc output format", code); goto cleanup; }
    ofmt->pb = out_io;
    ofmt->flags |= AVFMT_FLAG_CUSTOM_IO;

    int global_hdr = (ofmt->oformat->flags & AVFMT_GLOBALHEADER) != 0;
    code = open_audio_encoder_for(format, sample_rate, channels, global_hdr, &aenc, err, err_len);
    if (code < 0) goto cleanup;

    AVStream *ast = avformat_new_stream(ofmt, NULL);
    if (!ast) { code = AVERROR(ENOMEM); set_err(err, err_len, "new audio stream", code); goto cleanup; }
    code = avcodec_parameters_from_context(ast->codecpar, aenc);
    if (code < 0) { set_err(err, err_len, "copy audio params", code); goto cleanup; }
    ast->time_base = aenc->time_base;

    code = avformat_write_header(ofmt, NULL);
    if (code < 0) { set_err(err, err_len, "write audio header", code); goto cleanup; }
    header_written = 1;

    code = ap_init(&ap, aenc, err, err_len);
    if (code < 0) goto cleanup;
    AVChannelLayout in_lay;
    av_channel_layout_default(&in_lay, channels);
    code = ap_ensure_swr(&ap, aenc, &in_lay, AV_SAMPLE_FMT_FLT, sample_rate, err, err_len);
    av_channel_layout_uninit(&in_lay);
    if (code < 0) goto cleanup;

    pkt = av_packet_alloc();
    if (!pkt) { code = AVERROR(ENOMEM); set_err(err, err_len, "alloc packet", code); goto cleanup; }

    double total_sec = (double)frames / (double)sample_rate;
    int pos = 0;
    const int chunk = 4096;
    while (pos < frames) {
        if (progress && progress(prog_user, (double)pos / (double)sample_rate, total_sec) != 0) {
            code = AVERROR_EXIT;
            set_err(err, err_len, "cancelled", 0);
            goto cleanup;
        }
        int n = frames - pos < chunk ? frames - pos : chunk;
        const uint8_t *src[1] = { (const uint8_t *)(pcm + (size_t)pos * (size_t)channels) };
        code = ap_push_data(&ap, aenc, ofmt, ast, pkt, src, n, err, err_len);
        if (code < 0) goto cleanup;
        pos += n;
    }

    code = ap_flush(&ap, aenc, ofmt, ast, pkt, err, err_len);
    if (code < 0) goto cleanup;

    if (progress) progress(prog_user, total_sec, total_sec);
    code = av_write_trailer(ofmt);
    if (code < 0) { set_err(err, err_len, "write audio trailer", code); goto cleanup; }
    avio_flush(out_io);
    code = 0;

cleanup:
    (void)header_written;
    ap_free(&ap);
    av_packet_free(&pkt);
    avcodec_free_context(&aenc);
    if (ofmt) avformat_free_context(ofmt);
    if (out_io) {
        av_freep(&out_io->buffer);
        avio_context_free(&out_io);
    }
    return code;
}

static int open_video_encoder_for(
    int width, int height, AVRational fps, AVRational enc_tb, int global_header,
    AVCodecContext **out_enc, char *err, int err_len
) {
    *out_enc = NULL;
    double fps_d = av_q2d(fps);
    if (!isfinite(fps_d) || fps_d <= 0.0) {
        set_err(err, err_len, "invalid source video frame rate", AVERROR(EINVAL));
        return AVERROR(EINVAL);
    }
    const AVCodec *codec = avcodec_find_encoder_by_name("h264_mf");
    if (!codec) {
        set_err(err, err_len, "h264_mf encoder not found", AVERROR_ENCODER_NOT_FOUND);
        return AVERROR_ENCODER_NOT_FOUND;
    }
    static const enum AVPixelFormat PIX_FMTS[] = { AV_PIX_FMT_NV12, AV_PIX_FMT_YUV420P };
    int64_t br = (int64_t)((double)width * (double)height * fps_d * 0.14);
    if (br < 1500000) br = 1500000;
    if (br > 12000000) br = 12000000;
    int gop = (int)llround(fps_d * 2.0);
    if (gop < 24) gop = 24;
    if (gop > 120) gop = 120;

    int last_code = AVERROR_ENCODER_NOT_FOUND;
    for (size_t i = 0; i < sizeof PIX_FMTS / sizeof PIX_FMTS[0]; i++) {
        AVCodecContext *enc = avcodec_alloc_context3(codec);
        if (!enc) { last_code = AVERROR(ENOMEM); continue; }
        enc->width = width;
        enc->height = height;
        enc->pix_fmt = PIX_FMTS[i];
        enc->time_base = enc_tb;
        enc->framerate = fps;
        enc->bit_rate = br;
        enc->gop_size = gop;
        enc->max_b_frames = 0;
        enc->profile = AV_PROFILE_H264_MAIN;
        if (global_header) enc->flags |= AV_CODEC_FLAG_GLOBAL_HEADER;
        int r = avcodec_open2(enc, codec, NULL);
        if (r >= 0) {
            *out_enc = enc;
            return 0;
        }
        last_code = r;
        avcodec_free_context(&enc);
    }
    set_err(err, err_len, "open h264_mf video encoder", last_code);
    return last_code;
}

static int feed_ext_audio_until(
    AudioPipe *ap, AVCodecContext *aenc, AVFormatContext *ofmt, AVStream *ast, AVPacket *opkt,
    const float *ext_pcm, int ext_frames, int ext_rate, int ext_channels, int ext_loop,
    int64_t *ext_fed, int64_t target_frames, char *err, int err_len
) {
    (void)ext_rate;
    const int chunk = 4096;
    while (*ext_fed < target_frames) {
        if (!ext_loop && *ext_fed >= ext_frames) break;
        int64_t want = target_frames - *ext_fed;
        int pos = (int)(*ext_fed % ext_frames);
        int avail = ext_frames - pos;
        int n = want < chunk ? (int)want : chunk;
        if (n > avail) n = avail;
        if (n <= 0) break;
        const uint8_t *src[1] = { (const uint8_t *)(ext_pcm + (size_t)pos * (size_t)ext_channels) };
        int r = ap_push_data(ap, aenc, ofmt, ast, opkt, src, n, err, err_len);
        if (r < 0) return r;
        *ext_fed += n;
    }
    return 0;
}

int vm_transcode_video(
    void *in_user, vm_read_fn in_read, vm_seek_fn in_seek,
    int audio_stream, double fps_hint,
    const float *ext_pcm, int ext_frames, int ext_rate, int ext_channels, int ext_loop,
    const char *format,
    void *out_user, vm_write_fn out_write, vm_seek_fn out_seek,
    void *prog_user, vm_progress_fn progress,
    char *err, int err_len
) {
    if (!in_read || !in_seek || !format || !out_write || !out_seek) {
        set_err(err, err_len, "invalid transcode_video arguments", AVERROR(EINVAL));
        return AVERROR(EINVAL);
    }
    const char *mux_name = NULL;
    if (strcmp(format, "mp4") == 0) mux_name = "mp4";
    else if (strcmp(format, "mkv") == 0) mux_name = "matroska";
    else {
        set_err(err, err_len, "unsupported video format", AVERROR(EINVAL));
        return AVERROR(EINVAL);
    }
    av_log_set_level(AV_LOG_ERROR);

    int code = 0;
    InIo in_wrap = { in_user, in_read, in_seek };
    OutIo out_wrap = { out_user, out_write, out_seek };
    AVIOContext *in_io = NULL, *out_io = NULL;
    AVFormatContext *ifmt = NULL, *ofmt = NULL;
    AVCodecContext *vdec = NULL, *adec = NULL, *venc = NULL, *aenc = NULL;
    struct SwsContext *sws = NULL;
    int sws_w = 0, sws_h = 0, sws_fmt = AV_PIX_FMT_NONE;
    AVPacket *ipkt = NULL, *opkt = NULL;
    AVFrame *dframe = NULL, *enc_vframe = NULL;
    AudioPipe ap;
    memset(&ap, 0, sizeof ap);
    ap.swr_fmt = AV_SAMPLE_FMT_NONE;

    const int buf_size = 1 << 16;
    uint8_t *in_buf = av_malloc(buf_size);
    in_io = in_buf ? avio_alloc_context(in_buf, buf_size, 0, &in_wrap, in_io_read, NULL, in_io_seek) : NULL;
    if (!in_io) { av_free(in_buf); code = AVERROR(ENOMEM); set_err(err, err_len, "alloc input io", code); goto cleanup; }
    ifmt = avformat_alloc_context();
    if (!ifmt) { code = AVERROR(ENOMEM); set_err(err, err_len, "alloc input format", code); goto cleanup; }
    ifmt->pb = in_io;
    if ((code = avformat_open_input(&ifmt, NULL, NULL, NULL)) < 0) { ifmt = NULL; set_err(err, err_len, "open video", code); goto cleanup; }
    if ((code = avformat_find_stream_info(ifmt, NULL)) < 0) { set_err(err, err_len, "find stream info", code); goto cleanup; }

    int vi = av_find_best_stream(ifmt, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
    if (vi < 0) { code = vi; set_err(err, err_len, "no video stream", code); goto cleanup; }
    AVStream *ist_v = ifmt->streams[vi];
    if (!(vdec = open_decoder(ist_v, &code))) { set_err(err, err_len, "video decoder", code); goto cleanup; }

    int use_ext_audio = (ext_pcm != NULL && ext_frames > 0 && ext_rate > 0 && ext_channels > 0);
    int ai = -1;
    if (!use_ext_audio && audio_stream != -2) {
        if (audio_stream >= 0 && (unsigned)audio_stream < ifmt->nb_streams &&
            ifmt->streams[audio_stream]->codecpar->codec_type == AVMEDIA_TYPE_AUDIO) {
            ai = audio_stream;
        } else {
            ai = av_find_best_stream(ifmt, AVMEDIA_TYPE_AUDIO, -1, vi, NULL, 0);
        }
        if (ai >= 0) {
            if (!(adec = open_decoder(ifmt->streams[ai], &code))) {
                set_err(err, err_len, "audio decoder", code);
                goto cleanup;
            }
        } else {
            ai = -1;
        }
    }
    for (unsigned i = 0; i < ifmt->nb_streams; i++) {
        if ((int)i != vi && (int)i != ai) ifmt->streams[i]->discard = AVDISCARD_ALL;
    }

    int enc_w = (vdec->width + 1) & ~1;
    int enc_h = (vdec->height + 1) & ~1;
    if (enc_w <= 0 || enc_h <= 0) { code = AVERROR_INVALIDDATA; set_err(err, err_len, "invalid video dimensions", code); goto cleanup; }

    AVRational fps = {30, 1};
    if (fps_hint > 0.5 && fps_hint <= 240.0) {
        fps = av_d2q(fps_hint, 100000);
    } else if (ist_v->avg_frame_rate.num > 0 && ist_v->avg_frame_rate.den > 0) {
        fps = ist_v->avg_frame_rate;
    } else if (ist_v->r_frame_rate.num > 0 && ist_v->r_frame_rate.den > 0) {
        fps = ist_v->r_frame_rate;
    }
    double fps_d = av_q2d(fps);
    if (!isfinite(fps_d) || fps_d < 1.0 || fps_d > 240.0) {
        fps = (AVRational){30, 1};
        fps_d = 30.0;
    }
    const AVRational enc_tb = {1, 10000};
    const int64_t frame_dur_tb = (int64_t)llround(10000.0 / fps_d) > 0 ? (int64_t)llround(10000.0 / fps_d) : 333;

    uint8_t *out_buf = av_malloc(buf_size);
    out_io = out_buf ? avio_alloc_context(out_buf, buf_size, 1, &out_wrap, NULL, out_io_write, out_io_seek) : NULL;
    if (!out_io) { av_free(out_buf); code = AVERROR(ENOMEM); set_err(err, err_len, "alloc output io", code); goto cleanup; }
    code = avformat_alloc_output_context2(&ofmt, NULL, mux_name, NULL);
    if (code < 0 || !ofmt) { set_err(err, err_len, "alloc output format", code); goto cleanup; }
    ofmt->pb = out_io;
    ofmt->flags |= AVFMT_FLAG_CUSTOM_IO;
    av_dict_copy(&ofmt->metadata, ifmt->metadata, 0);

    int global_hdr = (ofmt->oformat->flags & AVFMT_GLOBALHEADER) != 0;
    code = open_video_encoder_for(enc_w, enc_h, fps, enc_tb, global_hdr, &venc, err, err_len);
    if (code < 0) goto cleanup;

    AVStream *ost_v = avformat_new_stream(ofmt, NULL);
    if (!ost_v) { code = AVERROR(ENOMEM); set_err(err, err_len, "new video stream", code); goto cleanup; }
    code = avcodec_parameters_from_context(ost_v->codecpar, venc);
    if (code < 0) { set_err(err, err_len, "copy video params", code); goto cleanup; }
    ost_v->time_base = enc_tb;
    ost_v->avg_frame_rate = fps;
    if (ist_v->sample_aspect_ratio.num > 0 && ist_v->sample_aspect_ratio.den > 0) {
        ost_v->sample_aspect_ratio = ist_v->sample_aspect_ratio;
    }

    AVStream *ost_a = NULL;
    if (use_ext_audio || adec) {
        int src_rate = use_ext_audio ? ext_rate : (adec->sample_rate > 0 ? adec->sample_rate : ifmt->streams[ai]->codecpar->sample_rate);
        int src_ch = use_ext_audio ? ext_channels : (adec->ch_layout.nb_channels > 0 ? adec->ch_layout.nb_channels : ifmt->streams[ai]->codecpar->ch_layout.nb_channels);
        code = open_audio_encoder_for("aac", src_rate, src_ch, global_hdr, &aenc, err, err_len);
        if (code < 0) goto cleanup;
        ost_a = avformat_new_stream(ofmt, NULL);
        if (!ost_a) { code = AVERROR(ENOMEM); set_err(err, err_len, "new audio stream", code); goto cleanup; }
        code = avcodec_parameters_from_context(ost_a->codecpar, aenc);
        if (code < 0) { set_err(err, err_len, "copy audio params", code); goto cleanup; }
        ost_a->time_base = aenc->time_base;
        code = ap_init(&ap, aenc, err, err_len);
        if (code < 0) goto cleanup;
        if (use_ext_audio) {
            AVChannelLayout ext_lay;
            av_channel_layout_default(&ext_lay, ext_channels);
            code = ap_ensure_swr(&ap, aenc, &ext_lay, AV_SAMPLE_FMT_FLT, ext_rate, err, err_len);
            av_channel_layout_uninit(&ext_lay);
            if (code < 0) goto cleanup;
        }
    }

    code = avformat_write_header(ofmt, NULL);
    if (code < 0) { set_err(err, err_len, "write video header", code); goto cleanup; }

    ipkt = av_packet_alloc();
    opkt = av_packet_alloc();
    dframe = av_frame_alloc();
    enc_vframe = av_frame_alloc();
    if (!ipkt || !opkt || !dframe || !enc_vframe) { code = AVERROR(ENOMEM); set_err(err, err_len, "alloc transcode frames", code); goto cleanup; }
    enc_vframe->format = venc->pix_fmt;
    enc_vframe->width = enc_w;
    enc_vframe->height = enc_h;
    if ((code = av_frame_get_buffer(enc_vframe, 32)) < 0) { set_err(err, err_len, "alloc enc video frame", code); goto cleanup; }

    double total_sec = (ifmt->duration > 0 && ifmt->duration_estimation_method != AVFMT_DURATION_FROM_BITRATE)
        ? (double)ifmt->duration / AV_TIME_BASE : 0.0;
    int64_t v_frame_idx = 0;
    int64_t first_vts = AV_NOPTS_VALUE;
    int64_t last_vpts = AV_NOPTS_VALUE;
    int64_t ext_fed = 0;
    int eof = 0;

    for (;;) {
        if (!eof) {
            int r = av_read_frame(ifmt, ipkt);
            if (r == AVERROR_EOF) {
                eof = 1;
                avcodec_send_packet(vdec, NULL);
                if (adec) avcodec_send_packet(adec, NULL);
            } else if (r < 0) {
                code = r; set_err(err, err_len, "read packet", code); goto cleanup;
            } else {
                if (ipkt->stream_index == vi) {
                    int sr = avcodec_send_packet(vdec, ipkt);
                    if (sr < 0 && sr != AVERROR_INVALIDDATA && sr != AVERROR(EAGAIN)) {
                        av_packet_unref(ipkt);
                        code = sr; set_err(err, err_len, "decode video packet", code); goto cleanup;
                    }
                } else if (adec && ipkt->stream_index == ai) {
                    int sr = avcodec_send_packet(adec, ipkt);
                    if (sr < 0 && sr != AVERROR_INVALIDDATA && sr != AVERROR(EAGAIN)) {
                        av_packet_unref(ipkt);
                        code = sr; set_err(err, err_len, "decode audio packet", code); goto cleanup;
                    }
                }
                av_packet_unref(ipkt);
            }
        }

        /* 排空已解出的视频帧 */
        int v_eof = 0;
        for (;;) {
            int r = avcodec_receive_frame(vdec, dframe);
            if (r == AVERROR(EAGAIN)) break;
            if (r == AVERROR_EOF) { v_eof = 1; break; }
            if (r < 0) {
                if (r == AVERROR_INVALIDDATA) continue;
                code = r; set_err(err, err_len, "receive video frame", code); goto cleanup;
            }
            if (!sws || dframe->width != sws_w || dframe->height != sws_h || dframe->format != sws_fmt) {
                sws_freeContext(sws);
                sws = sws_getContext(dframe->width, dframe->height, dframe->format, enc_w, enc_h, venc->pix_fmt, SWS_BILINEAR, NULL, NULL, NULL);
                if (!sws) { av_frame_unref(dframe); code = AVERROR(EINVAL); set_err(err, err_len, "init scaler", code); goto cleanup; }
                sws_w = dframe->width; sws_h = dframe->height; sws_fmt = dframe->format;
            }
            if ((code = av_frame_make_writable(enc_vframe)) < 0) { av_frame_unref(dframe); set_err(err, err_len, "video frame writable", code); goto cleanup; }
            sws_scale(sws, (const uint8_t *const *)dframe->data, dframe->linesize, 0, dframe->height, enc_vframe->data, enc_vframe->linesize);

            int64_t pts = 0;
            if (fps_hint > 0.5) {
                pts = (int64_t)llround((double)v_frame_idx * 10000.0 / fps_d);
            } else {
                int64_t ts = dframe->best_effort_timestamp;
                if (ts == AV_NOPTS_VALUE) ts = dframe->pts;
                if (ts != AV_NOPTS_VALUE) {
                    if (first_vts == AV_NOPTS_VALUE) first_vts = ts;
                    pts = av_rescale_q(ts - first_vts, ist_v->time_base, enc_tb);
                    if (pts < 0) pts = 0;
                } else {
                    pts = last_vpts == AV_NOPTS_VALUE ? 0 : last_vpts + frame_dur_tb;
                }
            }
            if (last_vpts != AV_NOPTS_VALUE && pts <= last_vpts) pts = last_vpts + 1;
            last_vpts = pts;
            v_frame_idx++;
            enc_vframe->pts = pts;
            enc_vframe->pict_type = AV_PICTURE_TYPE_NONE;
            av_frame_unref(dframe);

            code = avcodec_send_frame(venc, enc_vframe);
            if (code < 0) { set_err(err, err_len, "send video frame", code); goto cleanup; }
            code = drain_encoder_packets(venc, ofmt, ost_v, opkt, err, err_len);
            if (code < 0) goto cleanup;

            double done_sec = (double)pts / 10000.0;
            if (use_ext_audio && aenc && ost_a) {
                int64_t target = (int64_t)llround((done_sec + 0.25) * (double)ext_rate);
                code = feed_ext_audio_until(&ap, aenc, ofmt, ost_a, opkt, ext_pcm, ext_frames, ext_rate, ext_channels, ext_loop, &ext_fed, target, err, err_len);
                if (code < 0) goto cleanup;
            }
            if (progress && (v_frame_idx % 8 == 0) && progress(prog_user, done_sec, total_sec) != 0) {
                code = AVERROR_EXIT; set_err(err, err_len, "cancelled", 0); goto cleanup;
            }
        }

        /* 排空已解出的容器音频帧 */
        int a_eof = (adec == NULL);
        if (adec && aenc && ost_a) {
            for (;;) {
                int r = avcodec_receive_frame(adec, dframe);
                if (r == AVERROR(EAGAIN)) break;
                if (r == AVERROR_EOF) { a_eof = 1; break; }
                if (r < 0) {
                    if (r == AVERROR_INVALIDDATA) continue;
                    code = r; set_err(err, err_len, "receive audio frame", code); goto cleanup;
                }
                code = ap_ensure_swr(&ap, aenc, &dframe->ch_layout, (enum AVSampleFormat)dframe->format, dframe->sample_rate, err, err_len);
                if (code >= 0) {
                    code = ap_push_data(&ap, aenc, ofmt, ost_a, opkt, (const uint8_t *const *)dframe->extended_data, dframe->nb_samples, err, err_len);
                }
                av_frame_unref(dframe);
                if (code < 0) goto cleanup;
            }
        }

        if (eof && v_eof && a_eof) break;
    }

    /* 刷出视频编码器残余帧 */
    code = avcodec_send_frame(venc, NULL);
    if (code < 0 && code != AVERROR_EOF) { set_err(err, err_len, "flush video encoder", code); goto cleanup; }
    code = drain_encoder_packets(venc, ofmt, ost_v, opkt, err, err_len);
    if (code < 0) goto cleanup;

    /* 补齐外挂配乐到视频总长并刷出音频编码器 */
    if (aenc && ost_a) {
        if (use_ext_audio) {
            double video_end_sec = last_vpts == AV_NOPTS_VALUE ? 0.0 : ((double)(last_vpts + frame_dur_tb) / 10000.0);
            int64_t target = (int64_t)llround(video_end_sec * (double)ext_rate);
            code = feed_ext_audio_until(&ap, aenc, ofmt, ost_a, opkt, ext_pcm, ext_frames, ext_rate, ext_channels, ext_loop, &ext_fed, target, err, err_len);
            if (code < 0) goto cleanup;
        }
        code = ap_flush(&ap, aenc, ofmt, ost_a, opkt, err, err_len);
        if (code < 0) goto cleanup;
    }

    if (progress) {
        double end_sec = last_vpts == AV_NOPTS_VALUE ? total_sec : (double)(last_vpts + frame_dur_tb) / 10000.0;
        progress(prog_user, end_sec, total_sec > 0.0 ? total_sec : end_sec);
    }
    code = av_write_trailer(ofmt);
    if (code < 0) { set_err(err, err_len, "write video trailer", code); goto cleanup; }
    avio_flush(out_io);
    code = 0;

cleanup:
    ap_free(&ap);
    sws_freeContext(sws);
    av_packet_free(&ipkt);
    av_packet_free(&opkt);
    av_frame_free(&dframe);
    av_frame_free(&enc_vframe);
    avcodec_free_context(&vdec);
    avcodec_free_context(&adec);
    avcodec_free_context(&venc);
    avcodec_free_context(&aenc);
    if (ifmt) avformat_close_input(&ifmt);
    if (in_io) {
        av_freep(&in_io->buffer);
        avio_context_free(&in_io);
    }
    if (ofmt) avformat_free_context(ofmt);
    if (out_io) {
        av_freep(&out_io->buffer);
        avio_context_free(&out_io);
    }
    return code;
}
