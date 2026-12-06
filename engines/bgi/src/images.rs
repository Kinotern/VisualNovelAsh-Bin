//! BGI / Ethornell 图像编解码：
//! - `CompressedBG___\0` v1（霍夫曼 + 零游程 RLE + 左上均值预测，8/16/24/32bpp，编解码）
//! - `CompressedBG___\0` v2（AAN 8×8 IDCT/FDCT + YCbCr + Alpha 1/2，8/24/32bpp，编解码）
//! - `CompressedBG_MT\0`（多线程分条带 `WeightOrder::V2` LSB 霍夫曼 + RLE + 条带预测，8/24/32bpp，编解码；已通过 `ona.exe` IDA 逆向与逐字节像素比对确认）
//! - 原始 BGI 位图（16 字节头，`flag=0` 线性 / `flag=1` 分通道蛇形差分，8/24/32bpp，编解码）
//! - 标准 PNG / BMP / TGA 透传与 PNG 编解码

use std::io::Cursor;

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use vnab_core::browse::Frame;
use vnab_core::inspect::{CanvasGuide, GuideKind, InspectReport, MetaSection, hex_preview};
use vnab_kit::palette;

use crate::codec::{
    LsbBitReader, LsbBitWriter, MsbBitReader, MsbBitWriter, WeightOrder, WeightedHuffman, crypt_bytes, read_uleb32, unwrap_layer, wrap_layer, write_uleb32,
};

pub const CBG_MAGIC: &[u8; 16] = b"CompressedBG___\0";
pub const CBG_MT_MAGIC: &[u8; 16] = b"CompressedBG_MT\0";
const MAX_PIXELS: usize = 134_217_728;

pub(crate) const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29,
    22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// AAN IDCT 缩放系数表（对应运行时 `0x140166150`）。
pub(crate) const AAN_SCALE: [f32; 64] = [
    1.0,
    1.387_039_9,
    1.306_563,
    1.175_875_5,
    1.0,
    0.785_694_96,
    0.541_196_1,
    0.275_899_38,
    1.387_039_9,
    1.923_879_5,
    1.812_254_9,
    1.630_986_3,
    1.387_039_9,
    1.089_790_2,
    0.750_660_54,
    0.382_683_43,
    1.306_563,
    1.812_254_9,
    1.707_106_8,
    1.536_355_5,
    1.306_563,
    1.026_56,
    0.707_106_77,
    0.360_479_92,
    1.175_875_5,
    1.630_986_3,
    1.536_355_5,
    1.382_683_4,
    1.175_875_5,
    0.923_879_5,
    0.636_379_3,
    0.324_423_34,
    1.0,
    1.387_039_9,
    1.306_563,
    1.175_875_5,
    1.0,
    0.785_694_96,
    0.541_196_1,
    0.275_899_38,
    0.785_694_96,
    1.089_790_2,
    1.026_56,
    0.923_879_5,
    0.785_694_96,
    0.617_316_54,
    0.425_215_04,
    0.216_772_75,
    0.541_196_1,
    0.750_660_54,
    0.707_106_77,
    0.636_379_3,
    0.541_196_1,
    0.425_215_04,
    0.292_893_23,
    0.149_315_67,
    0.275_899_38,
    0.382_683_43,
    0.360_479_92,
    0.324_423_34,
    0.275_899_38,
    0.216_772_75,
    0.149_315_67,
    0.076_120_466,
];

/// 图片格式种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    CbgV1,
    CbgV2,
    CbgMt,
    RawBgi,
    Png,
    Bmp,
}

impl ImageKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::CbgV1 => "CompressedBG v1",
            Self::CbgV2 => "CompressedBG v2",
            Self::CbgMt => "CompressedBG_MT",
            Self::RawBgi => "BGI Raw",
            Self::Png => "PNG",
            Self::Bmp => "BMP",
        }
    }
}

/// 图片元信息（不含像素，便于快速列表与导出索引）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageMeta {
    pub kind: ImageKind,
    pub width: u32,
    pub height: u32,
    pub bpp: u16,
    pub origin: Option<(u16, u16)>,
}

/// 判断解开外层封装后的字节是否为受支持的图像格式，并解析头部元信息。
#[must_use]
pub fn probe_unwrapped(data: &[u8]) -> Option<ImageMeta> {
    probe_unwrapped_head(data, data.len())
}

/// 仅凭解开封装后的前段头部切片与真实总长度探测图片元信息（避免大文件全量解压）。
#[must_use]
pub(crate) fn probe_unwrapped_head(data: &[u8], full_size: usize) -> Option<ImageMeta> {
    if data.len() >= 48 && data.starts_with(CBG_MAGIC) {
        let width = u32::from(u16::from_le_bytes([data[16], data[17]]));
        let height = u32::from(u16::from_le_bytes([data[18], data[19]]));
        let bpp = u16::from_le_bytes([data[20], data[21]]);
        let ver = u16::from_le_bytes([data[46], data[47]]);
        if width == 0 || height == 0 || !matches!(bpp, 8 | 16 | 24 | 32) || ver > 2 {
            return None;
        }
        let has_orig = u16::from_le_bytes([data[26], data[27]]) == 1;
        let ox = u16::from_le_bytes([data[28], data[29]]);
        let oy = u16::from_le_bytes([data[30], data[31]]);
        let kind = if ver == 2 { ImageKind::CbgV2 } else { ImageKind::CbgV1 };
        return Some(ImageMeta { kind, width, height, bpp, origin: has_orig.then_some((ox, oy)) });
    }
    if data.len() >= 48 && data.starts_with(CBG_MT_MAGIC) {
        let width = u32::from_le_bytes([data[16], data[17], data[18], data[19]]);
        let height = u32::from_le_bytes([data[20], data[21], data[22], data[23]]);
        let strip_h = u32::from_le_bytes([data[24], data[25], data[26], data[27]]);
        let bpp = u32::from_le_bytes([data[28], data[29], data[30], data[31]]);
        if width == 0 || height == 0 || strip_h == 0 || !matches!(bpp, 8 | 24 | 32) {
            return None;
        }
        return Some(ImageMeta { kind: ImageKind::CbgMt, width, height, bpp: bpp as u16, origin: None });
    }
    if data.len() >= 24 && data.starts_with(b"\x89PNG\r\n\x1a\n") {
        let width = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
        let height = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
        return Some(ImageMeta { kind: ImageKind::Png, width, height, bpp: 32, origin: None });
    }
    if data.len() >= 30 && data.starts_with(b"BM") {
        let width = i32::from_le_bytes([data[18], data[19], data[20], data[21]]).unsigned_abs();
        let height = i32::from_le_bytes([data[22], data[23], data[24], data[25]]).unsigned_abs();
        let bpp = u16::from_le_bytes([data[28], data[29]]);
        if width > 0 && height > 0 && matches!(bpp, 8 | 16 | 24 | 32) {
            return Some(ImageMeta { kind: ImageKind::Bmp, width, height, bpp, origin: None });
        }
    }
    probe_raw_bgi_with_len(data, full_size)
}

#[must_use]
fn probe_raw_bgi_with_len(data: &[u8], full_size: usize) -> Option<ImageMeta> {
    if data.len() < 16 {
        return None;
    }
    let width = u32::from(u16::from_le_bytes([data[0], data[1]]));
    let height = u32::from(u16::from_le_bytes([data[2], data[3]]));
    let bpp = u16::from_le_bytes([data[4], data[5]]);
    let flag = u16::from_le_bytes([data[6], data[7]]);
    let has_orig = u16::from_le_bytes([data[10], data[11]]);
    if width == 0 || height == 0 || !matches!(bpp, 8 | 24 | 32) || flag > 1 || has_orig > 1 {
        return None;
    }
    let need = 16usize.checked_add((width as usize).checked_mul(height as usize)?.checked_mul(usize::from(bpp / 8))?)?;
    if need != full_size {
        return None;
    }
    let ox = u16::from_le_bytes([data[12], data[13]]);
    let oy = u16::from_le_bytes([data[14], data[15]]);
    Some(ImageMeta { kind: ImageKind::RawBgi, width, height, bpp, origin: (has_orig == 1).then_some((ox, oy)) })
}

/// 解码任意 BGI 图像（自动解开 DSC / BSE 外层封装），返回 RGBA8 [`Frame`] 与元信息。
pub fn decode_any(raw_member: &[u8]) -> Result<(Frame, ImageMeta)> {
    let (data, _) = unwrap_layer(raw_member)?;
    decode_unwrapped(&data)
}

/// 解码已解开 DSC/BSE 的图像字节。
pub fn decode_unwrapped(data: &[u8]) -> Result<(Frame, ImageMeta)> {
    let meta = probe_unwrapped(data).ok_or_else(|| anyhow::anyhow!("{}", tr!("不是受支持的 BGI 图片格式", "not a supported BGI image format")))?;
    let frame = match meta.kind {
        ImageKind::CbgV1 => decode_cbg_v1(data, meta)?,
        ImageKind::CbgV2 => decode_cbg_v2(data, meta)?,
        ImageKind::CbgMt => decode_cbg_mt(data, meta)?,
        ImageKind::RawBgi => decode_raw_bgi(data, meta)?,
        ImageKind::Png => decode_png(data)?,
        ImageKind::Bmp => decode_bmp(data)?,
    };
    Ok((frame, meta))
}

/// 探查 CBG v2 32bpp 图像中 Alpha 流的编码模式（1=LZ 回溯 / 2=霍夫曼 8×8 掩码）。
fn peek_v2_alpha_mode(payload: &[u8], height: usize, bpp: u16) -> Option<u32> {
    if bpp != 32 {
        return None;
    }
    let rows = height.div_ceil(8);
    let mut pos = 0usize;
    let _ = read_weights(payload, &mut pos, 16).ok()?;
    let _ = read_weights(payload, &mut pos, 176).ok()?;
    let need = rows.checked_add(1)?.checked_mul(4)?;
    let off_end = pos.checked_add(need)?;
    if off_end > payload.len() {
        return None;
    }
    let last_row_off = u32::from_le_bytes(payload.get(pos + (rows - 1) * 4..pos + rows * 4)?.try_into().ok()?) as usize;
    let alpha_off = u32::from_le_bytes(payload.get(pos + rows * 4..pos + (rows + 1) * 4)?.try_into().ok()?) as usize;
    if alpha_off < last_row_off || alpha_off + 4 > payload.len() {
        return None;
    }
    Some(u32::from_le_bytes(payload.get(alpha_off..alpha_off + 4)?.try_into().ok()?))
}

/// 生成已解封 BGI 图像（CBG v1/v2、CBG_MT、RawBgi，或内嵌 PNG/BMP）的结构化检视报告。
#[must_use]
pub fn inspect_unwrapped(name: &str, data: &[u8], meta: ImageMeta) -> Option<InspectReport> {
    match meta.kind {
        ImageKind::Png | ImageKind::Bmp => vnab_core::media::inspect_media(name, data),
        ImageKind::CbgV1 | ImageKind::CbgV2 => {
            if data.len() < 48 || !data.starts_with(CBG_MAGIC) {
                return None;
            }
            let mut rep = InspectReport::default();
            let mut sec = MetaSection::new("engine", tr!("CompressedBG 图像头", "CompressedBG Image Header"));
            let ver = u16::from_le_bytes([data[46], data[47]]);
            let has_orig = u16::from_le_bytes([data[26], data[27]]);
            let ox = u16::from_le_bytes([data[28], data[29]]);
            let oy = u16::from_le_bytes([data[30], data[31]]);
            let intermediate = u32::from_le_bytes([data[32], data[33], data[34], data[35]]);
            let seed = u32::from_le_bytes([data[36], data[37], data[38], data[39]]);
            let enc_len = u32::from_le_bytes([data[40], data[41], data[42], data[43]]);
            let sum = data[44];
            let xor = data[45];

            sec.push(tr!("格式版本", "Version"), format!("v{ver}"));
            sec.push(tr!("位深", "Bit depth"), format!("{} bpp", meta.bpp));
            sec.push(
                tr!("原点标志", "Origin flag"),
                if has_orig == 1 {
                    tr!("启用（1）", "Enabled (1)").to_owned()
                } else if has_orig == 0 {
                    tr!("关闭（0）", "Disabled (0)").to_owned()
                } else {
                    trf!("异常值（{has_orig}）", "Unexpected value ({has_orig})")
                },
            );
            if has_orig == 1 || ox != 0 || oy != 0 {
                sec.push(tr!("原点偏移", "Origin offset"), format!("({ox}, {oy})"));
                rep.guides.push(CanvasGuide {
                    label: tr!("原点", "Origin").to_owned(),
                    left: i64::from(ox),
                    top: i64::from(oy),
                    width: 0,
                    height: 0,
                    kind: GuideKind::Origin,
                });
            }
            if meta.kind == ImageKind::CbgV1 || intermediate != 0 {
                sec.push(tr!("中间 RLE 长度", "Intermediate RLE length"), format!("{intermediate} B"));
            }
            sec.push(tr!("加密种子", "Encryption seed"), format!("0x{seed:08X}"));
            sec.push(tr!("元数据表长度", "Metadata table length"), format!("{enc_len} B"));
            sec.push(tr!("校验和", "Checksums"), format!("sum=0x{sum:02X}, xor=0x{xor:02X}"));

            let mut unk = MetaSection::new("unknown", tr!("未解析 / 保留字节", "Unparsed / Reserved Bytes"));
            if let Some(unr) = data.get(22..26)
                && unr.iter().any(|&b| b != 0)
            {
                let hex = hex_preview(unr, 16);
                let msg = tr!("头部 0x16..0x1A (22..26) 存在非零未解析字节", "Non-zero unparsed bytes at header 0x16..0x1A (22..26)").to_owned();
                unk.push_warn("0x16..0x1A (22..26)", hex, Some(msg.clone()));
                rep.warnings.push(msg);
            }

            if meta.kind == ImageKind::CbgV2
                && let Ok((table, payload_off)) = verify_cbg_table(data)
            {
                if let Some(mode) = peek_v2_alpha_mode(&data[payload_off..], meta.height as usize, meta.bpp) {
                    let mode_desc = match mode {
                        1 => tr!("模式 1（2D LZ 回溯）", "Mode 1 (2D LZ back-reference)").to_owned(),
                        2 => tr!("模式 2（霍夫曼 + 8×8 块掩码）", "Mode 2 (Huffman + 8×8 block mask)").to_owned(),
                        other => trf!("模式 {other}（未知）", "Mode {other} (unknown)"),
                    };
                    sec.push(tr!("Alpha 编码", "Alpha mode"), mode_desc);
                } else if meta.bpp == 32 {
                    sec.push(tr!("Alpha 编码", "Alpha mode"), tr!("无独立 Alpha 流", "No separate alpha stream"));
                }
                if table.len() > 128 {
                    let extra = &table[128..];
                    let hex = hex_preview(extra, 32);
                    if extra.iter().any(|&b| b != 0) {
                        let msg =
                            trf!("v2 元数据表 128..{} 存在非零附加字节（{} B）", "Non-zero extra bytes in v2 table[128..{}] ({} B)", table.len(), extra.len());
                        unk.push_warn(format!("table[128..{}]", table.len()), hex, Some(msg.clone()));
                        rep.warnings.push(msg);
                    } else {
                        unk.push(format!("table[128..{}]", table.len()), trf!("{} B 全零", "{} B all zeros", extra.len()));
                    }
                }
            }
            rep.color_summary = Some(match meta.bpp {
                8 => "Gray/8".to_owned(),
                16 => "RGB565/16".to_owned(),
                24 => if meta.kind == ImageKind::CbgV2 { "RGB/8 (YCbCr 8×8 DCT)" } else { "BGR/8" }.to_owned(),
                _ => if meta.kind == ImageKind::CbgV2 { "RGBA/8 (YCbCr 8×8 DCT + Alpha)" } else { "BGRA/8" }.to_owned(),
            });
            rep.push_section(sec);
            rep.push_section(unk);
            Some(rep)
        }
        ImageKind::CbgMt => {
            if data.len() < 48 || !data.starts_with(CBG_MT_MAGIC) {
                return None;
            }
            let strip_h = u32::from_le_bytes([data[24], data[25], data[26], data[27]]);
            let strips = if strip_h > 0 { meta.height.div_ceil(strip_h) } else { 0 };
            let mut rep = InspectReport::default();
            let mut sec = MetaSection::new("engine", tr!("CompressedBG_MT 图像头", "CompressedBG_MT Image Header"));
            sec.push(tr!("位深", "Bit depth"), format!("{} bpp", meta.bpp));
            sec.push(tr!("条带高度", "Strip height"), trf!("{strip_h} 行", "{strip_h} rows"));
            sec.push(tr!("条带数量", "Strip count"), strips.to_string());
            rep.color_summary = Some(match meta.bpp {
                8 => "Gray/8".to_owned(),
                24 => "BGR/8".to_owned(),
                _ => "BGRA/8".to_owned(),
            });
            rep.push_section(sec);
            if let Some(unr) = data.get(32..48)
                && unr.iter().any(|&b| b != 0)
            {
                let mut unk = MetaSection::new("unknown", tr!("未解析 / 保留字节", "Unparsed / Reserved Bytes"));
                let hex = hex_preview(unr, 32);
                let msg = tr!("头部 0x20..0x30 (32..48) 存在非零未解析字节", "Non-zero unparsed bytes at header 0x20..0x30 (32..48)").to_owned();
                unk.push_warn("0x20..0x30 (32..48)", hex, Some(msg.clone()));
                rep.warnings.push(msg);
                rep.push_section(unk);
            }
            Some(rep)
        }
        ImageKind::RawBgi => {
            if data.len() < 16 {
                return None;
            }
            let flag = u16::from_le_bytes([data[6], data[7]]);
            let has_orig = u16::from_le_bytes([data[10], data[11]]);
            let ox = u16::from_le_bytes([data[12], data[13]]);
            let oy = u16::from_le_bytes([data[14], data[15]]);
            let mut rep = InspectReport::default();
            let mut sec = MetaSection::new("engine", tr!("BGI 原始位图头", "BGI Raw Bitmap Header"));
            sec.push(tr!("位深", "Bit depth"), format!("{} bpp", meta.bpp));
            sec.push(
                tr!("像素排列", "Pixel layout"),
                match flag {
                    0 => tr!("0（线性像素）", "0 (Linear)").to_owned(),
                    1 => tr!("1（分通道蛇形差分）", "1 (Per-channel serpentine delta)").to_owned(),
                    other => trf!("{other}（未知）", "{other} (unknown)"),
                },
            );
            sec.push(tr!("原点标志", "Origin flag"), if has_orig == 1 { tr!("启用（1）", "Enabled (1)") } else { tr!("关闭（0）", "Disabled (0)") });
            if has_orig == 1 || ox != 0 || oy != 0 {
                sec.push(tr!("原点偏移", "Origin offset"), format!("({ox}, {oy})"));
                rep.guides.push(CanvasGuide {
                    label: tr!("原点", "Origin").to_owned(),
                    left: i64::from(ox),
                    top: i64::from(oy),
                    width: 0,
                    height: 0,
                    kind: GuideKind::Origin,
                });
            }
            rep.color_summary = Some(match meta.bpp {
                8 => "Gray/8".to_owned(),
                24 => "BGR/8".to_owned(),
                _ => "BGRA/8".to_owned(),
            });
            rep.push_section(sec);
            if let Some(unr) = data.get(8..10)
                && unr.iter().any(|&b| b != 0)
            {
                let mut unk = MetaSection::new("unknown", tr!("未解析 / 保留字节", "Unparsed / Reserved Bytes"));
                let hex = hex_preview(unr, 16);
                let msg = tr!("头部 0x08..0x0A (8..10) 存在非零未解析字节", "Non-zero unparsed bytes at header 0x08..0x0A (8..10)").to_owned();
                unk.push_warn("0x08..0x0A (8..10)", hex, Some(msg.clone()));
                rep.warnings.push(msg);
                rep.push_section(unk);
            }
            Some(rep)
        }
    }
}

fn decode_bmp(data: &[u8]) -> Result<Frame> {
    ensure!(data.len() >= 54 && data.starts_with(b"BM"), "{}", tr!("BMP 文件头不完整", "incomplete BMP header"));
    let data_off = u32::from_le_bytes([data[10], data[11], data[12], data[13]]) as usize;
    let dib_size = u32::from_le_bytes([data[14], data[15], data[16], data[17]]) as usize;
    let raw_w = i32::from_le_bytes([data[18], data[19], data[20], data[21]]);
    let raw_h = i32::from_le_bytes([data[22], data[23], data[24], data[25]]);
    let bpp = u16::from_le_bytes([data[28], data[29]]);
    let comp = u32::from_le_bytes([data[30], data[31], data[32], data[33]]);
    ensure!(
        raw_w > 0 && raw_h != 0 && matches!(bpp, 8 | 24 | 32) && comp == 0,
        "{}",
        tr!("不支持的 BMP 编码或尺寸", "unsupported BMP compression or dimensions")
    );
    let w = raw_w as usize;
    let h = raw_h.unsigned_abs() as usize;
    let top_down = raw_h < 0;
    let ch = usize::from(bpp / 8);
    let stride = (w * ch).div_ceil(4) * 4;
    ensure!(data_off + stride * h <= data.len(), "{}", tr!("BMP 像素数据不完整", "truncated BMP pixel data"));
    let pal_off = 14 + dib_size;
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        let src_y = if top_down { y } else { h - 1 - y };
        let row = &data[data_off + src_y * stride..data_off + (src_y + 1) * stride];
        for x in 0..w {
            let d = &mut rgba[(y * w + x) * 4..(y * w + x + 1) * 4];
            match bpp {
                8 => {
                    let idx = usize::from(row[x]);
                    if pal_off + (idx + 1) * 4 <= data_off {
                        let p = &data[pal_off + idx * 4..pal_off + (idx + 1) * 4];
                        d.copy_from_slice(&[p[2], p[1], p[0], 255]);
                    } else {
                        d.copy_from_slice(&[row[x], row[x], row[x], 255]);
                    }
                }
                24 => {
                    let s = &row[x * 3..x * 3 + 3];
                    d.copy_from_slice(&[s[2], s[1], s[0], 255]);
                }
                _ => {
                    let s = &row[x * 4..x * 4 + 4];
                    d.copy_from_slice(&[s[2], s[1], s[0], s[3]]);
                }
            }
        }
    }
    Ok(Frame { width: w as u32, height: h as u32, channels: 4, pixels: rgba, delay_ms: 0 })
}

fn bgr_to_rgba_frame(width: u32, height: u32, bpp: u16, bytes: &[u8]) -> Result<Frame> {
    let pixels_n = (width as usize).checked_mul(height as usize).ok_or_else(|| anyhow::anyhow!("{}", tr!("图片尺寸溢出", "image dimensions overflow")))?;
    let mut rgba = Vec::with_capacity(pixels_n * 4);
    match bpp {
        8 => {
            ensure!(bytes.len() == pixels_n, "{}", tr!("8 位像素缓冲大小不符", "8-bit pixel buffer length mismatch"));
            for &v in bytes {
                rgba.extend_from_slice(&[v, v, v, 255]);
            }
        }
        16 => {
            ensure!(bytes.len() == pixels_n * 2, "{}", tr!("16 位像素缓冲大小不符", "16-bit pixel buffer length mismatch"));
            for chunk in bytes.as_chunks::<2>().0 {
                let p = u16::from_le_bytes([chunk[0], chunk[1]]);
                let b = ((p & 0x1F) << 3) as u8;
                let g = (((p >> 5) & 0x3F) << 2) as u8;
                let r = (((p >> 11) & 0x1F) << 3) as u8;
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
        }
        24 => {
            ensure!(bytes.len() == pixels_n * 3, "{}", tr!("24 位像素缓冲大小不符", "24-bit pixel buffer length mismatch"));
            for chunk in bytes.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[chunk[2], chunk[1], chunk[0], 255]);
            }
        }
        32 => {
            ensure!(bytes.len() == pixels_n * 4, "{}", tr!("32 位像素缓冲大小不符", "32-bit pixel buffer length mismatch"));
            for chunk in bytes.as_chunks::<4>().0 {
                rgba.extend_from_slice(&[chunk[2], chunk[1], chunk[0], chunk[3]]);
            }
        }
        _ => bail!("{}", trf!("不支持的位深：{bpp}", "unsupported bit depth: {bpp}")),
    }
    Ok(Frame { width, height, channels: 4, pixels: rgba, delay_ms: 0 })
}

fn rgba_to_bgr(frame: &Frame, bpp: u16) -> Result<Vec<u8>> {
    let rgba = frame.to_rgba()?;
    let n = (frame.width as usize) * (frame.height as usize);
    let mut out = Vec::with_capacity(n * usize::from(bpp / 8));
    match bpp {
        8 => {
            for px in rgba.as_chunks::<4>().0 {
                let luma = (u32::from(px[0]) * 77 + u32::from(px[1]) * 150 + u32::from(px[2]) * 29) >> 8;
                out.push(luma as u8);
            }
        }
        16 => {
            for px in rgba.as_chunks::<4>().0 {
                let r5 = u16::from(px[0] >> 3);
                let g6 = u16::from(px[1] >> 2);
                let b5 = u16::from(px[2] >> 3);
                let packed = (r5 << 11) | (g6 << 5) | b5;
                out.extend_from_slice(&packed.to_le_bytes());
            }
        }
        24 => {
            for px in rgba.as_chunks::<4>().0 {
                out.extend_from_slice(&[px[2], px[1], px[0]]);
            }
        }
        32 => {
            for px in rgba.as_chunks::<4>().0 {
                out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
            }
        }
        _ => bail!("{}", trf!("不支持重新编码的位深：{bpp}", "unsupported bit depth for encoding: {bpp}")),
    }
    Ok(out)
}

fn undo_avg_predictor(pixels: &mut [u8], width: usize, height: usize, channels: usize) {
    let stride = width * channels;
    for i in channels..stride {
        pixels[i] = pixels[i].wrapping_add(pixels[i - channels]);
    }
    for y in 1..height {
        let at = y * stride;
        for c in 0..channels {
            pixels[at + c] = pixels[at + c].wrapping_add(pixels[at + c - stride]);
        }
        for i in at + channels..at + stride {
            let pred = ((u16::from(pixels[i - channels]) + u16::from(pixels[i - stride])) / 2) as u8;
            pixels[i] = pixels[i].wrapping_add(pred);
        }
    }
}

fn apply_avg_predictor(raw: &[u8], width: usize, height: usize, channels: usize) -> Vec<u8> {
    let stride = width * channels;
    let mut delta = raw.to_vec();
    for y in 0..height {
        for x in 0..width {
            for c in 0..channels {
                let i = y * stride + x * channels + c;
                let pred = match (x > 0, y > 0) {
                    (false, false) => 0u16,
                    (true, false) => u16::from(raw[i - channels]),
                    (false, true) => u16::from(raw[i - stride]),
                    (true, true) => (u16::from(raw[i - channels]) + u16::from(raw[i - stride])) / 2,
                };
                delta[i] = raw[i].wrapping_sub(pred as u8);
            }
        }
    }
    delta
}

fn decode_zero_rle(runs: &[u8], expected_len: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(expected_len);
    let mut pos = 0usize;
    let mut zeros = false;
    while pos < runs.len() {
        let count = read_uleb32(runs, &mut pos)? as usize;
        ensure!(count <= expected_len - out.len(), "{}", tr!("RLE 解码超出像素缓冲大小", "RLE output exceeds pixel buffer"));
        if zeros {
            out.resize(out.len() + count, 0);
        } else {
            ensure!(pos + count <= runs.len(), "{}", tr!("RLE 字面量段被截断", "truncated RLE literal run"));
            out.extend_from_slice(&runs[pos..pos + count]);
            pos += count;
        }
        zeros = !zeros;
    }
    ensure!(out.len() == expected_len, "{}", tr!("RLE 输出像素数与文件头不符", "RLE output length does not match header"));
    Ok(out)
}

fn encode_zero_rle(delta: &[u8]) -> Vec<u8> {
    let mut packed = Vec::with_capacity(delta.len() / 2 + 16);
    let mut literal = 0usize;
    let mut i = 0usize;
    while i < delta.len() {
        if delta[i] != 0 {
            i += 1;
            continue;
        }
        let start = i;
        while i < delta.len() && delta[i] == 0 {
            i += 1;
        }
        if i - start > 4 {
            write_uleb32(&mut packed, (start - literal) as u32);
            packed.extend_from_slice(&delta[literal..start]);
            write_uleb32(&mut packed, (i - start) as u32);
            literal = i;
        }
    }
    if literal < delta.len() {
        write_uleb32(&mut packed, (delta.len() - literal) as u32);
        packed.extend_from_slice(&delta[literal..]);
    }
    packed
}

fn decode_raw_bgi(data: &[u8], meta: ImageMeta) -> Result<Frame> {
    let flag = u16::from_le_bytes([data[6], data[7]]);
    let ch = usize::from(meta.bpp / 8);
    let (w, h) = (meta.width as usize, meta.height as usize);
    let payload = &data[16..];
    if flag == 0 {
        return bgr_to_rgba_frame(meta.width, meta.height, meta.bpp, payload);
    }
    let mut pixels = vec![0u8; w * h * ch];
    let mut pos = 0usize;
    for c in 0..ch {
        let mut acc = 0u8;
        for y in 0..h {
            if y % 2 == 0 {
                for x in 0..w {
                    acc = acc.wrapping_add(payload[pos]);
                    pos += 1;
                    pixels[(y * w + x) * ch + c] = acc;
                }
            } else {
                for x in (0..w).rev() {
                    acc = acc.wrapping_add(payload[pos]);
                    pos += 1;
                    pixels[(y * w + x) * ch + c] = acc;
                }
            }
        }
    }
    bgr_to_rgba_frame(meta.width, meta.height, meta.bpp, &pixels)
}

#[cfg(test)]
fn encode_raw_bgi(frame: &Frame, bpp: u16, template: Option<&[u8]>) -> Result<Vec<u8>> {
    encode_raw_bgi_with_meta(frame, bpp, template, None)
}

fn encode_raw_bgi_with_meta(frame: &Frame, bpp: u16, template: Option<&[u8]>, origin_meta: Option<&ImageOriginMeta>) -> Result<Vec<u8>> {
    ensure!(
        frame.width <= u32::from(u16::MAX) && frame.height <= u32::from(u16::MAX),
        "{}",
        tr!("原始 BGI 位图尺寸超出 16 位上限", "raw BGI bitmap dimensions exceed 16-bit limit")
    );
    let mut hdr = [0u8; 16];
    if let Some(t) = template.filter(|t| t.len() >= 16) {
        hdr.copy_from_slice(&t[..16]);
    }
    let flag = u16::from_le_bytes([hdr[6], hdr[7]]).min(1);
    hdr[0..2].copy_from_slice(&(frame.width as u16).to_le_bytes());
    hdr[2..4].copy_from_slice(&(frame.height as u16).to_le_bytes());
    hdr[4..6].copy_from_slice(&bpp.to_le_bytes());
    hdr[6..8].copy_from_slice(&flag.to_le_bytes());
    apply_origin_to_raw_hdr(&mut hdr, origin_meta);
    let raw = rgba_to_bgr(frame, bpp)?;
    let body = if flag == 0 {
        raw
    } else {
        let ch = usize::from(bpp / 8);
        let (w, h) = (frame.width as usize, frame.height as usize);
        let mut enc = Vec::with_capacity(raw.len());
        for c in 0..ch {
            let mut prev = 0u8;
            for y in 0..h {
                if y % 2 == 0 {
                    for x in 0..w {
                        let v = raw[(y * w + x) * ch + c];
                        enc.push(v.wrapping_sub(prev));
                        prev = v;
                    }
                } else {
                    for x in (0..w).rev() {
                        let v = raw[(y * w + x) * ch + c];
                        enc.push(v.wrapping_sub(prev));
                        prev = v;
                    }
                }
            }
        }
        enc
    };
    let mut out = Vec::with_capacity(16 + body.len());
    out.extend_from_slice(&hdr);
    out.extend_from_slice(&body);
    Ok(out)
}

fn verify_cbg_table(data: &[u8]) -> Result<(Vec<u8>, usize)> {
    let seed = u32::from_le_bytes([data[36], data[37], data[38], data[39]]);
    let enc_len = u32::from_le_bytes([data[40], data[41], data[42], data[43]]) as usize;
    let expected_sum = data[44];
    let expected_xor = data[45];
    let table_end = 48usize
        .checked_add(enc_len)
        .filter(|&e| e <= data.len())
        .ok_or_else(|| anyhow::anyhow!("{}", tr!("CompressedBG 加密表被截断", "CompressedBG metadata table truncated")))?;
    let table = crypt_bytes(&data[48..table_end], seed, false);
    let mut sum = 0u8;
    let mut xor = 0u8;
    for &b in &table {
        sum = sum.wrapping_add(b);
        xor ^= b;
    }
    ensure!(sum == expected_sum && xor == expected_xor, "{}", tr!("CompressedBG 元数据校验不符", "CompressedBG metadata checksum mismatch"));
    Ok((table, table_end))
}

fn read_weights(data: &[u8], pos: &mut usize, count: usize) -> Result<Vec<u32>> {
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(read_uleb32(data, pos)?);
    }
    Ok(out)
}

fn decode_cbg_v1(data: &[u8], meta: ImageMeta) -> Result<Frame> {
    let intermediate = u32::from_le_bytes([data[32], data[33], data[34], data[35]]) as usize;
    let (table, payload_off) = verify_cbg_table(data)?;
    let mut pos = 0usize;
    let weights = read_weights(&table, &mut pos, 256)?;
    let tree = WeightedHuffman::build(&weights, WeightOrder::V1)?;
    let mut bits = MsbBitReader::new(&data[payload_off..]);
    let mut runs = Vec::with_capacity(intermediate);
    for _ in 0..intermediate {
        runs.push(tree.decode_msb(&mut bits)? as u8);
    }
    let ch = usize::from(meta.bpp / 8);
    let expected = (meta.width as usize) * (meta.height as usize) * ch;
    let mut pixels = decode_zero_rle(&runs, expected)?;
    undo_avg_predictor(&mut pixels, meta.width as usize, meta.height as usize, ch);
    bgr_to_rgba_frame(meta.width, meta.height, meta.bpp, &pixels)
}

pub fn encode_cbg_v1(frame: &Frame, bpp: u16, template: Option<&[u8]>) -> Result<Vec<u8>> {
    encode_cbg_v1_with_meta(frame, bpp, template, None)
}

fn encode_cbg_v1_with_meta(frame: &Frame, bpp: u16, template: Option<&[u8]>, origin_meta: Option<&ImageOriginMeta>) -> Result<Vec<u8>> {
    ensure!(
        frame.width <= u32::from(u16::MAX) && frame.height <= u32::from(u16::MAX),
        "{}",
        tr!("CBG v1 尺寸超出 16 位上限", "CBG v1 dimensions exceed 16-bit limit")
    );
    let ch = usize::from(bpp / 8);
    let raw = rgba_to_bgr(frame, bpp)?;
    let delta = apply_avg_predictor(&raw, frame.width as usize, frame.height as usize, ch);
    let packed = encode_zero_rle(&delta);
    let mut weights = [0u32; 256];
    for &b in &packed {
        weights[usize::from(b)] += 1;
    }
    let tree = WeightedHuffman::build(&weights, WeightOrder::V1)?;
    let codes = tree.codes(256);
    let mut table = Vec::with_capacity(512);
    for w in weights {
        write_uleb32(&mut table, w);
    }
    let mut bw = MsbBitWriter::default();
    for &b in &packed {
        for &bit in &codes[usize::from(b)] {
            bw.put_bit(bit);
        }
    }
    bw.align_byte();
    let mut hdr = [0u8; 48];
    if let Some(t) = template.filter(|t| t.len() >= 48) {
        hdr.copy_from_slice(&t[..48]);
    }
    hdr[..16].copy_from_slice(CBG_MAGIC);
    hdr[16..18].copy_from_slice(&(frame.width as u16).to_le_bytes());
    hdr[18..20].copy_from_slice(&(frame.height as u16).to_le_bytes());
    hdr[20..24].copy_from_slice(&u32::from(bpp).to_le_bytes());
    apply_origin_to_cbg_hdr(&mut hdr, origin_meta);
    hdr[32..36].copy_from_slice(&(packed.len() as u32).to_le_bytes());
    let seed = u32::from_le_bytes([hdr[36], hdr[37], hdr[38], hdr[39]]);
    hdr[40..44].copy_from_slice(&(table.len() as u32).to_le_bytes());
    let mut sum = 0u8;
    let mut xor = 0u8;
    for &b in &table {
        sum = sum.wrapping_add(b);
        xor ^= b;
    }
    hdr[44] = sum;
    hdr[45] = xor;
    hdr[46..48].copy_from_slice(&1u16.to_le_bytes());
    let enc_table = crypt_bytes(&table, seed, true);
    let mut out = Vec::with_capacity(48 + enc_table.len() + bw.data.len());
    out.extend_from_slice(&hdr);
    out.extend_from_slice(&enc_table);
    out.extend_from_slice(&bw.data);
    Ok(out)
}

/// 解码 `CompressedBG_MT\0`（多线程条带，`WeightOrder::V2` + LSB 位流，验证于 `ona.exe` `sub_1400C02A0`）。
fn decode_cbg_mt(data: &[u8], meta: ImageMeta) -> Result<Frame> {
    let width = meta.width as usize;
    let height = meta.height as usize;
    let strip_h = u32::from_le_bytes([data[24], data[25], data[26], data[27]]) as usize;
    let bpp = meta.bpp;
    let ch = usize::from(bpp / 8);
    ensure!(width * height <= MAX_PIXELS && strip_h > 0, "{}", tr!("CompressedBG_MT 尺寸或条带高度无效", "invalid CompressedBG_MT dimensions or strip height"));
    let strips = height.div_ceil(strip_h);
    let table_end = 48usize
        .checked_add(strips * 4)
        .filter(|&e| e <= data.len())
        .ok_or_else(|| anyhow::anyhow!("{}", tr!("CompressedBG_MT 条带偏移表不完整", "truncated CompressedBG_MT strip table")))?;
    let mut offsets = Vec::with_capacity(strips + 1);
    for i in 0..strips {
        let p = 48 + i * 4;
        offsets.push(u32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]) as usize);
    }
    offsets.push(data.len());
    ensure!(
        offsets[0] >= table_end && offsets.windows(2).all(|w| w[0] < w[1] && w[1] <= data.len()),
        "{}",
        tr!("CompressedBG_MT 条带偏移无效", "invalid CompressedBG_MT strip offsets")
    );

    let decoded_strips: Result<Vec<Vec<u8>>> = (0..strips)
        .into_par_iter()
        .map(|si| {
            let sdata = &data[offsets[si]..offsets[si + 1]];
            ensure!(sdata.len() >= 4, "{}", tr!("CompressedBG_MT 条带头不完整", "truncated CompressedBG_MT strip header"));
            let rle_len = u32::from_le_bytes([sdata[0], sdata[1], sdata[2], sdata[3]]) as usize;
            let mut pos = 4usize;
            let weights = read_weights(sdata, &mut pos, 256)?;
            let tree = WeightedHuffman::build(&weights, WeightOrder::V2)?;
            let mut bits = LsbBitReader::new(&sdata[pos..]);
            let mut runs = Vec::with_capacity(rle_len);
            for _ in 0..rle_len {
                runs.push(tree.decode_lsb(&mut bits)? as u8);
            }
            let cur_h = strip_h.min(height - si * strip_h);
            let mut raw = decode_zero_rle(&runs, width * cur_h * ch)?;
            undo_avg_predictor(&mut raw, width, cur_h, ch);
            Ok(raw)
        })
        .collect();
    let mut all_pixels = Vec::with_capacity(width * height * ch);
    for strip in decoded_strips? {
        all_pixels.extend_from_slice(&strip);
    }
    bgr_to_rgba_frame(meta.width, meta.height, bpp, &all_pixels)
}

/// 编码 `CompressedBG_MT\0`（保留原条带高度，默认 60 行）。
pub fn encode_cbg_mt(frame: &Frame, bpp: u16, template: Option<&[u8]>) -> Result<Vec<u8>> {
    let width = frame.width as usize;
    let height = frame.height as usize;
    let ch = usize::from(bpp / 8);
    let strip_h = template
        .filter(|t| t.len() >= 48 && t.starts_with(CBG_MT_MAGIC))
        .map(|t| u32::from_le_bytes([t[24], t[25], t[26], t[27]]) as usize)
        .filter(|&h| h > 0)
        .unwrap_or(60);
    let raw = rgba_to_bgr(frame, bpp)?;
    let strips = height.div_ceil(strip_h);
    let stride = width * ch;
    let encoded_strips: Result<Vec<Vec<u8>>> = (0..strips)
        .into_par_iter()
        .map(|si| {
            let y0 = si * strip_h;
            let cur_h = strip_h.min(height - y0);
            let slice = &raw[y0 * stride..(y0 + cur_h) * stride];
            let delta = apply_avg_predictor(slice, width, cur_h, ch);
            let packed = encode_zero_rle(&delta);
            let mut weights = [0u32; 256];
            for &b in &packed {
                weights[usize::from(b)] += 1;
            }
            let tree = WeightedHuffman::build(&weights, WeightOrder::V2)?;
            let codes = tree.codes(256);
            let mut sbuf = Vec::with_capacity(4 + 512 + packed.len());
            sbuf.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            for w in weights {
                write_uleb32(&mut sbuf, w);
            }
            let mut lw = LsbBitWriter::default();
            for &b in &packed {
                for &bit in &codes[usize::from(b)] {
                    lw.put_bit(bit);
                }
            }
            lw.flush();
            sbuf.extend_from_slice(&lw.data);
            Ok(sbuf)
        })
        .collect();
    let encoded_strips = encoded_strips?;
    let mut hdr = [0u8; 48];
    if let Some(t) = template.filter(|t| t.len() >= 48 && t.starts_with(CBG_MT_MAGIC)) {
        hdr.copy_from_slice(&t[..48]);
    }
    hdr[..16].copy_from_slice(CBG_MT_MAGIC);
    hdr[16..20].copy_from_slice(&frame.width.to_le_bytes());
    hdr[20..24].copy_from_slice(&frame.height.to_le_bytes());
    hdr[24..28].copy_from_slice(&(strip_h as u32).to_le_bytes());
    hdr[28..32].copy_from_slice(&u32::from(bpp).to_le_bytes());
    let mut cur_off = 48 + strips * 4;
    let total_len: usize = cur_off + encoded_strips.iter().map(Vec::len).sum::<usize>();
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&hdr);
    for s in &encoded_strips {
        let off_u32 = u32::try_from(cur_off)
            .map_err(|_| anyhow::anyhow!("{}", tr!("CompressedBG_MT 超出 32 位偏移范围", "CompressedBG_MT exceeds 32-bit offset range")))?;
        out.extend_from_slice(&off_u32.to_le_bytes());
        cur_off += s.len();
    }
    for s in &encoded_strips {
        out.extend_from_slice(s);
    }
    Ok(out)
}

// ============================================================================
// CompressedBG v2（8×8 AAN IDCT / FDCT + YCbCr + Alpha 1/2），同时供 bm.rs 复用
// ============================================================================

pub(crate) fn read_signed_bits(bits: &mut MsbBitReader<'_>, width: u8) -> Result<i16> {
    if width == 0 {
        return Ok(0);
    }
    let value = bits.read_bits(width)? as i32;
    Ok(if value < (1 << (width - 1)) { value + 1 - (1 << width) } else { value } as i16)
}

fn aan_1d(input: [f32; 8]) -> [f32; 8] {
    let even_sum = input[0] + input[4];
    let even_diff = input[0] - input[4];
    let diag_sum = input[2] + input[6];
    let diag_diff = (input[2] - input[6]) * std::f32::consts::SQRT_2 - diag_sum;
    let even = [even_sum + diag_sum, even_diff + diag_diff, even_diff - diag_diff, even_sum - diag_sum];
    let outer_sum = input[1] + input[7];
    let outer_diff = input[1] - input[7];
    let inner_sum = input[5] + input[3];
    let inner_diff = input[5] - input[3];
    let odd_sum = outer_sum + inner_sum;
    let rot = (outer_diff + inner_diff) * 1.847_759;
    let odd1 = (-2.613_126 * inner_diff + rot) - odd_sum;
    let odd2 = (outer_sum - inner_sum) * std::f32::consts::SQRT_2 - odd1;
    let odd3 = odd2 + (1.082_392_2 * outer_diff - rot);
    [even[0] + odd_sum, even[1] + odd1, even[2] + odd2, even[3] - odd3, even[3] + odd3, even[2] - odd2, even[1] - odd1, even[0] - odd_sum]
}

pub(crate) fn idct_block(coeffs: &[i16; 64], quant: &[f32; 64]) -> [u8; 64] {
    let mut mid = [[0.0f32; 8]; 8];
    for x in 0..8 {
        let col = aan_1d(std::array::from_fn(|y| f32::from(coeffs[y * 8 + x]) * quant[y * 8 + x]));
        for y in 0..8 {
            mid[y][x] = col[y];
        }
    }
    let mut out = [0u8; 64];
    for (y, row) in mid.into_iter().enumerate() {
        for (x, val) in aan_1d(row).into_iter().enumerate() {
            let int = (val as i32).clamp(i32::from(i16::MIN), i32::from(i16::MAX));
            out[y * 8 + x] = ((int >> 3) + 128).clamp(0, 255) as u8;
        }
    }
    out
}

pub(crate) fn decode_v2_alpha(data: &[u8], pixels: &mut [u8], width: usize, height: usize) -> Result<()> {
    let stride = width.div_ceil(8) * 8;
    let padded_h = height.div_ceil(8) * 8;
    let mut alpha = vec![0u8; stride * padded_h];
    ensure!(data.len() >= 4, "{}", tr!("CompressedBG Alpha 头不完整", "truncated CompressedBG alpha header"));
    let mode = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    let mut pos = 4usize;
    match mode {
        1 => {
            let mut at = 0usize;
            while at < alpha.len() {
                ensure!(pos < data.len(), "{}", tr!("CompressedBG Alpha 1 流提前结束", "truncated CompressedBG alpha mode 1 stream"));
                let flags = data[pos];
                pos += 1;
                for bit in 0..8 {
                    if at == alpha.len() {
                        break;
                    }
                    if (flags & (1 << bit)) == 0 {
                        ensure!(pos < data.len(), "{}", tr!("CompressedBG Alpha 字面量越界", "truncated CompressedBG alpha literal"));
                        alpha[at] = data[pos];
                        pos += 1;
                        at += 1;
                    } else {
                        ensure!(pos + 2 <= data.len(), "{}", tr!("CompressedBG Alpha 回溯标记截断", "truncated CompressedBG alpha token"));
                        let token = u16::from_le_bytes([data[pos], data[pos + 1]]);
                        pos += 2;
                        let x = i32::from(token & 63);
                        let x = if x > 31 { x - 64 } else { x };
                        let y = i32::from((token >> 6) & 7);
                        let y = if y != 0 { y - 8 } else { y };
                        let dist = -(i64::from(x) + i64::from(y) * stride as i64);
                        let count = usize::from(token >> 9) + 3;
                        ensure!(
                            dist > 0 && (dist as usize) <= at && count <= alpha.len() - at,
                            "{}",
                            tr!("CompressedBG Alpha 回溯引用无效", "invalid CompressedBG alpha back-reference")
                        );
                        for _ in 0..count {
                            alpha[at] = alpha[at - dist as usize];
                            at += 1;
                        }
                    }
                }
            }
        }
        2 => {
            ensure!(pos + 4 <= data.len(), "{}", tr!("CompressedBG Alpha 2 长度字段截断", "truncated CompressedBG alpha mode 2 length"));
            let length = u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
            pos += 4;
            let weights = read_weights(data, &mut pos, 256)?;
            let tree = WeightedHuffman::build(&weights, WeightOrder::V2)?;
            let mut bits = MsbBitReader::new(&data[pos..]);
            let mut decoded = Vec::with_capacity(length);
            for _ in 0..length {
                decoded.push(tree.decode_msb(&mut bits)? as u8);
            }
            let blocks_x = width.div_ceil(8);
            let blocks = blocks_x * height.div_ceil(8);
            let mask_len = blocks.div_ceil(8);
            ensure!(decoded.len() >= mask_len, "{}", tr!("CompressedBG Alpha 2 掩码截断", "truncated CompressedBG alpha mode 2 mask"));
            let mask = &decoded[..mask_len];
            let mut p = mask_len;
            for blk in 0..blocks {
                if (mask[blk / 8] & (1 << (blk % 8))) == 0 {
                    continue;
                }
                ensure!(p + 64 <= decoded.len(), "{}", tr!("CompressedBG Alpha 2 块数据截断", "truncated CompressedBG alpha mode 2 block"));
                let bx = (blk % blocks_x) * 8;
                let by = (blk / blocks_x) * 8;
                for row in 0..8 {
                    alpha[(by + row) * stride + bx..(by + row) * stride + bx + 8].copy_from_slice(&decoded[p..p + 8]);
                    p += 8;
                }
            }
        }
        _ => bail!("{}", trf!("不支持的 CompressedBG Alpha 模式：{mode}", "unsupported CompressedBG alpha mode: {mode}")),
    }
    for y in 0..height {
        for x in 0..width {
            pixels[(y * width + x) * 4 + 3] = alpha[y * stride + x];
        }
    }
    Ok(())
}

/// 解码一帧 CBG v2 / BM 帧数据到 RGBA8 缓冲（`preserve_canvas = true` 时按行掩码增量更新上一帧）。
pub(crate) fn decode_v2_frame_into(
    data: &[u8], quant_bytes: &[u8; 128], width: usize, height: usize, bpp: u16, pixels: &mut [u8], preserve_canvas: bool,
) -> Result<()> {
    let tables: [[f32; 64]; 2] = std::array::from_fn(|c| std::array::from_fn(|i| f32::from(quant_bytes[c * 64 + i]) * AAN_SCALE[i]));
    let blocks_x = width.div_ceil(8);
    let rows = height.div_ceil(8);
    let components = if bpp == 8 { 1 } else { 3 };
    let mut pos = 0usize;
    let dc_w = read_weights(data, &mut pos, 16)?;
    let ac_w = read_weights(data, &mut pos, 176)?;
    let dc = WeightedHuffman::build(&dc_w, WeightOrder::V2)?;
    let ac = WeightedHuffman::build(&ac_w, WeightOrder::V2)?;
    let need_offsets = rows + usize::from(bpp == 32);
    ensure!(pos + need_offsets * 4 <= data.len(), "{}", tr!("CompressedBG v2 行偏移表截断", "truncated CompressedBG v2 row offsets"));
    let mut offsets = Vec::with_capacity(rows + 1);
    for _ in 0..need_offsets {
        offsets.push(u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize);
        pos += 4;
    }
    if bpp != 32 {
        offsets.push(data.len());
    }
    // 兼容部分 BM 帧只有 `rows` 个偏移而无额外 Alpha 偏移的情况。
    let has_alpha_stream = bpp == 32 && offsets[rows] < data.len() && offsets[rows] >= offsets[rows - 1];
    if !has_alpha_stream && bpp == 32 && offsets.len() > rows && offsets[rows] < pos {
        offsets[rows] = data.len();
    }
    ensure!(
        offsets[0] >= pos && offsets.windows(2).all(|w| w[0] <= w[1]) && offsets[rows] <= data.len(),
        "{}",
        tr!("CompressedBG v2 行偏移无效", "invalid CompressedBG v2 row offsets")
    );
    if !preserve_canvas && bpp != 32 {
        for px in pixels.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
    let mask_len = blocks_x.div_ceil(8);
    for row in 0..rows {
        let strip = &data[offsets[row]..offsets[row + 1]];
        ensure!(strip.len() >= mask_len, "{}", tr!("CompressedBG v2 行掩码截断", "truncated CompressedBG v2 row mask"));
        let mask = &strip[..mask_len];
        let mut sp = mask_len;
        let count = read_uleb32(strip, &mut sp)? as usize;
        let present = (0..blocks_x).filter(|&x| (mask[x / 8] & (1 << (x % 8))) != 0).count();
        ensure!(count == present * 64 * components, "{}", tr!("CompressedBG v2 系数数量与掩码不符", "CompressedBG v2 coefficient count disagrees with mask"));
        if present == 0 {
            continue;
        }
        let mut values = vec![0i16; count];
        let mut bits = MsbBitReader::new(&strip[sp..]);
        let mut acc = 0i16;
        for blk in values.as_chunks_mut::<64>().0 {
            let w = dc.decode_msb(&mut bits)? as u8;
            acc = acc.wrapping_add(read_signed_bits(&mut bits, w)?);
            blk[0] = acc;
        }
        bits.align_byte();
        for blk in values.as_chunks_mut::<64>().0 {
            let mut idx = 1usize;
            while idx < 64 {
                let code = ac.decode_msb(&mut bits)?;
                if code == 0 {
                    break;
                }
                if code == 15 {
                    idx += 16;
                    ensure!(idx <= 64, "{}", tr!("CompressedBG v2 AC 零游程越界", "CompressedBG v2 AC zero run exceeds block"));
                    continue;
                }
                idx += code & 15;
                ensure!(idx < 64, "{}", tr!("CompressedBG v2 AC 系数越界", "CompressedBG v2 AC coefficient exceeds block"));
                blk[ZIGZAG[idx]] = read_signed_bits(&mut bits, (code >> 4) as u8)?;
                idx += 1;
            }
        }
        let mut p_idx = 0usize;
        for bx in 0..blocks_x {
            if (mask[bx / 8] & (1 << (bx % 8))) == 0 {
                continue;
            }
            let mut planes = [[0u8; 64]; 3];
            for comp in 0..components {
                let start = (comp * present + p_idx) * 64;
                let mut block_arr = [0i16; 64];
                block_arr.copy_from_slice(&values[start..start + 64]);
                planes[comp] = idct_block(&block_arr, &tables[usize::from(comp != 0)]);
            }
            for y in 0..8.min(height - row * 8) {
                for x in 0..8.min(width - bx * 8) {
                    let at = ((row * 8 + y) * width + bx * 8 + x) * 4;
                    let idx = y * 8 + x;
                    let luma = f32::from(planes[0][idx]);
                    if components == 1 {
                        pixels[at..at + 3].fill(planes[0][idx]);
                    } else {
                        let cb = f64::from(planes[1][idx]) - 128.0;
                        let cr = f64::from(planes[2][idx]) - 128.0;
                        pixels[at] = (luma + (cr * 1.402 + 0.5) as f32).clamp(0.0, 255.0) as u8;
                        pixels[at + 1] = ((luma + (cb * -0.34414) as f32) + (0.5 - cr * 0.71414) as f32).clamp(0.0, 255.0) as u8;
                        pixels[at + 2] = (luma + (cb * 1.772 + 0.5) as f32).clamp(0.0, 255.0) as u8;
                    }
                    if !preserve_canvas && bpp != 32 {
                        pixels[at + 3] = 255;
                    }
                }
            }
            p_idx += 1;
        }
    }
    if has_alpha_stream {
        decode_v2_alpha(&data[offsets[rows]..], pixels, width, height)?;
    }
    Ok(())
}

fn decode_cbg_v2(data: &[u8], meta: ImageMeta) -> Result<Frame> {
    ensure!(meta.bpp != 16, "{}", tr!("CompressedBG v2 不支持 16 位色深", "CompressedBG v2 does not support 16-bit depth"));
    let (table, payload_off) = verify_cbg_table(data)?;
    ensure!(table.len() >= 128, "{}", tr!("CompressedBG v2 量化表不足 128 字节", "CompressedBG v2 quantization table shorter than 128 bytes"));
    let mut quant = [0u8; 128];
    quant.copy_from_slice(&table[..128]);
    let (w, h) = (meta.width as usize, meta.height as usize);
    let mut pixels = vec![0u8; w * h * 4];
    decode_v2_frame_into(&data[payload_off..], &quant, w, h, meta.bpp, &mut pixels, false)?;
    Ok(Frame { width: meta.width, height: meta.height, channels: 4, pixels, delay_ms: 0 })
}

fn v2_width(value: i32) -> u8 {
    let mut v = value.unsigned_abs();
    let mut n = 0u8;
    while v != 0 {
        v >>= 1;
        n += 1;
    }
    n
}

fn v2_put_signed(bits: &mut MsbBitWriter, value: i32, width: u8) {
    if width > 0 {
        let enc = if value >= 0 { value as u32 } else { (value + (1 << width) - 1) as u32 };
        bits.put_bits(enc, width);
    }
}

fn fdct_basis() -> [[f64; 8]; 8] {
    let mut b = [[0.0f64; 8]; 8];
    for (u, row) in b.iter_mut().enumerate() {
        let scale = if u == 0 { (0.125f64).sqrt() } else { 0.5 };
        for (x, slot) in row.iter_mut().enumerate() {
            *slot = scale * (((2 * x + 1) * u) as f64 * std::f64::consts::PI / 16.0).cos();
        }
    }
    b
}

fn fdct_block(samples: &[f64; 64], quant: &[u8], basis: &[[f64; 8]; 8]) -> [i32; 64] {
    let mut tmp = [0.0f64; 64];
    for y in 0..8 {
        for u in 0..8 {
            let mut s = 0.0;
            for x in 0..8 {
                s += (samples[y * 8 + x] - 128.0) * basis[u][x];
            }
            tmp[y * 8 + u] = s;
        }
    }
    let mut out = [0i32; 64];
    for v in 0..8 {
        for u in 0..8 {
            let mut s = 0.0;
            for y in 0..8 {
                s += tmp[y * 8 + u] * basis[v][y];
            }
            out[v * 8 + u] = (s / f64::from(quant[v * 8 + u].max(1))).round() as i32;
        }
    }
    out
}

fn encode_v2_alpha(alpha: &[u8], width: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(alpha.len() / 2 + 16);
    out.extend_from_slice(&1u32.to_le_bytes());
    let mut pos = 0usize;
    while pos < alpha.len() {
        let ctl_at = out.len();
        out.push(0);
        for bit in 0..8 {
            if pos >= alpha.len() {
                break;
            }
            let mut best = 0usize;
            let mut best_y = 0i32;
            let limit = 130usize.min(alpha.len() - pos);
            for row in 0..=7usize {
                let dist = if row == 0 { 1 } else { row * width };
                if dist > pos {
                    continue;
                }
                let mut count = 0usize;
                while count < limit && alpha[pos + count] == alpha[pos + count - dist] {
                    count += 1;
                }
                if count > best {
                    best = count;
                    best_y = -(row as i32);
                    if best == limit {
                        break;
                    }
                }
            }
            if best >= 3 {
                let x = if best_y == 0 { 63u16 } else { 0u16 };
                let token = x | (((best_y as u16) & 7) << 6) | (((best - 3) as u16) << 9);
                out[ctl_at] |= 1u8 << bit;
                out.extend_from_slice(&token.to_le_bytes());
                pos += best;
            } else {
                out.push(alpha[pos]);
                pos += 1;
            }
        }
    }
    out
}

/// 图片原点旁车元数据（`<member>.meta.toml`），用于自由编辑 `CompressedBG` / `RawBgi` 的 `(ox, oy)` 基点。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImageOriginMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ox: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oy: Option<u16>,
}

pub fn parse_origin_meta(text: &str) -> Result<ImageOriginMeta> {
    toml::from_str(text).with_context(|| tr!("无法解析图片元信息 .meta.toml", "cannot parse image metadata .meta.toml"))
}

pub fn format_origin_meta(ox: u16, oy: u16) -> Result<String> {
    toml::to_string_pretty(&ImageOriginMeta { ox: Some(ox), oy: Some(oy) }).context("serialize image origin meta")
}

fn apply_origin_to_cbg_hdr(hdr: &mut [u8; 48], meta: Option<&ImageOriginMeta>) {
    let Some(m) = meta else { return };
    if m.ox.is_none() && m.oy.is_none() {
        return;
    }
    hdr[26..28].copy_from_slice(&1u16.to_le_bytes());
    if let Some(ox) = m.ox {
        hdr[28..30].copy_from_slice(&ox.to_le_bytes());
    }
    if let Some(oy) = m.oy {
        hdr[30..32].copy_from_slice(&oy.to_le_bytes());
    }
}

fn apply_origin_to_raw_hdr(hdr: &mut [u8; 16], meta: Option<&ImageOriginMeta>) {
    let Some(m) = meta else { return };
    if m.ox.is_none() && m.oy.is_none() {
        return;
    }
    hdr[10..12].copy_from_slice(&1u16.to_le_bytes());
    if let Some(ox) = m.ox {
        hdr[12..14].copy_from_slice(&ox.to_le_bytes());
    }
    if let Some(oy) = m.oy {
        hdr[14..16].copy_from_slice(&oy.to_le_bytes());
    }
}

/// 编码一帧 CBG v2 / BM 帧数据（`prev_rgba = Some(...)` 时仅编码像素有变化的 8×8 块）。
pub(crate) fn encode_v2_frame(frame: &Frame, bpp: u16, quant: &[u8; 128], prev_rgba: Option<&[u8]>) -> Result<Vec<u8>> {
    ensure!(matches!(bpp, 8 | 24 | 32), "{}", trf!("CBG v2 / BM 不支持位深：{bpp}", "unsupported CBG v2 / BM bit depth: {bpp}"));
    let rgba = frame.to_rgba()?;
    let width = frame.width as usize;
    let height = frame.height as usize;
    let pw = width.div_ceil(8) * 8;
    let ph = height.div_ceil(8) * 8;
    let rows = ph / 8;
    let cols = pw / 8;
    let channels = if bpp == 8 { 1 } else { 3 };
    let basis = fdct_basis();

    let mut present_grid = vec![vec![true; cols]; rows];
    if let Some(prev) = prev_rgba
        && prev.len() == rgba.len()
    {
        let mut any_diff = false;
        for (row, grid_row) in present_grid.iter_mut().enumerate() {
            for (col, slot) in grid_row.iter_mut().enumerate() {
                let mut diff = false;
                let y_end = ((row + 1) * 8).min(height);
                let x_end = ((col + 1) * 8).min(width);
                'blk: for y in row * 8..y_end {
                    for x in col * 8..x_end {
                        let p = (y * width + x) * 4;
                        if rgba[p..p + 3] != prev[p..p + 3] {
                            diff = true;
                            break 'blk;
                        }
                    }
                }
                *slot = diff;
                if diff {
                    any_diff = true;
                }
            }
        }
        // 即使两帧完全相同也至少编码 (0, 0) 块，确保 DC/AC 霍夫曼权重表非零。
        if !any_diff && !present_grid.is_empty() && !present_grid[0].is_empty() {
            present_grid[0][0] = true;
        }
    }

    let mut row_coeffs: Vec<Vec<i32>> = vec![Vec::new(); rows];
    let mut dc_w = [0u32; 16];
    let mut ac_w = [0u32; 176];
    for (row, values) in row_coeffs.iter_mut().enumerate() {
        let active_cols: Vec<usize> = (0..cols).filter(|&c| present_grid[row][c]).collect();
        let present = active_cols.len();
        if present == 0 {
            continue;
        }
        values.resize(present * 64 * channels, 0);
        for channel in 0..channels {
            for (p_idx, &col) in active_cols.iter().enumerate() {
                let mut samples = [0.0f64; 64];
                for (j, slot) in samples.iter_mut().enumerate() {
                    let x = col * 8 + j % 8;
                    let y = row * 8 + j / 8;
                    let v = if x < width && y < height {
                        let p = (y * width + x) * 4;
                        let r = f64::from(rgba[p]);
                        let g = f64::from(rgba[p + 1]);
                        let b = f64::from(rgba[p + 2]);
                        if channels == 1 {
                            f64::from((u32::from(rgba[p]) * 77 + u32::from(rgba[p + 1]) * 150 + u32::from(rgba[p + 2]) * 29) >> 8)
                        } else {
                            match channel {
                                0 => (0.299 * r + 0.587 * g + 0.114 * b + 0.5).clamp(0.0, 255.0).floor(),
                                1 => (-0.16874 * r - 0.33126 * g + 0.5 * b + 128.5).clamp(0.0, 255.0).floor(),
                                _ => (0.5 * r - 0.41869 * g - 0.08131 * b + 128.5).clamp(0.0, 255.0).floor(),
                            }
                        }
                    } else if channel > 0 {
                        128.0
                    } else {
                        0.0
                    };
                    *slot = v;
                }
                let q = if channel == 0 { &quant[..64] } else { &quant[64..128] };
                let blk = fdct_block(&samples, q, &basis);
                let dst = (channel * present + p_idx) * 64;
                values[dst..dst + 64].copy_from_slice(&blk);
            }
        }
        let mut prev_dc = 0i32;
        for blk in values.as_chunks::<64>().0 {
            let delta = blk[0] - prev_dc;
            prev_dc = blk[0];
            let n = v2_width(delta);
            ensure!(usize::from(n) < 16, "{}", tr!("CBG v2 DC 类别溢出", "CBG v2 DC category overflow"));
            dc_w[usize::from(n)] += 1;
            let mut zeros = 0usize;
            for &zi in &ZIGZAG[1..] {
                let val = blk[zi];
                if val == 0 {
                    zeros += 1;
                    continue;
                }
                while zeros >= 16 {
                    ac_w[15] += 1;
                    zeros -= 16;
                }
                let an = v2_width(val).min(10);
                ac_w[(usize::from(an) << 4) | zeros] += 1;
                zeros = 0;
            }
            if zeros > 0 {
                ac_w[0] += 1;
            }
        }
    }
    let dc_tree = WeightedHuffman::build(&dc_w, WeightOrder::V2)?;
    let ac_tree = WeightedHuffman::build(&ac_w, WeightOrder::V2)?;
    let dc_codes = dc_tree.codes(16);
    let ac_codes = ac_tree.codes(176);

    let mut body = Vec::new();
    for w in dc_w {
        write_uleb32(&mut body, w);
    }
    for w in ac_w {
        write_uleb32(&mut body, w);
    }
    let off_pos = body.len();
    let off_count = rows + usize::from(bpp == 32);
    body.resize(off_pos + off_count * 4, 0);
    let mask_len = cols.div_ceil(8);
    for (row, values) in row_coeffs.iter().enumerate() {
        let cur = u32::try_from(body.len()).map_err(|_| anyhow::anyhow!("{}", tr!("CBG v2 帧大小超出 32 位上限", "CBG v2 frame exceeds 32-bit size")))?;
        body[off_pos + row * 4..off_pos + (row + 1) * 4].copy_from_slice(&cur.to_le_bytes());
        let mut mask = vec![0u8; mask_len];
        for col in 0..cols {
            if present_grid[row][col] {
                mask[col / 8] |= 1u8 << (col % 8);
            }
        }
        body.extend_from_slice(&mask);
        write_uleb32(&mut body, values.len() as u32);
        if values.is_empty() {
            continue;
        }
        let mut bw = MsbBitWriter::default();
        let mut prev_dc = 0i32;
        for blk in values.as_chunks::<64>().0 {
            let delta = blk[0] - prev_dc;
            prev_dc = blk[0];
            let n = v2_width(delta);
            for &bit in &dc_codes[usize::from(n)] {
                bw.put_bit(bit);
            }
            v2_put_signed(&mut bw, delta, n);
        }
        bw.align_byte();
        for blk in values.as_chunks::<64>().0 {
            let mut zeros = 0usize;
            for &zi in &ZIGZAG[1..] {
                let mut val = blk[zi];
                if val == 0 {
                    zeros += 1;
                    continue;
                }
                while zeros >= 16 {
                    for &bit in &ac_codes[15] {
                        bw.put_bit(bit);
                    }
                    zeros -= 16;
                }
                let an = v2_width(val).min(10);
                let max_v = (1i32 << an) - 1;
                val = val.clamp(-max_v, max_v);
                let sym = (usize::from(an) << 4) | zeros;
                for &bit in &ac_codes[sym] {
                    bw.put_bit(bit);
                }
                v2_put_signed(&mut bw, val, an);
                zeros = 0;
            }
            if zeros > 0 {
                for &bit in &ac_codes[0] {
                    bw.put_bit(bit);
                }
            }
        }
        bw.align_byte();
        body.extend_from_slice(&bw.data);
    }
    if bpp == 32 {
        let cur = u32::try_from(body.len()).map_err(|_| anyhow::anyhow!("{}", tr!("CBG v2 帧大小超出 32 位上限", "CBG v2 frame exceeds 32-bit size")))?;
        body[off_pos + rows * 4..off_pos + (rows + 1) * 4].copy_from_slice(&cur.to_le_bytes());
        let mut alpha = vec![0u8; pw * ph];
        for y in 0..height {
            for x in 0..width {
                alpha[y * pw + x] = rgba[(y * width + x) * 4 + 3];
            }
        }
        body.extend_from_slice(&encode_v2_alpha(&alpha, pw));
    }
    Ok(body)
}

/// 编码 `CompressedBG___\0` v2（保留原模板中的量化表；无模板时使用高质量默认量化表）。
fn encode_cbg_v2(frame: &Frame, bpp: u16, template: Option<&[u8]>, origin_meta: Option<&ImageOriginMeta>) -> Result<Vec<u8>> {
    ensure!(
        frame.width <= u32::from(u16::MAX) && frame.height <= u32::from(u16::MAX),
        "{}",
        tr!("CBG v2 尺寸超出 16 位上限", "CBG v2 dimensions exceed 16-bit limit")
    );
    let mut quant = [2u8; 128];
    let mut hdr = [0u8; 48];
    if let Some(t) = template.filter(|t| t.len() >= 48 && t.starts_with(CBG_MAGIC)) {
        hdr.copy_from_slice(&t[..48]);
        if u16::from_le_bytes([t[46], t[47]]) == 2
            && let Ok((qt, _)) = verify_cbg_table(t)
            && qt.len() >= 128
        {
            quant.copy_from_slice(&qt[..128]);
            for q in &mut quant {
                if *q == 0 {
                    *q = 1;
                }
            }
        }
    }
    let body = encode_v2_frame(frame, bpp, &quant, None)?;

    hdr[..16].copy_from_slice(CBG_MAGIC);
    hdr[16..18].copy_from_slice(&(frame.width as u16).to_le_bytes());
    hdr[18..20].copy_from_slice(&(frame.height as u16).to_le_bytes());
    hdr[20..24].copy_from_slice(&u32::from(bpp).to_le_bytes());
    apply_origin_to_cbg_hdr(&mut hdr, origin_meta);
    hdr[32..36].copy_from_slice(&0u32.to_le_bytes());
    let seed = u32::from_le_bytes([hdr[36], hdr[37], hdr[38], hdr[39]]);
    hdr[40..44].copy_from_slice(&132u32.to_le_bytes());
    let mut table = Vec::with_capacity(132);
    table.extend_from_slice(&quant);
    table.extend_from_slice(&180u32.to_le_bytes());
    let mut sum = 0u8;
    let mut xor = 0u8;
    for &b in &table {
        sum = sum.wrapping_add(b);
        xor ^= b;
    }
    hdr[44] = sum;
    hdr[45] = xor;
    hdr[46..48].copy_from_slice(&2u16.to_le_bytes());
    let enc_table = crypt_bytes(&table, seed, true);
    let mut out = Vec::with_capacity(48 + enc_table.len() + body.len());
    out.extend_from_slice(&hdr);
    out.extend_from_slice(&enc_table);
    out.extend_from_slice(&body);
    Ok(out)
}

/// 按原封包成员的格式（含原 DSC/BSE/SDC 外层封装与原图片格式/位深/基点/量化表）把 PNG 编回 BGI 图像字节。
pub fn encode_matching_original(png_bytes: &[u8], original_member: &[u8]) -> Result<Vec<u8>> {
    encode_matching_original_with_meta(png_bytes, original_member, None)
}

/// 同 [`encode_matching_original`]，额外支持通过可选 `.meta.toml` 覆盖 `(ox, oy)` 基点。
pub fn encode_matching_original_with_meta(png_bytes: &[u8], original_member: &[u8], origin_meta: Option<&ImageOriginMeta>) -> Result<Vec<u8>> {
    let frame = decode_png(png_bytes)?;
    let (unwrapped, wrapper) = unwrap_layer(original_member)?;
    let meta = probe_unwrapped(&unwrapped)
        .ok_or_else(|| anyhow::anyhow!("{}", tr!("原成员不是受支持的 BGI 图片格式", "original member is not a supported BGI image")))?;
    let encoded = match meta.kind {
        ImageKind::CbgV1 => encode_cbg_v1_with_meta(&frame, meta.bpp, Some(&unwrapped), origin_meta)?,
        ImageKind::CbgV2 => encode_cbg_v2(&frame, if meta.bpp == 16 { 32 } else { meta.bpp }, Some(&unwrapped), origin_meta)?,
        ImageKind::CbgMt => encode_cbg_mt(&frame, if meta.bpp == 16 { 32 } else { meta.bpp }, Some(&unwrapped))?,
        ImageKind::RawBgi => encode_raw_bgi_with_meta(&frame, if meta.bpp == 16 { 32 } else { meta.bpp }, Some(&unwrapped), origin_meta)?,
        ImageKind::Png => png_bytes.to_vec(),
        ImageKind::Bmp => encode_bmp(&frame, meta.bpp, Some(&unwrapped))?,
    };
    wrap_layer(&encoded, &wrapper)
}

fn read_bmp8_palette(template: &[u8]) -> Option<Vec<[u8; 3]>> {
    if template.len() < 54 || !template.starts_with(b"BM") {
        return None;
    }
    let data_off = u32::from_le_bytes([template[10], template[11], template[12], template[13]]) as usize;
    let dib_size = u32::from_le_bytes([template[14], template[15], template[16], template[17]]) as usize;
    let bpp = u16::from_le_bytes([template[28], template[29]]);
    if bpp != 8 {
        return None;
    }
    let pal_off = 14 + dib_size;
    if data_off <= pal_off || data_off > template.len() {
        return None;
    }
    let count = ((data_off - pal_off) / 4).min(256);
    if count == 0 {
        return None;
    }
    let mut pal = Vec::with_capacity(count);
    for i in 0..count {
        let p = &template[pal_off + i * 4..pal_off + (i + 1) * 4];
        pal.push([p[2], p[1], p[0]]);
    }
    Some(pal)
}

fn encode_bmp(frame: &Frame, bpp: u16, template: Option<&[u8]>) -> Result<Vec<u8>> {
    let rgba = frame.to_rgba()?;
    let (w, h) = (frame.width as usize, frame.height as usize);
    if bpp == 8 {
        let (pal, indices) = if let Some(orig_pal) = template.and_then(read_bmp8_palette)
            && let Some(idx) = palette::exact_indices(&rgba, &orig_pal)
        {
            (orig_pal, idx)
        } else {
            let built = palette::build_palette(&rgba, 256);
            let idx = palette::map_to_palette(&rgba, &built);
            (built, idx)
        };
        let row_stride = w.div_ceil(4) * 4;
        let img_size = row_stride * h;
        let data_off = 54 + 256 * 4;
        let file_size = data_off + img_size;
        let mut out = vec![0u8; file_size];
        out[0..2].copy_from_slice(b"BM");
        out[2..6].copy_from_slice(&(file_size as u32).to_le_bytes());
        out[10..14].copy_from_slice(&(data_off as u32).to_le_bytes());
        out[14..18].copy_from_slice(&40u32.to_le_bytes());
        out[18..22].copy_from_slice(&(frame.width as i32).to_le_bytes());
        out[22..26].copy_from_slice(&(frame.height as i32).to_le_bytes());
        out[26..28].copy_from_slice(&1u16.to_le_bytes());
        out[28..30].copy_from_slice(&8u16.to_le_bytes());
        out[34..38].copy_from_slice(&(img_size as u32).to_le_bytes());
        out[46..50].copy_from_slice(&256u32.to_le_bytes());
        for (i, &[r, g, b]) in pal.iter().take(256).enumerate() {
            let p = 54 + i * 4;
            out[p] = b;
            out[p + 1] = g;
            out[p + 2] = r;
            out[p + 3] = 0;
        }
        for y in 0..h {
            let dst_row = data_off + (h - 1 - y) * row_stride;
            out[dst_row..dst_row + w].copy_from_slice(&indices[y * w..(y + 1) * w]);
        }
        return Ok(out);
    }
    let use_bpp = if bpp == 32 { 32u16 } else { 24u16 };
    let ch = usize::from(use_bpp / 8);
    let row_stride = (w * ch).div_ceil(4) * 4;
    let img_size = row_stride * h;
    let file_size = 54 + img_size;
    let mut out = vec![0u8; file_size];
    out[0..2].copy_from_slice(b"BM");
    out[2..6].copy_from_slice(&(file_size as u32).to_le_bytes());
    out[10..14].copy_from_slice(&54u32.to_le_bytes());
    out[14..18].copy_from_slice(&40u32.to_le_bytes());
    out[18..22].copy_from_slice(&(frame.width as i32).to_le_bytes());
    out[22..26].copy_from_slice(&(frame.height as i32).to_le_bytes());
    out[26..28].copy_from_slice(&1u16.to_le_bytes());
    out[28..30].copy_from_slice(&use_bpp.to_le_bytes());
    out[34..38].copy_from_slice(&(img_size as u32).to_le_bytes());
    for y in 0..h {
        let dst_row = 54 + (h - 1 - y) * row_stride;
        for x in 0..w {
            let s = &rgba[(y * w + x) * 4..];
            let d = &mut out[dst_row + x * ch..dst_row + (x + 1) * ch];
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            if ch == 4 {
                d[3] = s[3];
            }
        }
    }
    Ok(out)
}

/// 将 RGBA [`Frame`] 编码为无损 PNG 字节。
pub fn to_png(frame: &Frame) -> Result<Vec<u8>> {
    let rgba = frame.to_rgba()?;
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, frame.width, frame.height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().context("png header")?;
        writer.write_image_data(&rgba).context("png pixels")?;
    }
    Ok(out)
}

/// 解码 PNG 字节为 RGBA8 [`Frame`]。
pub fn decode_png(data: &[u8]) -> Result<Frame> {
    let mut dec = png::Decoder::new(Cursor::new(data));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().with_context(|| tr!("无法解析 PNG 头", "cannot read PNG header"))?;
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap_or(0)];
    let info = reader.next_frame(&mut buf).with_context(|| tr!("无法解码 PNG 像素", "cannot decode PNG pixels"))?;
    let bytes = &buf[..info.buffer_size()];
    let (w, h) = (info.width, info.height);
    let pixels = match info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => bytes.as_chunks::<3>().0.iter().flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => bytes.as_chunks::<2>().0.iter().flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
        png::ColorType::Grayscale => bytes.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        _ => bail!("{}", tr!("不支持的 PNG 颜色类型", "unsupported PNG color type")),
    };
    Ok(Frame { width: w, height: h, channels: 4, pixels, delay_ms: 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_frame() -> Frame {
        let (w, h) = (32u32, 24u32);
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                pixels.extend_from_slice(&[
                    ((x * 7) & 255) as u8,
                    ((y * 11) & 255) as u8,
                    (((x + y) * 5) & 255) as u8,
                    if (x + y) % 5 == 0 { 128 } else { 255 },
                ]);
            }
        }
        Frame { width: w, height: h, channels: 4, pixels, delay_ms: 0 }
    }

    #[test]
    fn cbg_v1_v2_mt_and_raw_roundtrip() {
        let f = sample_frame();
        // CBG v1 逐像素无损往返
        let v1 = encode_cbg_v1(&f, 32, None).unwrap();
        let (d1, m1) = decode_unwrapped(&v1).unwrap();
        assert_eq!(m1.kind, ImageKind::CbgV1);
        assert_eq!(d1.pixels, f.pixels);

        // CBG_MT 多条带（条带高 10）逐像素无损往返
        let mut tpl = vec![0u8; 48];
        tpl[..16].copy_from_slice(CBG_MT_MAGIC);
        tpl[24..28].copy_from_slice(&10u32.to_le_bytes());
        let mt = encode_cbg_mt(&f, 32, Some(&tpl)).unwrap();
        let (dmt, mmt) = decode_unwrapped(&mt).unwrap();
        assert_eq!(mmt.kind, ImageKind::CbgMt);
        assert_eq!(dmt.pixels, f.pixels);

        // CBG v2 有损 DCT 色彩与无损 Alpha 通道
        let v2 = encode_cbg_v2(&f, 32, None, None).unwrap();
        let (d2, m2) = decode_unwrapped(&v2).unwrap();
        assert_eq!(m2.kind, ImageKind::CbgV2);
        assert_eq!((d2.width, d2.height), (f.width, f.height));
        for (a, b) in d2.pixels.as_chunks::<4>().0.iter().zip(f.pixels.as_chunks::<4>().0.iter()) {
            assert_eq!(a[3], b[3]);
            for c in 0..3 {
                assert!(a[c].abs_diff(b[c]) <= 12);
            }
        }

        // 原始 BGI 图片（线性与差分模式）
        let mut raw_tpl = [0u8; 16];
        raw_tpl[6..8].copy_from_slice(&1u16.to_le_bytes());
        let r1 = encode_raw_bgi(&f, 32, Some(&raw_tpl)).unwrap();
        let (dr1, mr1) = decode_unwrapped(&r1).unwrap();
        assert_eq!(mr1.kind, ImageKind::RawBgi);
        assert_eq!(dr1.pixels, f.pixels);
    }

    #[test]
    fn preserves_16bpp_cbg1_8bpp_bmp_and_origin_meta() {
        let f = sample_frame();
        // 16bpp CBG1 保持 16bpp 位深并通过元数据更新 (ox, oy)
        let cbg16 = encode_cbg_v1(&f, 16, None).unwrap();
        let png = to_png(&f).unwrap();
        let meta = ImageOriginMeta { ox: Some(120), oy: Some(45) };
        let rebuilt = encode_matching_original_with_meta(&png, &cbg16, Some(&meta)).unwrap();
        let (dec, m) = decode_unwrapped(&rebuilt).unwrap();
        assert_eq!(m.kind, ImageKind::CbgV1);
        assert_eq!(m.bpp, 16);
        assert_eq!(m.origin, Some((120, 45)));
        assert_eq!((dec.width, dec.height), (f.width, f.height));

        // 8bpp BMP 在精确调色板匹配及新增颜色量化场景下均保持 8bpp
        let bmp8 = encode_bmp(&f, 8, None).unwrap();
        let (dec_bmp8, m_bmp8) = decode_unwrapped(&bmp8).unwrap();
        assert_eq!(m_bmp8.kind, ImageKind::Bmp);
        assert_eq!(m_bmp8.bpp, 8);
        let bmp8_png = to_png(&dec_bmp8).unwrap();
        let rebuilt_bmp8 = encode_matching_original(&bmp8_png, &bmp8).unwrap();
        let (dec_bmp8_2, m_bmp8_2) = decode_unwrapped(&rebuilt_bmp8).unwrap();
        assert_eq!(m_bmp8_2.bpp, 8);
        assert_eq!(dec_bmp8_2.pixels, dec_bmp8.pixels);

        // 新增颜色超出原调色板时自动量化生成新的 256 色调色板
        let mut edited = dec_bmp8.clone();
        edited.pixels[0..4].copy_from_slice(&[250, 12, 99, 255]);
        let edited_png = to_png(&edited).unwrap();
        let rebuilt_bmp8_new = encode_matching_original(&edited_png, &bmp8).unwrap();
        let (dec_new, m_new) = decode_unwrapped(&rebuilt_bmp8_new).unwrap();
        assert_eq!(m_new.bpp, 8);
        assert_eq!((dec_new.width, dec_new.height), (edited.width, edited.height));
    }
}
