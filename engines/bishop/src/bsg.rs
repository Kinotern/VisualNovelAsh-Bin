//! BISHOP `BSS-Graphics` 与 `BSS-Composition` 图像编解码器（`.bsg` 与 `cache/bg_thumb*`）。
//!
//! 二进制依据（原引擎 exe `sub_51C870` RVA `0x11C870`、`sub_51BF80`/`0x11C110`、
//! `sub_51C190`/`0x11C3F0`、`sub_487A90` RVA `0x87A90`）：
//! - `BSS-Graphics`（64 字节头）：
//!   - 色彩模式：`0` = 32bpp BGRA、`1` = 24bpp BGR（解码补 `A = 0xFF`）、`2` = 8bpp 索引色（可选 1024B BGRA 调色板）；
//!   - 压缩模式：`0` = Raw、`1` = 通道分离 PackBits RLE、`2` = 通道分离一阶差分 + 最小频次逃逸 LZ77；
//!   - 像素排列为 Windows DIB Bottom-Up（底行在前），转 [`Frame`] 时垂直翻转并转换为 RGBA8。
//! - `BSS-Composition`（32 字节头 + 顺序拼接的 `layer_count` 个子 `BSS-Graphics`）：
//!   - 解析全部图层并按 `(pos_x, pos_y)`、透明度与混合模式合成到 `canvas_width × canvas_height` 画布；
//!   - 同时提供 [`Layered`] / [`LayerSource`] 供 GUI 图层面板交互查看。

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail, ensure};
use vnab_core::browse::{Frame, LayerInfo, LayerSource, Layered, prop};

/// 单层图像魔数（16 字节）。
pub const BSG_MAGIC: &[u8; 16] = b"BSS-Graphics\0\0\0\0";
/// 多层组合图像魔数（16 字节）。
pub const COMP_MAGIC: &[u8; 16] = b"BSS-Composition\0";

/// `BSS-Graphics` 64 字节固定头。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BsgHeader {
    pub ver_flag: u8,
    pub sub_ver: u8,
    pub unpacked_size: u32,
    pub width: u16,
    pub height: u16,
    pub align_tag: u32,
    pub pad_1e: u16,
    /// 画布 X 坐标偏移（左上角，`UDIB+56`）。
    pub pos_x: i16,
    /// 画布 Y 坐标偏移（左上角，`UDIB+60`）。
    pub pos_y: i16,
    pub rect_left: i16,
    pub rect_top: i16,
    pub rect_right: i16,
    pub frame_height: i16,
    pub unk44: u8,
    pub frame_count: u8,
    pub pad_2e: u16,
    /// `0` = 32bpp BGRA，`1` = 24bpp BGR，`2` = 8bpp 索引/灰度。
    pub color_mode: u8,
    /// `0` = Raw，`1` = 通道 PackBits RLE，`2` = 通道 Delta + 逃逸 LZ77。
    pub comp_mode: u8,
    pub data_offset: u32,
    pub data_size: u32,
    pub palette_offset: u32,
    /// 引擎加载时 `opacity = 255 - transparency`（`0` = 完全不透明）。
    pub transparency: u8,
    /// `0` = 不透明覆盖，`2` = 标准 Alpha 混合。
    pub blend_mode: u8,
}

impl BsgHeader {
    /// 解析 64 字节 `BSS-Graphics` 头。
    pub fn parse(data: &[u8]) -> Result<Self> {
        ensure!(data.len() >= 64, "{}", tr!("BSS-Graphics 文件头不足 64 字节", "BSS-Graphics header shorter than 64 bytes"));
        ensure!(&data[0..13] == b"BSS-Graphics\0", "{}", tr!("不是 BSS-Graphics 魔数", "Not a BSS-Graphics magic"));
        Ok(Self {
            ver_flag: data[16],
            sub_ver: data[17],
            unpacked_size: u32::from_le_bytes([data[18], data[19], data[20], data[21]]),
            width: u16::from_le_bytes([data[22], data[23]]),
            height: u16::from_le_bytes([data[24], data[25]]),
            align_tag: u32::from_le_bytes([data[26], data[27], data[28], data[29]]),
            pad_1e: u16::from_le_bytes([data[30], data[31]]),
            pos_x: i16::from_le_bytes([data[32], data[33]]),
            pos_y: i16::from_le_bytes([data[34], data[35]]),
            rect_left: i16::from_le_bytes([data[36], data[37]]),
            rect_top: i16::from_le_bytes([data[38], data[39]]),
            rect_right: i16::from_le_bytes([data[40], data[41]]),
            frame_height: i16::from_le_bytes([data[42], data[43]]),
            unk44: data[44],
            frame_count: data[45],
            pad_2e: u16::from_le_bytes([data[46], data[47]]),
            color_mode: data[48],
            comp_mode: data[49],
            data_offset: u32::from_le_bytes([data[50], data[51], data[52], data[53]]),
            data_size: u32::from_le_bytes([data[54], data[55], data[56], data[57]]),
            palette_offset: u32::from_le_bytes([data[58], data[59], data[60], data[61]]),
            transparency: data[62],
            blend_mode: data[63],
        })
    }

    /// 实际不透明度 `0..=255`。
    #[must_use]
    pub const fn opacity(&self) -> u8 {
        255u8.saturating_sub(self.transparency)
    }

    /// 占用的总字节跨度（用于 `BSS-Composition` 步进）。
    #[must_use]
    pub fn block_span(&self) -> Option<usize> {
        let data_end = (self.data_offset as usize).checked_add(self.data_size as usize)?;
        if self.palette_offset != 0 {
            let pal_end = (self.palette_offset as usize).checked_add(1024)?;
            Some(data_end.max(pal_end))
        } else {
            Some(data_end)
        }
    }

    /// 色彩模式名称。
    #[must_use]
    pub const fn color_label(&self) -> &'static str {
        match self.color_mode {
            0 => "32bpp BGRA",
            1 => "24bpp BGR",
            2 if self.palette_offset != 0 => "8bpp Indexed",
            2 => "8bpp Grayscale",
            _ => "Unknown",
        }
    }

    /// 压缩模式名称（不含内部编号）。
    #[must_use]
    pub const fn comp_label(&self) -> &'static str {
        match self.comp_mode {
            0 => "Raw",
            1 => "PackBits RLE",
            2 => "Delta+LZ77",
            _ => "Unknown",
        }
    }

    /// 混合模式名称。
    #[must_use]
    pub const fn blend_label(&self) -> &'static str {
        match self.blend_mode {
            0 => "Opaque",
            2 => "Alpha",
            _ => "Custom",
        }
    }
}

/// 判断封包单个成员的压缩算法名称（供 `pak list` 压缩列展示）。
#[must_use]
pub fn member_compression_label(raw: &[u8]) -> &'static str {
    if raw.starts_with(b"BSS-Graphics\0")
        && let Ok(h) = BsgHeader::parse(raw)
    {
        return h.comp_label();
    }
    if raw.starts_with(COMP_MAGIC) {
        return "Composition";
    }
    tr!("无", "None")
}

/// 抽样概括封包内成员的图像压缩算法（供概览与 `info` 封包表压缩列展示）。
///
/// `BSArc` 容器本身不压缩数据区；仅当成员为 `BSS-Graphics` 时才有像素压缩
/// （`Delta+LZ77` / `PackBits RLE` / `Raw`）。按均匀步长最多抽样 24 个成员，
/// 避免全量扫描同时兼顾混合封包。
#[must_use]
pub fn archive_compression_summary(arc: &crate::bsa::Archive) -> String {
    let n = arc.entries.len();
    if n == 0 {
        return tr!("无", "None").to_owned();
    }
    let sample = n.min(24);
    let (mut has_lz77, mut has_rle, mut has_raw, mut has_comp) = (false, false, false, false);
    for s in 0..sample {
        let idx = if sample == n { s } else { s * (n - 1) / (sample - 1) };
        let Ok(slice) = arc.raw_slice(idx) else {
            continue;
        };
        if slice.starts_with(b"BSS-Graphics\0")
            && let Ok(h) = BsgHeader::parse(slice)
        {
            match h.comp_mode {
                0 => has_raw = true,
                1 => has_rle = true,
                2 => has_lz77 = true,
                _ => {}
            }
        } else if slice.starts_with(COMP_MAGIC) {
            has_comp = true;
        }
    }
    let mut parts: Vec<&str> = Vec::new();
    if has_lz77 {
        parts.push("Delta+LZ77");
    }
    if has_rle {
        parts.push("PackBits RLE");
    }
    if has_raw {
        parts.push("Raw");
    }
    if parts.is_empty() { if has_comp { "Composition".to_owned() } else { tr!("无", "None").to_owned() } } else { parts.join(" / ") }
}

/// `BSS-Composition` 32 字节固定头。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompositionHeader {
    pub reserved_10: u8,
    pub layer_count: u8,
    pub reserved_12: u32,
    pub canvas_width: i16,
    pub canvas_height: i16,
    pub reserved_1a: [u8; 6],
}

impl CompositionHeader {
    /// 解析 32 字节 `BSS-Composition` 头。
    pub fn parse(data: &[u8]) -> Result<Self> {
        ensure!(data.len() >= 32, "{}", tr!("BSS-Composition 文件头不足 32 字节", "BSS-Composition header shorter than 32 bytes"));
        ensure!(&data[0..16] == COMP_MAGIC, "{}", tr!("不是 BSS-Composition 魔数", "Not a BSS-Composition magic"));
        Ok(Self {
            reserved_10: data[16],
            layer_count: data[17],
            reserved_12: u32::from_le_bytes([data[18], data[19], data[20], data[21]]),
            canvas_width: i16::from_le_bytes([data[22], data[23]]),
            canvas_height: i16::from_le_bytes([data[24], data[25]]),
            reserved_1a: [data[26], data[27], data[28], data[29], data[30], data[31]],
        })
    }
}

/// 快速图像头探测摘要（不解码像素）。
#[derive(Debug, Clone)]
pub enum BsgProbe {
    Single(BsgHeader),
    Composition { header: CompositionHeader, layers: Vec<BsgHeader> },
}

impl BsgProbe {
    /// 画布或图像显示尺寸 `(width, height)`。
    #[must_use]
    pub fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Single(h) => (u32::from(h.width), u32::from(h.height)),
            Self::Composition { header, layers } => {
                let cw = u32::try_from(header.canvas_width).unwrap_or(0);
                let ch = u32::try_from(header.canvas_height).unwrap_or(0);
                if cw > 0 && ch > 0 { (cw, ch) } else { layers.first().map_or((0, 0), |l| (u32::from(l.width), u32::from(l.height))) }
            }
        }
    }
}

/// 检查数据是否以 `BSS-Graphics` 或 `BSS-Composition` 魔数开头。
#[must_use]
pub fn is_bsg_magic(head: &[u8]) -> bool {
    head.starts_with(b"BSS-Graphics\0") || head.starts_with(COMP_MAGIC)
}

/// 仅解析 `BSS-Graphics` / `BSS-Composition` 头结构并校验子块边界（不解压像素）。
pub fn probe(data: &[u8]) -> Result<BsgProbe> {
    if data.starts_with(b"BSS-Graphics\0") {
        let hdr = BsgHeader::parse(data)?;
        validate_bsg_span(&hdr, data.len())?;
        Ok(BsgProbe::Single(hdr))
    } else if data.starts_with(COMP_MAGIC) {
        let ch = CompositionHeader::parse(data)?;
        let mut pos = 32usize;
        let mut layers = Vec::with_capacity(usize::from(ch.layer_count));
        for li in 0..usize::from(ch.layer_count) {
            ensure!(pos < data.len(), "{}", trf!("BSS-Composition 第 {li} 层越界", "BSS-Composition layer {li} out of range"));
            let slice = &data[pos..];
            let lh = BsgHeader::parse(slice).with_context(|| format!("BSS-Composition layer {li}"))?;
            let span = lh.block_span().context("BSS-Composition layer span overflow")?;
            validate_bsg_span(&lh, slice.len())?;
            ensure!(
                pos.checked_add(span).is_some_and(|end| end <= data.len()),
                "{}",
                trf!("BSS-Composition 第 {li} 层跨度越界", "BSS-Composition layer {li} span out of bounds")
            );
            layers.push(lh);
            pos += span;
        }
        Ok(BsgProbe::Composition { header: ch, layers })
    } else {
        bail!("{}", tr!("不支持的 BSG 图像魔数", "Unsupported BSG image magic"))
    }
}

fn validate_bsg_span(hdr: &BsgHeader, avail: usize) -> Result<()> {
    let pixels = usize::from(hdr.width).checked_mul(usize::from(hdr.height)).context("BSG pixel count overflow")?;
    ensure!(pixels > 0, "{}", tr!("BSG 图像宽高不能为 0", "BSG image width or height is zero"));
    let out_bpp = match hdr.color_mode {
        0 | 1 => 4usize,
        2 => 1usize,
        m => bail!("{}", trf!("不支持的 BSG 色彩模式：{m}", "Unsupported BSG color mode: {m}")),
    };
    let expected = pixels.checked_mul(out_bpp).context("BSG unpacked size overflow")?;
    ensure!(
        hdr.unpacked_size as usize == expected,
        "{}",
        trf!("BSG 解压尺寸 {} 与期望值 {expected} 不一致", "BSG unpacked_size {} mismatches expected {expected}", hdr.unpacked_size)
    );
    let data_end = (hdr.data_offset as usize).checked_add(hdr.data_size as usize).context("BSG data range overflow")?;
    ensure!(
        data_end <= avail,
        "{}",
        trf!("BSG 像素数据区 0x{:X}+0x{:X} 超出缓冲长度 {avail}", "BSG pixel data 0x{:X}+0x{:X} exceeds buffer size {avail}", hdr.data_offset, hdr.data_size)
    );
    if hdr.palette_offset != 0 {
        let pal_end = (hdr.palette_offset as usize).checked_add(1024).context("BSG palette range overflow")?;
        ensure!(pal_end <= avail, "{}", tr!("BSG 调色板越界", "BSG palette exceeds buffer size"));
    }
    Ok(())
}

/// 单层解码结果。
#[derive(Debug, Clone)]
pub struct DecodedBsg {
    pub header: BsgHeader,
    pub frame: Frame,
}

/// 多层组合解码结果。
#[derive(Debug, Clone)]
pub struct DecodedComposition {
    pub header: CompositionHeader,
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub layers: Vec<DecodedBsg>,
}

/// 统一解码结果（单层或多层）。
#[derive(Debug, Clone)]
pub enum DecodedImage {
    Single(DecodedBsg),
    Composition(DecodedComposition),
}

impl DecodedImage {
    /// 获取合成后的平铺画布 [`Frame`]（单层返回自身，多层按画布坐标叠加）。
    pub fn to_frame(&self) -> Result<Frame> {
        match self {
            Self::Single(s) => Ok(s.frame.clone()),
            Self::Composition(c) => c.composite(&vec![true; c.layers.len()]),
        }
    }
}

/// 统一解码 `BSS-Graphics` 或 `BSS-Composition`。
pub fn decode(data: &[u8]) -> Result<DecodedImage> {
    if data.starts_with(b"BSS-Graphics\0") {
        Ok(DecodedImage::Single(decode_bsg(data)?))
    } else if data.starts_with(COMP_MAGIC) {
        Ok(DecodedImage::Composition(decode_composition(data)?))
    } else {
        bail!("{}", tr!("不支持的 BSG 图像魔数", "Unsupported BSG image magic"))
    }
}

/// 解码单层 `BSS-Graphics` 为顶行在前 RGBA8 [`Frame`]。
pub fn decode_bsg(data: &[u8]) -> Result<DecodedBsg> {
    let hdr = BsgHeader::parse(data)?;
    validate_bsg_span(&hdr, data.len())?;

    let w = usize::from(hdr.width);
    let h = usize::from(hdr.height);
    let pixels = w * h;
    let mut dst = vec![0u8; hdr.unpacked_size as usize];
    let payload_start = hdr.data_offset as usize;
    let payload_end = payload_start + hdr.data_size as usize;
    let payload = &data[payload_start..payload_end];

    match hdr.comp_mode {
        0 => match hdr.color_mode {
            0 => {
                let need = dst.len();
                ensure!(payload.len() >= need, "{}", tr!("Raw 32bpp 像素数据不足", "Raw 32bpp pixel data truncated"));
                dst.copy_from_slice(&payload[..need]);
            }
            1 => {
                ensure!(payload.len() >= pixels * 3, "{}", tr!("Raw 24bpp 像素数据不足", "Raw 24bpp pixel data truncated"));
                for i in 0..pixels {
                    dst[i * 4] = payload[i * 3];
                    dst[i * 4 + 1] = payload[i * 3 + 1];
                    dst[i * 4 + 2] = payload[i * 3 + 2];
                    dst[i * 4 + 3] = 0xFF;
                }
            }
            2 => {
                let need = dst.len();
                ensure!(payload.len() >= need, "{}", tr!("Raw 8bpp 像素数据不足", "Raw 8bpp pixel data truncated"));
                dst.copy_from_slice(&payload[..need]);
            }
            _ => bail!("{}", tr!("不支持的 BSG 色彩模式", "Unsupported BSG color mode")),
        },
        1 => {
            let (channels, stride) = match hdr.color_mode {
                0 => (4usize, 4usize),
                1 => (3usize, 4usize),
                2 => (1usize, 1usize),
                _ => bail!("{}", tr!("不支持的 BSG 色彩模式", "Unsupported BSG color mode")),
            };
            let mut off = 0usize;
            for ch in 0..channels {
                off += decode_rle_channel(&payload[off..], &mut dst, ch, stride, pixels)?;
            }
            if hdr.color_mode == 1 {
                for i in 0..pixels {
                    dst[i * 4 + 3] = 0xFF;
                }
            }
        }
        2 => {
            ensure!(hdr.ver_flag == 1, "{}", tr!("BSG Delta+LZ77 要求 ver_flag == 1", "BSG Delta+LZ77 requires ver_flag == 1"));
            let (channels, stride) = match hdr.color_mode {
                0 => (4usize, 4usize),
                1 => (3usize, 4usize),
                2 => (1usize, 1usize),
                _ => bail!("{}", tr!("不支持的 BSG 色彩模式", "Unsupported BSG color mode")),
            };
            let mut off = 0usize;
            for ch in 0..channels {
                off += decode_lz_channel(&payload[off..], &mut dst, ch, stride, pixels)?;
            }
            if hdr.color_mode == 1 {
                for i in 0..pixels {
                    dst[i * 4 + 3] = 0xFF;
                }
            }
        }
        m => bail!("{}", trf!("不支持的 BSG 压缩模式：{m}", "Unsupported BSG compression mode: {m}")),
    }

    // Bottom-Up DIB → Top-Down RGBA8
    let mut rgba = vec![0u8; pixels * 4];
    match hdr.color_mode {
        0 | 1 => {
            let row_bytes = w * 4;
            for y in 0..h {
                let src_row = &dst[(h - 1 - y) * row_bytes..(h - y) * row_bytes];
                let dst_row = &mut rgba[y * row_bytes..(y + 1) * row_bytes];
                for x in 0..w {
                    let s = x * 4;
                    dst_row[s] = src_row[s + 2];
                    dst_row[s + 1] = src_row[s + 1];
                    dst_row[s + 2] = src_row[s];
                    dst_row[s + 3] = if hdr.color_mode == 1 { 0xFF } else { src_row[s + 3] };
                }
            }
        }
        2 => {
            let pal = if hdr.palette_offset != 0 {
                let po = hdr.palette_offset as usize;
                Some(&data[po..po + 1024])
            } else {
                None
            };
            // Windows RGBQUAD 第 4 字节通常全为 0（rgbReserved），此时视作不透明 0xFF。
            let pal_has_alpha = pal.is_some_and(|p| p.as_chunks::<4>().0.iter().any(|q| q[3] != 0));
            for y in 0..h {
                let src_row = &dst[(h - 1 - y) * w..(h - y) * w];
                let dst_row = &mut rgba[y * w * 4..(y + 1) * w * 4];
                for (x, &byte) in src_row.iter().enumerate().take(w) {
                    let idx = usize::from(byte);
                    let d = x * 4;
                    if let Some(p) = pal {
                        dst_row[d] = p[idx * 4 + 2];
                        dst_row[d + 1] = p[idx * 4 + 1];
                        dst_row[d + 2] = p[idx * 4];
                        dst_row[d + 3] = if pal_has_alpha { p[idx * 4 + 3] } else { 0xFF };
                    } else {
                        dst_row[d] = byte;
                        dst_row[d + 1] = byte;
                        dst_row[d + 2] = byte;
                        dst_row[d + 3] = 0xFF;
                    }
                }
            }
        }
        _ => {}
    }

    let frame = Frame { width: u32::from(hdr.width), height: u32::from(hdr.height), channels: 4, pixels: rgba, delay_ms: 0 };
    Ok(DecodedBsg { header: hdr, frame })
}

fn decode_rle_channel(buf: &[u8], dst: &mut [u8], ch: usize, stride: usize, expected_pixels: usize) -> Result<usize> {
    ensure!(buf.len() >= 4, "{}", tr!("BSG RLE 通道头不足 4 字节", "BSG RLE channel header shorter than 4 bytes"));
    let data_size = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    let end = 4usize.checked_add(data_size).context("BSG RLE block overflow")?;
    ensure!(end <= buf.len(), "{}", tr!("BSG RLE 通道数据越界", "BSG RLE channel data exceeds block"));

    let mut p = 4usize;
    let mut out_idx = ch;
    let target_end = ch + expected_pixels * stride;
    while p < end {
        let ctrl = buf[p];
        p += 1;
        if ctrl < 0x80 {
            let cnt = usize::from(ctrl) + 1;
            ensure!(p + cnt <= end, "{}", tr!("BSG RLE 字面段越界", "BSG RLE literal run out of bounds"));
            ensure!(out_idx + cnt * stride <= target_end, "{}", tr!("BSG RLE 解压输出溢出", "BSG RLE output overflow"));
            for _ in 0..cnt {
                dst[out_idx] = buf[p];
                p += 1;
                out_idx += stride;
            }
        } else {
            ensure!(p < end, "{}", tr!("BSG RLE 重复值缺失", "BSG RLE repeat value missing"));
            let cnt = 257usize - usize::from(ctrl);
            let val = buf[p];
            p += 1;
            ensure!(out_idx + cnt * stride <= target_end, "{}", tr!("BSG RLE 重复输出溢出", "BSG RLE repeat output overflow"));
            for _ in 0..cnt {
                dst[out_idx] = val;
                out_idx += stride;
            }
        }
    }
    ensure!(out_idx == target_end, "{}", tr!("BSG RLE 解压像素数与尺寸不一致", "BSG RLE decoded pixel count mismatch"));
    Ok(end)
}

fn decode_lz_channel(buf: &[u8], dst: &mut [u8], ch: usize, stride: usize, expected_pixels: usize) -> Result<usize> {
    ensure!(buf.len() >= 5, "{}", tr!("BSG LZ77 通道头不足 5 字节", "BSG LZ77 channel header shorter than 5 bytes"));
    let esc = buf[0];
    let block_size = u32::from_le_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
    ensure!(block_size >= 5 && block_size <= buf.len(), "{}", tr!("BSG LZ77 块大小无效", "BSG LZ77 invalid block size"));

    let mut p = 5usize;
    let mut out_idx = ch;
    let target_end = ch + expected_pixels * stride;
    while p < block_size {
        let b = buf[p];
        p += 1;
        if b == esc {
            ensure!(p < block_size, "{}", tr!("BSG LZ77 逃逸序列截断", "BSG LZ77 truncated escape sequence"));
            let nxt = buf[p];
            p += 1;
            if nxt == esc {
                ensure!(out_idx < target_end, "{}", tr!("BSG LZ77 逃逸字面值溢出", "BSG LZ77 literal escape overflow"));
                dst[out_idx] = esc;
                out_idx += stride;
            } else {
                ensure!(p < block_size, "{}", tr!("BSG LZ77 回溯长度缺失", "BSG LZ77 missing match length"));
                let dist = usize::from(if nxt > esc { nxt - 1 } else { nxt });
                let cnt = usize::from(buf[p]);
                p += 1;
                ensure!(dist > 0, "{}", tr!("BSG LZ77 回溯距离为 0", "BSG LZ77 zero match distance"));
                let dist_bytes = dist * stride;
                ensure!(out_idx >= ch + dist_bytes, "{}", tr!("BSG LZ77 回溯越界", "BSG LZ77 back-reference before start"));
                ensure!(out_idx + cnt * stride <= target_end, "{}", tr!("BSG LZ77 回溯输出溢出", "BSG LZ77 copy output overflow"));
                let mut src_idx = out_idx - dist_bytes;
                for _ in 0..cnt {
                    dst[out_idx] = dst[src_idx];
                    out_idx += stride;
                    src_idx += stride;
                }
            }
        } else {
            ensure!(out_idx < target_end, "{}", tr!("BSG LZ77 字面输出溢出", "BSG LZ77 literal output overflow"));
            dst[out_idx] = b;
            out_idx += stride;
        }
    }
    ensure!(out_idx == target_end, "{}", tr!("BSG LZ77 解压像素数与尺寸不一致", "BSG LZ77 decoded pixel count mismatch"));

    // 逆一阶差分（通道内模 256 前缀和）
    if expected_pixels > 0 {
        let mut acc = dst[ch];
        let mut idx = ch + stride;
        while idx < target_end {
            acc = acc.wrapping_add(dst[idx]);
            dst[idx] = acc;
            idx += stride;
        }
    }
    Ok(block_size)
}

/// 解码 `BSS-Composition` 全部图层。
pub fn decode_composition(data: &[u8]) -> Result<DecodedComposition> {
    let header = CompositionHeader::parse(data)?;
    let mut pos = 32usize;
    let mut layers = Vec::with_capacity(usize::from(header.layer_count));
    for li in 0..usize::from(header.layer_count) {
        ensure!(pos < data.len(), "{}", trf!("BSS-Composition 第 {li} 层越界", "BSS-Composition layer {li} out of range"));
        let slice = &data[pos..];
        let decoded = decode_bsg(slice).with_context(|| format!("BSS-Composition layer {li}"))?;
        let span = decoded.header.block_span().context("BSS-Composition layer span overflow")?;
        ensure!(
            pos.checked_add(span).is_some_and(|end| end <= data.len()),
            "{}",
            trf!("BSS-Composition 第 {li} 层跨度越界", "BSS-Composition layer {li} span out of bounds")
        );
        layers.push(decoded);
        pos += span;
    }

    let (canvas_width, canvas_height) = compute_canvas_dims(&header, &layers);
    Ok(DecodedComposition { header, canvas_width, canvas_height, layers })
}

fn compute_canvas_dims(header: &CompositionHeader, layers: &[DecodedBsg]) -> (u32, u32) {
    let cw = u32::try_from(header.canvas_width).unwrap_or(0);
    let ch = u32::try_from(header.canvas_height).unwrap_or(0);
    if cw > 0 && ch > 0 {
        return (cw, ch);
    }
    let mut max_w = 1u32;
    let mut max_h = 1u32;
    for l in layers {
        let rx = (i32::from(l.header.pos_x).max(0) as u32).saturating_add(l.frame.width);
        let ry = (i32::from(l.header.pos_y).max(0) as u32).saturating_add(l.frame.height);
        max_w = max_w.max(rx);
        max_h = max_h.max(ry);
    }
    (max_w, max_h)
}

impl DecodedComposition {
    /// 按层顺序（自底向上）合成指定可见状态的画布。
    pub fn composite(&self, visible: &[bool]) -> Result<Frame> {
        ensure!(
            visible.len() == self.layers.len(),
            "{}",
            trf!("图层可见表长度 {} 与图层数 {} 不一致", "Visibility mask length {} mismatches layer count {}", visible.len(), self.layers.len())
        );
        let cw = self.canvas_width as usize;
        let ch = self.canvas_height as usize;
        let mut canvas = vec![0u8; cw * ch * 4];
        for (layer, &vis) in self.layers.iter().zip(visible) {
            if !vis {
                continue;
            }
            blit_rgba(
                &mut canvas,
                self.canvas_width,
                self.canvas_height,
                &layer.frame,
                i32::from(layer.header.pos_x),
                i32::from(layer.header.pos_y),
                layer.header.opacity(),
                layer.header.blend_mode != 0,
            );
        }
        Ok(Frame { width: self.canvas_width, height: self.canvas_height, channels: 4, pixels: canvas, delay_ms: 0 })
    }

    /// 构造 GUI 图层面板所需的 [`Layered`] 模型（图层列表顺序为自顶向下，与 Photoshop 一致）。
    pub fn into_layered(self, export_dir: Option<PathBuf>) -> Result<Layered> {
        let count = self.layers.len();
        let composite = self.composite(&vec![true; count])?;
        let mut info_layers = Vec::with_capacity(count);
        // 面板自顶向下：索引 0 对应文件最顶层（layers[count - 1]）
        for panel_idx in 0..count {
            let file_idx = count - 1 - panel_idx;
            let l = &self.layers[file_idx];
            let (blend, blend_title) = if l.header.blend_mode == 0 {
                ("opaque".to_owned(), tr!("不透明", "Opaque").to_owned())
            } else {
                ("normal".to_owned(), tr!("正常", "Normal").to_owned())
            };
            let props = vec![
                prop(tr!("色彩", "Color"), l.header.color_label()),
                prop(tr!("压缩", "Compression"), l.header.comp_label()),
                prop(tr!("偏移", "Offset"), format!("({}, {})", l.header.pos_x, l.header.pos_y)),
            ]
            .into_iter()
            .filter_map(|p| p.split_once('\t').map(|(k, v)| (k.to_owned(), v.to_owned())))
            .collect();
            info_layers.push(LayerInfo {
                name: format!("layer_{file_idx:02}"),
                parent: None,
                group: false,
                left: i64::from(l.header.pos_x),
                top: i64::from(l.header.pos_y),
                width: i64::from(l.frame.width),
                height: i64::from(l.frame.height),
                opacity: l.header.opacity(),
                visible: true,
                blend,
                blend_title,
                pixels: true,
                note: None,
                label: None,
                exclusive: false,
                props,
                placeholder: false,
            });
        }

        let width = self.canvas_width;
        let height = self.canvas_height;
        let source = Arc::new(CompLayerSource { comp: self });
        Ok(Layered { width, height, layers: info_layers, composite, source, export_dir })
    }
}

struct CompLayerSource {
    comp: DecodedComposition,
}

impl LayerSource for CompLayerSource {
    fn compose(&self, own: &[bool]) -> Result<Frame> {
        let count = self.comp.layers.len();
        ensure!(own.len() == count, "{}", tr!("图层可见性数组长度与图层数不一致", "Layer visibility array length mismatch"));
        // own 为自顶向下顺序，反转为自底向上绘制顺序
        let file_order: Vec<bool> = own.iter().rev().copied().collect();
        self.comp.composite(&file_order)
    }

    fn layer(&self, index: usize) -> Result<Frame> {
        let count = self.comp.layers.len();
        ensure!(index < count, "{}", trf!("图层下标 {index} 越界（共 {count} 层）", "Layer index {index} out of bounds ({count} layers)"));
        let file_idx = count - 1 - index;
        Ok(self.comp.layers[file_idx].frame.clone())
    }
}

/// 将单帧 RGBA8 贴图按 `(dx, dy)` 与 `opacity` 叠加到目标画布（标准 Porter-Duff Source-Over）。
#[allow(clippy::too_many_arguments)]
pub fn blit_rgba(dst: &mut [u8], dst_w: u32, dst_h: u32, src: &Frame, dx: i32, dy: i32, opacity: u8, alpha_blend: bool) {
    if opacity == 0 || src.width == 0 || src.height == 0 || dst_w == 0 || dst_h == 0 {
        return;
    }
    let dw = dst_w as i32;
    let dh = dst_h as i32;
    let sw = src.width as i32;
    let sh = src.height as i32;

    let x0 = dx.max(0);
    let y0 = dy.max(0);
    let x1 = (dx + sw).min(dw);
    let y1 = (dy + sh).min(dh);
    if x0 >= x1 || y0 >= y1 {
        return;
    }

    let op = u32::from(opacity);
    for y in y0..y1 {
        let sy = (y - dy) as usize;
        let ty = y as usize;
        for x in x0..x1 {
            let sx = (x - dx) as usize;
            let tx = x as usize;
            let si = (sy * src.width as usize + sx) * 4;
            let di = (ty * dst_w as usize + tx) * 4;
            let sr = u32::from(src.pixels[si]);
            let sg = u32::from(src.pixels[si + 1]);
            let sb = u32::from(src.pixels[si + 2]);
            let raw_sa = if alpha_blend { u32::from(src.pixels[si + 3]) } else { 255 };
            let sa = (raw_sa * op + 127) / 255;
            if sa == 0 {
                continue;
            }
            if sa == 255 {
                dst[di] = sr as u8;
                dst[di + 1] = sg as u8;
                dst[di + 2] = sb as u8;
                dst[di + 3] = 255;
                continue;
            }
            let da = u32::from(dst[di + 3]);
            let inv_sa = 255 - sa;
            let out_a = sa + (da * inv_sa + 127) / 255;
            if out_a == 0 {
                continue;
            }
            let dr = u32::from(dst[di]);
            let dg = u32::from(dst[di + 1]);
            let db = u32::from(dst[di + 2]);
            let out_r = (sr * sa * 255 + dr * da * inv_sa + out_a * 127) / (out_a * 255);
            let out_g = (sg * sa * 255 + dg * da * inv_sa + out_a * 127) / (out_a * 255);
            let out_b = (sb * sa * 255 + db * da * inv_sa + out_a * 127) / (out_a * 255);
            dst[di] = out_r.min(255) as u8;
            dst[di + 1] = out_g.min(255) as u8;
            dst[di + 2] = out_b.min(255) as u8;
            dst[di + 3] = out_a.min(255) as u8;
        }
    }
}

// ============================================================================
// 无损 BSG 编码器（Mode 0 Raw & Mode 1 PackBits RLE）
// ============================================================================

fn frame_to_bottom_up_bgra(frame: &Frame) -> Result<Vec<u8>> {
    frame.check()?;
    let rgba = frame.to_rgba()?;
    let w = frame.width as usize;
    let h = frame.height as usize;
    let mut bgra = vec![0u8; w * h * 4];
    let row_bytes = w * 4;
    for y in 0..h {
        let src_row = &rgba[(h - 1 - y) * row_bytes..(h - y) * row_bytes];
        let dst_row = &mut bgra[y * row_bytes..(y + 1) * row_bytes];
        for x in 0..w {
            let s = x * 4;
            dst_row[s] = src_row[s + 2];
            dst_row[s + 1] = src_row[s + 1];
            dst_row[s + 2] = src_row[s];
            dst_row[s + 3] = src_row[s + 3];
        }
    }
    Ok(bgra)
}

fn build_bsg_header(width: u16, height: u16, comp_mode: u8, payload_len: u32, meta: Option<&BsgHeader>) -> [u8; 64] {
    let mut hdr = [0u8; 64];
    hdr[0..16].copy_from_slice(BSG_MAGIC);
    hdr[16] = if comp_mode >= 2 { 1 } else { 0 };
    hdr[17] = 1;
    let unpacked_size = u32::from(width) * u32::from(height) * 4;
    hdr[18..22].copy_from_slice(&unpacked_size.to_le_bytes());
    hdr[22..24].copy_from_slice(&width.to_le_bytes());
    hdr[24..26].copy_from_slice(&height.to_le_bytes());
    hdr[26..30].copy_from_slice(&16u32.to_le_bytes());
    let (pos_x, pos_y, frame_count, transparency, blend_mode) = match meta {
        Some(m) => (m.pos_x, m.pos_y, m.frame_count.max(1), m.transparency, if m.blend_mode == 0 { 2 } else { m.blend_mode }),
        None => (0i16, 0i16, 1u8, 0u8, 2u8),
    };
    let frame_h = (i32::from(height) / i32::from(frame_count.max(1))) as i16;
    hdr[32..34].copy_from_slice(&pos_x.to_le_bytes());
    hdr[34..36].copy_from_slice(&pos_y.to_le_bytes());
    hdr[36..38].copy_from_slice(&0i16.to_le_bytes());
    hdr[38..40].copy_from_slice(&0i16.to_le_bytes());
    hdr[40..42].copy_from_slice(&(width as i16).to_le_bytes());
    hdr[42..44].copy_from_slice(&frame_h.to_le_bytes());
    hdr[44] = 0;
    hdr[45] = frame_count;
    hdr[48] = 0; // color_mode = 32bpp BGRA
    hdr[49] = comp_mode;
    hdr[50..54].copy_from_slice(&64u32.to_le_bytes());
    hdr[54..58].copy_from_slice(&payload_len.to_le_bytes());
    hdr[58..62].copy_from_slice(&0u32.to_le_bytes());
    hdr[62] = transparency;
    hdr[63] = blend_mode;
    hdr
}

/// 将 [`Frame`] 无损编码为 `BSS-Graphics` Mode 0（32bpp BGRA 未压缩）。
pub fn encode_bsg_mode0(frame: &Frame, meta: Option<&BsgHeader>) -> Result<Vec<u8>> {
    let w = u16::try_from(frame.width).context(tr!("图像宽度超出 u16 上限", "Image width exceeds u16 limit"))?;
    let h = u16::try_from(frame.height).context(tr!("图像高度超出 u16 上限", "Image height exceeds u16 limit"))?;
    ensure!(w > 0 && h > 0, "{}", tr!("图像宽高不能为 0", "Image width or height is zero"));
    let bgra = frame_to_bottom_up_bgra(frame)?;
    let plen = u32::try_from(bgra.len()).context("BSG payload size overflow")?;
    let hdr = build_bsg_header(w, h, 0, plen, meta);
    let mut out = Vec::with_capacity(64 + bgra.len());
    out.extend_from_slice(&hdr);
    out.extend_from_slice(&bgra);
    Ok(out)
}

/// 将 [`Frame`] 无损编码为 `BSS-Graphics` Mode 1（32bpp BGRA 通道分离 PackBits RLE）。
pub fn encode_bsg_mode1(frame: &Frame, meta: Option<&BsgHeader>) -> Result<Vec<u8>> {
    let w = u16::try_from(frame.width).context(tr!("图像宽度超出 u16 上限", "Image width exceeds u16 limit"))?;
    let h = u16::try_from(frame.height).context(tr!("图像高度超出 u16 上限", "Image height exceeds u16 limit"))?;
    ensure!(w > 0 && h > 0, "{}", tr!("图像宽高不能为 0", "Image width or height is zero"));
    let bgra = frame_to_bottom_up_bgra(frame)?;
    let pixels = usize::from(w) * usize::from(h);
    let mut payload = Vec::with_capacity(bgra.len() / 2 + 16);
    for ch in 0..4 {
        let vals: Vec<u8> = (0..pixels).map(|i| bgra[i * 4 + ch]).collect();
        encode_rle_channel(&vals, &mut payload)?;
    }
    let plen = u32::try_from(payload.len()).context("BSG RLE payload size overflow")?;
    let hdr = build_bsg_header(w, h, 1, plen, meta);
    let mut out = Vec::with_capacity(64 + payload.len());
    out.extend_from_slice(&hdr);
    out.extend_from_slice(&payload);
    Ok(out)
}

fn encode_rle_channel(vals: &[u8], dst: &mut Vec<u8>) -> Result<()> {
    let mut encoded = Vec::with_capacity(vals.len() / 2 + 8);
    let n = vals.len();
    let mut i = 0usize;
    while i < n {
        if i + 1 < n && vals[i] == vals[i + 1] {
            let mut run = 2usize;
            while i + run < n && vals[i + run] == vals[i] && run < 129 {
                run += 1;
            }
            encoded.push((257 - run) as u8);
            encoded.push(vals[i]);
            i += run;
        } else {
            let start = i;
            let mut run = 1usize;
            while i + run < n && run < 128 {
                if i + run + 1 < n && vals[i + run] == vals[i + run + 1] {
                    break;
                }
                run += 1;
            }
            encoded.push((run - 1) as u8);
            encoded.extend_from_slice(&vals[start..start + run]);
            i += run;
        }
    }
    let len = u32::try_from(encoded.len()).context("BSG RLE channel overflow")?;
    dst.extend_from_slice(&len.to_le_bytes());
    dst.extend_from_slice(&encoded);
    Ok(())
}

/// 将单帧封装为单层 `BSS-Composition`（用于回封或测试）。
pub fn encode_single_layer_composition(frame: &Frame, canvas_w: i16, canvas_h: i16, pos_x: i16, pos_y: i16) -> Result<Vec<u8>> {
    let meta = BsgHeader {
        ver_flag: 0,
        sub_ver: 1,
        unpacked_size: frame.width * frame.height * 4,
        width: u16::try_from(frame.width).context("width overflow")?,
        height: u16::try_from(frame.height).context("height overflow")?,
        align_tag: 16,
        pad_1e: 0,
        pos_x,
        pos_y,
        rect_left: 0,
        rect_top: 0,
        rect_right: frame.width as i16,
        frame_height: frame.height as i16,
        unk44: 0,
        frame_count: 1,
        pad_2e: 0,
        color_mode: 0,
        comp_mode: 1,
        data_offset: 64,
        data_size: 0,
        palette_offset: 0,
        transparency: 0,
        blend_mode: 2,
    };
    let layer = encode_bsg_mode1(frame, Some(&meta))?;
    let mut out = Vec::with_capacity(32 + layer.len());
    out.extend_from_slice(COMP_MAGIC);
    out.push(0); // reserved_10
    out.push(1); // layer_count = 1
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&canvas_w.to_le_bytes());
    out.extend_from_slice(&canvas_h.to_le_bytes());
    out.extend_from_slice(&[0u8; 6]);
    out.extend_from_slice(&layer);
    Ok(out)
}

/// 按原 `.bsg` 类型（`BSS-Graphics` 或 `BSS-Composition`）将修改后的 [`Frame`] 转回原格式字节。
pub fn reencode_matching_original(orig: &[u8], replacement: &Frame) -> Result<Vec<u8>> {
    match probe(orig)? {
        BsgProbe::Single(h) => {
            if h.comp_mode == 0 {
                encode_bsg_mode0(replacement, Some(&h))
            } else {
                encode_bsg_mode1(replacement, Some(&h))
            }
        }
        BsgProbe::Composition { header, layers } => {
            let cw = if header.canvas_width > 0 { header.canvas_width } else { replacement.width as i16 };
            let ch = if header.canvas_height > 0 { header.canvas_height } else { replacement.height as i16 };
            // 若新图与原单层尺寸一致则保留原 (pos_x, pos_y)，否则按全画布 (0, 0) 打包为单层组合图
            let (ox, oy) = if layers.len() == 1 && u32::from(layers[0].width) == replacement.width && u32::from(layers[0].height) == replacement.height {
                (layers[0].pos_x, layers[0].pos_y)
            } else {
                (0, 0)
            };
            encode_single_layer_composition(replacement, cw, ch, ox, oy)
        }
    }
}

// ============================================================================
// PNG / BMP 通用编解码辅助
// ============================================================================

/// 将 RGBA8 [`Frame`] 编码为标准 PNG 字节。
pub fn encode_png(frame: &Frame) -> Result<Vec<u8>> {
    frame.check()?;
    let rgba = frame.to_rgba()?;
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, frame.width, frame.height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header()?;
        writer.write_image_data(&rgba)?;
    }
    Ok(out)
}

/// 解码标准 PNG / BMP 等通用图片为 RGBA8 [`Frame`]。
pub fn decode_standard_image(bytes: &[u8]) -> Result<Frame> {
    let img = image::load_from_memory(bytes).context(tr!("无法解码标准图像", "Cannot decode standard image"))?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    Ok(Frame { width, height, channels: 4, pixels: rgba.into_raw(), delay_ms: 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode0_and_mode1_roundtrip_and_orientation() {
        // 构造上下不对称图像验证 Bottom-Up DIB 翻转正确性：顶行红、底行蓝
        let w = 6u32;
        let h = 4u32;
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                pixels[i] = if y == 0 { 255 } else { (x * 40) as u8 };
                pixels[i + 1] = (y * 50) as u8;
                pixels[i + 2] = if y == h - 1 { 255 } else { 10 };
                pixels[i + 3] = if x == 0 { 128 } else { 255 };
            }
        }
        let frame = Frame { width: w, height: h, channels: 4, pixels, delay_ms: 0 };

        let m0 = encode_bsg_mode0(&frame, None).unwrap();
        let d0 = decode_bsg(&m0).unwrap();
        assert_eq!(d0.header.comp_mode, 0);
        assert_eq!(d0.frame.pixels, frame.pixels);

        let m1 = encode_bsg_mode1(&frame, None).unwrap();
        let d1 = decode_bsg(&m1).unwrap();
        assert_eq!(d1.header.comp_mode, 1);
        assert_eq!(d1.frame.pixels, frame.pixels);
    }

    #[test]
    fn mode2_delta_lz77_decode_with_escape_literal() {
        // 构造 8bpp 1×8 图像：原始底行值 [10, 10, 10, 10, 10, 15, 15, 15]
        // 差分：[10, 0, 0, 0, 0, 5, 0, 0]；选 escape = 10（出现 1 次）
        // 流：[10, 10] (字面 10), 0, [10, 1, 3] (dist=1<10 -> 1, cnt=3), 5, 0, 0
        let stream = [10u8, 10, 0, 10, 1, 3, 5, 0, 0];
        let block_size = (5 + stream.len()) as u32;
        let mut payload = Vec::new();
        payload.push(10u8); // esc
        payload.extend_from_slice(&block_size.to_le_bytes());
        payload.extend_from_slice(&stream);

        let mut raw = vec![0u8; 64 + payload.len()];
        raw[0..16].copy_from_slice(BSG_MAGIC);
        raw[16] = 1; // ver_flag required for mode 2
        raw[17] = 1;
        raw[18..22].copy_from_slice(&8u32.to_le_bytes());
        raw[22..24].copy_from_slice(&8u16.to_le_bytes());
        raw[24..26].copy_from_slice(&1u16.to_le_bytes());
        raw[48] = 2; // 8bpp grayscale
        raw[49] = 2; // mode 2 Delta+LZ77
        raw[50..54].copy_from_slice(&64u32.to_le_bytes());
        raw[54..58].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        raw[64..].copy_from_slice(&payload);

        let dec = decode_bsg(&raw).unwrap();
        let expected_gray = [10u8, 10, 10, 10, 10, 15, 15, 15];
        for (i, &g) in expected_gray.iter().enumerate() {
            assert_eq!(dec.frame.pixels[i * 4], g);
            assert_eq!(dec.frame.pixels[i * 4 + 3], 255);
        }
    }

    #[test]
    fn composition_layered_and_reencode() {
        let base = Frame { width: 4, height: 4, channels: 4, pixels: [200, 0, 0, 255].repeat(16), delay_ms: 0 };
        let comp = encode_single_layer_composition(&base, 8, 8, 2, 2).unwrap();
        let dec = decode_composition(&comp).unwrap();
        assert_eq!((dec.canvas_width, dec.canvas_height), (8, 8));
        assert_eq!(dec.layers.len(), 1);
        let layered = dec.into_layered(None).unwrap();
        assert_eq!(layered.layers.len(), 1);
        assert_eq!(layered.composite.pixel_rgba(0, 0), Some([0, 0, 0, 0]));
        assert_eq!(layered.composite.pixel_rgba(2, 2), Some([200, 0, 0, 255]));
        let solo_off = layered.source.compose(&[false]).unwrap();
        assert_eq!(solo_off.pixel_rgba(2, 2), Some([0, 0, 0, 0]));
        assert!(layered.source.layer(0).is_ok());
        assert!(layered.source.layer(1).is_err());

        let re = reencode_matching_original(&comp, &base).unwrap();
        let dec2 = decode_composition(&re).unwrap();
        assert_eq!((dec2.layers[0].header.pos_x, dec2.layers[0].header.pos_y), (2, 2));
    }
}
