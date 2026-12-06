//! 声音预览（OGG Vorbis、OGG Opus、WAV）：解码、播放（循环、放完通知）、频谱（CPU 计算）与电平。
//!
//! 解码不猜：WAV 按 RIFF 的块、OGG 按页结构和第一个包的签名认；块、页越界或对不上就报错。
//! 唯一放过的是 OGG 的结尾——最后一页被截断或没有结束标记（EOS）时解到最后一个完整的页为止，并在格式说明里写明。

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};

use anyhow::{Context, Result, bail, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rayon::prelude::*;
use rustfft::FftPlanner;
use rustfft::num_complex::Complex;

pub use vnab_core::browse::Audio;
use vnab_core::inspect::{InspectReport, MarkerKind, MetaSection, TimelineMarker, hex_preview};
pub use vnab_core::media::{encode_wav_f32, encode_wav_pcm16};

/// 按水平宽度计算每声道每列的 `(min, max)` 波形包络，用于波形 / 频谱双轨渲染。
#[must_use]
pub fn waveform_peaks(a: &Audio, width: usize) -> Vec<Vec<(f32, f32)>> {
    let frames = a.frames();
    if width == 0 || frames == 0 || a.channels.is_empty() {
        return Vec::new();
    }
    a.channels
        .iter()
        .map(|ch| {
            (0..width)
                .map(|x| {
                    let s0 = x * frames / width;
                    let s1 = ((x + 1) * frames / width).max(s0 + 1).min(frames);
                    let mut lo = 0.0f32;
                    let mut hi = 0.0f32;
                    for &v in &ch[s0..s1] {
                        if v < lo {
                            lo = v;
                        }
                        if v > hi {
                            hi = v;
                        }
                    }
                    (lo.clamp(-1.0, 1.0), hi.clamp(-1.0, 1.0))
                })
                .collect()
        })
        .collect()
}

/// RGBA8 图像（用于频谱图渲染）。
#[derive(Debug, Clone, Default)]
pub struct Rgba {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

/// 计算 `at` 秒附近 50 ms 窗口内各声道的 `(RMS, peak)` 电平（单位 dBFS）。
#[must_use]
pub fn levels(a: &Audio, at: f64) -> Vec<(f32, f32)> {
    let n = (a.rate as usize / 20).max(1);
    let start = ((at * f64::from(a.rate)) as usize).min(a.frames().saturating_sub(1));
    a.channels
        .iter()
        .map(|c| {
            let w = &c[start..(start + n).min(c.len())];
            let (sum, peak) = w.iter().fold((0f64, 0f32), |(s, p), &x| (s + f64::from(x * x), p.max(x.abs())));
            let rms = (sum / w.len().max(1) as f64).sqrt() as f32;
            (db(rms), db(peak))
        })
        .collect()
}

fn db(x: f32) -> f32 {
    if x <= 1e-6 { -120.0 } else { 20.0 * x.log10() }
}

/// 按内容解码一个声音：WAV（`RIFF`，含 PCM / Float 及经 FFmpeg 的压缩 WAV）、OGG（Vorbis / Opus）、
/// 以及 FFmpeg 支持的常见音频（MP3 / AAC / M4A / WMA / AC3 / FLAC），返回声音和格式说明。
pub fn decode_any(bytes: &[u8]) -> Result<(Audio, String)> {
    let (a, fmt, _) = decode_any_with_inspect(bytes)?;
    Ok((a, fmt))
}

/// 按内容解码一个声音并同时产出完整的结构化检视报告（WAV / OGG / AIFF / AU / FFmpeg 全音频格式）。
pub fn decode_any_with_inspect(bytes: &[u8]) -> Result<(Audio, String, InspectReport)> {
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
        decode_wav_with_inspect(bytes)
    } else if bytes.starts_with(b"OggS") {
        decode_ogg_with_inspect(bytes)
    } else if bytes.starts_with(b"FORM") && matches!(bytes.get(8..12), Some(b"AIFF" | b"AIFC")) {
        decode_aiff_with_inspect(bytes)
    } else if bytes.starts_with(b".snd") {
        decode_au_with_inspect(bytes)
    } else {
        crate::dll::decode_audio_ffmpeg(bytes).map_err(|e| {
            let head: String = bytes.iter().take(8).map(|b| format!("{b:02X} ")).collect();
            anyhow::anyhow!("{} ({e:#})", trf!("不是支持的音频格式（开头 {head}）", "Unsupported audio format (starts with {head})"))
        })
    }
}

fn decode_ieee80_extended(b: &[u8; 10]) -> f64 {
    let sign = if b[0] & 0x80 != 0 { -1.0 } else { 1.0 };
    let exp = i32::from(((u16::from(b[0] & 0x7F)) << 8) | u16::from(b[1]));
    let mant = u64::from_be_bytes([b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9]]);
    if exp == 0 && mant == 0 {
        return 0.0;
    }
    if exp == 0x7FFF {
        return f64::NAN;
    }
    sign * (mant as f64) * 2.0f64.powi(exp - 16383 - 63)
}

fn decode_ulaw_sample(u: u8) -> f32 {
    let u = !u;
    let sign = if u & 0x80 != 0 { -1.0f32 } else { 1.0f32 };
    let exp = (u >> 4) & 0x07;
    let mant = u & 0x0F;
    let t = (((i32::from(mant) << 3) + 0x84) << exp) - 0x84;
    (sign * (t as f32) / 32768.0).clamp(-1.0, 1.0)
}

fn decode_alaw_sample(a: u8) -> f32 {
    let a = a ^ 0x55;
    let sign = if a & 0x80 != 0 { 1.0f32 } else { -1.0f32 };
    let exp = (a >> 4) & 0x07;
    let mant = i32::from(a & 0x0F);
    let t = if exp == 0 { (mant << 4) + 8 } else { ((mant << 4) + 0x108) << (exp - 1) };
    (sign * (t as f32) / 32768.0).clamp(-1.0, 1.0)
}

fn rd_be16(b: &[u8], i: usize) -> u16 {
    u16::from_be_bytes([b[i], b[i + 1]])
}
fn rd_be32(b: &[u8], i: usize) -> u32 {
    u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}
fn rd_le16(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn rd_le32(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

/// 解码 AIFF / AIFF-C（PCM 8/16/24/32 BE/LE、IEEE Float 32/64、μ-law、A-law）并生成结构化元数据报告。
pub fn decode_aiff_with_inspect(bytes: &[u8]) -> Result<(Audio, String, InspectReport)> {
    ensure!(
        bytes.len() >= 12 && bytes.starts_with(b"FORM") && matches!(bytes.get(8..12), Some(b"AIFF" | b"AIFC")),
        "{}",
        tr!("不是有效的 AIFF/AIFC 文件", "Not a valid AIFF/AIFC file")
    );
    let is_aifc = bytes.get(8..12) == Some(b"AIFC");
    let form_size = rd_be32(bytes, 4) as usize;
    let end = form_size.saturating_add(8).min(bytes.len());
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("audio_header", if is_aifc { "AIFF-C" } else { "AIFF" });
    let mut chunks = MetaSection::new("chunks", tr!("IFF 块列表", "IFF Chunks"));
    let mut tags = MetaSection::new("tags", tr!("AIFF 标签", "AIFF Metadata"));

    let mut ch = 0usize;
    let mut sample_frames = 0usize;
    let mut bit_depth = 0u16;
    let mut rate = 0u32;
    let mut comp = *b"NONE";
    let mut ssnd: Option<&[u8]> = None;
    let mut markers: HashMap<u16, u64> = HashMap::new();
    let mut sustain_loop: Option<(u16, u16)> = None;

    let mut pos = 12usize;
    while pos + 8 <= end {
        let id = &bytes[pos..pos + 4];
        let clen = rd_be32(bytes, pos + 4) as usize;
        let body_start = pos + 8;
        let body_end = body_start.saturating_add(clen).min(end);
        let body = &bytes[body_start..body_end];
        if body_start.saturating_add(clen) > end {
            chunks.push_warn(String::from_utf8_lossy(id).into_owned(), format!("offset 0x{pos:X}, declared {clen} B (truncated)"), None);
        } else {
            chunks.push(String::from_utf8_lossy(id).into_owned(), format!("offset 0x{pos:X}, {clen} B"));
        }
        match id {
            b"COMM" if body.len() >= 18 => {
                ch = usize::from(rd_be16(body, 0));
                sample_frames = rd_be32(body, 2) as usize;
                bit_depth = rd_be16(body, 6);
                if let Some(ext_bytes) = body.get(8..18).and_then(|s| <[u8; 10]>::try_from(s).ok()) {
                    let sr = decode_ieee80_extended(&ext_bytes);
                    if sr.is_finite() && sr > 0.0 {
                        rate = sr.round() as u32;
                    }
                }
                if is_aifc && let Some(c) = body.get(18..22).and_then(|s| <[u8; 4]>::try_from(s).ok()) {
                    comp = c;
                }
            }
            b"COMM" => {
                chunks.push_warn("COMM", format!("{} B (truncated, expected >= 18 B)", body.len()), None);
            }
            b"SSND" if body.len() >= 8 => {
                let offset = rd_be32(body, 0) as usize;
                if let Some(pcm) = body.get(8 + offset..) {
                    ssnd = Some(pcm);
                }
            }
            b"SSND" => {
                chunks.push_warn("SSND", format!("{} B (truncated, expected >= 8 B)", body.len()), None);
            }
            b"NAME" | b"AUTH" | b"(c) " | b"ANNO" => {
                let label = match id {
                    b"NAME" => tr!("标题", "Title"),
                    b"AUTH" => tr!("作者", "Author"),
                    b"(c) " => tr!("版权", "Copyright"),
                    _ => tr!("注释", "Annotation"),
                };
                let text = String::from_utf8_lossy(body).trim_matches('\0').trim().to_owned();
                if !text.is_empty() {
                    tags.push(label, text);
                }
            }
            b"MARK" if body.len() >= 2 => {
                let n = usize::from(rd_be16(body, 0));
                let mut mpos = 2usize;
                for _ in 0..n {
                    if mpos + 7 > body.len() {
                        chunks.push_warn("MARK", tr!("MARK 块截断", "Truncated MARK chunk"), None);
                        break;
                    }
                    let mid = rd_be16(body, mpos);
                    let mframe = u64::from(rd_be32(body, mpos + 2));
                    let plen = usize::from(body[mpos + 6]);
                    let step = 7 + plen + usize::from(plen % 2 == 0);
                    markers.insert(mid, mframe);
                    mpos = mpos.saturating_add(step);
                }
            }
            b"INST" if body.len() >= 20 => {
                let mode = rd_be16(body, 8);
                let begin = rd_be16(body, 10);
                let finish = rd_be16(body, 12);
                if mode != 0 {
                    sustain_loop = Some((begin, finish));
                }
            }
            b"INST" => {
                chunks.push_warn("INST", format!("{} B (truncated, expected 20 B)", body.len()), None);
            }
            _ => {}
        }
        let step = 8usize.saturating_add(clen).saturating_add(clen & 1);
        pos = pos.saturating_add(step);
    }

    ensure!((1..=16).contains(&ch) && rate > 0, "{}", tr!("AIFF 缺少有效 COMM 声道/采样率参数", "AIFF missing valid COMM parameters"));
    let pcm = ssnd.context(tr!("AIFF 缺少 SSND 采样块", "AIFF missing SSND audio data"))?;
    let comp_str = String::from_utf8_lossy(&comp).into_owned();

    let (sample_bytes, codec_label) = match &comp {
        b"NONE" | b"twos" => (usize::from(bit_depth.div_ceil(8)), format!("PCM {bit_depth}-bit BE")),
        b"sowt" => (usize::from(bit_depth.div_ceil(8)), format!("PCM {bit_depth}-bit LE")),
        b"fl32" | b"FL32" => (4usize, "IEEE Float 32-bit BE".to_owned()),
        b"fl64" | b"FL64" => (8usize, "IEEE Float 64-bit BE".to_owned()),
        b"ulaw" | b"ULAW" => (1usize, "μ-law".to_owned()),
        b"alaw" | b"ALAW" => (1usize, "A-law".to_owned()),
        _ => bail!("{}", trf!("不支持的 AIFF-C 压缩编码：{comp_str}", "Unsupported AIFF-C compression: {comp_str}")),
    };
    ensure!(sample_bytes > 0, "{}", tr!("AIFF 位深非法", "Invalid AIFF bit depth"));
    let frame_stride = ch * sample_bytes;
    let avail_frames = pcm.len() / frame_stride;
    let total_frames = if sample_frames > 0 { sample_frames.min(avail_frames) } else { avail_frames };

    let mut channels = vec![Vec::with_capacity(total_frames); ch];
    for f in 0..total_frames {
        let base = f * frame_stride;
        for (c, out_ch) in channels.iter_mut().enumerate() {
            let off = base + c * sample_bytes;
            let s = match &comp {
                b"ulaw" | b"ULAW" => decode_ulaw_sample(pcm[off]),
                b"alaw" | b"ALAW" => decode_alaw_sample(pcm[off]),
                b"fl32" | b"FL32" => f32::from_be_bytes([pcm[off], pcm[off + 1], pcm[off + 2], pcm[off + 3]]),
                b"fl64" | b"FL64" => {
                    f64::from_be_bytes([pcm[off], pcm[off + 1], pcm[off + 2], pcm[off + 3], pcm[off + 4], pcm[off + 5], pcm[off + 6], pcm[off + 7]]) as f32
                }
                b"sowt" => match sample_bytes {
                    1 => f32::from(pcm[off] as i8) / 128.0,
                    2 => f32::from(i16::from_le_bytes([pcm[off], pcm[off + 1]])) / 32768.0,
                    3 => {
                        let v = (i32::from(pcm[off]) | (i32::from(pcm[off + 1]) << 8) | (i32::from(pcm[off + 2] as i8) << 16)) as f32;
                        v / 8_388_608.0
                    }
                    4 => i32::from_le_bytes([pcm[off], pcm[off + 1], pcm[off + 2], pcm[off + 3]]) as f32 / 2_147_483_648.0,
                    _ => 0.0,
                },
                _ => match sample_bytes {
                    1 => f32::from(pcm[off] as i8) / 128.0,
                    2 => f32::from(i16::from_be_bytes([pcm[off], pcm[off + 1]])) / 32768.0,
                    3 => {
                        let v = ((i32::from(pcm[off] as i8) << 16) | (i32::from(pcm[off + 1]) << 8) | i32::from(pcm[off + 2])) as f32;
                        v / 8_388_608.0
                    }
                    4 => i32::from_be_bytes([pcm[off], pcm[off + 1], pcm[off + 2], pcm[off + 3]]) as f32 / 2_147_483_648.0,
                    _ => 0.0,
                },
            };
            out_ch.push(if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 });
        }
    }

    let loop_range = sustain_loop.and_then(|(b, e)| {
        let s0 = *markers.get(&b)?;
        let s1 = *markers.get(&e)?;
        (s1 > s0 && (s1 as usize) <= total_frames).then_some((s0, s1))
    });

    hdr.push(tr!("格式", "Format"), if is_aifc { format!("AIFF-C ({codec_label})") } else { format!("AIFF ({codec_label})") });
    hdr.push(tr!("采样率", "Sample rate"), format!("{rate} Hz"));
    hdr.push(tr!("声道数", "Channels"), ch.to_string());
    hdr.push(tr!("总帧数", "Total frames"), total_frames.to_string());
    rep.push_section(hdr);
    rep.push_section(tags);
    rep.push_section(chunks);
    if let Some((s0, s1)) = loop_range {
        let r = f64::from(rate.max(1));
        rep.markers.push(TimelineMarker {
            label: tr!("延音循环", "Sustain loop").to_owned(),
            start_sec: s0 as f64 / r,
            end_sec: Some(s1 as f64 / r),
            start_sample: Some(s0),
            end_sample: Some(s1),
            kind: MarkerKind::Loop,
        });
    }

    let fmt = if is_aifc { format!("AIFF-C · {codec_label}") } else { format!("AIFF · {codec_label}") };
    Ok((Audio { rate, channels, loop_range }, fmt, rep))
}

/// 解码 Sun/NeXT AU（`.au` / `.snd`）音频文件（μ-law、A-law、PCM 8/16/24/32 BE、IEEE Float 32/64 BE）。
pub fn decode_au_with_inspect(bytes: &[u8]) -> Result<(Audio, String, InspectReport)> {
    ensure!(bytes.len() >= 24 && bytes.starts_with(b".snd"), "{}", tr!("不是有效的 Sun AU 文件", "Not a valid Sun AU file"));
    let data_offset = rd_be32(bytes, 4) as usize;
    let data_size = rd_be32(bytes, 8);
    let encoding = rd_be32(bytes, 12);
    let rate = rd_be32(bytes, 16);
    let ch = rd_be32(bytes, 20) as usize;
    ensure!(data_offset >= 24 && data_offset <= bytes.len(), "{}", tr!("AU 数据偏移越界", "AU data offset out of bounds"));
    ensure!((1..=16).contains(&ch) && rate > 0, "{}", tr!("AU 声道或采样率非法", "Invalid AU channel count or sample rate"));

    let raw_end = if data_size == 0xFFFF_FFFF { bytes.len() } else { data_offset.saturating_add(data_size as usize).min(bytes.len()) };
    let pcm = &bytes[data_offset..raw_end];
    let (sample_bytes, enc_label) = match encoding {
        1 => (1usize, "μ-law 8-bit"),
        2 => (1usize, "PCM 8-bit"),
        3 => (2usize, "PCM 16-bit BE"),
        4 => (3usize, "PCM 24-bit BE"),
        5 => (4usize, "PCM 32-bit BE"),
        6 => (4usize, "IEEE Float 32-bit BE"),
        7 => (8usize, "IEEE Float 64-bit BE"),
        27 => (1usize, "A-law 8-bit"),
        other => bail!("{}", trf!("不支持的 AU 编码编号：{other}", "Unsupported AU encoding id: {other}")),
    };
    let frame_stride = ch * sample_bytes;
    let total_frames = pcm.len() / frame_stride;
    let mut channels = vec![Vec::with_capacity(total_frames); ch];
    for f in 0..total_frames {
        let base = f * frame_stride;
        for (c, out_ch) in channels.iter_mut().enumerate() {
            let off = base + c * sample_bytes;
            let s = match encoding {
                1 => decode_ulaw_sample(pcm[off]),
                2 => f32::from(pcm[off] as i8) / 128.0,
                3 => f32::from(i16::from_be_bytes([pcm[off], pcm[off + 1]])) / 32768.0,
                4 => (((i32::from(pcm[off] as i8) << 16) | (i32::from(pcm[off + 1]) << 8) | i32::from(pcm[off + 2])) as f32) / 8_388_608.0,
                5 => i32::from_be_bytes([pcm[off], pcm[off + 1], pcm[off + 2], pcm[off + 3]]) as f32 / 2_147_483_648.0,
                6 => f32::from_be_bytes([pcm[off], pcm[off + 1], pcm[off + 2], pcm[off + 3]]),
                7 => f64::from_be_bytes([pcm[off], pcm[off + 1], pcm[off + 2], pcm[off + 3], pcm[off + 4], pcm[off + 5], pcm[off + 6], pcm[off + 7]]) as f32,
                27 => decode_alaw_sample(pcm[off]),
                _ => 0.0,
            };
            out_ch.push(if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 });
        }
    }

    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("audio_header", "Sun/NeXT AU");
    hdr.push(tr!("编码", "Encoding"), enc_label);
    hdr.push(tr!("采样率", "Sample rate"), format!("{rate} Hz"));
    hdr.push(tr!("声道数", "Channels"), ch.to_string());
    hdr.push(tr!("总帧数", "Total frames"), total_frames.to_string());
    if data_offset > 24 {
        let anno = String::from_utf8_lossy(&bytes[24..data_offset]).trim_matches('\0').trim().to_owned();
        if !anno.is_empty() {
            hdr.push(tr!("注释", "Annotation"), anno);
        }
    }
    rep.push_section(hdr);
    Ok((Audio { rate, channels, loop_range: None }, format!("AU · {enc_label}"), rep))
}

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(*b.get(at..)?.first_chunk()?))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*b.get(at..)?.first_chunk()?))
}

/// `WAVE_FORMAT_EXTENSIBLE` 子格式 GUID 在编码号后面的部分（`xxxxxxxx-0000-0010-8000-00AA00389B71`）。
const KS_GUID_TAIL: [u8; 14] = [0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71];

fn wav_channel_mask_desc(mask: u32) -> String {
    const NAMES: [(u32, &str); 18] = [
        (0x1, "FL"),
        (0x2, "FR"),
        (0x4, "FC"),
        (0x8, "LFE"),
        (0x10, "BL"),
        (0x20, "BR"),
        (0x40, "FLC"),
        (0x80, "FRC"),
        (0x100, "BC"),
        (0x200, "SL"),
        (0x400, "SR"),
        (0x800, "TC"),
        (0x1000, "TFL"),
        (0x2000, "TFC"),
        (0x4000, "TFR"),
        (0x8000, "TBL"),
        (0x10000, "TBC"),
        (0x20000, "TBR"),
    ];
    let list: Vec<&str> = NAMES.iter().filter(|&&(bit, _)| mask & bit != 0).map(|&(_, n)| n).collect();
    if list.is_empty() { format!("0x{mask:08X}") } else { format!("0x{mask:08X} ({})", list.join(", ")) }
}

fn wav_tag_name(tag: u16) -> &'static str {
    match tag {
        0x0001 => "PCM",
        0x0002 => "MS-ADPCM",
        0x0003 => "IEEE Float",
        0x0006 => "A-Law",
        0x0007 => "μ-Law",
        0x0011 => "IMA-ADPCM",
        0x0055 => "MP3",
        0x0161 | 0x0162 => "WMA",
        0xFFFE => "WAVE_FORMAT_EXTENSIBLE",
        _ => "Unknown",
    }
}

fn decode_cstr_lossy(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    let slice = &b[..end];
    match std::str::from_utf8(slice) {
        Ok(s) => s.trim().to_owned(),
        Err(_) => {
            let decoded = encoding_rs::SHIFT_JIS.decode(slice).0.trim().to_owned();
            if decoded.is_empty() { decoded } else { trf!("{decoded}（非 UTF-8，按 CP932 显示）", "{decoded} (non-UTF-8, shown as CP932)") }
        }
    }
}

/// 扫描全部 WAV RIFF 块（`fmt `、`smpl`、`cue `、`LIST/INFO`、`LIST/adtl`、`bext`、`inst`、`fact`、`id3 `、`iXML` 及未知块）产出结构化报告。
pub fn inspect_wav(bytes: &[u8], frames_hint: Option<u64>) -> Option<InspectReport> {
    if !bytes.starts_with(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return None;
    }
    let riff = le32(bytes, 4)? as usize;
    let end = riff.checked_add(8)?.min(bytes.len());
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("audio_header", tr!("WAV 文件头（fmt）", "WAV Header (fmt)"));
    let mut chunks = MetaSection::new("chunks", tr!("RIFF 块列表", "RIFF Chunks"));
    let mut tags = MetaSection::new("tags", tr!("RIFF 标签（LIST/INFO · bext · inst）", "RIFF Tags (LIST/INFO · bext · inst)"));
    let mut loops_sec = MetaSection::new("loops", tr!("循环与 Cue 标记", "Loops & Cue Markers"));
    let mut rate = 0u32;
    let mut cue_points: Vec<(u32, u32)> = Vec::new();
    let mut adtl_labels: HashMap<u32, String> = HashMap::new();
    let mut adtl_notes: HashMap<u32, String> = HashMap::new();
    let mut at = 12usize;
    while at + 8 <= end {
        let id = &bytes[at..at + 4];
        let len = le32(bytes, at + 4)? as usize;
        let body_end = (at + 8).saturating_add(len).min(end);
        let body = &bytes[at + 8..body_end];
        let id_str = String::from_utf8_lossy(id).into_owned();
        let truncated = at + 8 + len > end;
        if truncated {
            chunks.push_warn(&id_str, format!("offset 0x{at:X}, declared {len} B (truncated)"), None);
        } else {
            chunks.push(&id_str, format!("offset 0x{at:X}, {len} B"));
        }
        match id {
            b"fmt " if body.len() >= 16 => {
                let raw_tag = rd_le16(body, 0);
                let ch = rd_le16(body, 2);
                rate = rd_le32(body, 4);
                let byte_rate = rd_le32(body, 8);
                let align = rd_le16(body, 12);
                let bits = rd_le16(body, 14);
                hdr.push(tr!("格式标签", "Format tag"), format!("0x{raw_tag:04X} ({})", wav_tag_name(raw_tag)));
                hdr.push(tr!("声道数", "Channels"), ch.to_string());
                hdr.push(tr!("采样率", "Sample rate"), format!("{rate} Hz"));
                hdr.push(tr!("平均字节率", "Avg byte rate"), format!("{byte_rate} B/s ({} kbps)", u64::from(byte_rate) * 8 / 1000));
                hdr.push(tr!("块对齐", "Block align"), format!("{align} B"));
                hdr.push(tr!("位深", "Bit depth"), format!("{bits} bit"));
                if raw_tag == 0xFFFE && body.len() >= 40 {
                    let valid = rd_le16(body, 18);
                    let mask = rd_le32(body, 20);
                    let sub_tag = rd_le16(body, 24);
                    hdr.push(tr!("有效位深", "Valid bits"), format!("{valid} bit"));
                    hdr.push(tr!("声道掩码", "Channel mask"), wav_channel_mask_desc(mask));
                    hdr.push(tr!("子格式", "Sub-format"), format!("0x{sub_tag:04X} ({})", wav_tag_name(sub_tag)));
                } else if body.len() >= 18 {
                    let cb = rd_le16(body, 16);
                    hdr.push(tr!("扩展参数", "Extra fmt bytes"), format!("{cb} B ({})", hex_preview(&body[16..], 24)));
                } else if body.len() > 16 {
                    chunks.push_warn("fmt ", format!("{} B (truncated cbSize)", body.len()), None);
                }
            }
            b"fmt " => {
                chunks.push_warn("fmt ", format!("{} B (truncated, expected >= 16 B)", body.len()), None);
                rep.warnings.push(tr!("WAV fmt 块截断", "Truncated WAV fmt chunk").to_owned());
            }
            b"fact" if body.len() >= 4 => {
                hdr.push(tr!("fact 采样帧数", "fact sample length"), rd_le32(body, 0).to_string());
            }
            b"fact" => {
                chunks.push_warn("fact", format!("{} B (truncated, expected 4 B)", body.len()), None);
            }
            b"smpl" if body.len() >= 36 => {
                let mfr = rd_le32(body, 0);
                let prod = rd_le32(body, 4);
                let period = rd_le32(body, 8);
                let midi_note = rd_le32(body, 12);
                let pitch_frac = rd_le32(body, 16);
                let smpte_fmt = rd_le32(body, 20);
                let smpte_off = rd_le32(body, 24);
                let n_loops = rd_le32(body, 28) as usize;
                let extra_sz = rd_le32(body, 32) as usize;
                loops_sec.push(
                    "smpl",
                    format!(
                        "manufacturer={mfr}, product={prod}, period={period} ns, MIDI={midi_note}, pitch=0x{pitch_frac:X}, SMPTE={smpte_fmt}/{smpte_off}, loops={n_loops}, extra={extra_sz} B"
                    ),
                );
                for i in 0..n_loops {
                    let Some(l) = body.get(36 + i * 24..36 + (i + 1) * 24) else {
                        chunks.push_warn("smpl", tr!("smpl 循环条目截断", "Truncated smpl loop entry"), None);
                        break;
                    };
                    let cid = rd_le32(l, 0);
                    let kind = rd_le32(l, 4);
                    let start = u64::from(rd_le32(l, 8));
                    let end_s = u64::from(rd_le32(l, 12)).saturating_add(1);
                    let frac = rd_le32(l, 16);
                    let play_count = rd_le32(l, 20);
                    let kind_str = match kind {
                        0 => tr!("正向循环", "Forward"),
                        1 => tr!("往返循环", "Ping-Pong"),
                        2 => tr!("倒放循环", "Reverse"),
                        _ => tr!("自定义循环", "Custom"),
                    };
                    let cnt_str = if play_count == 0 { tr!("无限", "infinite").to_owned() } else { format!("{play_count}×") };
                    let s0 = if rate > 0 { start as f64 / f64::from(rate) } else { 0.0 };
                    let s1 = if rate > 0 { end_s as f64 / f64::from(rate) } else { 0.0 };
                    loops_sec
                        .push(format!("smpl loop #{i} (id={cid})"), format!("{kind_str} · {start}..{end_s} ({s0:.3} s – {s1:.3} s) · {cnt_str} · frac={frac}"));
                    rep.markers.push(TimelineMarker {
                        label: format!("Loop #{i} ({kind_str})"),
                        start_sec: s0,
                        end_sec: Some(s1),
                        start_sample: Some(start),
                        end_sample: Some(end_s),
                        kind: MarkerKind::Loop,
                    });
                }
            }
            b"smpl" => {
                chunks.push_warn("smpl", format!("{} B (truncated, expected >= 36 B)", body.len()), None);
            }
            b"cue " if body.len() >= 4 => {
                let count = rd_le32(body, 0) as usize;
                for i in 0..count {
                    let Some(c) = body.get(4 + i * 24..4 + (i + 1) * 24) else {
                        chunks.push_warn("cue ", tr!("cue 条目截断", "Truncated cue entry"), None);
                        break;
                    };
                    let id_v = rd_le32(c, 0);
                    let sample_off = rd_le32(c, 20);
                    cue_points.push((id_v, sample_off));
                }
            }
            b"cue " => {
                chunks.push_warn("cue ", format!("{} B (truncated, expected >= 4 B)", body.len()), None);
            }
            b"LIST" if body.len() >= 4 => {
                let ltype = &body[..4];
                let mut pos = 4usize;
                while pos + 8 <= body.len() {
                    let sub_id = &body[pos..pos + 4];
                    let sub_len = rd_le32(body, pos + 4) as usize;
                    let sub_end = (pos + 8).saturating_add(sub_len).min(body.len());
                    let sub_body = &body[pos + 8..sub_end];
                    if ltype == b"INFO" {
                        let k = String::from_utf8_lossy(sub_id).into_owned();
                        let v = decode_cstr_lossy(sub_body);
                        if !v.is_empty() {
                            tags.push(format!("INFO/{k}"), v);
                        }
                    } else if ltype == b"adtl" && sub_body.len() >= 4 {
                        let cid = rd_le32(sub_body, 0);
                        match sub_id {
                            b"labl" => {
                                adtl_labels.insert(cid, decode_cstr_lossy(&sub_body[4..]));
                            }
                            b"note" => {
                                adtl_notes.insert(cid, decode_cstr_lossy(&sub_body[4..]));
                            }
                            b"ltxt" if sub_body.len() >= 20 => {
                                let slen = rd_le32(sub_body, 4);
                                let purp = String::from_utf8_lossy(&sub_body[8..12]).into_owned();
                                let txt = decode_cstr_lossy(&sub_body[20..]);
                                loops_sec.push(format!("adtl/ltxt #{cid}"), format!("len={slen}, purpose={purp}, {txt}"));
                            }
                            _ => {}
                        }
                    }
                    pos = (pos + 8 + sub_len + (sub_len & 1)).min(body.len());
                }
            }
            b"bext" if body.len() >= 348 => {
                let desc = decode_cstr_lossy(&body[..256]);
                let orig = decode_cstr_lossy(&body[256..288]);
                let orig_ref = decode_cstr_lossy(&body[288..320]);
                let date = decode_cstr_lossy(&body[320..330]);
                let time = decode_cstr_lossy(&body[330..338]);
                let tref_lo = rd_le32(body, 338);
                let tref_hi = rd_le32(body, 342);
                let ver = rd_le16(body, 346);
                if !desc.is_empty() {
                    tags.push("bext/Description", desc);
                }
                if !orig.is_empty() {
                    tags.push("bext/Originator", orig);
                }
                if !orig_ref.is_empty() {
                    tags.push("bext/OriginatorRef", orig_ref);
                }
                if !date.is_empty() || !time.is_empty() {
                    tags.push("bext/DateTime", format!("{date} {time}").trim().to_owned());
                }
                tags.push("bext/Version", format!("v{ver}, TimeRef={}", (u64::from(tref_hi) << 32) | u64::from(tref_lo)));
            }
            b"bext" => {
                chunks.push_warn("bext", format!("{} B (truncated, expected >= 348 B)", body.len()), None);
            }
            b"inst" if body.len() >= 7 => {
                tags.push(
                    "inst",
                    format!(
                        "unshiftedNote={}, fineTune={}, gain={} dB, noteRange={}..{}, velRange={}..{}",
                        body[0], body[1] as i8, body[2] as i8, body[3], body[4], body[5], body[6]
                    ),
                );
            }
            b"inst" => {
                chunks.push_warn("inst", format!("{} B (truncated, expected 7 B)", body.len()), None);
            }
            b"iXML" | b"DISP" => {
                let s = decode_cstr_lossy(body);
                if !s.is_empty() {
                    let preview: String = s.chars().take(240).collect();
                    tags.push(&id_str, preview);
                }
            }
            b"data" | b"JUNK" | b"PAD " | b"FLLR" => {}
            _ => {
                chunks.push_detail(format!("{id_str} (data)"), hex_preview(body, 24), format!("{len} B"));
            }
        }
        at = (at + 8 + len + (len & 1)).min(end);
    }
    if let Some(f) = frames_hint {
        hdr.push(tr!("总帧数", "Total frames"), f.to_string());
    }
    for (cid, sample_off) in cue_points {
        let label = adtl_labels.get(&cid).cloned().filter(|s| !s.is_empty()).unwrap_or_else(|| format!("Cue #{cid}"));
        let sec = if rate > 0 { f64::from(sample_off) / f64::from(rate) } else { 0.0 };
        let extra = adtl_notes.get(&cid).map(|n| format!(" ({n})")).unwrap_or_default();
        loops_sec.push(format!("cue #{cid}"), format!("{label} @ {sample_off} ({sec:.3} s){extra}"));
        rep.markers.push(TimelineMarker {
            label,
            start_sec: sec,
            end_sec: None,
            start_sample: Some(u64::from(sample_off)),
            end_sample: None,
            kind: MarkerKind::Cue,
        });
    }
    if bytes.len() > end {
        let extra = bytes.len() - end;
        chunks.push_warn(tr!("RIFF 尾部多余字节", "Trailing bytes after RIFF"), format!("{extra} B"), Some(hex_preview(&bytes[end..], 24)));
    }
    rep.push_section(hdr);
    rep.push_section(loops_sec);
    rep.push_section(tags);
    rep.push_section(chunks);
    Some(rep)
}

/// 解码 WAV（RIFF）：支持无压缩 PCM / Float，以及经 `vnab_media.dll`（FFmpeg）的压缩 WAV（ADPCM / MP3-in-WAV 等）。
pub fn decode_wav(bytes: &[u8]) -> Result<(Audio, String)> {
    let (a, fmt, _) = decode_wav_with_inspect(bytes)?;
    Ok((a, fmt))
}

/// 解码 WAV 并同时返回完整的 RIFF 块/循环/Cue/标签检视报告。
pub fn decode_wav_with_inspect(bytes: &[u8]) -> Result<(Audio, String, InspectReport)> {
    ensure!(bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE"), "{}", tr!("不是 WAV", "Not a WAV file"));
    let riff = le32(bytes, 4).context(tr!("WAV 头不完整", "Truncated WAV header"))? as usize;
    let end = riff.checked_add(8).filter(|e| *e <= bytes.len()).with_context(|| {
        trf!("WAV 被截断：RIFF 头写的长度 {riff} 超出文件（{} 字节）", "Truncated WAV: the RIFF length {riff} runs past the file ({} bytes)", bytes.len())
    })?;
    let (mut fmt, mut data, mut smpl) = (None, None, None);
    let mut at = 12;
    while at < end {
        let (Some(id), Some(len)) = (bytes.get(at..at + 4).filter(|_| at + 8 <= end), le32(bytes, at + 4)) else {
            bail!("{}", trf!("WAV 第 {at} 字节：块头不完整", "WAV at byte {at}: truncated chunk header"));
        };
        let len = len as usize;
        let body = bytes.get(at + 8..).and_then(|b| b.get(..len)).filter(|_| at + 8 + len <= end).with_context(|| {
            trf!(
                "WAV 第 {at} 字节的块 {} 长 {len}，超出 RIFF 的范围",
                "WAV chunk {} at byte {at} ({len} bytes) runs past the RIFF chunk",
                String::from_utf8_lossy(id)
            )
        })?;
        let slot = match id {
            b"fmt " => Some(&mut fmt),
            b"data" => Some(&mut data),
            b"smpl" => Some(&mut smpl),
            _ => None,
        };
        if let Some(slot) = slot {
            ensure!(slot.is_none(), "{}", trf!("WAV 里有两个 {} 块", "The WAV has two {} chunks", String::from_utf8_lossy(id)));
            *slot = Some(body);
        }
        // 块按偶数字节对齐（最后一块的填充字节可以没有）。
        at = (at + 8 + len + (len & 1)).min(end);
    }
    let fmt = fmt.context(tr!("WAV 里没有 fmt 块", "The WAV has no fmt chunk"))?;
    let data = data.context(tr!("WAV 里没有 data 块", "The WAV has no data chunk"))?;
    let bad = || anyhow::anyhow!(tr!("WAV 的 fmt 块不完整", "Truncated fmt chunk"));
    let (mut tag, ch, rate) = (le16(fmt, 0).ok_or_else(bad)?, le16(fmt, 2).ok_or_else(bad)?, le32(fmt, 4).ok_or_else(bad)?);
    let (align, bits) = (le16(fmt, 12).ok_or_else(bad)?, le16(fmt, 14).ok_or_else(bad)?);
    if tag == 0xFFFE {
        ensure!(le16(fmt, 16).is_some_and(|n| n >= 22), "{}", tr!("WAV 的扩展格式块太短", "The WAV extensible format block is too short"));
        let guid = fmt.get(24..40).ok_or_else(bad)?;
        ensure!(
            guid.get(2..) == Some(&KS_GUID_TAIL[..]),
            "{}",
            trf!("无法识别 WAV 子格式 GUID：{}", "Unknown WAV sub-format GUID: {}", guid.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join("-"))
        );
        tag = le16(guid, 0).ok_or_else(bad)?;
    }
    ensure!(ch > 0 && rate > 0, "{}", tr!("声道数或采样率为 0", "Zero channels or sample rate"));
    let sample_fn: Option<fn(&[u8]) -> f32> = match (tag, bits) {
        (1, 8) => Some(|s| (f32::from(s[0]) - 128.0) / 128.0),
        (1, 16) => Some(|s| f32::from(i16::from_le_bytes([s[0], s[1]])) / 32768.0),
        (1, 24) => Some(|s| (i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8) as f32 / 8_388_608.0),
        (1, 32) => Some(|s| i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f32 / 2_147_483_648.0),
        (3, 32) => Some(|s| f32::from_le_bytes([s[0], s[1], s[2], s[3]])),
        (3, 64) => Some(|s| f64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]) as f32),
        _ => None,
    };
    let Some(sample) = sample_fn else {
        // 压缩 WAV（MS-ADPCM / IMA-ADPCM / MP3 / WMA 等）走 vnab_media.dll 的 FFmpeg 解码，同时保留完整 RIFF 块元数据。
        let (mut audio, codec_label, ff_rep) = crate::dll::decode_audio_ffmpeg(bytes)
            .with_context(|| trf!("这个压缩 WAV（编码 0x{tag:04X}，{bits} 位）无法解码", "Cannot decode compressed WAV (format 0x{tag:04X}, {bits}-bit)"))?;
        let mut format = format!("{}（{codec_label}）", wav_tag_name(tag));
        let frames = audio.frames() as u64;
        if let Some(s) = smpl
            && let Ok((range, note)) = sampler_loop(s, frames)
        {
            audio.loop_range = range;
            if let Some(n) = note {
                format = format!("{format} · {n}");
            }
        }
        let mut rep = inspect_wav(bytes, Some(frames)).context(tr!("WAV 块检视失败", "WAV chunk inspection failed"))?;
        rep.merge(ff_rep);
        return Ok((audio, format, rep));
    };
    let (ch, width) = (usize::from(ch), usize::from(bits / 8));
    ensure!(
        usize::from(align) == ch * width,
        "{}",
        trf!("WAV 的块对齐 {align} 不等于声道数 {ch} × 样本宽 {width}", "The WAV block align {align} is not channels {ch} × sample width {width}")
    );
    ensure!(
        data.len().is_multiple_of(ch * width),
        "{}",
        trf!("WAV 的 data 块长 {} 字节，不是整帧（每帧 {} 字节）", "The WAV data chunk ({} bytes) is not whole frames of {} bytes", data.len(), ch * width)
    );
    let frames = data.len() / (width * ch);
    let mut channels = vec![Vec::with_capacity(frames); ch];
    for frame in data.chunks_exact(width * ch) {
        for (c, s) in frame.chunks_exact(width).enumerate() {
            channels[c].push(sample(s));
        }
    }
    let mut format = if tag == 3 { trf!("浮点 {bits} 位", "float {bits}-bit") } else { trf!("PCM {bits} 位", "PCM {bits}-bit") };
    let loop_range = match smpl {
        Some(s) => {
            let (range, note) = sampler_loop(s, frames as u64)?;
            if let Some(n) = note {
                format = format!("{format} · {n}");
            }
            range
        }
        None => None,
    };
    let rep = inspect_wav(bytes, Some(frames as u64)).context(tr!("WAV 块检视失败", "WAV chunk inspection failed"))?;
    Ok((Audio { rate, channels, loop_range }, format, rep))
}

/// `smpl` 块的循环：一个向前循环时是 (起点, 终点之后)（帧）；别的循环（多个、往返、倒放）`Audio` 表示不了，写进说明。
/// 循环（帧）和说明。
type SamplerLoop = (Option<(u64, u64)>, Option<String>);

fn sampler_loop(s: &[u8], frames: u64) -> Result<SamplerLoop> {
    let bad = || anyhow::anyhow!(tr!("WAV 的 smpl 块不完整", "Truncated smpl chunk"));
    let n = le32(s, 28).ok_or_else(bad)? as usize;
    let extra = le32(s, 32).ok_or_else(bad)? as usize;
    ensure!(s.len() >= 36 + n * 24 + extra, "{}", tr!("WAV 的 smpl 块比它写的循环数短", "The smpl chunk is shorter than its loop count says"));
    let mut loops = Vec::with_capacity(n);
    for i in 0..n {
        let l = s.get(36 + i * 24..).ok_or_else(bad)?;
        let (kind, start, end) = (le32(l, 4).ok_or_else(bad)?, u64::from(le32(l, 8).ok_or_else(bad)?), u64::from(le32(l, 12).ok_or_else(bad)?));
        ensure!(
            start <= end && end < frames,
            "{}",
            trf!("WAV 的循环 {i}（{start}–{end}）超出声音（{frames} 帧）", "WAV loop {i} ({start}–{end}) runs past the sound ({frames} frames)")
        );
        loops.push((kind, start, end));
    }
    Ok(match loops.as_slice() {
        [] => (None, None),
        [(0, start, end)] => (Some((*start, end + 1)), None),
        _ => {
            let kinds = loops.iter().map(|l| l.0.to_string()).collect::<Vec<_>>().join(", ");
            let unit = if n == 1 { "loop" } else { "loops" };
            (None, Some(trf!("{n} 个循环（类型 {kinds}），暂不支持显示", "{n} {unit} (type {kinds}) not shown here")))
        }
    })
}

/// OGG 的页结构：能解的部分到哪里、结尾有什么不对（写进格式说明）、第一个与第二个包、页数与链接段数。
struct OggLayout {
    end: usize,
    warning: Option<String>,
    first: Vec<u8>,
    second: Option<Vec<u8>>,
    pages: usize,
    chains: usize,
    serials: Vec<u32>,
    last_granule: i64,
}

/// 按页走一遍（RFC 3533）：页头、段表、页体都要在文件里；页之间不能有别的东西。
fn ogg_layout(b: &[u8]) -> Result<OggLayout> {
    let mut at = 0;
    let mut streams: HashMap<u32, bool> = HashMap::new();
    let mut first: Option<Vec<u8>> = None;
    let mut second_buf: Vec<u8> = Vec::new();
    let mut second_done = false;
    let mut first_serial: Option<u32> = None;
    let mut warning = None;
    let mut pages = 0usize;
    let mut chains = 0usize;
    let mut serials: Vec<u32> = Vec::new();
    let mut last_granule = 0i64;
    while at < b.len() {
        let rest = &b[at..];
        let all_ended = !streams.is_empty() && streams.values().all(|e| *e);
        if !rest.starts_with(b"OggS") {
            if all_ended {
                let unit = if rest.len() == 1 { "byte" } else { "bytes" };
                warning = Some(trf!("流结束以后还有 {} 字节不属于 OGG（已忽略）", "{} {unit} after the end of the stream not OGG (ignored)", rest.len()));
                break;
            }
            if !b"OggS".starts_with(rest) {
                bail!("{}", trf!("OGG 第 {at} 字节不是页头", "OGG at byte {at}: not a page header"));
            }
        }
        let segs = rest.get(26).map(|n| usize::from(*n));
        let body = segs.and_then(|n| rest.get(27..27 + n)).map(|t| t.iter().map(|x| usize::from(*x)).sum::<usize>());
        let Some((segs, body)) = segs.zip(body).filter(|(n, body)| 27 + n + body <= rest.len()) else {
            warning = Some(trf!(
                "文件不完整：第 {at} 字节起的最后一页被截断，只解到它之前",
                "Incomplete file: the last page (from byte {at}) is cut off; decoded up to it"
            ));
            return Ok(OggLayout {
                end: at,
                warning,
                first: first.context(tr!("OGG 里一页完整的也没有", "No complete OGG page"))?,
                second: second_done.then_some(second_buf),
                pages,
                chains: chains.max(1),
                serials,
                last_granule,
            });
        };
        ensure!(rest[4] == 0, "{}", trf!("OGG 第 {at} 字节：未知的页版本 {}", "OGG at byte {at}: unknown page version {}", rest[4]));
        let flags = rest[5];
        if let Some(g) = rest.get(6..14).and_then(|s| s.first_chunk::<8>()) {
            let gv = i64::from_le_bytes(*g);
            if gv >= 0 {
                last_granule = gv;
            }
        }
        let serial = le32(rest, 14).context("OGG")?;
        if flags & 2 != 0 {
            if all_ended {
                streams.clear();
                chains += 1;
            } else if chains == 0 {
                chains = 1;
            }
            if !serials.contains(&serial) {
                serials.push(serial);
            }
            ensure!(
                streams.insert(serial, false).is_none(),
                "{}",
                trf!("OGG 第 {at} 字节：流 {serial:08X} 开始了两次", "OGG at byte {at}: stream {serial:08X} begins twice")
            );
        }
        let ended = streams
            .get_mut(&serial)
            .with_context(|| trf!("OGG 第 {at} 字节：流 {serial:08X} 没有开始页", "OGG at byte {at}: stream {serial:08X} has no beginning page"))?;
        ensure!(!*ended, "{}", trf!("OGG 第 {at} 字节：流 {serial:08X} 结束以后还有页", "OGG at byte {at}: stream {serial:08X} has pages after its end"));
        *ended = flags & 4 != 0;
        let table = &rest[27..27 + segs];
        let payload = &rest[27 + segs..27 + segs + body];
        if first.is_none() {
            let n = table
                .iter()
                .position(|x| *x < 255)
                .with_context(|| trf!("OGG 第 {at} 字节：第一个包跨了页", "OGG at byte {at}: the first packet spans pages"))?;
            let len: usize = table[..=n].iter().map(|x| usize::from(*x)).sum();
            first = Some(payload[..len].to_vec());
            first_serial = Some(serial);
            // 若第二包（Vorbis/Opus 注释包）也在第 0 页里，顺手提取
            let mut off = len;
            for &seg in &table[n + 1..] {
                let sl = usize::from(seg);
                if let Some(s) = payload.get(off..off + sl) {
                    second_buf.extend_from_slice(s);
                }
                off += sl;
                if seg < 255 {
                    second_done = true;
                    break;
                }
            }
        } else if !second_done && first_serial == Some(serial) {
            let mut off = 0usize;
            for &seg in table {
                let sl = usize::from(seg);
                if let Some(s) = payload.get(off..off + sl) {
                    second_buf.extend_from_slice(s);
                }
                off += sl;
                if seg < 255 {
                    second_done = true;
                    break;
                }
            }
        }
        pages += 1;
        at += 27 + segs + body;
    }
    let first = first.context(tr!("OGG 里一页也没有", "No OGG page"))?;
    if warning.is_none() && streams.values().any(|e| !*e) {
        warning = Some(tr!("最后一页没有结束标记（EOS），文件可能被截断", "The last page has no end-of-stream mark; the file may be cut off").to_owned());
    }
    Ok(OggLayout { end: at, warning, first, second: second_done.then_some(second_buf), pages, chains: chains.max(1), serials, last_granule })
}

/// 解析标准 VorbisComment / OpusTags 载荷（不含前导魔数），返回 `(vendor, [(KEY, VAL), ...])`。
fn parse_vorbis_comment_block(b: &[u8]) -> Option<(String, Vec<(String, String)>)> {
    let vlen = le32(b, 0)? as usize;
    let vendor = String::from_utf8_lossy(b.get(4..4 + vlen)?).into_owned();
    let mut pos = 4 + vlen;
    let count = le32(b, pos)? as usize;
    pos += 4;
    let mut out = Vec::with_capacity(count.min(256));
    for _ in 0..count.min(1024) {
        let len = le32(b, pos)? as usize;
        pos += 4;
        let raw = b.get(pos..pos.checked_add(len)?)?;
        pos += len;
        let s = String::from_utf8_lossy(raw);
        if let Some((k, v)) = s.split_once('=') {
            out.push((k.trim().to_owned(), v.to_owned()));
        } else {
            out.push((String::new(), s.into_owned()));
        }
    }
    Some((vendor, out))
}

/// 从 Vorbis Comments / OpusTags 提取标准循环点（`LOOPSTART` + `LOOPLENGTH` / `LOOPEND` / `LOOP_START` / `LOOP_END`）。
fn loop_from_comments(comments: &[(String, String)], total_frames: u64) -> Option<(u64, u64)> {
    let find_u64 = |names: &[&str]| -> Option<u64> {
        comments.iter().find(|(k, _)| names.iter().any(|n| k.eq_ignore_ascii_case(n))).and_then(|(_, v)| v.trim().parse::<u64>().ok())
    };
    let start = find_u64(&["LOOPSTART", "LOOP_START"])?;
    let end = if let Some(len) = find_u64(&["LOOPLENGTH", "LOOP_LENGTH"]) {
        start.saturating_add(len)
    } else if let Some(e) = find_u64(&["LOOPEND", "LOOP_END"]) {
        e
    } else {
        total_frames
    };
    let clamped_end = if total_frames > 0 { end.min(total_frames) } else { end };
    (start < clamped_end).then_some((start, clamped_end))
}

/// 仅扫描 OGG 头部与 Vorbis/Opus 标签（不解码全部 PCM），产出检视报告。
pub fn inspect_ogg(bytes: &[u8]) -> Option<InspectReport> {
    let layout = ogg_layout(bytes).ok()?;
    let codec = ogg_codec(&layout.first).ok()?;
    let mut rep = InspectReport::default();
    let mut csec = MetaSection::new("ogg_container", tr!("OGG 容器与流", "OGG Container & Stream"));
    csec.push(tr!("编码", "Codec"), format!("OGG {codec}"));
    csec.push(tr!("页数 / 链段", "Pages / chains"), format!("{} / {}", layout.pages, layout.chains));
    if !layout.serials.is_empty() {
        csec.push(tr!("流序列号", "Serial numbers"), layout.serials.iter().map(|s| format!("0x{s:08X}")).collect::<Vec<_>>().join(", "));
    }
    if layout.last_granule > 0 {
        csec.push(tr!("末页颗粒位置", "Last granule pos"), layout.last_granule.to_string());
    }
    if let Some(w) = &layout.warning {
        csec.push_warn(tr!("容器告警", "Container warning"), w, None);
        rep.warnings.push(w.clone());
    }
    let mut rate = 0u32;
    if codec == "Vorbis" && layout.first.len() >= 30 {
        let ver = rd_le32(&layout.first, 7);
        let ch = layout.first[11];
        rate = rd_le32(&layout.first, 12);
        let br_max = rd_le32(&layout.first, 16) as i32;
        let br_nom = rd_le32(&layout.first, 20) as i32;
        let br_min = rd_le32(&layout.first, 24) as i32;
        let bs0 = 1u32 << (layout.first[28] & 0x0F);
        let bs1 = 1u32 << (layout.first[28] >> 4);
        csec.push("Vorbis 版本", format!("v{ver}"));
        csec.push(tr!("声道 / 采样率", "Channels / sample rate"), format!("{ch} ch · {rate} Hz"));
        if br_nom > 0 {
            csec.push(tr!("标称码率", "Nominal bitrate"), format!("{} kbps", br_nom / 1000));
        }
        if br_min > 0 || br_max > 0 {
            csec.push(tr!("最小 / 最大码率", "Min / max bitrate"), format!("{} / {} kbps", br_min.max(0) / 1000, br_max.max(0) / 1000));
        }
        csec.push(tr!("块大小", "Block sizes"), format!("{bs0} / {bs1}"));
    } else if codec == "Vorbis" {
        csec.push_warn("Vorbis", format!("{} B (truncated ident header, expected >= 30 B)", layout.first.len()), None);
        rep.warnings.push(tr!("Vorbis 标识头截断", "Truncated Vorbis identification header").to_owned());
    } else if codec == "Opus" && layout.first.len() >= 19 {
        rate = 48_000;
        let ver = layout.first[8];
        let ch = layout.first[9];
        let pre_skip = rd_le16(&layout.first, 10);
        let in_rate = rd_le32(&layout.first, 12);
        let gain_q8 = rd_le16(&layout.first, 16) as i16;
        let family = layout.first[18];
        csec.push("OpusHead", format!("v{ver} · {ch} ch · pre_skip={pre_skip}"));
        if in_rate > 0 {
            csec.push(tr!("原始输入采样率", "Input sample rate"), format!("{in_rate} Hz（输出 48000 Hz）"));
        }
        csec.push(tr!("输出增益", "Output gain"), format!("{:+.2} dB", f64::from(gain_q8) / 256.0));
        csec.push(tr!("声道映射族", "Channel mapping family"), family.to_string());
    } else if codec == "Opus" {
        csec.push_warn("OpusHead", format!("{} B (truncated, expected >= 19 B)", layout.first.len()), None);
        rep.warnings.push(tr!("OpusHead 截断", "Truncated OpusHead").to_owned());
    }
    rep.push_section(csec);

    let comments_parsed = layout.second.as_deref().and_then(|pkt| {
        if let Some(rest) = pkt.strip_prefix(b"\x03vorbis") {
            parse_vorbis_comment_block(rest)
        } else if let Some(rest) = pkt.strip_prefix(b"OpusTags") {
            parse_vorbis_comment_block(rest)
        } else {
            None
        }
    });
    if let Some((vendor, comments)) = comments_parsed {
        let mut tsec = MetaSection::new("tags", tr!("Vorbis / Opus 标签", "Vorbis / Opus Tags"));
        if !vendor.is_empty() {
            tsec.push(tr!("编码器标识 (Vendor)", "Vendor"), vendor);
        }
        for (k, v) in &comments {
            if k.eq_ignore_ascii_case("METADATA_BLOCK_PICTURE") {
                tsec.push(k, format!("<base64 {} chars>", v.len()));
            } else {
                tsec.push(k, v);
            }
        }
        if let Some((s0, s1)) = loop_from_comments(&comments, layout.last_granule.max(0) as u64) {
            let t0 = if rate > 0 { s0 as f64 / f64::from(rate) } else { 0.0 };
            let t1 = if rate > 0 { s1 as f64 / f64::from(rate) } else { 0.0 };
            rep.markers.push(TimelineMarker {
                label: tr!("标签循环 (LOOPSTART)", "Tag Loop (LOOPSTART)").to_owned(),
                start_sec: t0,
                end_sec: Some(t1),
                start_sample: Some(s0),
                end_sample: Some(s1),
                kind: MarkerKind::Loop,
            });
        }
        rep.push_section(tsec);
    }
    Some(rep)
}

/// 第一个包的签名 → 编码。
fn ogg_codec(first: &[u8]) -> Result<&'static str> {
    Ok(match first {
        p if p.starts_with(b"\x01vorbis") => "Vorbis",
        p if p.starts_with(b"OpusHead") => "Opus",
        p if p.starts_with(b"Speex   ") => bail!("{}", tr!("OGG 里是 Speex，不支持", "The OGG holds Speex, which is not supported")),
        p if p.starts_with(b"\x7FFLAC") => bail!("{}", tr!("OGG 里是 FLAC，不支持", "The OGG holds FLAC, which is not supported")),
        p if p.starts_with(b"\x80theora") => bail!("{}", tr!("OGG 里是 Theora 影片，不是声音", "The OGG holds a Theora video, not a sound")),
        p => {
            let head: String = p.iter().take(8).map(|b| format!("{b:02X} ")).collect();
            bail!("{}", trf!("OGG 中的音频编码无法识别（首个数据包头 {head}）", "Unknown codec in the OGG (first packet starts with {head})"))
        }
    })
}

/// 解码 OGG Opus（FFmpeg，严格：坏包是错误；Opus 总是 48 kHz）。
fn decode_opus(bytes: &[u8], head: &[u8]) -> Result<Audio> {
    const RATE: u32 = 48_000;
    let bad = || anyhow::anyhow!(tr!("OpusHead 不完整", "Truncated OpusHead"));
    let version = *head.get(8).ok_or_else(bad)?;
    ensure!(version >> 4 == 0, "{}", trf!("未知的 Opus 版本 {version}", "Unknown Opus version {version}"));
    let ch = u16::from(*head.get(9).ok_or_else(bad)?);
    ensure!(ch > 0, "{}", tr!("Opus 头写的声道数是 0", "The Opus header says zero channels"));
    let mut d = crate::video::Decoder::open_any(Box::new(Cursor::new(bytes.to_vec())), RATE, ch)?;
    let n = usize::from(ch);
    let mut channels = vec![Vec::new(); n];
    while let Some(item) = d.next_item()? {
        if let crate::video::Item::Audio { samples, .. } = item {
            ensure!(samples.len().is_multiple_of(n), "Opus: {} samples / {n} channels", samples.len());
            for (i, s) in samples.into_iter().enumerate() {
                channels[i % n].push(s);
            }
        }
    }
    Ok(Audio { rate: RATE, channels, loop_range: None })
}

/// 解码 OGG Vorbis（lewton）。链在一起的几段声道数、采样率必须一样；自动识别 Vorbis Comments 中的循环标签。
fn decode_vorbis(bytes: &[u8]) -> Result<(Audio, Vec<(String, String)>)> {
    let mut r =
        lewton::inside_ogg::OggStreamReader::new(Cursor::new(bytes)).context(tr!("无法解析 OGG Vorbis 文件头", "Cannot read the OGG Vorbis headers"))?;
    let (ch, rate) = (r.ident_hdr.audio_channels, r.ident_hdr.audio_sample_rate);
    ensure!(ch > 0, "{}", tr!("声道数为 0", "Zero channels"));
    let comments = r.comment_hdr.comment_list.clone();
    let n = usize::from(ch);
    let mut channels = vec![Vec::new(); n];
    while let Some(packet) = r.read_dec_packet_itl().context(tr!("OGG 解码出错", "OGG decoding failed"))? {
        ensure!(
            (r.ident_hdr.audio_channels, r.ident_hdr.audio_sample_rate) == (ch, rate),
            "{}",
            tr!("OGG 里链着的几段声道数或采样率不一样", "The chained OGG streams differ in channels or sample rate")
        );
        ensure!(packet.len().is_multiple_of(n), "Vorbis: {} samples / {n} channels", packet.len());
        for (i, s) in packet.iter().enumerate() {
            channels[i % n].push(f32::from(*s) / 32768.0);
        }
    }
    let frames = channels.first().map_or(0, Vec::len) as u64;
    let loop_range = loop_from_comments(&comments, frames);
    Ok((Audio { rate, channels, loop_range }, comments))
}

/// 解码整个 OGG（Vorbis、Opus），返回声音和格式说明（结尾不完整时说明里写着）。
pub fn decode_ogg(bytes: &[u8]) -> Result<(Audio, String)> {
    let (a, fmt, _) = decode_ogg_with_inspect(bytes)?;
    Ok((a, fmt))
}

/// 解码整个 OGG 并产出完整容器、编码器头、Vorbis Comments / OpusTags 与循环标记报告。
pub fn decode_ogg_with_inspect(bytes: &[u8]) -> Result<(Audio, String, InspectReport)> {
    let layout = ogg_layout(bytes)?;
    let codec = ogg_codec(&layout.first)?;
    let usable = bytes.get(..layout.end).unwrap_or(bytes);
    let mut audio = if codec == "Opus" {
        let mut a = decode_opus(usable, &layout.first)?;
        if let Some(pkt) = layout.second.as_deref()
            && let Some(rest) = pkt.strip_prefix(b"OpusTags")
            && let Some((_, comments)) = parse_vorbis_comment_block(rest)
        {
            a.loop_range = loop_from_comments(&comments, a.frames() as u64);
        }
        a
    } else {
        decode_vorbis(usable)?.0
    };
    let mut rep = inspect_ogg(bytes).context(tr!("OGG 头部检视失败", "OGG header inspection failed"))?;
    if let Some((s0, s1)) = audio.loop_range
        && rep.markers.is_empty()
    {
        rep.markers.push(TimelineMarker {
            label: tr!("标签循环 (LOOPSTART)", "Tag Loop (LOOPSTART)").to_owned(),
            start_sec: s0 as f64 / f64::from(audio.rate.max(1)),
            end_sec: Some(s1 as f64 / f64::from(audio.rate.max(1))),
            start_sample: Some(s0),
            end_sample: Some(s1),
            kind: MarkerKind::Loop,
        });
    }
    let _ = &mut audio;
    let format = match &layout.warning {
        Some(w) => format!("OGG {codec}（{w}）"),
        None => format!("OGG {codec}"),
    };
    Ok((audio, format, rep))
}

/// 解码整个 OGG（Vorbis、Opus）；格式说明见 [`decode_ogg`]。
pub fn decode(bytes: &[u8]) -> Result<Audio> {
    decode_ogg(bytes).map(|x| x.0)
}

/// 频率轴刻度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Scale {
    Log,
    Mel,
    Linear,
}

impl Scale {
    pub const ALL: [Self; 3] = [Self::Log, Self::Mel, Self::Linear];

    pub fn name(self) -> &'static str {
        match self {
            Self::Log => tr!("对数", "Log"),
            Self::Mel => "Mel",
            Self::Linear => tr!("线性", "Linear"),
        }
    }

    /// 频率 → 纵轴位置（0 = 底，1 = 顶）。对数刻度从 20 Hz 起（Nyquist ≤ 20 Hz 时退回线性）。
    pub fn position(self, f: f32, nyquist: f32) -> f32 {
        if nyquist <= 0.0 {
            return 0.0;
        }
        let mel = |f: f32| 2595.0 * (1.0 + f / 700.0).log10();
        match self {
            Self::Log if nyquist <= 20.0 => (f / nyquist).clamp(0.0, 1.0),
            Self::Log => ((f.max(20.0) / 20.0).ln() / (nyquist / 20.0).ln()).clamp(0.0, 1.0),
            Self::Mel => (mel(f.max(0.0)) / mel(nyquist)).clamp(0.0, 1.0),
            Self::Linear => (f / nyquist).clamp(0.0, 1.0),
        }
    }

    fn frequency(self, t: f32, nyquist: f32) -> f32 {
        if nyquist <= 0.0 {
            return 0.0;
        }
        match self {
            Self::Log if nyquist <= 20.0 => t * nyquist,
            Self::Log => 20.0 * (nyquist / 20.0).powf(t),
            Self::Mel => {
                let m = t * 2595.0 * (1.0 + nyquist / 700.0).log10();
                700.0 * (10f32.powf(m / 2595.0) - 1.0)
            }
            Self::Linear => t * nyquist,
        }
    }
}

/// 256 级 inferno 颜色查找表（RGBA8）。
static INFERNO_LUT: LazyLock<[[u8; 4]; 256]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let [r, g, b] = inferno(i as f32 / 255.0);
        [r, g, b, 255]
    })
});

const SPECTRO_N: usize = 4096;

struct SpectroPlan {
    fft: Arc<dyn rustfft::Fft<f32>>,
    window: Vec<f32>,
    scratch_len: usize,
}

static SPECTRO_PLAN: OnceLock<SpectroPlan> = OnceLock::new();

fn spectro_plan() -> &'static SpectroPlan {
    SPECTRO_PLAN.get_or_init(|| {
        let fft = FftPlanner::<f32>::new().plan_fft_forward(SPECTRO_N);
        let scratch_len = fft.get_inplace_scratch_len();
        let window = (0..SPECTRO_N).map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / (SPECTRO_N - 1) as f32).cos()).collect();
        SpectroPlan { fft, window, scratch_len }
    })
}

/// 频谱图：每个声道一张，上下排列。亮度按整首的最大值归一（dB rel.，显示 90 dB 范围）。
pub fn spectrogram(audio: &Audio, width: usize, scale: Scale) -> Rgba {
    const N: usize = SPECTRO_N;
    const H: usize = 300;
    const RANGE: f32 = 90.0;
    let ch = audio.channels.len();
    if ch == 0 || width == 0 {
        return Rgba::default();
    }
    let frames = audio.frames();
    let plan = spectro_plan();
    let nyquist = audio.rate as f32 / 2.0;
    let eff_scale = if scale == Scale::Log && nyquist <= 20.0 { Scale::Linear } else { scale };
    let half = N / 2;
    // 每一行（自上而下）覆盖的 bin 区间，取区间内最大值。
    let rows: Vec<(usize, usize)> = (0..H)
        .map(|y| {
            let t0 = 1.0 - (y as f32 + 1.0) / H as f32;
            let t1 = 1.0 - y as f32 / H as f32;
            let (r0, r1) = if nyquist > 0.0 { (eff_scale.frequency(t0, nyquist) / nyquist, eff_scale.frequency(t1, nyquist) / nyquist) } else { (t0, t1) };
            let a = ((r0 * half as f32) as usize).min(half - 1);
            let b = ((r1 * half as f32).ceil() as usize).clamp(a + 1, half);
            (a, b)
        })
        .collect();
    // 按列（声道 × x）并行计算 FFT 与各行分贝值，每个工作线程复用一组输入/临时缓冲。
    let mut cols = vec![0f32; ch * width * H];
    let peak = cols
        .par_chunks_mut(H)
        .enumerate()
        .map_init(
            || (vec![Complex::new(0f32, 0f32); N], vec![Complex::new(0f32, 0f32); plan.scratch_len]),
            |(buf, scratch), (col_idx, col)| {
                let c = col_idx / width;
                let x = col_idx % width;
                let data = &audio.channels[c];
                let center = (x as f64 + 0.5) / width as f64 * frames as f64;
                let start = center as isize - half as isize;
                for (i, b) in buf.iter_mut().enumerate() {
                    let at = start + i as isize;
                    let s = if at >= 0 && (at as usize) < data.len() { data[at as usize] } else { 0.0 };
                    *b = Complex::new(s * plan.window[i], 0.0);
                }
                plan.fft.process_with_scratch(buf, scratch);
                let mut col_peak = f32::MIN;
                for (y, &(a, b)) in rows.iter().enumerate() {
                    let mag = buf[a..b].iter().map(|v| v.norm_sqr()).fold(0f32, f32::max).sqrt();
                    let d = db(mag);
                    col_peak = col_peak.max(d);
                    col[y] = d;
                }
                col_peak
            },
        )
        .reduce(|| f32::MIN, f32::max);
    let gap = 8;
    let height = ch * H + (ch - 1) * gap;
    let lut = &*INFERNO_LUT;
    let mut img = Rgba { width, height, pixels: [10u8, 10, 16, 255].repeat(width * height) };
    for c in 0..ch {
        for y in 0..H {
            for x in 0..width {
                let v = ((cols[(c * width + x) * H + y] - peak + RANGE) / RANGE).clamp(0.0, 1.0);
                let at = ((c * (H + gap) + y) * width + x) * 4;
                if let Some(px) = img.pixels.get_mut(at..at + 4) {
                    let idx = ((v * 255.0 + 0.5) as usize).min(255);
                    px.copy_from_slice(&lut[idx]);
                }
            }
        }
    }
    img
}

/// 近似 inferno 配色（黑 → 紫 → 橙 → 黄白）。
fn inferno(t: f32) -> [u8; 3] {
    const STOPS: [(f32, [f32; 3]); 6] = [
        (0.0, [0.0, 0.0, 4.0]),
        (0.25, [66.0, 10.0, 104.0]),
        (0.5, [147.0, 38.0, 103.0]),
        (0.7, [221.0, 81.0, 58.0]),
        (0.85, [252.0, 165.0, 10.0]),
        (1.0, [252.0, 255.0, 164.0]),
    ];
    let t = t.clamp(0.0, 1.0);
    let i = STOPS.iter().position(|(s, _)| *s >= t).unwrap_or(STOPS.len() - 1).max(1);
    let (t0, c0) = STOPS[i - 1];
    let (t1, c1) = STOPS[i];
    let k = if t1 > t0 { (t - t0) / (t1 - t0) } else { 0.0 };
    let m = |a: f32, b: f32| (a + (b - a) * k) as u8;
    [m(c0[0], c1[0]), m(c0[1], c1[1]), m(c0[2], c1[2])]
}

/// 播放器：cpal 输出流，位置用原采样率的帧号（f64 位模式存进原子量）。
pub struct Player {
    _stream: cpal::Stream,
    position: Arc<AtomicU64>,
    /// 待生效的跳转请求（帧号 f64 位模式；NaN = 无请求），避免被回调写回旧位置覆盖。
    seek_req: Arc<AtomicU64>,
    playing: Arc<AtomicBool>,
    /// 放到头接着循环（优先用 `Audio::loop_range`，否则从头，在输出回调里接上，不停顿）。
    looping: Arc<AtomicBool>,
    /// 放到头自己停下了（[`Self::take_ended`]）。
    ended: Arc<AtomicBool>,
    rate: u32,
    total: usize,
}

/// 输出回调用到的播放状态。
struct State {
    pos: Arc<AtomicU64>,
    seek_req: Arc<AtomicU64>,
    play: Arc<AtomicBool>,
    looping: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
}

impl Player {
    pub fn new(audio: Arc<Audio>) -> Result<Self> {
        let host = cpal::default_host();
        let device = host.default_output_device().context(tr!("没有可用的音频输出设备", "No audio output device available"))?;
        let config = device.default_output_config().context(tr!("读取音频输出设置失败", "Failed to read the audio output config"))?;
        let out_rate = config.sample_rate() as f64;
        let out_ch = usize::from(config.channels());
        let stream_config = config.config();
        let position = Arc::new(AtomicU64::new(0f64.to_bits()));
        let seek_req = Arc::new(AtomicU64::new(f64::NAN.to_bits()));
        let playing = Arc::new(AtomicBool::new(false));
        let (looping, ended) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let state = State { pos: position.clone(), seek_req: seek_req.clone(), play: playing.clone(), looping: looping.clone(), ended: ended.clone() };
        let src = audio.clone();
        let step = f64::from(src.rate) / out_rate;
        let total = src.frames();
        let err = |e| eprintln!("{}", trf!("音频输出出错：{e}", "Audio output error: {e}"));
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => {
                device.build_output_stream::<f32, _, _>(stream_config, move |out, _| fill(out, out_ch, &src, &state, step, |x| x), err, None)
            }
            cpal::SampleFormat::I16 => device.build_output_stream::<i16, _, _>(
                stream_config,
                move |out, _| fill(out, out_ch, &src, &state, step, |x| (x.clamp(-1.0, 1.0) * 32767.0) as i16),
                err,
                None,
            ),
            other => bail!(trf!("不支持的输出采样格式 {other:?}", "Unsupported output sample format {other:?}")),
        }
        .context(tr!("打开音频输出失败", "Failed to open the audio output"))?;
        stream.play().context(tr!("启动音频输出失败", "Failed to start the audio output"))?;
        Ok(Self { _stream: stream, position, seek_req, playing, looping, ended, rate: audio.rate, total })
    }

    pub fn set_looping(&self, on: bool) {
        self.looping.store(on, Ordering::Release);
    }

    /// 上次问过以后是不是放到头自己停下了。
    pub fn take_ended(&self) -> bool {
        self.ended.swap(false, Ordering::AcqRel)
    }

    pub fn playing(&self) -> bool {
        self.playing.load(Ordering::Acquire)
    }

    pub fn set_playing(&self, on: bool) {
        if on && self.total > 0 && self.seconds() >= self.total as f64 / f64::from(self.rate.max(1)) - 0.01 {
            self.seek(0.0);
        }
        self.playing.store(on, Ordering::Release);
    }

    pub fn seconds(&self) -> f64 {
        let req = f64::from_bits(self.seek_req.load(Ordering::Acquire));
        let pos = if req.is_nan() { f64::from_bits(self.position.load(Ordering::Acquire)) } else { req };
        pos / f64::from(self.rate.max(1))
    }

    pub fn seek(&self, seconds: f64) {
        if !seconds.is_finite() {
            return;
        }
        let f = (seconds * f64::from(self.rate)).clamp(0.0, self.total as f64);
        self.seek_req.store(f.to_bits(), Ordering::Release);
        self.position.store(f.to_bits(), Ordering::Release);
    }
}

/// 写入一帧输出样本：单声道复制到所有输出声道，多声道按序对应，超出源声道数填静音。
fn write_frame<T: Copy + Default>(frame: &mut [T], src: &Audio, i: usize, j: usize, k: f32, conv: &impl Fn(f32) -> T) {
    if src.channels.len() == 1 {
        let data = &src.channels[0];
        let v = conv(data[i] + (data[j] - data[i]) * k);
        frame.fill(v);
        return;
    }
    for (c, o) in frame.iter_mut().enumerate() {
        if let Some(data) = src.channels.get(c) {
            *o = conv(data[i] + (data[j] - data[i]) * k);
        } else {
            *o = T::default();
        }
    }
}

/// 填输出缓冲：线性插值重采样；单声道复制到所有输出声道，多声道按序对应（多余声道填静音）。
/// 放到头：循环开启时优先在合法 `Audio::loop_range` `[a, b)` 内回绕，否则回到 0；不循环则停下并记下“放完了”。
fn fill<T: Copy + Default>(out: &mut [T], out_ch: usize, src: &Audio, s: &State, step: f64, conv: impl Fn(f32) -> T) {
    let req = f64::from_bits(s.seek_req.swap(f64::NAN.to_bits(), Ordering::AcqRel));
    if !req.is_nan() {
        s.pos.store(req.to_bits(), Ordering::Release);
    }
    if !s.play.load(Ordering::Acquire) {
        out.fill(T::default());
        return;
    }
    let total = src.channels.iter().map(Vec::len).min().unwrap_or(0);
    if out_ch == 0 || src.channels.is_empty() || total == 0 {
        out.fill(T::default());
        if s.play.swap(false, Ordering::AcqRel) {
            s.ended.store(true, Ordering::Release);
        }
        return;
    }
    let mut p = if !req.is_nan() { req } else { f64::from_bits(s.pos.load(Ordering::Acquire)) };
    if !p.is_finite() || p < 0.0 {
        p = 0.0;
    }
    let loop_bounds = src.loop_range.filter(|&(a, b)| a < b && (b as usize) <= total).map(|(a, b)| (a as usize, b as usize));
    let mut stopped = false;
    for frame in out.chunks_mut(out_ch) {
        let looping = s.looping.load(Ordering::Acquire);
        if looping {
            let (la, lb) = loop_bounds.unwrap_or((0, total));
            let (af, bf) = (la as f64, lb as f64);
            if p >= bf {
                p = af + (p - af).rem_euclid(bf - af);
            }
            let i = (p as usize).min(total - 1);
            let j = if i + 1 >= lb && i >= la {
                la
            } else if i + 1 < total {
                i + 1
            } else {
                la
            };
            let k = (p - i as f64).clamp(0.0, 1.0) as f32;
            write_frame(frame, src, i, j, k, &conv);
            p += step;
        } else {
            let i = p as usize;
            if i >= total {
                frame.fill(T::default());
                if !stopped {
                    stopped = true;
                    s.play.store(false, Ordering::Release);
                    s.ended.store(true, Ordering::Release);
                }
                continue;
            }
            let j = (i + 1).min(total - 1);
            let k = (p - i as f64).clamp(0.0, 1.0) as f32;
            write_frame(frame, src, i, j, k, &conv);
            p += step;
        }
    }
    if f64::from_bits(s.seek_req.load(Ordering::Acquire)).is_nan() {
        s.pos.store(p.min(total as f64).to_bits(), Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn decodes_aiff_and_au_samples() {
        // Minimal 16-bit BE stereo AIFF (2 frames at 44100 Hz)
        let mut aiff = Vec::new();
        aiff.extend_from_slice(b"FORM");
        aiff.extend_from_slice(&0u32.to_be_bytes());
        aiff.extend_from_slice(b"AIFF");
        // COMM chunk: 18 bytes
        aiff.extend_from_slice(b"COMM");
        aiff.extend_from_slice(&18u32.to_be_bytes());
        aiff.extend_from_slice(&2u16.to_be_bytes()); // 2 ch
        aiff.extend_from_slice(&2u32.to_be_bytes()); // 2 frames
        aiff.extend_from_slice(&16u16.to_be_bytes()); // 16-bit
        // 44100 Hz in 80-bit IEEE extended: 0x400E, 0xAC44000000000000
        aiff.extend_from_slice(&[0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]);
        // SSND chunk: 8 + 8 = 16 bytes
        aiff.extend_from_slice(b"SSND");
        aiff.extend_from_slice(&16u32.to_be_bytes());
        aiff.extend_from_slice(&0u32.to_be_bytes());
        aiff.extend_from_slice(&0u32.to_be_bytes());
        for s in [16384i16, -16384i16, 0i16, 32767i16] {
            aiff.extend_from_slice(&s.to_be_bytes());
        }
        let body_len = (aiff.len() - 8) as u32;
        aiff[4..8].copy_from_slice(&body_len.to_be_bytes());
        let (au, fmt, rep) = super::decode_any_with_inspect(&aiff).unwrap();
        assert_eq!(au.rate, 44100);
        assert_eq!(au.channels.len(), 2);
        assert_eq!(au.frames(), 2);
        assert!((au.channels[0][0] - 0.5).abs() < 1e-3);
        assert!((au.channels[1][0] + 0.5).abs() < 1e-3);
        assert!(fmt.contains("AIFF"));
        assert!(!rep.is_empty());

        // Minimal 16-bit BE mono Sun AU (2 frames at 48000 Hz)
        let mut snd = Vec::new();
        snd.extend_from_slice(b".snd");
        snd.extend_from_slice(&24u32.to_be_bytes());
        snd.extend_from_slice(&4u32.to_be_bytes());
        snd.extend_from_slice(&3u32.to_be_bytes()); // PCM16 BE
        snd.extend_from_slice(&48000u32.to_be_bytes());
        snd.extend_from_slice(&1u32.to_be_bytes());
        snd.extend_from_slice(&16384i16.to_be_bytes());
        snd.extend_from_slice(&(-16384i16).to_be_bytes());
        let (au2, fmt2, rep2) = super::decode_any_with_inspect(&snd).unwrap();
        assert_eq!((au2.rate, au2.channels.len(), au2.frames()), (48000, 1, 2));
        assert!((au2.channels[0][0] - 0.5).abs() < 1e-3);
        assert!(fmt2.contains("AU"));
        assert!(!rep2.is_empty());
    }

    use super::*;

    /// 一个 WAV：fmt（编码、声道、采样率、对齐、位数）、data，再加别的块。
    fn wav(tag: u16, ch: u16, align: u16, bits: u16, data: &[u8], extra: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut fmt = Vec::new();
        for v in [tag, ch] {
            fmt.extend(v.to_le_bytes());
        }
        fmt.extend(8000u32.to_le_bytes());
        fmt.extend((8000u32 * u32::from(align)).to_le_bytes());
        fmt.extend(align.to_le_bytes());
        fmt.extend(bits.to_le_bytes());
        let mut body = b"WAVE".to_vec();
        let mut chunk = |id: &[u8; 4], b: &[u8]| {
            body.extend(id);
            body.extend((b.len() as u32).to_le_bytes());
            body.extend(b);
            if b.len() % 2 == 1 {
                body.push(0);
            }
        };
        chunk(b"fmt ", &fmt);
        chunk(b"data", data);
        for (id, b) in extra {
            chunk(id, b);
        }
        let mut out = b"RIFF".to_vec();
        out.extend((body.len() as u32).to_le_bytes());
        out.extend(body);
        out
    }

    fn smpl(loops: &[(u32, u32, u32)]) -> Vec<u8> {
        let mut s = vec![0u8; 28];
        s.extend((loops.len() as u32).to_le_bytes());
        s.extend(0u32.to_le_bytes());
        for (kind, a, b) in loops {
            for v in [0, *kind, *a, *b, 0, 0] {
                s.extend(v.to_le_bytes());
            }
        }
        s
    }

    fn err(r: Result<(Audio, String)>) -> String {
        format!("{:#}", r.err().unwrap_or_else(|| anyhow::anyhow!("ok")))
    }

    #[test]
    fn wav_reads_and_loops() {
        let pcm: Vec<u8> = [0i16, 16384, -16384, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
        let (a, f) = decode_any(&wav(1, 2, 4, 16, &pcm, &[(b"smpl", smpl(&[(0, 0, 1)]))])).unwrap();
        assert_eq!((a.rate, a.channels.len(), a.frames(), a.loop_range), (8000, 2, 2, Some((0, 2))));
        assert_eq!(a.channels[1][0], 0.5);
        assert!(f.contains("16"));
        // 两个循环：表示不了，写进说明。
        let (a, f) = decode_wav(&wav(1, 2, 4, 16, &pcm, &[(b"smpl", smpl(&[(0, 0, 0), (1, 0, 1)]))])).unwrap();
        assert!(a.loop_range.is_none() && f.contains("2"), "{f}");
        // 扩展格式：GUID 对的照读，不对的报错。
        let mut ext = wav(0xFFFE, 1, 2, 16, &[1, 0], &[]);
        let fmt_at = 20;
        let mut tail = 22u16.to_le_bytes().to_vec();
        tail.extend([16, 0, 4, 0, 0, 0]);
        tail.extend([1, 0]);
        tail.extend(KS_GUID_TAIL);
        ext.splice(fmt_at + 16..fmt_at + 16, tail.clone());
        ext[16..20].copy_from_slice(&40u32.to_le_bytes());
        let riff = (ext.len() - 8) as u32;
        ext[4..8].copy_from_slice(&riff.to_le_bytes());
        assert_eq!(decode_wav(&ext).unwrap().0.frames(), 1);
        let mut wrong = ext.clone();
        let last = fmt_at + 39;
        wrong[last] ^= 1;
        assert!(err(decode_wav(&wrong)).contains("GUID"));
    }

    #[test]
    fn wav_errors() {
        let pcm = [0u8; 8];
        // 截断：RIFF 写的比文件长。
        let w = wav(1, 2, 4, 16, &pcm, &[]);
        assert!(err(decode_wav(&w[..w.len() - 2])).contains("截断") || err(decode_wav(&w[..w.len() - 2])).contains("Truncated"));
        // 块对齐和声道 × 样本宽对不上（24 位装在 32 位里却写 24 位）。
        assert!(err(decode_wav(&wav(1, 2, 8, 24, &pcm, &[]))).contains('8'));
        // data 不是整帧。
        assert!(!err(decode_wav(&wav(1, 2, 4, 16, &[0; 6], &[]))).is_empty());
        assert!(decode_wav(&wav(1, 2, 4, 16, &[0; 6], &[])).is_err());
        // 循环超出声音。
        assert!(decode_wav(&wav(1, 2, 4, 16, &pcm, &[(b"smpl", smpl(&[(0, 0, 9)]))])).is_err());
        // 两个 data。
        assert!(decode_wav(&wav(1, 2, 4, 16, &pcm, &[(b"data", vec![0; 4])])).is_err());
        // 压缩的。
        assert!(decode_wav(&wav(2, 1, 2, 4, &pcm, &[])).is_err());
        assert!(decode_any(b"ID3\x03").is_err());
    }

    /// 一页：标志、序列号、各段。
    fn page(flags: u8, serial: u32, packets: &[&[u8]]) -> Vec<u8> {
        let mut table = Vec::new();
        let mut body: Vec<u8> = Vec::new();
        for p in packets {
            let mut n = p.len();
            while n >= 255 {
                table.push(255);
                n -= 255;
            }
            table.push(n as u8);
            body.extend(*p);
        }
        let mut out = b"OggS\0".to_vec();
        out.push(flags);
        out.extend([0u8; 8]);
        out.extend(serial.to_le_bytes());
        out.extend([0u8; 8]);
        out.push(table.len() as u8);
        out.extend(table);
        out.extend(body);
        out
    }

    #[test]
    fn ogg_layout_and_codec() {
        let head: &[u8] = b"OpusHead\x01\x02";
        let whole = [page(2, 7, &[head]), page(0, 7, &[b"abc"]), page(4, 7, &[b"de"])].concat();
        let l = ogg_layout(&whole).unwrap();
        assert_eq!((l.end, l.warning.is_none(), ogg_codec(&l.first).unwrap()), (whole.len(), true, "Opus"));
        // 最后一页被截断：解到它之前，并说明。
        let l = ogg_layout(&whole[..whole.len() - 1]).unwrap();
        assert!(l.end < whole.len() && l.warning.is_some());
        // 没有 EOS。
        let open = [page(2, 7, &[head]), page(0, 7, &[b"abc"])].concat();
        assert!(ogg_layout(&open).unwrap().warning.is_some());
        // 结束以后的多余数据：说明，不算进去。
        let mut tail = whole.clone();
        tail.extend(b"junk");
        let l = ogg_layout(&tail).unwrap();
        assert!(l.end == whole.len() && l.warning.is_some());
        // 中间不是页头、没有开始页、结束后还有页：错误。
        let mut broken = whole.clone();
        broken.splice(page(2, 7, &[head]).len()..page(2, 7, &[head]).len(), *b"XXXX");
        assert!(ogg_layout(&broken).is_err());
        assert!(ogg_layout(&page(0, 7, &[head])).is_err());
        assert!(ogg_layout(&[whole.clone(), page(0, 7, &[b"x"])].concat()).is_err());
        // 编码：认得的、不支持的、不认识的。
        assert_eq!(ogg_codec(b"\x01vorbis...").unwrap(), "Vorbis");
        assert!(ogg_codec(b"Speex   x").is_err() && ogg_codec(b"\x7FFLAC").is_err() && ogg_codec(b"what").is_err());
        assert!(decode_opus(&whole, b"OpusHead\x01\x00").is_err());
        assert!(decode_opus(&whole, b"OpusHead\x10\x02").is_err());
        // RFC 3533 链接流（复用同一序列号）合法。
        let chained = [whole.clone(), whole.clone()].concat();
        let lc = ogg_layout(&chained).unwrap();
        assert_eq!((lc.end, lc.warning.is_none()), (chained.len(), true));
        // EOS 后跟 1..3 字节的 "OggS" 前缀：按尾部多余字节提示，而不是误报截断页。
        let mut short_tail = whole.clone();
        short_tail.extend(b"Og");
        let lt = ogg_layout(&short_tail).unwrap();
        assert_eq!(lt.end, whole.len());
        assert!(lt.warning.as_deref().is_some_and(|w| w.contains('2')));
    }

    #[test]
    fn fill_loop_range_seek_and_channels() {
        let make_state = || State {
            pos: Arc::new(AtomicU64::new(0f64.to_bits())),
            seek_req: Arc::new(AtomicU64::new(f64::NAN.to_bits())),
            play: Arc::new(AtomicBool::new(true)),
            looping: Arc::new(AtomicBool::new(true)),
            ended: Arc::new(AtomicBool::new(false)),
        };
        // loop_range = [2, 5)：前奏 0, 1 后在 2, 3, 4 循环。
        let a = Audio { rate: 48_000, channels: vec![vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0]], loop_range: Some((2, 5)) };
        let s = make_state();
        let mut out = vec![0f32; 9];
        fill(&mut out, 1, &a, &s, 1.0, |x| x);
        assert_eq!(out, vec![0.0, 1.0, 2.0, 3.0, 4.0, 2.0, 3.0, 4.0, 2.0]);

        // seek_req 原子生效，不会被旧 pos 覆盖。
        s.seek_req.store(1.0f64.to_bits(), Ordering::Release);
        let mut out2 = vec![0f32; 4];
        fill(&mut out2, 1, &a, &s, 1.0, |x| x);
        assert_eq!(out2, vec![1.0, 2.0, 3.0, 4.0]);

        // 2 声道输出到 6 声道（5.1）：前两声道按序映射，其余填静音 0.0。
        let stereo = Audio { rate: 48_000, channels: vec![vec![0.25, 0.5], vec![-0.25, -0.5]], loop_range: None };
        let s51 = make_state();
        s51.looping.store(false, Ordering::Release);
        let mut out51 = vec![9.0f32; 12];
        fill(&mut out51, 6, &stereo, &s51, 1.0, |x| x);
        assert_eq!(out51, vec![0.25, -0.25, 0.0, 0.0, 0.0, 0.0, 0.5, -0.5, 0.0, 0.0, 0.0, 0.0]);

        // 单声道输出到 6 声道：复制到全部声道。
        let mono = Audio { rate: 48_000, channels: vec![vec![0.75]], loop_range: None };
        let sm = make_state();
        sm.looping.store(false, Ordering::Release);
        let mut outm = vec![0.0f32; 6];
        fill(&mut outm, 6, &mono, &sm, 1.0, |x| x);
        assert_eq!(outm, vec![0.75; 6]);

        // 0 声道 / 空音频不 panic，并正确置 ended。
        let empty = Audio { rate: 48_000, channels: Vec::new(), loop_range: None };
        let se = make_state();
        let mut oute = vec![1.0f32; 4];
        fill(&mut oute, 2, &empty, &se, 1.0, |x| x);
        assert_eq!(oute, vec![0.0; 4]);
        assert!(!se.play.load(Ordering::Acquire) && se.ended.load(Ordering::Acquire));
    }

    #[test]
    fn spectrogram_guards_edge_cases() {
        let empty = Audio { rate: 44_100, channels: Vec::new(), loop_range: None };
        assert_eq!(spectrogram(&empty, 16, Scale::Log).pixels.len(), 0);
        let low = Audio { rate: 20, channels: vec![vec![0.1; 16]], loop_range: None };
        assert_eq!(spectrogram(&low, 0, Scale::Log).pixels.len(), 0);
        for scale in Scale::ALL {
            let img = spectrogram(&low, 4, scale);
            assert_eq!((img.width, img.height, img.pixels.len()), (4, 300, 4 * 300 * 4));
            assert!(scale.position(5.0, 10.0).is_finite());
            assert!(scale.position(5.0, 0.0).is_finite());
        }
    }

    #[test]
    fn encode_wav_f32_and_pcm16_roundtrip_with_loop() {
        let src = Audio { rate: 44_100, channels: vec![vec![0.0, 0.5, -0.5, -1.0, 0.25], vec![-0.25, 0.75, 0.0, 0.5, -0.75]], loop_range: Some((1, 4)) };

        // 32 位浮点 WAV 往返在采样值与 loop_range 上逐位精确一致。
        let wav_f32 = encode_wav_f32(&src).unwrap();
        let (dec_f32, fmt_f32) = decode_any(&wav_f32).unwrap();
        assert_eq!(dec_f32.rate, src.rate);
        assert_eq!(dec_f32.loop_range, Some((1, 4)));
        assert_eq!(dec_f32.channels, src.channels);
        assert!(fmt_f32.contains("32"), "{fmt_f32}");

        // 16 位 PCM 往返精确保留二进有理采样值与 loop_range。
        let wav_pcm16 = encode_wav_pcm16(&src).unwrap();
        let (dec_pcm16, fmt_pcm16) = decode_any(&wav_pcm16).unwrap();
        assert_eq!(dec_pcm16.rate, src.rate);
        assert_eq!(dec_pcm16.loop_range, Some((1, 4)));
        assert_eq!(dec_pcm16.channels, src.channels);
        assert!(fmt_pcm16.contains("16"), "{fmt_pcm16}");

        // 未设置 loop_range 时解码结果应保持 loop_range == None。
        let no_loop = Audio { rate: 22_050, channels: vec![vec![0.125, -0.125]], loop_range: None };
        let (dec_nl, _) = decode_wav(&encode_wav_pcm16(&no_loop).unwrap()).unwrap();
        assert_eq!(dec_nl.loop_range, None);

        // 非法输入应干净地返回错误。
        assert!(encode_wav_f32(&Audio { rate: 0, channels: vec![vec![0.0]], loop_range: None }).is_err());
        assert!(encode_wav_pcm16(&Audio { rate: 48_000, channels: vec![], loop_range: None }).is_err());
        assert!(encode_wav_pcm16(&Audio { rate: 48_000, channels: vec![vec![0.0; 2], vec![0.0; 3]], loop_range: None }).is_err());
        assert!(encode_wav_f32(&Audio { rate: 48_000, channels: vec![vec![0.0; 3]], loop_range: Some((2, 2)) }).is_err());
        assert!(encode_wav_f32(&Audio { rate: 48_000, channels: vec![vec![0.0; 3]], loop_range: Some((0, 4)) }).is_err());
    }
}
