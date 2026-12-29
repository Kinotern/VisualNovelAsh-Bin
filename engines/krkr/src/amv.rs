//! AlphaMovie 透明通道影片（`.amv`，魔数 `AJPM`）：KiriKiri 2 / Z 插件 `AlphaMovie.dll` 使用的逐帧有损透明视频格式。
//!
//! 二进制结构（静态逆向核实 `AlphaMovie.dll` 基址 `0x10000000`：`0x10015B60` 打开头、`0x10014230` zlib 透明解码、
//! `0x10014B50` JPEG 透明解码、`0x100159B0` 量化表、`0x10018510`/`0x100186A0` Huffman AC/DC、`0x10017C80` 整型 IDCT、
//! `0x10015F50` YCbCr→RGB 查表）：
//!
//! ```text
//! 文件头（0x28 + quant_len 字节，小端）：
//!   0x00  4 B   "AJPM"
//!   0x04  u32   file_size      文件总字节数
//!   0x08  u32   revision       修订号（须为 0）
//!   0x0C  u32   header_size    头长：0xA8（2 张量化表）或 0xE8（3 张量化表）
//!   0x10  u32   reserved       保留/校验字段（解码器不校验）
//!   0x14  u32   frame_count    帧数（> 0）
//!   0x18  u32   fps_scale      帧率分母 FPSScale（> 0）
//!   0x1C  u32   fps_rate       帧率分子 FPSRate（> 0，fps = fps_rate / fps_scale）
//!   0x20  u16   width          画布宽（> 0）
//!   0x22  u16   height         画布高（> 0）
//!   0x24  u32   attr           属性标志：bit 0 = JPEG 透明（3 张量化表 0xC0），bit 1 = zlib 透明（2 张量化表 0x80）
//!   0x28  ...   quant          按自然行序（8×8）存放的量化表：Y（64 B）、C（64 B）[、A（64 B）]
//!
//! 帧块（自 header_size 起连续排列，步进 8 + chunk_size）：
//!   0x00  4 B   "FRAM"
//!   0x04  u32   chunk_size     本块紧随其后的字节数
//!   0x08  u32   frame_index    帧序号
//!   0x0C  i16   x              帧在画布上的 X 偏移
//!   0x0E  i16   y              帧在画布上的 Y 偏移
//!   0x10  u16   frame_width    帧宽（须为 16 的倍数）
//!   0x12  u16   frame_height   帧高（须为 16 的倍数）
//!   [仅 zlib 透明模式]
//!   0x14  u32   alpha_len      zlib 压缩透明通道字节数（解压后为 frame_width × frame_height 字节 8-bit Alpha）
//!   0x18  ...   alpha_zlib     zlib 流
//!   余下字节：无 FF 00 字节填充的大端位流，采用标准 ITU-T T.81 霍夫曼表（K.3–K.6）编码 16×16 宏块：
//!     - zlib 透明模式：每 MCU 6 块，顺序 Cb, Cr, Y0, Y1, Y2, Y3
//!     - JPEG 透明模式：每 MCU 10 块，顺序 Cb, Cr, Y0, Y1, Y2, Y3, A0, A1, A2, A3
//!     每帧开头清零两组 DC 预测器：dc_c（Cb/Cr 共用）与 dc_y（Y0..Y3 与 A0..A3 共用）。
//! ```

use std::io::Read as _;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail, ensure};
use flate2::read::ZlibDecoder;
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::browse::{AnimStep, Animation, Frame};
use vnab_core::inspect::{InspectReport, MetaSection, hex_preview};

pub const MAGIC: &[u8; 4] = b"AJPM";
const FRAM_MAGIC: &[u8; 4] = b"FRAM";
/// 预览像素预算上限（与 YU-RIS YSMV 一致，超出则仅解码前段帧并标注警告）。
const PREVIEW_PIXELS: usize = 512 << 20;

/// 透明通道编码模式（由头部的 `attr` 决定）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlphaMode {
    /// `attr & 1 != 0`：与亮度同走 8×8 DCT / 霍夫曼压缩（3 张量化表，每 MCU 10 块）。
    Jpeg,
    /// `attr & 2 != 0`：独立 zlib 压缩的 8-bit Alpha 平面（2 张量化表，每 MCU 6 块）。
    Zlib,
}

impl AlphaMode {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            AlphaMode::Jpeg => tr!("JPEG DCT（10 块/MCU）", "JPEG DCT (10 blocks/MCU)"),
            AlphaMode::Zlib => tr!("zlib 透明平面（6 块/MCU）", "zlib alpha plane (6 blocks/MCU)"),
        }
    }
}

/// 单个 `FRAM` 帧块索引。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameEntry {
    pub offset: usize,
    pub chunk_size: u32,
    pub index: u32,
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
    pub alpha_len: u32,
    alpha_range: std::ops::Range<usize>,
    bits_range: std::ops::Range<usize>,
}

/// 已解析的 AlphaMovie 文件头与帧索引。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Amv {
    pub file_size: u32,
    pub revision: u32,
    pub header_size: u32,
    pub reserved: u32,
    pub declared_frames: u32,
    pub fps_scale: u32,
    pub fps_rate: u32,
    pub width: u16,
    pub height: u16,
    pub attr: u32,
    pub alpha_mode: AlphaMode,
    pub quant_y: [u8; 64],
    pub quant_c: [u8; 64],
    pub quant_a: Option<[u8; 64]>,
    pub frames: Vec<FrameEntry>,
    pub trailing_bytes: usize,
}

/// 快速检查文件头是否为 AlphaMovie（`AJPM`）。
#[must_use]
pub fn is_amv(head: &[u8]) -> bool {
    head.starts_with(MAGIC)
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn i16_at(b: &[u8], at: usize) -> Option<i16> {
    Some(i16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

impl Amv {
    /// 解析 `AJPM` 文件头与全部 `FRAM` 帧索引（不解码像素）。
    pub fn parse(data: &[u8]) -> Result<Self> {
        ensure!(is_amv(data), "{}", tr!("不是 AlphaMovie（AJPM）影片", "not an AlphaMovie (AJPM) file"));
        ensure!(data.len() >= 0x28, "{}", tr!("AMV 文件头不完整", "truncated AMV header"));
        let file_size = u32_at(data, 0x04).context(tr!("AMV 文件头不完整", "truncated AMV header"))?;
        let revision = u32_at(data, 0x08).context(tr!("AMV 文件头不完整", "truncated AMV header"))?;
        ensure!(revision == 0, "{}", trf!("不支持的 AMV 修订号 {revision}（仅支持 0）", "unsupported AMV revision {revision} (only 0 is supported)"));
        let header_size = u32_at(data, 0x0C).context(tr!("AMV 文件头不完整", "truncated AMV header"))?;
        let reserved = u32_at(data, 0x10).context(tr!("AMV 文件头不完整", "truncated AMV header"))?;
        let declared_frames = u32_at(data, 0x14).context(tr!("AMV 文件头不完整", "truncated AMV header"))?;
        ensure!(declared_frames > 0, "{}", tr!("AMV 帧数为 0", "AMV declares 0 frames"));
        let fps_scale = u32_at(data, 0x18).context(tr!("AMV 文件头不完整", "truncated AMV header"))?;
        let fps_rate = u32_at(data, 0x1C).context(tr!("AMV 文件头不完整", "truncated AMV header"))?;
        ensure!(fps_scale > 0 && fps_rate > 0, "{}", tr!("AMV 帧率参数无效（为 0）", "invalid AMV frame rate (zero)"));
        let width = u16_at(data, 0x20).context(tr!("AMV 文件头不完整", "truncated AMV header"))?;
        let height = u16_at(data, 0x22).context(tr!("AMV 文件头不完整", "truncated AMV header"))?;
        ensure!(width > 0 && height > 0, "{}", tr!("AMV 画布尺寸为 0", "AMV dimensions are zero"));
        let attr = u32_at(data, 0x24).context(tr!("AMV 文件头不完整", "truncated AMV header"))?;
        let alpha_mode = if attr & 1 != 0 {
            AlphaMode::Jpeg
        } else if attr & 2 != 0 {
            AlphaMode::Zlib
        } else {
            bail!("{}", trf!("不支持的 AMV 属性标志 0x{attr:08X}", "unsupported AMV attribute flags 0x{attr:08X}"));
        };
        let quant_len = (header_size as usize).checked_sub(0x28).context(tr!("AMV 头长度小于 40 字节", "AMV header size < 40"))?;
        let expected_quant = match alpha_mode {
            AlphaMode::Jpeg => 0xC0,
            AlphaMode::Zlib => 0x80,
        };
        ensure!(
            quant_len == expected_quant,
            "{}",
            trf!(
                "AMV 量化表长度 0x{quant_len:X} 与透明模式不匹配（应为 0x{expected_quant:X}）",
                "AMV quantization table size 0x{quant_len:X} does not match alpha mode (expected 0x{expected_quant:X})"
            )
        );
        ensure!(data.len() >= header_size as usize, "{}", tr!("AMV 量化表被截断", "truncated AMV quantization tables"));
        let quant_y: [u8; 64] = data[0x28..0x68].try_into().context(tr!("AMV Y 量化表不完整", "truncated AMV quant_y"))?;
        let quant_c: [u8; 64] = data[0x68..0xA8].try_into().context(tr!("AMV 色度量化表不完整", "truncated AMV quant_c"))?;
        let quant_a = if alpha_mode == AlphaMode::Jpeg {
            Some(data[0xA8..0xE8].try_into().context(tr!("AMV 透明量化表不完整", "truncated AMV quant_a"))?)
        } else {
            None
        };

        let mut frames = Vec::with_capacity((declared_frames as usize).min(4096));
        let mut pos = header_size as usize;
        while pos + 8 <= data.len() && &data[pos..pos + 4] == FRAM_MAGIC {
            let chunk_size = u32_at(data, pos + 4).context(tr!("AMV FRAM 帧块不完整", "truncated AMV FRAM chunk"))?;
            let end = pos
                .checked_add(8)
                .and_then(|v| v.checked_add(chunk_size as usize))
                .filter(|&e| e <= data.len())
                .with_context(|| trf!("AMV 第 {} 帧块超出文件末尾", "AMV frame {} runs past EOF", frames.len()))?;
            let min_hdr = match alpha_mode {
                AlphaMode::Zlib => 16usize,
                AlphaMode::Jpeg => 12usize,
            };
            ensure!((chunk_size as usize) >= min_hdr, "{}", trf!("AMV 第 {} 帧块头不完整", "AMV frame {} chunk header truncated", frames.len()));
            let index = u32_at(data, pos + 8).context(tr!("AMV FRAM 帧块不完整", "truncated AMV FRAM chunk"))?;
            let x = i16_at(data, pos + 12).context(tr!("AMV FRAM 帧块不完整", "truncated AMV FRAM chunk"))?;
            let y = i16_at(data, pos + 14).context(tr!("AMV FRAM 帧块不完整", "truncated AMV FRAM chunk"))?;
            let fw = u16_at(data, pos + 16).context(tr!("AMV FRAM 帧块不完整", "truncated AMV FRAM chunk"))?;
            let fh = u16_at(data, pos + 18).context(tr!("AMV FRAM 帧块不完整", "truncated AMV FRAM chunk"))?;
            ensure!(
                fw > 0 && fh > 0 && (fw & 0xF) == 0 && (fh & 0xF) == 0,
                "{}",
                trf!("AMV 第 {} 帧尺寸 {fw}×{fh} 不是非零 16 的倍数", "AMV frame {} size {fw}×{fh} must be non-zero multiples of 16", frames.len())
            );
            let (alpha_len, alpha_range, bits_range) = match alpha_mode {
                AlphaMode::Zlib => {
                    let alen = u32_at(data, pos + 20).context(tr!("AMV FRAM 帧块不完整", "truncated AMV FRAM chunk"))?;
                    let a_start = pos + 24;
                    let a_end = a_start
                        .checked_add(alen as usize)
                        .filter(|&ae| ae <= end)
                        .with_context(|| trf!("AMV 第 {} 帧透明流长度越界", "AMV frame {} alpha length out of bounds", frames.len()))?;
                    (alen, a_start..a_end, a_end..end)
                }
                AlphaMode::Jpeg => (0, pos + 20..pos + 20, pos + 20..end),
            };
            frames.push(FrameEntry { offset: pos, chunk_size, index, x, y, width: fw, height: fh, alpha_len, alpha_range, bits_range });
            pos = end;
        }
        ensure!(!frames.is_empty(), "{}", tr!("AMV 未找到任何 FRAM 帧块", "no FRAM chunks found in AMV"));
        let trailing_bytes = data.len().saturating_sub(pos);

        Ok(Self {
            file_size,
            revision,
            header_size,
            reserved,
            declared_frames,
            fps_scale,
            fps_rate,
            width,
            height,
            attr,
            alpha_mode,
            quant_y,
            quant_c,
            quant_a,
            frames,
            trailing_bytes,
        })
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// 精确帧率（`FPSRate / FPSScale`）。
    #[must_use]
    pub fn fps(&self) -> f64 {
        f64::from(self.fps_rate) / f64::from(self.fps_scale)
    }

    /// 单帧时长（毫秒，四舍五入且至少 1 ms）。
    #[must_use]
    pub fn delay_ms(&self) -> u32 {
        ((1000.0 * f64::from(self.fps_scale)) / f64::from(self.fps_rate)).round().clamp(1.0, u32::MAX as f64) as u32
    }

    /// 解码单帧到画布尺寸（`width × height`）的 RGBA8 [`Frame`]。
    pub fn frame(&self, data: &[u8], i: usize) -> Result<Frame> {
        let entry = self.frames.get(i).context(tr!("帧序号越界", "frame index out of range"))?;
        let fw = usize::from(entry.width);
        let fh = usize::from(entry.height);
        let npix = fw.checked_mul(fh).context(tr!("AMV 帧尺寸溢出", "AMV frame size overflow"))?;
        let alpha_plane = match self.alpha_mode {
            AlphaMode::Zlib => {
                let raw = data.get(entry.alpha_range.clone()).context(tr!("AMV 透明流切片越界", "AMV alpha slice out of bounds"))?;
                let mut dec = Vec::with_capacity(npix);
                ZlibDecoder::new(raw)
                    .read_to_end(&mut dec)
                    .with_context(|| trf!("AMV 第 {i} 帧透明通道 zlib 解压失败", "AMV frame {i} alpha zlib decode failed"))?;
                ensure!(
                    dec.len() == npix,
                    "{}",
                    trf!("AMV 第 {i} 帧透明通道解压后为 {} 字节，预期 {npix} 字节", "AMV frame {i} alpha decoded {} bytes, expected {npix}", dec.len())
                );
                Some(dec)
            }
            AlphaMode::Jpeg => None,
        };

        let bits = data.get(entry.bits_range.clone()).context(tr!("AMV 码流切片越界", "AMV bitstream slice out of bounds"))?;
        let mut decoded = vec![0u8; npix * 4];
        decode_frame_mcus(bits, fw, fh, &self.quant_y, &self.quant_c, self.quant_a.as_ref(), alpha_plane.as_deref(), &mut decoded)
            .with_context(|| trf!("AMV 第 {i} 帧宏块解码失败", "AMV frame {i} MCU decode failed"))?;

        let cw = usize::from(self.width);
        let ch = usize::from(self.height);
        let pixels = if entry.x == 0 && entry.y == 0 && fw == cw && fh == ch {
            decoded
        } else {
            let mut canvas = vec![0u8; cw * ch * 4];
            let ox = i32::from(entry.x);
            let oy = i32::from(entry.y);
            let src_x0 = (-ox).max(0) as usize;
            let src_y0 = (-oy).max(0) as usize;
            let dst_x0 = ox.max(0) as usize;
            let dst_y0 = oy.max(0) as usize;
            if src_x0 < fw && src_y0 < fh && dst_x0 < cw && dst_y0 < ch {
                let copy_w = (fw - src_x0).min(cw - dst_x0);
                let copy_h = (fh - src_y0).min(ch - dst_y0);
                for row in 0..copy_h {
                    let s = ((src_y0 + row) * fw + src_x0) * 4;
                    let d = ((dst_y0 + row) * cw + dst_x0) * 4;
                    canvas[d..d + copy_w * 4].copy_from_slice(&decoded[s..s + copy_w * 4]);
                }
            }
            canvas
        };

        Ok(Frame { width: u32::from(self.width), height: u32::from(self.height), channels: 4, pixels, delay_ms: self.delay_ms() })
    }

    /// 预览用的动画（并行解码并响应任务取消；超出 512 MiB 像素预算时仅解码前段帧）。
    pub fn preview(&self, data: &[u8], task: &Task) -> Result<(Vec<Frame>, Animation)> {
        let frame_bytes = usize::from(self.width)
            .checked_mul(usize::from(self.height))
            .and_then(|n| n.checked_mul(4))
            .context(tr!("AMV 画面尺寸溢出", "AMV frame size overflows"))?
            .max(1);
        let n = self.len().min((PREVIEW_PIXELS / frame_bytes).max(1));
        let stop = AtomicBool::new(false);
        let decoded: Vec<Result<Option<Frame>>> = (0..n)
            .into_par_iter()
            .map(|i| {
                task.check()?;
                if stop.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                match self.frame(data, i) {
                    Ok(f) => Ok(Some(f)),
                    Err(e) => {
                        stop.store(true, Ordering::Relaxed);
                        Err(e)
                    }
                }
            })
            .collect();
        task.check()?;
        let mut frames = Vec::with_capacity(n);
        for item in decoded {
            if let Some(f) = item? {
                frames.push(f);
            }
        }
        let steps = (0..frames.len()).map(|i| AnimStep { frame: Some(i), ticks: 1 }).collect();
        Ok((frames, Animation { audio: None, steps, ticks_per_second: self.fps(), looping: true, loop_from: 0 }))
    }

    /// 生成 AlphaMovie（`.amv`）的结构化检视报告。
    #[must_use]
    pub fn inspect(&self, data: &[u8], shown_frames: usize) -> InspectReport {
        let mut rep = InspectReport::default();
        let mut hdr = MetaSection::new("engine", tr!("AlphaMovie（AJPM）影片头", "AlphaMovie (AJPM) Header"));
        hdr.push(tr!("画面尺寸", "Dimensions"), format!("{}×{}", self.width, self.height));
        hdr.push(tr!("帧数", "Frame count"), format!("{}（头声明 {}）", self.frames.len(), self.declared_frames));
        let fps = self.fps();
        hdr.push(tr!("帧率", "Frame rate"), format!("{fps:.3} fps（{} / {}）", self.fps_rate, self.fps_scale));
        let secs = self.frames.len() as f64 / fps;
        hdr.push(tr!("时长", "Duration"), format!("{secs:.3} s"));
        hdr.push(tr!("透明编码", "Alpha mode"), format!("{} (attr=0x{:08X})", self.alpha_mode.label(), self.attr));
        hdr.push(tr!("头大小 / 修订号", "Header size / revision"), format!("{} B (0x{:X}) / rev {}", self.header_size, self.header_size, self.revision));
        if self.file_size as usize != data.len() {
            let msg = trf!("头部记录文件大小 {} B，实际 {} B", "Header file_size is {} B, actual length is {} B", self.file_size, data.len());
            hdr.push_warn(tr!("文件大小字段", "Header file_size"), msg.clone(), None);
            rep.warnings.push(msg);
        } else {
            hdr.push(tr!("文件大小字段", "Header file_size"), format!("{} B", self.file_size));
        }
        if self.frames.len() != self.declared_frames as usize {
            let msg = trf!(
                "实际 FRAM 块数 {} 与头声明帧数 {} 不一致",
                "Actual FRAM count {} differs from header frame_count {}",
                self.frames.len(),
                self.declared_frames
            );
            hdr.push_warn(tr!("帧数一致性", "Frame count check"), msg.clone(), None);
            rep.warnings.push(msg);
        }
        if shown_frames < self.frames.len() {
            let msg = trf!(
                "预览仅解码前 {shown_frames} / {} 帧（受 512 MiB 预览像素预算限制）",
                "Preview capped at first {shown_frames} of {} frames (512 MiB preview budget)",
                self.frames.len()
            );
            hdr.push_warn(tr!("预览截断", "Preview truncation"), &msg, None);
            rep.warnings.push(msg);
        }
        rep.color_summary = Some(match self.alpha_mode {
            AlphaMode::Zlib => "RGBA/8 (AMV YCbCr 4:2:0 DCT + zlib L8 alpha)".to_owned(),
            AlphaMode::Jpeg => "RGBA/8 (AMV YCbCr 4:2:0 DCT + DCT L8 alpha)".to_owned(),
        });
        rep.push_section(hdr);

        let mut qsec = MetaSection::new("quant", tr!("量化表（8×8 行序）", "Quantization Tables (8×8 row-major)"));
        let qfmt = |q: &[u8; 64]| {
            let min = q.iter().copied().min().unwrap_or(0);
            let max = q.iter().copied().max().unwrap_or(0);
            format!("min={min}, max={max}, DC={} · {}", q[0], hex_preview(&q[..16], 16))
        };
        qsec.push(tr!("亮度 Y 量化表", "Luma Y table"), qfmt(&self.quant_y));
        qsec.push(tr!("色度 C 量化表", "Chroma C table"), qfmt(&self.quant_c));
        if let Some(qa) = &self.quant_a {
            qsec.push(tr!("透明 A 量化表", "Alpha A table"), qfmt(qa));
        }
        rep.push_section(qsec);

        let mut fsec = MetaSection::new("frames", tr!("FRAM 帧块统计", "FRAM Chunk Summary"));
        let (mut chunk_sum, mut chunk_min, mut chunk_max) = (0u64, u32::MAX, 0u32);
        let (mut alpha_sum, mut alpha_min, mut alpha_max) = (0u64, u32::MAX, 0u32);
        let (mut bits_sum, mut bits_min, mut bits_max) = (0u64, usize::MAX, 0usize);
        let mut sub_rect_frames = 0usize;
        for f in &self.frames {
            chunk_sum += u64::from(f.chunk_size);
            chunk_min = chunk_min.min(f.chunk_size);
            chunk_max = chunk_max.max(f.chunk_size);
            alpha_sum += u64::from(f.alpha_len);
            alpha_min = alpha_min.min(f.alpha_len);
            alpha_max = alpha_max.max(f.alpha_len);
            let blen = f.bits_range.len();
            bits_sum += blen as u64;
            bits_min = bits_min.min(blen);
            bits_max = bits_max.max(blen);
            if f.x != 0 || f.y != 0 || f.width != self.width || f.height != self.height {
                sub_rect_frames += 1;
            }
        }
        let n = self.frames.len() as u64;
        fsec.push(
            tr!("帧块总计 / 最小 / 均值 / 最大", "Chunk total / min / avg / max"),
            format!("{chunk_sum} B / {chunk_min} B / {} B / {chunk_max} B", chunk_sum / n.max(1)),
        );
        if self.alpha_mode == AlphaMode::Zlib {
            fsec.push(
                tr!("透明 zlib 总计 / 最小 / 均值 / 最大", "Alpha zlib total / min / avg / max"),
                format!("{alpha_sum} B / {alpha_min} B / {} B / {alpha_max} B", alpha_sum / n.max(1)),
            );
        }
        fsec.push(
            tr!("DCT 位流总计 / 最小 / 均值 / 最大", "DCT bitstream total / min / avg / max"),
            format!("{bits_sum} B / {bits_min} B / {} B / {bits_max} B", bits_sum / n.max(1)),
        );
        if sub_rect_frames > 0 {
            fsec.push(tr!("子区域偏移帧数", "Sub-rect / offset frames"), sub_rect_frames.to_string());
        }
        rep.push_section(fsec);

        let mut unk = MetaSection::new("unknown", tr!("保留字段与尾部字节", "Reserved Fields & Trailing Bytes"));
        unk.push("reserved (0x10)", format!("0x{:08X} ({})", self.reserved, self.reserved));
        if self.trailing_bytes > 0 {
            let tail = &data[data.len() - self.trailing_bytes..];
            let msg = trf!("最后一个 FRAM 块之后仍有 {} 字节尾部数据", "{} trailing bytes after last FRAM chunk", self.trailing_bytes);
            unk.push_warn(tr!("尾部字节", "Trailing bytes"), format!("{} B ({})", self.trailing_bytes, hex_preview(tail, 16)), Some(msg.clone()));
            rep.warnings.push(msg);
        }
        rep.push_section(unk);
        rep
    }
}

// ---------------------------------------------------------------------- 霍夫曼表（ITU-T T.81 K.3–K.6）

const DC_LUMA_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_LUMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const DC_CHROMA_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_CHROMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const AC_LUMA_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125];
const AC_LUMA_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42,
    0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x34, 0x35,
    0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67,
    0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98,
    0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7,
    0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4,
    0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA,
];
const AC_CHROMA_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 119];
const AC_CHROMA_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1,
    0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0, 0x15, 0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26, 0x27, 0x28, 0x29, 0x2A,
    0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66,
    0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96,
    0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5,
    0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4,
    0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA,
];

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29,
    22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

struct HuffTable {
    fast: [u16; 512],
    maxcode: [i32; 17],
    valoffset: [i32; 17],
    vals: Vec<u8>,
}

impl HuffTable {
    fn build(bits: &[u8; 16], vals: &[u8]) -> Self {
        let mut fast = [0u16; 512];
        let mut maxcode = [-1i32; 17];
        let mut valoffset = [0i32; 17];
        let mut code = 0i32;
        let mut idx = 0usize;
        for len in 1..=16 {
            let count = usize::from(bits[len - 1]);
            if count > 0 {
                valoffset[len] = idx as i32 - code;
                if len <= 9 {
                    let shift = 9 - len;
                    let fill = 1usize << shift;
                    for k in 0..count {
                        let sym = vals[idx + k];
                        let base = ((code as usize) + k) << shift;
                        let entry = ((len as u16) << 8) | u16::from(sym);
                        for slot in &mut fast[base..base + fill] {
                            *slot = entry;
                        }
                    }
                }
                idx += count;
                code += count as i32;
                maxcode[len] = code - 1;
            }
            code <<= 1;
        }
        Self { fast, maxcode, valoffset, vals: vals.to_vec() }
    }
}

struct Tables {
    dc_y: HuffTable,
    ac_y: HuffTable,
    dc_c: HuffTable,
    ac_c: HuffTable,
    cr_r: [i32; 256],
    cb_b: [i32; 256],
    cr_g: [i32; 256],
    cb_g: [i32; 256],
}

fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        // 精确对齐 AlphaMovie.dll 0x10015F50 的 BT.601 定点 YCbCr→RGB 查表。
        let mut cr_r = [0i32; 256];
        let mut cb_b = [0i32; 256];
        let mut cr_g = [0i32; 256];
        let mut cb_g = [0i32; 256];
        let mut v_cr_r: i32 = -128 * 0x166E9 + 0x8000;
        let mut v_cb_b: i32 = -128 * 0x1C5A2 + 0x8000;
        let mut v_cr_g: i32 = 128 * 0xB6D2;
        let mut v_cb_g: i32 = 128 * 0x581A + 0x8000;
        for i in 0..256 {
            cr_r[i] = v_cr_r >> 16;
            cb_b[i] = v_cb_b >> 16;
            cr_g[i] = v_cr_g;
            cb_g[i] = v_cb_g;
            v_cr_r += 0x166E9;
            v_cb_b += 0x1C5A2;
            v_cr_g -= 0xB6D2;
            v_cb_g -= 0x581A;
        }
        Tables {
            dc_y: HuffTable::build(&DC_LUMA_BITS, &DC_LUMA_VALS),
            ac_y: HuffTable::build(&AC_LUMA_BITS, &AC_LUMA_VALS),
            dc_c: HuffTable::build(&DC_CHROMA_BITS, &DC_CHROMA_VALS),
            ac_c: HuffTable::build(&AC_CHROMA_BITS, &AC_CHROMA_VALS),
            cr_r,
            cb_b,
            cr_g,
            cb_g,
        }
    })
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    bits: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        let mut r = Self { data, pos: 0, buf: 0, bits: 0 };
        r.refill();
        r
    }

    #[inline]
    fn refill(&mut self) {
        while self.bits <= 56 && self.pos < self.data.len() {
            self.buf = (self.buf << 8) | u64::from(self.data[self.pos]);
            self.pos += 1;
            self.bits += 8;
        }
    }

    #[inline]
    fn peek9(&mut self) -> usize {
        if self.bits < 9 {
            self.refill();
        }
        if self.bits >= 9 { ((self.buf >> (self.bits - 9)) & 0x1FF) as usize } else { ((self.buf << (9 - self.bits)) & 0x1FF) as usize }
    }

    #[inline]
    fn consume(&mut self, n: u32) {
        self.bits = self.bits.saturating_sub(n);
    }

    #[inline]
    fn read_bits(&mut self, n: u32) -> i32 {
        if n == 0 {
            return 0;
        }
        if self.bits < n {
            self.refill();
        }
        let val = if self.bits >= n {
            self.bits -= n;
            (self.buf >> self.bits) & ((1u64 << n) - 1)
        } else {
            let have = self.bits;
            self.bits = 0;
            (self.buf & ((1u64 << have) - 1)) << (n - have)
        };
        val as i32
    }

    #[inline]
    fn decode_huff(&mut self, t: &HuffTable) -> Result<u8> {
        let entry = t.fast[self.peek9()];
        if entry != 0 {
            self.consume(u32::from(entry >> 8));
            return Ok((entry & 0xFF) as u8);
        }
        let mut code = self.read_bits(9);
        for len in 10..=16 {
            code = (code << 1) | self.read_bits(1);
            if code <= t.maxcode[len] {
                let idx = (code + t.valoffset[len]) as usize;
                return t.vals.get(idx).copied().context(tr!("非法霍夫曼码字", "invalid Huffman code"));
            }
        }
        bail!("{}", tr!("非法霍夫曼码字（超过 16 位）", "invalid Huffman code (> 16 bits)"))
    }
}

#[inline]
fn extend_sign(val: i32, bits: u32) -> i32 {
    if bits == 0 {
        return 0;
    }
    let half = 1i32 << (bits - 1);
    if val < half { val - (1i32 << bits) + 1 } else { val }
}

#[inline]
fn decode_block(br: &mut BitReader<'_>, dc_tbl: &HuffTable, ac_tbl: &HuffTable, prev_dc: &mut i32, block: &mut [i16; 64]) -> Result<bool> {
    block.fill(0);
    let cat = u32::from(br.decode_huff(dc_tbl)?);
    ensure!(cat <= 15, "{}", trf!("DC 分类值越界：{cat}", "DC category out of range: {cat}"));
    let diff = extend_sign(br.read_bits(cat), cat);
    *prev_dc += diff;
    block[0] = *prev_dc as i16;

    let mut k = 1usize;
    let mut dc_only = true;
    while k < 64 {
        let rs = br.decode_huff(ac_tbl)?;
        let run = usize::from(rs >> 4);
        let size = u32::from(rs & 0x0F);
        if size == 0 {
            if run == 15 {
                k += 16;
                continue;
            }
            break;
        }
        k += run;
        ensure!(k < 64, "{}", trf!("AC 系数游程越界：{k}", "AC coefficient index out of range: {k}"));
        let val = extend_sign(br.read_bits(size), size);
        if val != 0 {
            block[ZIGZAG[k]] = val as i16;
            dc_only = false;
        }
        k += 1;
    }
    Ok(dc_only)
}

const FIX_0_298631336: i32 = 2446;
const FIX_0_390180644: i32 = 3196;
const FIX_0_541196100: i32 = 4433;
const FIX_0_765366865: i32 = 6270;
const FIX_0_899976223: i32 = 7373;
const FIX_1_175875602: i32 = 9633;
const FIX_1_501321110: i32 = 12299;
const FIX_1_847759065: i32 = 15137;
const FIX_1_961570560: i32 = 16069;
const FIX_2_053119869: i32 = 16819;
const FIX_2_562915447: i32 = 20995;
const FIX_3_072711026: i32 = 25172;

#[inline]
fn clamp_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

#[inline]
fn dc_sample(dc: i16, q0: u8) -> u8 {
    clamp_u8(((i32::from(dc) * i32::from(q0)) >> 3) + 128)
}

fn idct_block(coef: &[i16; 64], quant: &[u8; 64], dc_only: bool, out: &mut [u8; 64]) {
    if dc_only {
        out.fill(dc_sample(coef[0], quant[0]));
        return;
    }
    let mut ws = [0i32; 64];
    for col in 0..8 {
        if coef[col + 8] == 0
            && coef[col + 16] == 0
            && coef[col + 24] == 0
            && coef[col + 32] == 0
            && coef[col + 40] == 0
            && coef[col + 48] == 0
            && coef[col + 56] == 0
        {
            let dcval = (i32::from(coef[col]) * i32::from(quant[col])) << 2;
            for r in 0..8 {
                ws[r * 8 + col] = dcval;
            }
            continue;
        }
        let d = |r: usize| i32::from(coef[r * 8 + col]) * i32::from(quant[r * 8 + col]);
        let (z2, z3) = (d(2), d(6));
        let z1 = (z2 + z3) * FIX_0_541196100;
        let tmp2 = z1 + z3 * (-FIX_1_847759065);
        let tmp3 = z1 + z2 * FIX_0_765366865;
        let (d0, d4) = (d(0), d(4));
        let (tmp0, tmp1) = ((d0 + d4) << 13, (d0 - d4) << 13);
        let (tmp10, tmp13, tmp11, tmp12) = (tmp0 + tmp3, tmp0 - tmp3, tmp1 + tmp2, tmp1 - tmp2);

        let (mut t0, mut t1, mut t2, mut t3) = (d(7), d(5), d(3), d(1));
        let (mut oz1, mut oz2, mut oz3, mut oz4) = (t0 + t3, t1 + t2, t0 + t2, t1 + t3);
        let oz5 = (oz3 + oz4) * FIX_1_175875602;
        t0 *= FIX_0_298631336;
        t1 *= FIX_2_053119869;
        t2 *= FIX_3_072711026;
        t3 *= FIX_1_501321110;
        oz1 *= -FIX_0_899976223;
        oz2 *= -FIX_2_562915447;
        oz3 = oz3 * (-FIX_1_961570560) + oz5;
        oz4 = oz4 * (-FIX_0_390180644) + oz5;
        t0 += oz1 + oz3;
        t1 += oz2 + oz4;
        t2 += oz2 + oz3;
        t3 += oz1 + oz4;

        ws[col] = (tmp10 + t3 + (1 << 10)) >> 11;
        ws[7 * 8 + col] = (tmp10 - t3 + (1 << 10)) >> 11;
        ws[8 + col] = (tmp11 + t2 + (1 << 10)) >> 11;
        ws[6 * 8 + col] = (tmp11 - t2 + (1 << 10)) >> 11;
        ws[2 * 8 + col] = (tmp12 + t1 + (1 << 10)) >> 11;
        ws[5 * 8 + col] = (tmp12 - t1 + (1 << 10)) >> 11;
        ws[3 * 8 + col] = (tmp13 + t0 + (1 << 10)) >> 11;
        ws[4 * 8 + col] = (tmp13 - t0 + (1 << 10)) >> 11;
    }

    for r in 0..8 {
        let row = &ws[r * 8..r * 8 + 8];
        let dst = &mut out[r * 8..r * 8 + 8];
        if row[1] == 0 && row[2] == 0 && row[3] == 0 && row[4] == 0 && row[5] == 0 && row[6] == 0 && row[7] == 0 {
            dst.fill(clamp_u8(((row[0] + 16) >> 5) + 128));
            continue;
        }
        let (z2, z3) = (row[2], row[6]);
        let z1 = (z2 + z3) * FIX_0_541196100;
        let tmp2 = z1 + z3 * (-FIX_1_847759065);
        let tmp3 = z1 + z2 * FIX_0_765366865;
        let (tmp0, tmp1) = ((row[0] + row[4]) << 13, (row[0] - row[4]) << 13);
        let (tmp10, tmp13, tmp11, tmp12) = (tmp0 + tmp3, tmp0 - tmp3, tmp1 + tmp2, tmp1 - tmp2);

        let (mut t0, mut t1, mut t2, mut t3) = (row[7], row[5], row[3], row[1]);
        let (mut oz1, mut oz2, mut oz3, mut oz4) = (t0 + t3, t1 + t2, t0 + t2, t1 + t3);
        let oz5 = (oz3 + oz4) * FIX_1_175875602;
        t0 *= FIX_0_298631336;
        t1 *= FIX_2_053119869;
        t2 *= FIX_3_072711026;
        t3 *= FIX_1_501321110;
        oz1 *= -FIX_0_899976223;
        oz2 *= -FIX_2_562915447;
        oz3 = oz3 * (-FIX_1_961570560) + oz5;
        oz4 = oz4 * (-FIX_0_390180644) + oz5;
        t0 += oz1 + oz3;
        t1 += oz2 + oz4;
        t2 += oz2 + oz3;
        t3 += oz1 + oz4;

        dst[0] = clamp_u8(((tmp10 + t3 + (1 << 17)) >> 18) + 128);
        dst[7] = clamp_u8(((tmp10 - t3 + (1 << 17)) >> 18) + 128);
        dst[1] = clamp_u8(((tmp11 + t2 + (1 << 17)) >> 18) + 128);
        dst[6] = clamp_u8(((tmp11 - t2 + (1 << 17)) >> 18) + 128);
        dst[2] = clamp_u8(((tmp12 + t1 + (1 << 17)) >> 18) + 128);
        dst[5] = clamp_u8(((tmp12 - t1 + (1 << 17)) >> 18) + 128);
        dst[3] = clamp_u8(((tmp13 + t0 + (1 << 17)) >> 18) + 128);
        dst[4] = clamp_u8(((tmp13 - t0 + (1 << 17)) >> 18) + 128);
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_frame_mcus(
    bits: &[u8], fw: usize, fh: usize, quant_y: &[u8; 64], quant_c: &[u8; 64], quant_a: Option<&[u8; 64]>, alpha_plane: Option<&[u8]>, out_rgba: &mut [u8],
) -> Result<()> {
    let t = tables();
    let mut br = BitReader::new(bits);
    let (mut dc_c, mut dc_y) = (0i32, 0i32);
    let mut coef = [0i16; 64];
    let (mut cb, mut cr) = ([0u8; 64], [0u8; 64]);
    let mut ys = [[0u8; 64]; 4];
    let mut alphas = [[255u8; 64]; 4];

    for my in 0..(fh >> 4) {
        let py0 = my << 4;
        for mx in 0..(fw >> 4) {
            let px0 = mx << 4;
            let d_cb = decode_block(&mut br, &t.dc_c, &t.ac_c, &mut dc_c, &mut coef)?;
            idct_block(&coef, quant_c, d_cb, &mut cb);
            let d_cr = decode_block(&mut br, &t.dc_c, &t.ac_c, &mut dc_c, &mut coef)?;
            idct_block(&coef, quant_c, d_cr, &mut cr);
            for y_blk in &mut ys {
                let d = decode_block(&mut br, &t.dc_y, &t.ac_y, &mut dc_y, &mut coef)?;
                idct_block(&coef, quant_y, d, y_blk);
            }
            if let Some(qa) = quant_a {
                for a_blk in &mut alphas {
                    let d = decode_block(&mut br, &t.dc_y, &t.ac_y, &mut dc_y, &mut coef)?;
                    idct_block(&coef, qa, d, a_blk);
                }
            }
            for ly in 0..16 {
                let y_blk_row = (ly >> 3) << 1;
                let in_by = (ly & 7) << 3;
                let cy_row = (ly >> 1) << 3;
                let row_pix = (py0 + ly) * fw + px0;
                let row_off = row_pix * 4;
                for lx in 0..16 {
                    let blk_idx = y_blk_row + (lx >> 3);
                    let in_idx = in_by + (lx & 7);
                    let c_idx = cy_row + (lx >> 1);
                    let yv = i32::from(ys[blk_idx][in_idx]);
                    let cbv = usize::from(cb[c_idx]);
                    let crv = usize::from(cr[c_idx]);
                    let o = row_off + lx * 4;
                    out_rgba[o] = clamp_u8(yv + t.cr_r[crv]);
                    out_rgba[o + 1] = clamp_u8(yv + ((t.cr_g[crv] + t.cb_g[cbv]) >> 16));
                    out_rgba[o + 2] = clamp_u8(yv + t.cb_b[cbv]);
                    out_rgba[o + 3] = match alpha_plane {
                        Some(ap) => ap[row_pix + lx],
                        None => alphas[blk_idx][in_idx],
                    };
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;

    fn build_enc(bits: &[u8; 16], vals: &[u8]) -> [(u16, u8); 256] {
        let mut out = [(0u16, 0u8); 256];
        let (mut code, mut idx) = (0u16, 0usize);
        for len in 1..=16 {
            for _ in 0..bits[len - 1] {
                out[usize::from(vals[idx])] = (code, len as u8);
                idx += 1;
                code += 1;
            }
            code <<= 1;
        }
        out
    }

    struct BitWriter {
        out: Vec<u8>,
        cur: u8,
        used: u8,
    }

    impl BitWriter {
        fn new() -> Self {
            Self { out: Vec::new(), cur: 0, used: 0 }
        }
        fn put(&mut self, val: u32, len: u8) {
            for i in (0..len).rev() {
                self.cur = (self.cur << 1) | (((val >> i) & 1) as u8);
                self.used += 1;
                if self.used == 8 {
                    self.out.push(self.cur);
                    self.cur = 0;
                    self.used = 0;
                }
            }
        }
        fn finish(mut self) -> Vec<u8> {
            if self.used > 0 {
                self.out.push(self.cur << (8 - self.used));
            }
            while !self.out.len().is_multiple_of(4) {
                self.out.push(0);
            }
            self.out
        }
    }

    fn write_coef_val(bw: &mut BitWriter, v: i32) {
        if v == 0 {
            return;
        }
        let abs = v.unsigned_abs();
        let bits = (32 - abs.leading_zeros()) as u8;
        let enc = if v > 0 { abs } else { ((1u32 << bits) - 1) - abs };
        bw.put(enc, bits);
    }

    fn cat_of(v: i32) -> u8 {
        if v == 0 { 0 } else { (32 - v.unsigned_abs().leading_zeros()) as u8 }
    }

    fn encode_dc_only(bw: &mut BitWriter, dc_enc: &[(u16, u8); 256], ac_enc: &[(u16, u8); 256], prev_dc: &mut i32, dc: i32) {
        let diff = dc - *prev_dc;
        *prev_dc = dc;
        let cat = cat_of(diff);
        let (c, l) = dc_enc[usize::from(cat)];
        bw.put(u32::from(c), l);
        write_coef_val(bw, diff);
        let (eob_c, eob_l) = ac_enc[0];
        bw.put(u32::from(eob_c), eob_l);
    }

    fn make_synthetic_amv(mode: AlphaMode, canvas: (u16, u16), rect: (i16, i16, u16, u16), alpha_val: u8) -> Vec<u8> {
        let dc_y = build_enc(&DC_LUMA_BITS, &DC_LUMA_VALS);
        let ac_y = build_enc(&AC_LUMA_BITS, &AC_LUMA_VALS);
        let dc_c = build_enc(&DC_CHROMA_BITS, &DC_CHROMA_VALS);
        let ac_c = build_enc(&AC_CHROMA_BITS, &AC_CHROMA_VALS);
        let mut bw = BitWriter::new();
        let (mut prev_c, mut prev_y) = (0i32, 0i32);
        let (_, _, fw, fh) = rect;
        for _ in 0..usize::from(fh / 16) {
            for _ in 0..usize::from(fw / 16) {
                encode_dc_only(&mut bw, &dc_c, &ac_c, &mut prev_c, 0);
                encode_dc_only(&mut bw, &dc_c, &ac_c, &mut prev_c, 0);
                for _ in 0..4 {
                    encode_dc_only(&mut bw, &dc_y, &ac_y, &mut prev_y, 72);
                }
                if mode == AlphaMode::Jpeg {
                    let adc = i32::from(alpha_val) - 128;
                    for _ in 0..4 {
                        encode_dc_only(&mut bw, &dc_y, &ac_y, &mut prev_y, adc);
                    }
                }
            }
        }
        let bits = bw.finish();
        let quant = [8u8; 64];
        let (hsz, attr) = match mode {
            AlphaMode::Zlib => (0xA8u32, 2u32),
            AlphaMode::Jpeg => (0xE8u32, 1u32),
        };
        let mut fram = Vec::new();
        fram.extend_from_slice(FRAM_MAGIC);
        fram.extend_from_slice(&0u32.to_le_bytes());
        fram.extend_from_slice(&0u32.to_le_bytes());
        fram.extend_from_slice(&rect.0.to_le_bytes());
        fram.extend_from_slice(&rect.1.to_le_bytes());
        fram.extend_from_slice(&fw.to_le_bytes());
        fram.extend_from_slice(&fh.to_le_bytes());
        if mode == AlphaMode::Zlib {
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
            enc.write_all(&vec![alpha_val; usize::from(fw) * usize::from(fh)]).unwrap();
            let az = enc.finish().unwrap();
            fram.extend_from_slice(&(az.len() as u32).to_le_bytes());
            fram.extend_from_slice(&az);
        }
        fram.extend_from_slice(&bits);
        let csz = (fram.len() - 8) as u32;
        fram[4..8].copy_from_slice(&csz.to_le_bytes());

        let total = hsz as usize + fram.len();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&hsz.to_le_bytes());
        out.extend_from_slice(&0x1234_5678u32.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&30u32.to_le_bytes());
        out.extend_from_slice(&canvas.0.to_le_bytes());
        out.extend_from_slice(&canvas.1.to_le_bytes());
        out.extend_from_slice(&attr.to_le_bytes());
        out.extend_from_slice(&quant);
        out.extend_from_slice(&quant);
        if mode == AlphaMode::Jpeg {
            out.extend_from_slice(&quant);
        }
        out.extend_from_slice(&fram);
        out
    }

    #[test]
    fn decodes_zlib_and_jpeg_alpha_modes_and_subrect() {
        let data = make_synthetic_amv(AlphaMode::Zlib, (48, 48), (16, 16, 16, 16), 180);
        assert!(is_amv(&data));
        let amv = Amv::parse(&data).unwrap();
        assert_eq!((amv.width, amv.height, amv.len(), amv.alpha_mode), (48, 48, 1, AlphaMode::Zlib));
        let (frames, anim) = amv.preview(&data, &Task::silent()).unwrap();
        assert_eq!(frames.len(), 1);
        assert!((anim.ticks_per_second - 30.0).abs() < 1e-6);
        assert_eq!(&frames[0].pixels[0..4], &[0, 0, 0, 0]);
        let off = (16 * 48 + 16) * 4;
        assert_eq!(&frames[0].pixels[off..off + 4], &[200, 200, 200, 180]);
        let rep = amv.inspect(&data, 1);
        assert!(rep.sections.iter().any(|s| s.id == "engine"));
        assert!(rep.sections.iter().any(|s| s.id == "quant"));
        assert!(rep.sections.iter().any(|s| s.id == "frames"));

        let data_j = make_synthetic_amv(AlphaMode::Jpeg, (16, 16), (0, 0, 16, 16), 96);
        let amv_j = Amv::parse(&data_j).unwrap();
        assert_eq!(amv_j.alpha_mode, AlphaMode::Jpeg);
        assert!(amv_j.quant_a.is_some());
        let fr_j = amv_j.frame(&data_j, 0).unwrap();
        assert_eq!(&fr_j.pixels[0..4], &[200, 200, 200, 96]);
    }

    #[test]
    fn rejects_invalid_headers_and_non_multiple_of_16() {
        assert!(Amv::parse(b"NOPE").is_err());
        let mut bad_rev = make_synthetic_amv(AlphaMode::Zlib, (16, 16), (0, 0, 16, 16), 255);
        bad_rev[8..12].copy_from_slice(&1u32.to_le_bytes());
        assert!(Amv::parse(&bad_rev).is_err());

        let mut bad_fw = make_synthetic_amv(AlphaMode::Zlib, (16, 16), (0, 0, 16, 16), 255);
        bad_fw[0xA8 + 16..0xA8 + 18].copy_from_slice(&12u16.to_le_bytes());
        assert!(Amv::parse(&bad_fw).is_err());

        let trunc = make_synthetic_amv(AlphaMode::Zlib, (16, 16), (0, 0, 16, 16), 255);
        assert!(Amv::parse(&trunc[..trunc.len() - 4]).is_err());
    }

    #[test]
    #[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
    fn samples_decode_amv() {
        for root in crate::samples::games() {
            let Ok(g) = crate::game::Game::open(Some(root.clone()), None) else { continue };
            for (a, i) in g.members().into_values() {
                let Ok(arc) = g.archive(a) else { continue };
                let name = arc.entries[i].name.clone();
                if crate::game::ext_of(&name) != "amv" {
                    continue;
                }
                let raw = arc.read(i).unwrap();
                let amv = Amv::parse(&raw).unwrap_or_else(|e| panic!("{name}: {e:#}"));
                let (frames, anim) = amv.preview(&raw, &Task::silent()).unwrap_or_else(|e| panic!("{name}: {e:#}"));
                assert!(!frames.is_empty());
                assert_eq!(anim.steps.len(), frames.len());
                let rep = amv.inspect(&raw, frames.len());
                assert!(!rep.sections.is_empty());
                println!("{name}: {}x{}, {} frames (shown {}), {:.2} fps, {:?}", amv.width, amv.height, amv.len(), frames.len(), amv.fps(), amv.alpha_mode);
                break;
            }
        }
    }
}
