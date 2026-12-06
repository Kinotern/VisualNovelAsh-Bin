//! BGI `bw  ` / `hw  ` 音频容器解析、零拷贝解包（Ogg Vorbis / 16 位 PCM→WAV）与回封。
//! 依据：`ona.exe` `sub_14011A550`、`vnlens-audio/src/bgi/mod.rs`、`bgi_toolkit/audio_tool.py`。

use anyhow::{Result, bail, ensure};
use vnab_core::inspect::{InspectReport, MarkerKind, MetaSection, TimelineMarker, hex_preview};

/// 解析后的 BW/HW 头部信息。
#[derive(Debug, Clone)]
pub struct BwHeader {
    pub magic: [u8; 4],
    pub payload_offset: usize,
    pub payload_size: usize,
    pub frames: u32,
    pub sample_rate: u32,
    pub channels: u32,
    pub loop_enabled: bool,
    pub loop_start: u32,
    pub codec: u32,
}

/// 检测一段字节是否为 BGI `bw  ` / `hw  ` 音频。
#[must_use]
pub fn is_bw(data: &[u8]) -> bool {
    data.len() >= 64 && matches!(data.get(4..8), Some(b"bw  " | b"hw  "))
}

/// 解析 BW/HW 头部。
pub fn parse_header(data: &[u8]) -> Result<BwHeader> {
    ensure!(is_bw(data), "{}", tr!("不是 BGI BW/HW 音频文件", "not a BGI BW/HW audio file"));
    let payload_offset = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let payload_size = u32::from_le_bytes([data[8], data[9], data[10], data[11]]) as usize;
    let frames = u32::from_le_bytes([data[12], data[13], data[14], data[15]]);
    let sample_rate = u32::from_le_bytes([data[16], data[17], data[18], data[19]]);
    let channels = u32::from_le_bytes([data[20], data[21], data[22], data[23]]);
    let loop_flag = u32::from_le_bytes([data[24], data[25], data[26], data[27]]);
    let loop_start = u32::from_le_bytes([data[28], data[29], data[30], data[31]]);
    let codec = u32::from_le_bytes([data[48], data[49], data[50], data[51]]);
    ensure!(payload_offset >= 64 && payload_offset <= data.len(), "{}", tr!("BW 音频数据偏移无效", "invalid BW payload offset"));
    let available = data.len() - payload_offset;
    let size = if payload_size == 0 || payload_size > available { available } else { payload_size };
    let mut magic = [0u8; 4];
    magic.copy_from_slice(&data[4..8]);
    Ok(BwHeader { magic, payload_offset, payload_size: size, frames, sample_rate, channels, loop_enabled: loop_flag != 0, loop_start, codec })
}

/// 仅凭解封后的前 68 字节快速判定标准音频扩展名（`"ogg"` / `"wav"`），不解压整首音频。
#[must_use]
pub fn peek_standard_ext(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"OggS") && !vnab_core::media::is_ogg_video(head) {
        return Some("ogg");
    }
    if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WAVE" {
        return Some("wav");
    }
    if is_bw(head) {
        let codec = u32::from_le_bytes([head[48], head[49], head[50], head[51]]);
        if codec == 3 {
            return Some("ogg");
        }
        if codec == 1 {
            return Some("wav");
        }
        let off = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        if head.get(off..off.saturating_add(4)) == Some(b"OggS") {
            return Some("ogg");
        }
    }
    None
}

/// 提取标准音频流（Ogg Vorbis 零拷贝，16 位 PCM 封装成 WAV；带循环时附带标准 `smpl` 块），返回 `(标准音频字节, 扩展名, 说明信息)`。
pub fn unwrap_to_standard(data: &[u8]) -> Result<(Vec<u8>, &'static str, Option<BwHeader>)> {
    if data.starts_with(b"OggS") && !vnab_core::media::is_ogg_video(data) {
        return Ok((data.to_vec(), "ogg", None));
    }
    if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WAVE" {
        return Ok((data.to_vec(), "wav", None));
    }
    if is_bw(data) {
        let hdr = parse_header(data)?;
        let payload = &data[hdr.payload_offset..hdr.payload_offset + hdr.payload_size];
        if payload.starts_with(b"OggS") || hdr.codec == 3 {
            ensure!(payload.starts_with(b"OggS"), "{}", tr!("BW 编码 3 载荷缺少 OggS 标识", "BW codec 3 payload lacks OggS header"));
            return Ok((payload.to_vec(), "ogg", Some(hdr)));
        }
        if hdr.codec == 1 {
            ensure!(
                hdr.channels > 0 && u16::try_from(hdr.channels).is_ok() && hdr.sample_rate > 0,
                "{}",
                tr!("BW PCM 采样率或声道数无效", "invalid BW PCM sample rate or channels")
            );
            let frame_bytes = (hdr.channels as usize).saturating_mul(2);
            let total_frames = payload.len().checked_div(frame_bytes).map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX));
            let loop_range = (hdr.loop_enabled && hdr.loop_start < total_frames).then_some((hdr.loop_start, total_frames));
            return Ok((wrap_pcm16_wav_with_loop(payload, hdr.sample_rate, hdr.channels as u16, loop_range), "wav", Some(hdr)));
        }
        bail!("{}", trf!("不支持的 BW 音频编码：{}", "unsupported BW audio codec: {}", hdr.codec));
    }
    bail!("{}", tr!("不是受支持的 BGI 音频格式", "unsupported BGI audio format"))
}

/// 将 16 位小端 PCM 打包为标准 RIFF WAVE 字节流。
#[must_use]
pub fn wrap_pcm16_wav(pcm: &[u8], sample_rate: u32, channels: u16) -> Vec<u8> {
    wrap_pcm16_wav_with_loop(pcm, sample_rate, channels, None)
}

/// 将 16 位小端 PCM 打包为标准 RIFF WAVE 字节流；提供有效 `loop_range = Some((start, end))` 时附加标准 `smpl` 循环块。
#[must_use]
pub fn wrap_pcm16_wav_with_loop(pcm: &[u8], sample_rate: u32, channels: u16, loop_range: Option<(u32, u32)>) -> Vec<u8> {
    let byte_rate = sample_rate * u32::from(channels) * 2;
    let block_align = channels * 2;
    let data_len = pcm.len() as u32;
    let smpl = loop_range.filter(|&(s, e)| s < e && sample_rate > 0).map(|(start, end)| {
        let period = (1_000_000_000u64 / u64::from(sample_rate)) as u32;
        let mut buf = Vec::with_capacity(60);
        for v in [0u32, 0, period, 60, 0, 0, 0, 1, 0, 0, 0, start, end - 1, 0, 0] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        buf
    });
    let pad = usize::from(smpl.is_some() && !pcm.len().is_multiple_of(2));
    let smpl_total = smpl.as_ref().map_or(0u32, |s| 8 + s.len() as u32) + pad as u32;
    let riff_len = 36u32.saturating_add(data_len).saturating_add(smpl_total);
    let mut out = Vec::with_capacity(44 + pcm.len() + smpl_total as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm);
    if let Some(s) = smpl {
        if pad != 0 {
            out.push(0);
        }
        out.extend_from_slice(b"smpl");
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(&s);
    }
    out
}

/// 生成 BGI `bw  ` / `hw  ` 音频容器的结构化检视报告（含真实魔数、循环区间与非零保留字节）。
#[must_use]
pub fn inspect_bw(data: &[u8], decoded_frames: Option<u64>, decoded_rate: Option<u32>) -> Option<InspectReport> {
    let hdr = parse_header(data).ok()?;
    let magic_text = String::from_utf8_lossy(&hdr.magic).into_owned();
    let declared_size = u32::from_le_bytes([data[8], data[9], data[10], data[11]]) as usize;
    let loop_flag = u32::from_le_bytes([data[24], data[25], data[26], data[27]]);

    let mut rep = InspectReport::default();
    let mut sec = MetaSection::new("engine", tr!("BGI 音频容器头", "BGI Audio Container Header"));
    sec.push(tr!("魔数", "Magic"), format!("\"{magic_text}\""));
    sec.push(tr!("载荷偏移", "Payload offset"), format!("0x{:X} ({} B)", hdr.payload_offset, hdr.payload_offset));
    if declared_size != hdr.payload_size {
        sec.push_detail(
            tr!("载荷长度", "Payload size"),
            format!("{} B", hdr.payload_size),
            trf!("头部声明 {declared_size} B", "Header declares {declared_size} B"),
        );
    } else {
        sec.push(tr!("载荷长度", "Payload size"), format!("{} B", hdr.payload_size));
    }
    sec.push(tr!("声明帧数", "Declared frames"), hdr.frames.to_string());
    sec.push(tr!("采样率", "Sample rate"), format!("{} Hz", hdr.sample_rate));
    sec.push(tr!("声道数", "Channels"), hdr.channels.to_string());
    let codec_desc = match hdr.codec {
        1 => tr!("1（16 位 PCM）", "1 (16-bit PCM)").to_owned(),
        3 => tr!("3（Ogg Vorbis）", "3 (Ogg Vorbis)").to_owned(),
        other => trf!("{other}（未知编码）", "{other} (unknown codec)"),
    };
    sec.push(tr!("音频编码", "Codec"), codec_desc);
    sec.push(
        tr!("循环开关", "Loop enabled"),
        if hdr.loop_enabled { trf!("启用（flag={loop_flag}）", "Enabled (flag={loop_flag})") } else { tr!("关闭（0）", "Disabled (0)").to_owned() },
    );
    sec.push(tr!("循环起点", "Loop start"), trf!("{} 帧", "{} frames", hdr.loop_start));

    if hdr.loop_enabled {
        let total = decoded_frames.unwrap_or_else(|| u64::from(hdr.frames));
        let start = u64::from(hdr.loop_start);
        let rate = f64::from(decoded_rate.unwrap_or(hdr.sample_rate).max(1));
        if start < total {
            let start_sec = start as f64 / rate;
            let end_sec = total as f64 / rate;
            sec.push(tr!("循环区间", "Loop range"), format!("{start}..{total} ({start_sec:.3} s – {end_sec:.3} s)"));
            rep.markers.push(TimelineMarker {
                label: trf!("{} 循环", "{} Loop", magic_text.trim()),
                start_sec,
                end_sec: Some(end_sec),
                start_sample: Some(start),
                end_sample: Some(total),
                kind: MarkerKind::Loop,
            });
        } else if total > 0 {
            let msg = trf!("循环起点 {start} 超出总帧数 {total}", "Loop start {start} exceeds total frames {total}");
            sec.push_warn(tr!("循环区间", "Loop range"), &msg, None);
            rep.warnings.push(msg);
        }
    }
    rep.push_section(sec);

    let mut unk = MetaSection::new("unknown", tr!("未解析 / 保留字节", "Unparsed / Reserved Bytes"));
    let regions: [(&str, usize, usize); 3] =
        [("0x20..0x30 (32..48)", 32, 48), ("0x34..0x40 (52..64)", 52, 64), ("0x40..payload_offset", 64, hdr.payload_offset)];
    for (label, s, e) in regions {
        if e > s
            && let Some(slice) = data.get(s..e)
            && slice.iter().any(|&b| b != 0)
        {
            let hex = hex_preview(slice, 32);
            let msg = trf!("{} 存在非零保留字节（{} B）", "Non-zero reserved bytes at {} ({} B)", label, slice.len());
            unk.push_warn(label, hex, Some(msg.clone()));
            rep.warnings.push(msg);
        }
    }
    let payload_end = hdr.payload_offset.saturating_add(hdr.payload_size);
    if payload_end < data.len() {
        let tail = &data[payload_end..];
        let hex = hex_preview(tail, 32);
        let msg = trf!("载荷后存在 {} B 尾部字节", "{} B trailing bytes after payload", tail.len());
        unk.push_warn(tr!("尾部字节", "Trailing bytes"), hex, Some(msg.clone()));
        rep.warnings.push(msg);
    }
    rep.push_section(unk);

    Some(rep)
}

/// 从 Ogg Vorbis 字节读取声道数、采样率与总样本帧数（解析 Ogg 页头，不解码音频）。
pub fn ogg_vorbis_info(ogg: &[u8]) -> Result<(u32, u32, u32)> {
    ensure!(ogg.len() >= 28 && ogg.starts_with(b"OggS"), "{}", tr!("不是合法的 Ogg 流", "not a valid Ogg stream"));
    let seg_cnt = usize::from(ogg[26]);
    let pkt = 27 + seg_cnt;
    ensure!(pkt + 16 <= ogg.len() && &ogg[pkt..pkt + 7] == b"\x01vorbis", "{}", tr!("不是 Ogg Vorbis 音频流", "not an Ogg Vorbis stream"));
    let channels = u32::from(ogg[pkt + 11]);
    let sample_rate = u32::from_le_bytes([ogg[pkt + 12], ogg[pkt + 13], ogg[pkt + 14], ogg[pkt + 15]]);
    let serial = &ogg[14..18];
    let mut pos = 0usize;
    let mut frames = 0u64;
    while pos + 27 <= ogg.len() && &ogg[pos..pos + 4] == b"OggS" {
        let nseg = usize::from(ogg[pos + 26]);
        let segs_end = pos + 27 + nseg;
        ensure!(segs_end <= ogg.len(), "{}", tr!("Ogg 页段表不完整", "truncated Ogg page segments"));
        let body: usize = ogg[pos + 27..segs_end].iter().map(|&b| usize::from(b)).sum();
        ensure!(segs_end + body <= ogg.len(), "{}", tr!("Ogg 页内容不完整", "truncated Ogg page body"));
        if &ogg[pos + 14..pos + 18] == serial {
            let gran = u64::from_le_bytes([ogg[pos + 6], ogg[pos + 7], ogg[pos + 8], ogg[pos + 9], ogg[pos + 10], ogg[pos + 11], ogg[pos + 12], ogg[pos + 13]]);
            if gran != u64::MAX {
                frames = gran;
            }
        }
        pos = segs_end + body;
    }
    let frames_u32 = u32::try_from(frames).map_err(|_| anyhow::anyhow!("{}", tr!("音频总帧数超出 32 位范围", "audio frame count exceeds 32-bit range")))?;
    Ok((sample_rate, channels, frames_u32))
}

/// 解析标准 16 位 PCM RIFF WAVE，返回 `(sample_rate, channels, pcm_bytes)`。
pub fn parse_wav_pcm16(wav: &[u8]) -> Result<(u32, u16, Vec<u8>)> {
    ensure!(wav.len() >= 44 && &wav[..4] == b"RIFF" && &wav[8..12] == b"WAVE", "{}", tr!("不是合法的 RIFF WAVE 文件", "not a valid RIFF WAVE file"));
    let mut pos = 12usize;
    let mut sample_rate = None;
    let mut channels = None;
    let mut pcm: Option<Vec<u8>> = None;
    while pos + 8 <= wav.len() {
        let id = &wav[pos..pos + 4];
        let size = u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]]) as usize;
        pos += 8;
        let end = pos
            .checked_add(size)
            .filter(|&e| e <= wav.len())
            .ok_or_else(|| anyhow::anyhow!("{}", tr!("WAV 区块超出文件末尾", "WAV chunk extends past EOF")))?;
        if id == b"fmt " {
            ensure!(size >= 16, "{}", tr!("WAV fmt 区块不完整", "truncated WAV fmt chunk"));
            let tag = u16::from_le_bytes([wav[pos], wav[pos + 1]]);
            let ch = u16::from_le_bytes([wav[pos + 2], wav[pos + 3]]);
            let rate = u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]]);
            let bits = u16::from_le_bytes([wav[pos + 14], wav[pos + 15]]);
            ensure!(tag == 1 && bits == 16, "{}", tr!("只支持 16 位 PCM 格式的 WAV 音频", "only 16-bit PCM WAV audio is supported"));
            ensure!(matches!(ch, 1 | 2) && (8000..=192_000).contains(&rate), "{}", tr!("WAV 采样率或声道数无效", "invalid WAV sample rate or channel count"));
            sample_rate = Some(rate);
            channels = Some(ch);
        } else if id == b"data" {
            pcm = Some(wav[pos..end].to_vec());
        }
        pos = end + (size & 1);
    }
    let rate = sample_rate.ok_or_else(|| anyhow::anyhow!("{}", tr!("WAV 缺少 fmt 区块", "WAV missing fmt chunk")))?;
    let ch = channels.ok_or_else(|| anyhow::anyhow!("{}", tr!("WAV 缺少声道信息", "WAV missing channel count")))?;
    let data = pcm.ok_or_else(|| anyhow::anyhow!("{}", tr!("WAV 缺少 data 区块", "WAV missing data chunk")))?;
    ensure!(data.len().is_multiple_of(usize::from(ch) * 2), "{}", tr!("WAV PCM 数据未按样本对齐", "WAV PCM data is not sample-aligned"));
    Ok((rate, ch, data))
}

fn prepare_bw_header(template: Option<&[u8]>) -> (Vec<u8>, [u8; 4]) {
    let (mut hdr, magic) = match template {
        Some(t) if is_bw(t) => {
            let off = u32::from_le_bytes([t[0], t[1], t[2], t[3]]) as usize;
            let magic = [t[4], t[5], t[6], t[7]];
            (t[..off.min(t.len()).max(64)].to_vec(), magic)
        }
        _ => (vec![0u8; 64], *b"bw  "),
    };
    if hdr.len() < 64 {
        hdr.resize(64, 0);
    }
    (hdr, magic)
}

/// 将 Ogg Vorbis 重新封装为 BW / HW（保留原 64+ 字节模板头、魔数与循环信息）。
pub fn wrap_ogg_bw(ogg: &[u8], template: Option<&[u8]>) -> Result<Vec<u8>> {
    let (rate, ch, frames) = ogg_vorbis_info(ogg)?;
    let (mut hdr, magic) = prepare_bw_header(template);
    let hdr_len = hdr.len() as u32;
    let payload_len = u32::try_from(ogg.len()).map_err(|_| anyhow::anyhow!("{}", tr!("音频文件超过 4 GiB 上限", "audio file exceeds 4 GiB limit")))?;
    hdr[0..4].copy_from_slice(&hdr_len.to_le_bytes());
    hdr[4..8].copy_from_slice(&magic);
    hdr[8..12].copy_from_slice(&payload_len.to_le_bytes());
    hdr[12..16].copy_from_slice(&frames.to_le_bytes());
    hdr[16..20].copy_from_slice(&rate.to_le_bytes());
    hdr[20..24].copy_from_slice(&ch.to_le_bytes());
    hdr[48..52].copy_from_slice(&3u32.to_le_bytes());
    let mut out = Vec::with_capacity(hdr.len() + ogg.len());
    out.extend_from_slice(&hdr);
    out.extend_from_slice(ogg);
    Ok(out)
}

/// 将 16 位 PCM WAV 重新封装为 BW / HW（codec 1，保留原模板头、魔数与循环信息）。
pub fn wrap_pcm_bw(wav: &[u8], template: Option<&[u8]>) -> Result<Vec<u8>> {
    let (rate, ch, pcm) = parse_wav_pcm16(wav)?;
    let frames = u32::try_from(pcm.len() / (usize::from(ch) * 2))
        .map_err(|_| anyhow::anyhow!("{}", tr!("音频总帧数超出 32 位范围", "audio frame count exceeds 32-bit range")))?;
    let payload_len = u32::try_from(pcm.len()).map_err(|_| anyhow::anyhow!("{}", tr!("音频文件超过 4 GiB 上限", "audio file exceeds 4 GiB limit")))?;
    let (mut hdr, magic) = prepare_bw_header(template);
    let hdr_len = hdr.len() as u32;
    hdr[0..4].copy_from_slice(&hdr_len.to_le_bytes());
    hdr[4..8].copy_from_slice(&magic);
    hdr[8..12].copy_from_slice(&payload_len.to_le_bytes());
    hdr[12..16].copy_from_slice(&frames.to_le_bytes());
    hdr[16..20].copy_from_slice(&rate.to_le_bytes());
    hdr[20..24].copy_from_slice(&u32::from(ch).to_le_bytes());
    hdr[48..52].copy_from_slice(&1u32.to_le_bytes());
    let mut out = Vec::with_capacity(hdr.len() + pcm.len());
    out.extend_from_slice(&hdr);
    out.extend_from_slice(&pcm);
    Ok(out)
}

/// 按原封包成员格式（含 DSC / BSE / SDC 封装及 `bw  ` / `hw  ` 模板）重新包装标准 OGG / WAV 音频。
pub fn encode_matching_original(input_bytes: &[u8], original_member: &[u8]) -> Result<Vec<u8>> {
    let (unwrapped, wrapper) = crate::codec::unwrap_layer(original_member)?;
    let encoded = if is_bw(input_bytes) {
        input_bytes.to_vec()
    } else if is_bw(&unwrapped) {
        if input_bytes.starts_with(b"OggS") {
            wrap_ogg_bw(input_bytes, Some(&unwrapped))?
        } else if input_bytes.len() >= 12 && &input_bytes[..4] == b"RIFF" && &input_bytes[8..12] == b"WAVE" {
            wrap_pcm_bw(input_bytes, Some(&unwrapped))?
        } else {
            bail!("{}", tr!("只支持导入 Ogg Vorbis 或 16 位 PCM WAV 音频", "only Ogg Vorbis or 16-bit PCM WAV audio is supported"));
        }
    } else if unwrapped.starts_with(b"OggS") {
        ogg_vorbis_info(input_bytes)?;
        input_bytes.to_vec()
    } else if unwrapped.len() >= 12 && &unwrapped[..4] == b"RIFF" && &unwrapped[8..12] == b"WAVE" {
        parse_wav_pcm16(input_bytes)?;
        input_bytes.to_vec()
    } else {
        bail!("{}", tr!("原成员不是受支持的 BGI 音频格式", "original member is not a supported BGI audio format"));
    };
    crate::codec::wrap_layer(&encoded, &wrapper)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_ogg_vorbis(sample_rate: u32, channels: u8, frames: u64) -> Vec<u8> {
        let mut pkt = vec![0u8; 30];
        pkt[0..7].copy_from_slice(b"\x01vorbis");
        pkt[11] = channels;
        pkt[12..16].copy_from_slice(&sample_rate.to_le_bytes());
        let mut ogg = Vec::new();
        ogg.extend_from_slice(b"OggS");
        ogg.push(0); // 版本号
        ogg.push(2); // BOS 页首标志
        ogg.extend_from_slice(&frames.to_le_bytes());
        ogg.extend_from_slice(&1u32.to_le_bytes()); // 流序列号
        ogg.extend_from_slice(&0u32.to_le_bytes()); // 页序号
        ogg.extend_from_slice(&0u32.to_le_bytes()); // CRC 校验
        ogg.push(1); // 1 个分段
        ogg.push(pkt.len() as u8);
        ogg.extend_from_slice(&pkt);
        ogg
    }

    #[test]
    fn bw_pcm_unwrap_and_rewrap_preserves_hw_magic() {
        let mut hw = vec![0u8; 64 + 8];
        hw[0..4].copy_from_slice(&64u32.to_le_bytes());
        hw[4..8].copy_from_slice(b"hw  ");
        hw[8..12].copy_from_slice(&8u32.to_le_bytes());
        hw[12..16].copy_from_slice(&2u32.to_le_bytes());
        hw[16..20].copy_from_slice(&44100u32.to_le_bytes());
        hw[20..24].copy_from_slice(&2u32.to_le_bytes());
        hw[24..28].copy_from_slice(&1u32.to_le_bytes()); // 启用循环
        hw[28..32].copy_from_slice(&1u32.to_le_bytes()); // 循环起始位置
        hw[48..52].copy_from_slice(&1u32.to_le_bytes());
        hw[64..72].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);

        let (wav, ext, hdr) = unwrap_to_standard(&hw).unwrap();
        assert_eq!(ext, "wav");
        assert!(wav.starts_with(b"RIFF"));
        let hdr = hdr.unwrap();
        assert_eq!(hdr.sample_rate, 44100);
        assert_eq!(&hdr.magic, b"hw  ");

        let rebuilt = wrap_pcm_bw(&wav, Some(&hw)).unwrap();
        assert_eq!(&rebuilt[4..8], b"hw  ");
        assert_eq!(rebuilt, hw);

        // 用 hw 模板重封装 OGG 时保留 hw 魔数与循环字段
        let ogg = fake_ogg_vorbis(48000, 2, 12345);
        let hw_ogg = wrap_ogg_bw(&ogg, Some(&hw)).unwrap();
        assert_eq!(&hw_ogg[4..8], b"hw  ");
        let (out_ogg, ext2, hdr2) = unwrap_to_standard(&hw_ogg).unwrap();
        assert_eq!(ext2, "ogg");
        assert_eq!(out_ogg, ogg);
        let hdr2 = hdr2.unwrap();
        assert_eq!((hdr2.sample_rate, hdr2.channels, hdr2.frames, hdr2.loop_enabled), (48000, 2, 12345, true));
        // WAV 应包含 smpl 块（因 loop_enabled=1, loop_start=1 < 2）。
        assert!(wav.windows(4).any(|w| w == b"smpl"));
        // inspect_bw 保留真实 hw 魔数、输出 Loop 标记并检测非零保留字节。
        let mut hw_nz = hw.clone();
        hw_nz[36] = 0xAB;
        let rep = inspect_bw(&hw_nz, Some(2), Some(44100)).unwrap();
        assert!(rep.sections.iter().flat_map(|s| &s.rows).any(|r| r.value.contains("hw  ")));
        assert_eq!(rep.markers.len(), 1);
        assert_eq!(rep.markers[0].kind, MarkerKind::Loop);
        assert_eq!(rep.markers[0].start_sample, Some(1));
        assert!(!rep.warnings.is_empty());
        // Ogg Theora 视频不应被当作纯音频。
        let mut ogv = vec![0u8; 40];
        ogv[..4].copy_from_slice(b"OggS");
        ogv[26] = 1;
        ogv[27] = 7;
        ogv[28..35].copy_from_slice(b"\x80theora");
        assert_eq!(peek_standard_ext(&ogv), None);
    }
}
