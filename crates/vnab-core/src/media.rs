//! 引擎侧可见的媒体解码接口：音频解码为采样、视频探测元信息，以及引擎无关的
//! WAV 编码与 OGG 容器流类型嗅探。
//!
//! 重型解码器（FFmpeg、OGG/WAV/ADPCM/MP3/AAC/WMA、完整二进制元数据检视）位于
//! `vnab-media` + `lib/vnab_media.dll`。引擎插件不直接链接 FFmpeg，而是经插件接口
//! 由宿主代为解码，确保进程内仅加载一份 FFmpeg。

use std::sync::OnceLock;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::browse::{Audio, MovieSource};
use crate::inspect::{InspectReport, MarkerKind, MetaSection, TimelineMarker};

/// 单条媒体流描述（视频 / 音频 / 字幕 / 数据 / 附件）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VideoStreamInfo {
    pub index: usize,
    /// 流类型：`"video"` | `"audio"` | `"subtitle"` | `"data"` | `"attachment"` | `"other"`。
    pub kind: String,
    pub codec: String,
    pub profile: String,
    /// 该流的关键参数摘要（如像素格式/色域/采样率/声道布局/文件名）。
    pub detail: String,
    pub language: String,
    pub title: String,
    pub bitrate: u64,
}

/// 视频章节（FFmpeg `AVChapter`）。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct VideoChapter {
    pub title: String,
    pub start_sec: f64,
    pub end_sec: f64,
}

/// FFmpeg / MPEG ES 探测出的完整容器、流、章节与元数据字典。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct VideoProbe {
    pub container: String,
    pub bitrate: u64,
    pub start_sec: f64,
    pub video_codec: String,
    pub video_profile: String,
    pub pix_fmt: String,
    pub color_space: String,
    pub color_primaries: String,
    pub color_transfer: String,
    pub color_range: String,
    pub field_order: String,
    pub sar_num: u32,
    pub sar_den: u32,
    pub r_fps: f64,
    pub nb_frames: u64,
    pub audio_codec: String,
    pub audio_rate: u32,
    pub audio_channels: u16,
    pub audio_layout: String,
    pub audio_sample_fmt: String,
    pub audio_bitrate: u64,
    pub streams: Vec<VideoStreamInfo>,
    pub chapters: Vec<VideoChapter>,
    pub tags: Vec<(String, String)>,
    /// 引擎或宿主解析后附加字段（C 端 FFmpeg JSON 不输出此项，因此反序列化时缺省为空）。
    #[serde(default)]
    pub extra: Vec<(String, String)>,
}

impl VideoProbe {
    /// 按 SAR 换算后的显示宽高（正方形像素或无 SAR 时原样返回）。
    #[must_use]
    pub fn display_size(&self, w: u32, h: u32) -> (u32, u32) {
        if self.sar_num > 0 && self.sar_den > 0 && self.sar_num != self.sar_den {
            let dw = ((u64::from(w) * u64::from(self.sar_num)) as f64 / f64::from(self.sar_den)).round().max(1.0) as u32;
            (dw, h)
        } else {
            (w, h)
        }
    }

    /// 转换为统一结构化检视报告，供类 Adobe 面板展示。
    #[must_use]
    pub fn to_inspect(&self, width: u32, height: u32, fps: f64, seconds: f64) -> InspectReport {
        let mut rep = InspectReport::default();
        let mut hdr = MetaSection::new("container", tr!("封装与容器", "Container"));
        if !self.container.is_empty() {
            hdr.push(tr!("封装格式", "Format"), &self.container);
        }
        if width > 0 && height > 0 {
            let (dw, dh) = self.display_size(width, height);
            let sar =
                if self.sar_num > 0 && self.sar_den > 0 { format!("（SAR {}:{}，显示 {dw}×{dh}）", self.sar_num, self.sar_den) } else { String::new() };
            hdr.push(tr!("画面尺寸", "Dimensions"), format!("{width}×{height}{sar}"));
        }
        if fps > 0.0 {
            let rf = if self.r_fps > 0.0 && (self.r_fps - fps).abs() > 0.05 { format!("（标称 {:.3} fps）", self.r_fps) } else { String::new() };
            hdr.push(tr!("帧率", "Frame rate"), format!("{fps:.3} fps{rf}"));
        }
        if seconds > 0.0 {
            hdr.push(tr!("时长", "Duration"), format!("{seconds:.3} s"));
        }
        if self.nb_frames > 0 {
            hdr.push(tr!("总帧数", "Frames"), self.nb_frames.to_string());
        }
        if self.bitrate > 0 {
            hdr.push(tr!("总码率", "Bitrate"), format!("{} kbps", self.bitrate / 1000));
        }
        if self.start_sec.abs() > 1e-4 {
            hdr.push(tr!("起始时间", "Start time"), format!("{:.3} s", self.start_sec));
        }
        rep.push_section(hdr);

        let mut vsec = MetaSection::new("video_stream", tr!("视频流参数", "Video stream"));
        if !self.video_codec.is_empty() {
            let v = if self.video_profile.is_empty() { self.video_codec.clone() } else { format!("{} ({})", self.video_codec, self.video_profile) };
            vsec.push(tr!("视频编码", "Video codec"), v);
        }
        if !self.pix_fmt.is_empty() {
            vsec.push(tr!("像素格式", "Pixel format"), &self.pix_fmt);
            rep.color_summary = Some(self.pix_fmt.clone());
        }
        let color_parts: Vec<&str> = [self.color_space.as_str(), self.color_primaries.as_str(), self.color_transfer.as_str(), self.color_range.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty() && *s != "unknown")
            .collect();
        if !color_parts.is_empty() {
            vsec.push(tr!("色彩空间", "Color space"), color_parts.join(" / "));
        }
        if !self.field_order.is_empty() && self.field_order != "unknown" {
            vsec.push(tr!("扫描方式", "Field order"), &self.field_order);
        }
        for (k, v) in &self.extra {
            vsec.push(k, v);
        }
        rep.push_section(vsec);

        let mut asec = MetaSection::new("audio_stream", tr!("音频流参数", "Audio stream"));
        if !self.audio_codec.is_empty() {
            asec.push(tr!("音频编码", "Audio codec"), &self.audio_codec);
        }
        if self.audio_rate > 0 {
            asec.push(tr!("原始采样率", "Sample rate"), format!("{} Hz", self.audio_rate));
        }
        if self.audio_channels > 0 {
            let lay = if self.audio_layout.is_empty() { String::new() } else { format!("（{}）", self.audio_layout) };
            asec.push(tr!("原始声道", "Channels"), format!("{}{lay}", self.audio_channels));
        }
        if !self.audio_sample_fmt.is_empty() {
            asec.push(tr!("采样格式", "Sample format"), &self.audio_sample_fmt);
        }
        if self.audio_bitrate > 0 {
            asec.push(tr!("音频码率", "Audio bitrate"), format!("{} kbps", self.audio_bitrate / 1000));
        }
        rep.push_section(asec);

        if !self.streams.is_empty() {
            let mut ssec = MetaSection::new("streams", tr!("全部轨道", "All streams"));
            for st in &self.streams {
                let mut parts = vec![st.kind.clone(), st.codec.clone()];
                if !st.profile.is_empty() {
                    parts.push(st.profile.clone());
                }
                if !st.detail.is_empty() {
                    parts.push(st.detail.clone());
                }
                if st.bitrate > 0 {
                    parts.push(format!("{} kbps", st.bitrate / 1000));
                }
                if !st.language.is_empty() {
                    parts.push(format!("lang={}", st.language));
                }
                if !st.title.is_empty() {
                    parts.push(st.title.clone());
                }
                ssec.push(format!("#{}", st.index), parts.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · "));
            }
            rep.push_section(ssec);
        }

        if !self.chapters.is_empty() {
            let mut csec = MetaSection::new("chapters", tr!("章节", "Chapters"));
            for (i, ch) in self.chapters.iter().enumerate() {
                let title = if ch.title.is_empty() { format!("Chapter {}", i + 1) } else { ch.title.clone() };
                csec.push(&title, format!("{:.3} s – {:.3} s", ch.start_sec, ch.end_sec));
                rep.markers.push(TimelineMarker {
                    label: title,
                    start_sec: ch.start_sec,
                    end_sec: Some(ch.end_sec),
                    start_sample: None,
                    end_sample: None,
                    kind: MarkerKind::Chapter,
                });
            }
            rep.push_section(csec);
        }

        if !self.tags.is_empty() {
            let mut tsec = MetaSection::new("tags", tr!("容器标签", "Container tags"));
            for (k, v) in &self.tags {
                tsec.push(k, v);
            }
            rep.push_section(tsec);
        }

        rep
    }
}

/// 视频基础信息（支持时附带完整容器、流、章节与元数据）。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub seconds: f64,
    pub has_audio: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<VideoProbe>,
}

/// 媒体解码与元数据检视提供者接口。
pub trait Provider: Send + Sync {
    /// 解码音频（WAV/ADPCM、OGG Vorbis、OGG Opus、MP3、AAC、WMA、FLAC 等），返回采样数据与简短格式说明。
    fn decode_audio(&self, bytes: &[u8]) -> Result<(Audio, String)>;
    /// Decode CRI HCA with the game key and the AWB header's subkey.
    fn decode_hca(&self, _bytes: &[u8], _key: u64, _subkey: u16) -> Result<(Audio, String)> {
        anyhow::bail!("{}", tr!("当前媒体后端不支持加密 HCA", "Current media provider does not support encrypted HCA"))
    }
    /// 解码音频并附带完整结构化元数据报告（RIFF 块、Vorbis/Opus 标签、循环点、Cue 点）。
    fn decode_audio_inspect(&self, bytes: &[u8]) -> Result<(Audio, String, Option<InspectReport>)> {
        let (a, fmt) = self.decode_audio(bytes)?;
        Ok((a, fmt, None))
    }
    /// 打开视频并读取基础信息及完整流、章节与标签元数据。
    fn probe_video(&self, source: &MovieSource) -> Result<VideoInfo>;
    /// 解码视频（或单帧 AVIF/HEIF 图像）的首帧并按需缩放到 `max_px`（0 表示保持原尺寸）。
    fn video_frame(&self, _source: &MovieSource, _max_px: u32) -> Result<crate::browse::Frame> {
        anyhow::bail!("{}", tr!("当前媒体后端不支持提取视频首帧", "Current media provider does not support video frame extraction"))
    }
    /// 常见标准格式（PNG/JPG/GIF/WebP/BMP/TGA/ICO/PSD/TIFF/DDS/QOI/EXR/HDR/WAV/OGG/AIFF/AU/字体等）的通用二进制元数据检视。
    fn inspect_media(&self, _name: &str, _bytes: &[u8]) -> Result<Option<InspectReport>> {
        Ok(None)
    }
}

/// 静态链接到当前二进制的媒体解码提供者注册项。
pub struct Linked(pub &'static dyn Provider);

inventory::collect!(Linked);

static PROVIDER: OnceLock<Box<dyn Provider>> = OnceLock::new();

/// 未静态链接解码器时设置后备提供者（插件进程中由宿主桥接提供）。
pub(crate) fn set_provider(p: Box<dyn Provider>) {
    let _ = PROVIDER.set(p);
}

fn provider() -> Result<&'static dyn Provider> {
    let linked = inventory::iter::<Linked>.into_iter().next().map(|l| l.0);
    linked.or_else(|| PROVIDER.get().map(|p| &**p)).with_context(|| tr!("没有媒体解码器", "no media decoder"))
}

/// 解码音频，返回采样数据与格式说明（如 `OGG Vorbis`、`PCM 16 位`）。
pub fn decode_audio(bytes: &[u8]) -> Result<(Audio, String)> {
    provider()?.decode_audio(bytes)
}

/// Decode a CRI HCA stream using a game-specific key and per-AWB subkey.
pub fn decode_hca(bytes: &[u8], key: u64, subkey: u16) -> Result<(Audio, String)> {
    provider()?.decode_hca(bytes, key, subkey)
}

/// 解码音频并返回完整结构化元数据报告。
pub fn decode_audio_inspect(bytes: &[u8]) -> Result<(Audio, String, Option<InspectReport>)> {
    provider()?.decode_audio_inspect(bytes)
}

/// 探测视频信息（支持时包含完整流、章节与标签元数据）。
pub fn probe_video(source: &MovieSource) -> Result<VideoInfo> {
    provider()?.probe_video(source)
}

/// 解码视频（或单帧 AVIF/HEIF 图像）的首帧并按需将长边缩放到 `max_px` 以内（`0` 表示原始尺寸）。
pub fn video_frame(source: &MovieSource, max_px: u32) -> Result<crate::browse::Frame> {
    provider()?.video_frame(source, max_px)
}

/// 对文件原始字节执行通用二进制元数据检视（保留底层提供者错误，用于插件边界转发）。
pub fn try_inspect_media(name: &str, bytes: &[u8]) -> Result<Option<InspectReport>> {
    match provider() {
        Ok(p) => p.inspect_media(name, bytes),
        Err(_) => Ok(None),
    }
}

/// 对文件原始字节执行通用二进制元数据检视；提供者通信或解码失败时以告警报告显式呈现。
#[must_use]
pub fn inspect_media(name: &str, bytes: &[u8]) -> Option<InspectReport> {
    match try_inspect_media(name, bytes) {
        Ok(rep) => rep,
        Err(err) => {
            let mut rep = InspectReport::default();
            let msg = trf!("媒体元数据检视失败：{err:#}", "Media metadata inspection failed: {err:#}");
            let mut sec = MetaSection::new("media_error", tr!("媒体检视", "Media Inspection"));
            sec.push_warn(tr!("错误", "Error"), msg.clone(), None);
            rep.push_section(sec);
            rep.warnings.push(msg);
            Some(rep)
        }
    }
}

/// 检查 `OggS` 容器的首个逻辑包是不是视频流（Theora / Skeleton / VP8 / Dirac / YUV4MPEG），
/// 防止各引擎仅凭 `OggS` 魔数将 `.ogv` 误判为纯音频。
#[must_use]
pub fn is_ogg_video(bytes: &[u8]) -> bool {
    if !bytes.starts_with(b"OggS") || bytes.len() < 28 {
        return false;
    }
    let segs = usize::from(bytes[26]);
    let body_at = 27 + segs;
    let Some(body) = bytes.get(body_at..) else { return false };
    let video_magic = |b: &[u8]| {
        b.starts_with(b"\x80theora")
            || b.starts_with(b"fishead\0")
            || b.starts_with(b"\x4fVP80")
            || b.starts_with(b"BBCD\0")
            || b.starts_with(b"KW-DIRAC")
            || b.starts_with(b"YUV4MPEG")
    };
    if video_magic(body) {
        return true;
    }
    // 部分多路复用 OGV 把音频页放在第 0 页，Theora/VP8 放在第 1–3 页：快速检查前 4 个 OggS 页。
    let mut pos = 0usize;
    for _ in 0..4 {
        let Some(page) = bytes.get(pos..) else { break };
        if !page.starts_with(b"OggS") || page.len() < 28 {
            break;
        }
        let n = usize::from(page[26]);
        let Some(table) = page.get(27..27 + n) else { break };
        let payload_len: usize = table.iter().map(|&x| usize::from(x)).sum();
        let start = 27 + n;
        if let Some(p) = page.get(start..start.saturating_add(payload_len))
            && video_magic(p)
        {
            return true;
        }
        pos = pos.saturating_add(start).saturating_add(payload_len);
    }
    false
}

/// 将 [`Audio`] 编码为 32 位 IEEE 浮点 WAV；有 [`Audio::loop_range`] 时嵌入标准 `smpl` 循环块。
pub fn encode_wav_f32(audio: &Audio) -> Result<Vec<u8>> {
    encode_wav(audio, 3, 32, |dst, s| dst.extend_from_slice(&s.to_le_bytes()))
}

/// 将 [`Audio`] 编码为 16 位有符号 PCM WAV；有 [`Audio::loop_range`] 时嵌入标准 `smpl` 循环块。
pub fn encode_wav_pcm16(audio: &Audio) -> Result<Vec<u8>> {
    encode_wav(audio, 1, 16, |dst, s| {
        let q = if s.is_finite() { (s.clamp(-1.0, 1.0) * 32768.0).round().clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16 } else { 0i16 };
        dst.extend_from_slice(&q.to_le_bytes());
    })
}

fn encode_wav(audio: &Audio, tag: u16, bits: u16, mut write_sample: impl FnMut(&mut Vec<u8>, f32)) -> Result<Vec<u8>> {
    ensure!(audio.rate > 0 && !audio.channels.is_empty(), "{}", tr!("声道数或采样率为 0，无法编码 WAV", "Zero channels or sample rate; cannot encode WAV"));
    let ch = u16::try_from(audio.channels.len()).context(tr!("声道数超出 WAV 格式上限", "Channel count exceeds WAV limit"))?;
    let frames = audio.frames();
    ensure!(audio.channels.iter().all(|c| c.len() == frames), "{}", tr!("各声道帧数不一致，无法编码 WAV", "Channel frame counts differ; cannot encode WAV"));
    let sample_bytes = bits / 8;
    let align = ch.checked_mul(sample_bytes).context(tr!("WAV 块对齐溢出", "WAV block align overflow"))?;
    let byte_rate = audio.rate.checked_mul(u32::from(align)).context(tr!("WAV 字节率溢出", "WAV byte rate overflow"))?;

    let smpl = match audio.loop_range {
        Some((start, end)) => {
            ensure!(
                start < end && end <= frames as u64,
                "{}",
                trf!("WAV 循环区间 {start}..{end} 超出音频范围（{frames} 帧）", "WAV loop range {start}..{end} is outside audio bounds ({frames} frames)")
            );
            let s0 = u32::try_from(start).context(tr!("WAV 循环起点超出 u32 上限", "WAV loop start exceeds u32 limit"))?;
            let s1 = u32::try_from(end - 1).context(tr!("WAV 循环终点超出 u32 上限", "WAV loop end exceeds u32 limit"))?;
            let period = (1_000_000_000u64 / u64::from(audio.rate)) as u32;
            let mut buf = Vec::with_capacity(60);
            for v in [0u32, 0, period, 60, 0, 0, 0, 1, 0, 0, 0, s0, s1, 0, 0] {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            Some(buf)
        }
        None => None,
    };

    let data_bytes = frames
        .checked_mul(usize::from(align))
        .and_then(|n| u32::try_from(n).ok())
        .context(tr!("WAV 音频数据超出 4 GiB RIFF 上限", "WAV audio data exceeds 4 GiB RIFF limit"))? as usize;
    let mut data = Vec::with_capacity(data_bytes);
    for f in 0..frames {
        for c in &audio.channels {
            write_sample(&mut data, c[f]);
        }
    }

    let mut fmt = Vec::with_capacity(16);
    fmt.extend_from_slice(&tag.to_le_bytes());
    fmt.extend_from_slice(&ch.to_le_bytes());
    fmt.extend_from_slice(&audio.rate.to_le_bytes());
    fmt.extend_from_slice(&byte_rate.to_le_bytes());
    fmt.extend_from_slice(&align.to_le_bytes());
    fmt.extend_from_slice(&bits.to_le_bytes());

    let mut body = Vec::with_capacity(4 + 24 + data.len() + 80);
    body.extend_from_slice(b"WAVE");
    let push_chunk = |dst: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]| -> Result<()> {
        let len = u32::try_from(payload.len()).context(tr!("WAV 块超出 4 GiB 上限", "WAV chunk exceeds 4 GiB limit"))?;
        dst.extend_from_slice(id);
        dst.extend_from_slice(&len.to_le_bytes());
        dst.extend_from_slice(payload);
        if !payload.len().is_multiple_of(2) {
            dst.push(0);
        }
        Ok(())
    };
    push_chunk(&mut body, b"fmt ", &fmt)?;
    if tag == 3 {
        let frames_u32 = u32::try_from(frames).context(tr!("WAV 帧数超出 u32 上限", "WAV frame count exceeds u32 limit"))?;
        push_chunk(&mut body, b"fact", &frames_u32.to_le_bytes())?;
    }
    push_chunk(&mut body, b"data", &data)?;
    if let Some(ref s) = smpl {
        push_chunk(&mut body, b"smpl", s)?;
    }

    let riff_len = u32::try_from(body.len()).context(tr!("WAV 文件总长超出 4 GiB RIFF 上限", "WAV total length exceeds 4 GiB RIFF limit"))?;
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}
