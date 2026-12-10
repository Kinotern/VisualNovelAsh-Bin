/* Keyed CRI HCA playback via vgmstream's clHCA decoder (see third_party/clhca).
 * The existing FFmpeg HCA decoder produces audibly rough PCM for some NekoConne
 * tracks even with the right key. This entry point returns the same interleaved
 * f32 contract as vm_decode_audio_mem and is called only for keyed HCA input. */
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <libavutil/mem.h>
#include "clhca.h"

static int hca_fail(char *err, int err_len, const char *reason) {
    if (err && err_len > 0)
        snprintf(err, (size_t)err_len, "clHCA: %s", reason);
    return -1;
}

int vm_decode_hca_cl(
    const uint8_t *data, int len, uint64_t key, uint32_t subkey,
    int *out_rate, int *out_channels, float **out_pcm, int *out_frames,
    char **out_meta_json, int *out_meta_len, char *err, int err_len
) {
    if (!data || len < 8 || !out_rate || !out_channels || !out_pcm || !out_frames ||
        subkey > UINT16_MAX)
        return hca_fail(err, err_len, "invalid input");

    int header = clHCA_isOurFile(data, (unsigned int)len);
    if (header < 0 || header > 0x1000 || header > len)
        return hca_fail(err, err_len, "invalid HCA header");

    clHCA *decoder = clHCA_new();
    if (!decoder)
        return hca_fail(err, err_len, "cannot allocate decoder");

    uint8_t *block = NULL;
    float *scratch = NULL;
    float *pcm = NULL;
    int result = -1;
    clHCA_stInfo info = {0};

    if (clHCA_DecodeHeader(decoder, data, (unsigned int)header) < 0 ||
        clHCA_getInfo(decoder, &info) < 0) {
        hca_fail(err, err_len, "unsupported HCA header");
        goto done;
    }

    const uint64_t block_samples = (uint64_t)info.blockCount * info.samplesPerBlock;
    const uint64_t encoded_bytes = (uint64_t)info.blockCount * info.blockSize;
    const uint64_t padding = (uint64_t)info.encoderDelay + info.encoderPadding;
    if (!info.samplingRate || info.samplingRate > INT_MAX ||
        !info.channelCount || info.channelCount > 32 ||
        !info.blockSize || !info.blockCount || !info.samplesPerBlock ||
        info.samplesPerBlock > 8192 || padding >= block_samples ||
        block_samples - padding > INT_MAX ||
        info.sampleCount != block_samples - padding ||
        encoded_bytes > (uint64_t)len - (unsigned int)header) {
        hca_fail(err, err_len, "invalid HCA dimensions");
        goto done;
    }

    /* CRI derives a per-AWB cipher key from the game's decimal seed and the
     * little-endian 16-bit subkey at AFS2 offset 0x0e. Unsigned overflow is
     * intentional; clHCA consumes the resulting 64-bit key. */
    if (subkey)
        key *= ((uint64_t)subkey << 16) | ((uint16_t)~subkey + 2u);
    clHCA_SetKey(decoder, key);

    /* Test a few blocks before reserving the full PCM buffer. A wrong key
     * often keeps the CRC valid but leaves impossible decoded tail bits. */
    block = av_malloc(info.blockSize);
    if (!block) {
        hca_fail(err, err_len, "cannot allocate HCA block buffer");
        goto done;
    }
    unsigned int checks = info.blockCount < 8 ? info.blockCount : 8;
    for (unsigned int i = 0; i < checks; ++i) {
        memcpy(block, data + (size_t)header + (size_t)i * info.blockSize,
               info.blockSize);
        int score = clHCA_TestBlock(decoder, block, info.blockSize);
        if (score < 0) {
            hca_fail(err, err_len, "HCA key or block data is invalid");
            goto done;
        }
    }
    clHCA_DecodeReset(decoder);

    const size_t channels = (size_t)info.channelCount;
    const size_t samples = (size_t)info.sampleCount;
    if (channels > SIZE_MAX / sizeof(float) / samples ||
        channels > SIZE_MAX / sizeof(float) / info.samplesPerBlock) {
        hca_fail(err, err_len, "HCA output is too large");
        goto done;
    }
    scratch = av_malloc_array((size_t)info.samplesPerBlock * channels, sizeof(float));
    pcm = av_malloc_array(samples * channels, sizeof(float));
    if (!scratch || !pcm) {
        hca_fail(err, err_len, "cannot allocate HCA output");
        goto done;
    }

    size_t written = 0;
    uint64_t skip = info.encoderDelay;
    for (unsigned int i = 0; i < info.blockCount && written < samples; ++i) {
        const uint8_t *src = data + (size_t)header + (size_t)i * info.blockSize;
        memcpy(block, src, info.blockSize);
        if (clHCA_DecodeBlock(decoder, block, info.blockSize) < 0) {
            hca_fail(err, err_len, "invalid or undecodable HCA block");
            goto done;
        }
        clHCA_ReadSamples(decoder, scratch);
        size_t first = (size_t)(skip < info.samplesPerBlock ? skip : info.samplesPerBlock);
        skip -= first;
        size_t take = (size_t)info.samplesPerBlock - first;
        if (take > samples - written)
            take = samples - written;
        if (take) {
            memcpy(pcm + written * channels, scratch + first * channels,
                   take * channels * sizeof(float));
            written += take;
        }
    }
    if (written != samples) {
        hca_fail(err, err_len, "HCA stream ended before declared sample count");
        goto done;
    }

    *out_rate = (int)info.samplingRate;
    *out_channels = (int)info.channelCount;
    *out_frames = (int)written;
    *out_pcm = pcm;
    pcm = NULL;
    if (out_meta_json && out_meta_len) {
        static const char meta[] =
            "{\"container\":\"CRI HCA (clHCA)\",\"codec\":\"hca\","
            "\"profile\":\"\",\"sample_fmt\":\"flt\",\"layout\":\"\","
            "\"bitrate\":0,\"tags\":[]}";
        *out_meta_json = av_strdup(meta);
        if (*out_meta_json)
            *out_meta_len = (int)strlen(meta);
    }
    result = 0;

done:
    av_free(pcm);
    av_free(scratch);
    av_free(block);
    clHCA_delete(decoder);
    return result;
}
