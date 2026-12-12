#!/usr/bin/env bash
# vnab 自带的纯 LGPL FFmpeg：含影片/音频解码与通用格式转码编码（MP4/MKV + WAV/FLAC/MP3/M4A/OGG），
# MSVC 静态库，仅链接进 lib/vnab_media.dll（运行时无需外置 ffmpeg.exe，零 GPL 依赖）。
#
# 用法（在 MSVC x64 开发环境里的 MSYS2 bash 中运行）：
#   bash build.sh /path/to/ffmpeg-9.1 /path/to/temporary-build
# 输出：本目录下的 include\ 与 lib\（提交进仓库，平时编译 vnab 不需要再跑这个脚本）。
set -euo pipefail
export LC_ALL=C
# FFmpeg parses MSVC /showIncludes output to track generated codec tables.
export VSLANG=1033
HERE=$(cd "$(dirname "$0")" && pwd)
SRC=${1:?pass the FFmpeg 9.1 source directory}
BDIR=${2:?pass an absolute temporary build directory}
[[ "$SRC" = /* && "$BDIR" = /* && "$BDIR" != / && "$BDIR" != "$HERE" ]] || { echo "absolute source/build paths required" >&2; exit 2; }
[[ -f "$SRC/configure" ]] || { echo "missing FFmpeg configure in $SRC" >&2; exit 2; }
[[ -n "${VCToolsInstallDir:-}" ]] || { echo "run from an MSVC x64 developer environment" >&2; exit 2; }
export PATH="$(cygpath -u "$VCToolsInstallDir")bin/Hostx64/x64:$PATH"
STAGE=$BDIR/stage
[[ ! -e "$BDIR" ]] || { echo "build directory already exists: $BDIR" >&2; exit 2; }
mkdir -p "$BDIR/obj" && cd "$BDIR/obj"

# 解封装 / 封装 / 解码 / 编码 / 解析器 / 比特流滤镜（全量纯 LGPL）
DEMUX=mpegps,mpegvideo,ogg,asf,avi,mov,matroska,mp3,wav,flv,flac,aac,ac3,hca,ivf,usm
MUX=mp4,ipod,matroska,ogg,flac,wav,mp3
DEC=mpeg1video,mpeg2video,mpeg4,msmpeg4v1,msmpeg4v2,msmpeg4v3,wmv1,wmv2,wmv3,vc1,h264,hevc,vp8,vp9,theora,av1
DEC=$DEC,mp1,mp1float,mp2,mp2float,mp3,mp3float,aac,vorbis,opus,flac,wmav1,wmav2,wmapro,wmalossless,wmavoice,ac3,eac3,hca,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s32le,pcm_f32le,pcm_u8,adpcm_ms,adpcm_ima_wav
ENC=h264_mf,hevc_mf,mpeg4,aac,aac_mf,mp3_mf,flac,opus,vorbis,pcm_s16le,pcm_f32le
PARSE=mpegvideo,mpegaudio,mpeg4video,h264,hevc,vc1,vp8,vp9,aac,ac3,vorbis,opus,flac,av1
BSF=null,h264_mp4toannexb,aac_adtstoasc,extract_extradata

"$SRC/configure" \
    --toolchain=msvc --arch=x86_64 --target-os=win64 --prefix="$STAGE" \
    --enable-static --disable-shared --disable-programs --disable-doc --disable-debug \
    --disable-autodetect --disable-network --disable-everything \
    --disable-avdevice --disable-avfilter \
    --enable-swscale --enable-swresample --enable-d3d11va --enable-mediafoundation \
    --enable-demuxer=$DEMUX --enable-muxer=$MUX \
    --enable-decoder=$DEC --enable-encoder=$ENC \
    --enable-parser=$PARSE --enable-bsf=$BSF \
    --extra-cflags="-MD"
make -j"$(nproc)"
make install

rm -rf "$HERE/include" "$HERE/lib"
cp -r "$STAGE/include" "$HERE/include"
mkdir -p "$HERE/lib"
cp "$STAGE"/lib/*.lib "$HERE/lib/"
cp "$SRC/COPYING.LGPLv2.1" "$SRC/LICENSE.md" "$HERE/"
cat > "$HERE/VERSION.h" <<'EOF'
/* FFmpeg release bundled with vnab_media.dll. */
#ifndef VNAB_FFMPEG_VERSION_H
#define VNAB_FFMPEG_VERSION_H
#define FFMPEG_VERSION "9.1"
#endif
EOF
echo "done: $HERE"
