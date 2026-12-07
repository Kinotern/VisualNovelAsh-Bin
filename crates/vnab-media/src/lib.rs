//! vnab media: 通用音频解码、全格式二进制元数据检视、频谱、声音播放（cpal）、字体解析，
//! 以及通过 `lib/vnab_media.dll` 动态调用的 FFmpeg 影片与多格式音频解码。无 GUI 依赖。

#[macro_use]
extern crate vnab_core;

pub mod audio;
mod dll;
pub mod font;
pub mod inspect;
pub mod psd;
pub mod transcode;
pub mod video;
pub mod xmp;

/// 挂载到 [`vnab_core::media`] 的解码器与二进制元数据检视实现。
struct Decoders;

impl vnab_core::media::Provider for Decoders {
    fn decode_audio(&self, bytes: &[u8]) -> anyhow::Result<(vnab_core::browse::Audio, String)> {
        audio::decode_any(bytes)
    }

    fn decode_hca(&self, bytes: &[u8], key: u64, subkey: u16) -> anyhow::Result<(vnab_core::browse::Audio, String)> {
        let (audio, label, _) = dll::decode_audio_ffmpeg_key(bytes, key, subkey)?;
        Ok((audio, label))
    }

    fn decode_audio_inspect(&self, bytes: &[u8]) -> anyhow::Result<(vnab_core::browse::Audio, String, Option<vnab_core::inspect::InspectReport>)> {
        let (a, fmt, rep) = audio::decode_any_with_inspect(bytes)?;
        Ok((a, fmt, (!rep.is_empty()).then_some(rep)))
    }

    /// 影片的基本与完整探测情况（容器、全流、章节、标签）：音轨解不了也算有声音（`has_audio` 看容器）。
    fn probe_video(&self, source: &vnab_core::browse::MovieSource) -> anyhow::Result<vnab_core::media::VideoInfo> {
        let i = video::open_source(source).and_then(|s| video::Decoder::open_playback(s, 48_000, 2))?.info.clone();
        Ok(vnab_core::media::VideoInfo { width: i.width, height: i.height, fps: i.fps, seconds: i.seconds, has_audio: i.has_audio, detail: i.detail })
    }

    fn video_frame(&self, source: &vnab_core::browse::MovieSource, max_px: u32) -> anyhow::Result<vnab_core::browse::Frame> {
        video::decode_first_frame(source, max_px)
    }

    fn inspect_media(&self, name: &str, bytes: &[u8]) -> anyhow::Result<Option<vnab_core::inspect::InspectReport>> {
        Ok(inspect::inspect_bytes(name, bytes))
    }
}

vnab_core::inventory::submit! { vnab_core::media::Linked(&Decoders) }

/// 在仅通过 [`vnab_core::media`] 间接调用本 crate 的二进制中强制保留其注册符号。
pub fn link() {}
