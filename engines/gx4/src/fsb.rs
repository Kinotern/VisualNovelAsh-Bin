//! FSB5（FMOD 采样库）头解析：Unity 的 `AudioClip`（Vorbis/ADPCM）码流外壳。
//!
//! ```text
//! 0x00  "FSB5"
//! 0x04  u32 version
//! 0x08  u32 numSamples
//! 0x0C  u32 sampleHeaderSize     // 子声音头总长
//! 0x10  u32 nameTableSize
//! 0x14  u32 dataSize
//! 0x18  u32 mode                 // 低 8 位 = 编码
//! 0x1C  u8[32] 保留 / 哈希（v1 固定头共 0x3C 字节）
//! 0x3C  子声音头 × numSamples（共 sampleHeaderSize 字节）
//!        名称表、数据段依次跟在后面
//! ```
//!
//! 《Aonatsu Line》的 FSB5 Vorbis 使用外置 setup ID 与 u16 长度前缀的音频包。
//! setup 包来自 vgmstream 的 FSB codebook 表，见 `data/LICENSE.vgmstream`。

use anyhow::{bail, Result};

/// 头魔术。
pub const MAGIC: &[u8] = b"FSB5";
/// 固定头长度（到子声音头之前）。
pub const HEADER_LEN: usize = 0x3c;

/// 解析出的头信息。
#[derive(Debug, Clone)]
pub struct Header {
    pub version: u32,
    pub num_samples: u32,
    pub sample_header_size: u32,
    pub name_table_size: u32,
    pub data_size: u32,
    pub mode: u32,
}

impl Header {
    /// 数据段起点（子声音头 + 名称表之后）。
    #[must_use]
    pub fn data_start(&self) -> usize {
        HEADER_LEN + self.sample_header_size as usize + self.name_table_size as usize
    }

    /// 编码名。低 8 位是 FMOD 的编码号；本作样本是 `0x0F`。
    #[must_use]
    pub fn codec(&self) -> &'static str {
        match self.mode & 0xFF {
            0 => "NONE",
            1 => "PCM8",
            2 => "PCM16",
            3 => "PCM24",
            4 => "PCM32",
            5 => "PCMFLOAT",
            6 => "GCADPCM",
            7 => "IMAADPCM",
            8 => "VAG",
            9 => "HEVAG",
            10 => "XMA",
            11 => "MPEG",
            12 => "CELT",
            13 => "AT9",
            14 => "XWMA",
            15 => "VORBIS",
            16 => "FADPCM",
            _ => "UNKNOWN",
        }
    }

    /// 诊断行（`notes` / 命令行用）。
    #[must_use]
    pub fn summary(&self) -> String {
        trf!(
            "FSB5 v{} · {} 子声音 · mode 0x{:X}（{}）· 头部 0x{:X} · 数据 {}",
            "FSB5 v{} · {} subsounds · mode 0x{:X} ({}) · header 0x{:X} · data {}",
            self.version,
            self.num_samples,
            self.mode,
            self.codec(),
            self.data_start(),
            crate::unity_fmt_size(u64::from(self.data_size))
        )
    }
}

/// 判定是否 FSB5。
#[must_use]
pub fn is_fsb5(bytes: &[u8]) -> bool {
    bytes.len() >= HEADER_LEN && bytes.starts_with(MAGIC)
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    let b = bytes.get(at..at + 4).ok_or_else(|| anyhow::anyhow!("{}", tr!("FSB5：头不完整", "FSB5: incomplete header")))?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// 解析头。
pub fn parse(bytes: &[u8]) -> Result<Header> {
    if !is_fsb5(bytes) {
        bail!("{}", tr!("不是 FSB5 采样库", "not an FSB5 sample bank"));
    }
    let version = u32_at(bytes, 4)?;
    if version != 1 {
        bail!("{}", trf!("FSB5：暂不支持版本 {version}", "FSB5: unsupported version {version}"));
    }
    let num_samples = u32_at(bytes, 8)?;
    let sample_header_size = u32_at(bytes, 0x0C)?;
    let name_table_size = u32_at(bytes, 0x10)?;
    let data_size = u32_at(bytes, 0x14)?;
    let mode = u32_at(bytes, 0x18)?;
    let total = HEADER_LEN as u64 + u64::from(sample_header_size) + u64::from(name_table_size) + u64::from(data_size);
    if total > bytes.len() as u64 {
        bail!("{}", trf!("FSB5：声明长度 {total} 超过实际 {}", "FSB5: declared length {total} exceeds actual {}", bytes.len()));
    }
    Ok(Header { version, num_samples, sample_header_size, name_table_size, data_size, mode })
}

/// 第一个子声音的参数和 Vorbis 音频包。本作所有语音 FSB 都只有一个子声音。
#[derive(Debug)]
pub struct VorbisSample<'a> {
    pub channels: u8,
    pub rate: u32,
    pub frames: u32,
    pub setup_id: u32,
    pub packets: Vec<&'a [u8]>,
}

fn u64_at(bytes: &[u8], at: usize) -> Result<u64> {
    let b = bytes.get(at..at + 8).ok_or_else(|| anyhow::anyhow!("{}", tr!("FSB5：子声音头不完整", "FSB5: incomplete subsound header")))?;
    Ok(u64::from_le_bytes(b.try_into()?))
}

/// 解析本作使用的单子声音 Vorbis 码流。
pub fn vorbis_sample(bytes: &[u8]) -> Result<VorbisSample<'_>> {
    let h = parse(bytes)?;
    if h.mode & 0xff != 15 || h.num_samples != 1 {
        bail!("{}", trf!("FSB5：预期单子声音 Vorbis，得到 {} / {} 子声音", "FSB5: expected one Vorbis subsound, got {} / {} subsounds", h.codec(), h.num_samples));
    }
    let header_end = HEADER_LEN.checked_add(h.sample_header_size as usize).ok_or_else(|| anyhow::anyhow!("{}", tr!("FSB5：头长度溢出", "FSB5: header length overflow")))?;
    let mode = u64_at(bytes, HEADER_LEN)?;
    let channels = match (mode >> 5) & 3 { 0 => 1, 1 => 2, 2 => 6, _ => 8 };
    let rates = [4000, 8000, 11000, 11025, 16000, 22050, 24000, 32000, 44100, 48000, 96000];
    let rate_index = ((mode >> 1) & 0xf) as usize;
    let mut rate = *rates.get(rate_index).ok_or_else(|| anyhow::anyhow!("{}", trf!("FSB5：采样率代码 {rate_index} 未知", "FSB5: unknown sample rate code {rate_index}")))?;
    let frames = (mode >> 34) as u32;
    let data_offset = (((mode >> 7) & 0x07ff_ffff) as usize).checked_mul(32).ok_or_else(|| anyhow::anyhow!("{}", tr!("FSB5：码流偏移溢出", "FSB5: stream offset overflow")))?;
    let mut setup_id = None;
    let mut at = HEADER_LEN + 8;
    if mode & 1 != 0 {
        while at < header_end {
            let flag = u32_at(bytes, at)?;
            let kind = flag >> 25;
            let len = ((flag >> 1) & 0x00ff_ffff) as usize;
            let payload = bytes.get(at + 4..at + 4 + len).ok_or_else(|| anyhow::anyhow!("{}", tr!("FSB5：扩展头越界", "FSB5: extension header out of bounds")))?;
            match kind {
                2 if len == 4 => rate = u32::from_le_bytes(payload.try_into()?),
                11 if len >= 4 => setup_id = Some(u32::from_le_bytes(payload[..4].try_into()?)),
                _ => {}
            }
            at += 4 + len;
            if flag & 1 == 0 { break; }
        }
    }
    if at > header_end { bail!("{}", tr!("FSB5：子声音头越界", "FSB5: subsound header out of bounds")); }
    let setup_id = setup_id.ok_or_else(|| anyhow::anyhow!("{}", tr!("FSB5：缺 Vorbis setup ID", "FSB5: missing Vorbis setup ID")))?;
    let start = h.data_start().checked_add(data_offset).ok_or_else(|| anyhow::anyhow!("{}", tr!("FSB5：码流偏移溢出", "FSB5: stream offset overflow")))?;
    let end = h.data_start().checked_add(h.data_size as usize).ok_or_else(|| anyhow::anyhow!("{}", tr!("FSB5：码流长度溢出", "FSB5: stream length overflow")))?;
    let mut packets = Vec::new();
    let mut pos = start;
    while pos + 2 <= end {
        let size = u16::from_le_bytes(bytes[pos..pos + 2].try_into()?) as usize;
        pos += 2;
        if size == 0 || size == usize::from(u16::MAX) { break; }
        let packet = bytes.get(pos..pos + size).ok_or_else(|| anyhow::anyhow!("{}", tr!("FSB5：Vorbis 包越界", "FSB5: Vorbis packet out of bounds")))?;
        packets.push(packet);
        pos += size;
    }
    if packets.is_empty() { bail!("{}", tr!("FSB5：没有 Vorbis 音频包", "FSB5: no Vorbis audio packets")); }
    Ok(VorbisSample { channels, rate, frames, setup_id, packets })
}

fn setup_packet(id: u32) -> Option<&'static [u8]> {
    Some(match id {
        0x08474b3b => include_bytes!("../data/08474b3b.bin"),
        0x1751f4d5 => include_bytes!("../data/1751f4d5.bin"),
        0x203c9fa1 => include_bytes!("../data/203c9fa1.bin"),
        0x41e240a0 => include_bytes!("../data/41e240a0.bin"),
        0x5d041107 => include_bytes!("../data/5d041107.bin"),
        0x61f44196 => include_bytes!("../data/61f44196.bin"),
        0x6b88bd52 => include_bytes!("../data/6b88bd52.bin"),
        0x782ee3ee => include_bytes!("../data/782ee3ee.bin"),
        0x7d121031 => include_bytes!("../data/7d121031.bin"),
        0x84199294 => include_bytes!("../data/84199294.bin"),
        0xb720b682 => include_bytes!("../data/b720b682.bin"),
        0xd6e0bbd4 => include_bytes!("../data/d6e0bbd4.bin"),
        0xd8220d13 => include_bytes!("../data/d8220d13.bin"),
        0xdddcadec => include_bytes!("../data/dddcadec.bin"),
        0xf20a3571 => include_bytes!("../data/f20a3571.bin"),
        _ => return None,
    })
}

fn ogg_crc(bytes: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in bytes {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04c1_1db7 } else { crc << 1 };
        }
    }
    crc
}

fn ogg_page(out: &mut Vec<u8>, packet: &[u8], sequence: u32, flags: u8, granule: u64) -> Result<()> {
    let full = packet.len() / 255;
    if full >= 255 { bail!("{}", tr!("Ogg：单包超过页大小", "Ogg: packet exceeds page size")); }
    let segments = full + 1;
    let start = out.len();
    out.extend_from_slice(b"OggS");
    out.push(0);
    out.push(flags);
    out.extend_from_slice(&granule.to_le_bytes());
    out.extend_from_slice(&0x4758_3401u32.to_le_bytes());
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.push(segments as u8);
    out.extend(std::iter::repeat_n(255u8, full));
    out.push((packet.len() % 255) as u8);
    out.extend_from_slice(packet);
    let crc = ogg_crc(&out[start..]);
    out[start + 22..start + 26].copy_from_slice(&crc.to_le_bytes());
    Ok(())
}

/// 将 FSB5 Vorbis 封装成可由宿主媒体解码器读取的 Ogg。
pub fn to_ogg(bytes: &[u8]) -> Result<Vec<u8>> {
    let s = vorbis_sample(bytes)?;
    let setup = setup_packet(s.setup_id).ok_or_else(|| anyhow::anyhow!("{}", trf!("FSB5：未知 Vorbis setup ID 0x{:08X}", "FSB5: unknown Vorbis setup ID 0x{:08X}", s.setup_id)))?;
    let mut id = Vec::with_capacity(30);
    id.extend_from_slice(b"\x01vorbis");
    id.extend_from_slice(&0u32.to_le_bytes());
    id.push(s.channels);
    id.extend_from_slice(&s.rate.to_le_bytes());
    id.extend_from_slice(&[0u8; 12]);
    id.extend_from_slice(&[0xb8, 1]);
    let mut comment = Vec::new();
    comment.extend_from_slice(b"\x03vorbis");
    comment.extend_from_slice(&4u32.to_le_bytes());
    comment.extend_from_slice(b"vnab");
    comment.extend_from_slice(&0u32.to_le_bytes());
    comment.push(1);
    let mut out = Vec::new();
    ogg_page(&mut out, &id, 0, 2, 0)?;
    ogg_page(&mut out, &comment, 1, 0, 0)?;
    ogg_page(&mut out, setup, 2, 0, 0)?;
    for (i, packet) in s.packets.iter().enumerate() {
        // 音频包的最终粒度取 FSB 声明帧数；中间页由解码器顺序推断。
        let last = i + 1 == s.packets.len();
        ogg_page(&mut out, packet, (i + 3) as u32, if last { 4 } else { 0 }, if last { u64::from(s.frames) } else { 0 })?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(mode: u32) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(MAGIC);
        v.extend_from_slice(&1u32.to_le_bytes());
        v.extend_from_slice(&1u32.to_le_bytes());
        v.extend_from_slice(&8u32.to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&mode.to_le_bytes());
        v.extend_from_slice(&[0u8; 0x20]);
        v.extend_from_slice(&[0u8; 8]); // 子声音头
        v.extend_from_slice(&[0xAA; 16]); // 数据
        v
    }

    #[test]
    fn parses_header_and_codec() {
        let h = parse(&build(0x0F)).unwrap();
        assert_eq!(h.num_samples, 1);
        assert_eq!(h.codec(), "VORBIS");
        assert_eq!(h.data_start(), HEADER_LEN + 8);
        assert!(h.summary().contains("0xF"));

        assert_eq!(parse(&build(16)).unwrap().codec(), "FADPCM");
    }

    #[test]
    fn rejects_foreign_and_truncated() {
        assert!(!is_fsb5(b"UnityFS"));
        assert!(parse(b"FSB5\0\0\0").is_err());
        let mut bad = build(0);
        bad.truncate(HEADER_LEN + 4);
        assert!(parse(&bad).is_err());
    }
}
