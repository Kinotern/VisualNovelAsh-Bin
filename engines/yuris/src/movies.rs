//! YSMV 影片（`.ymv`）：一串 JPEG，可以带透明度。
//!
//! ```text
//! 'YSMV'  u32  u32 帧数  u32 有透明度（1）  u32 宽  u32 高  u32 帧率  u32
//! u32[帧数] 位置  u32[帧数] 彩色 JPEG 长度  u32[帧数] 透明度 JPEG 长度
//! 每个 JPEG 逐字节异或 (i & 15) + 0x10（两个 JPEG 各自从头数）；透明度是一张灰度图
//! ```
//!
//! 依据：555 版 exe 0x458238（读文件、异或）、0x458554（取一帧）；494、554 版同。引擎不看签名，签名和灰度图照 vnlens 的实现
//! （MIT，见 THIRD_PARTY_NOTICES.md）。手头没有带这种影片的样本。

use std::collections::HashSet;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use vnab_core::browse::{AnimStep, Animation, Frame};
use vnab_core::inspect::{InspectReport, MetaSection, hex_preview};

use crate::fsx;
use crate::images::{self, Image};
use crate::io::u32_at;

pub const MAGIC: &[u8; 4] = b"YSMV";
/// 预览最多解这么多字节的像素（再多就只放前面的）。
const PREVIEW_PIXELS: usize = 512 << 20;
/// 帧清单文件名。
pub const MANIFEST: &str = "frames.toml";

/// 影片的头和各帧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Movie {
    pub unk1: u32,
    pub unk2: u32,
    pub width: u32,
    pub height: u32,
    pub rate: u32,
    pub alpha: bool,
    /// 各帧：彩色、透明度两段的位置和长度。
    frames: Vec<(usize, usize, usize)>,
}

fn default_quality() -> u8 {
    95
}

/// 导出目录里的 `frames.toml`：帧率、画布尺寸、透明通道与各帧顺序（支持增删改排与替换帧）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MovieManifest {
    pub width: u32,
    pub height: u32,
    pub rate: u32,
    pub alpha: bool,
    #[serde(default = "default_quality")]
    pub quality: u8,
    #[serde(default)]
    pub unk1: u32,
    #[serde(default)]
    pub unk2: u32,
    #[serde(default, rename = "frame")]
    pub frames: Vec<MovieFrame>,
}

/// 清单里的一帧。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MovieFrame {
    pub png: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<usize>,
}

fn xor_mask(b: &[u8]) -> Vec<u8> {
    b.iter().enumerate().map(|(i, v)| v ^ ((i & 15) as u8 + 0x10)).collect()
}

impl Movie {
    pub fn parse(b: &[u8]) -> Result<Self> {
        ensure!(b.starts_with(MAGIC), "{}", tr!("不是 YSMV 影片", "not a YSMV movie"));
        let at = |n: usize| u32_at(b, n).context(tr!("YSMV 头不完整", "truncated YSMV header"));
        let unk1 = at(4)?;
        let count = at(8)? as usize;
        ensure!(
            count.checked_mul(12).and_then(|n| n.checked_add(32)).is_some_and(|n| n <= b.len()),
            "{}",
            tr!("YSMV 的帧表不完整", "truncated YSMV frame table")
        );
        let (alpha, width, height, rate, unk2) = (at(12)? == 1, at(16)?, at(20)?, at(24)?, at(28)?);
        ensure!(rate > 0, "{}", tr!("YSMV 没写帧率", "YSMV has no frame rate"));
        let table = |k: usize, i: usize| at(32 + (k * count + i) * 4).map(|v| v as usize);
        let frames = (0..count).map(|i| Ok((table(0, i)?, table(1, i)?, table(2, i)?))).collect::<Result<_>>()?;
        Ok(Self { unk1, unk2, width, height, rate, alpha, frames })
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// 一帧尚未解异或的原始两段切片（未改动的帧直接复用，避免二次有损压缩）。
    pub fn raw_frame<'a>(&self, b: &'a [u8], i: usize) -> Result<(&'a [u8], Option<&'a [u8]>)> {
        let &(at, color, alpha) = self.frames.get(i).context(tr!("帧序号越界", "frame index out of range"))?;
        let cut =
            |from: usize, n: usize| from.checked_add(n).and_then(|end| b.get(from..end)).context(tr!("YSMV 的帧超出了文件", "a YSMV frame runs past the file"));
        let c = cut(at, color)?;
        let a = if self.alpha && alpha > 0 {
            let start = at.checked_add(color).context(tr!("YSMV 的帧超出了文件", "a YSMV frame runs past the file"))?;
            Some(cut(start, alpha)?)
        } else {
            None
        };
        Ok((c, a))
    }

    /// 一帧的两个 JPEG（解开异或）。
    pub fn jpegs(&self, b: &[u8], i: usize) -> Result<(Vec<u8>, Option<Vec<u8>>)> {
        let (c, a) = self.raw_frame(b, i)?;
        Ok((xor_mask(c), a.map(xor_mask)))
    }

    /// 一帧的像素。
    pub fn frame(&self, b: &[u8], i: usize) -> Result<Frame> {
        let (c, a) = self.jpegs(b, i)?;
        let jpeg = |d: &[u8]| image::load_from_memory_with_format(d, image::ImageFormat::Jpeg).context("YSMV JPEG");
        let mut img = jpeg(&c)?.to_rgba8();
        if let Some(a) = a {
            let mask = jpeg(&a)?.to_luma8();
            ensure!(mask.dimensions() == img.dimensions(), "{}", tr!("透明度图的大小和彩色图不同", "the alpha picture has another size"));
            img.pixels_mut().zip(mask.pixels()).for_each(|(p, m)| p.0[3] = m.0[0]);
        }
        Ok(Frame { width: img.width(), height: img.height(), channels: 4, pixels: img.into_raw(), delay_ms: 1000 / self.rate })
    }

    /// 预览用的动画（像素太多时只有前面一段；多帧并行解码并支持取消）。
    pub fn preview(&self, b: &[u8], task: &vnab_core::Task) -> Result<(Vec<Frame>, Animation)> {
        let size = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|n| n.checked_mul(4))
            .context(tr!("YSMV 画面尺寸溢出", "YSMV frame size overflows"))?
            .max(1);
        let n = self.len().min((PREVIEW_PIXELS / size).max(1));
        let stop = AtomicBool::new(false);
        let decoded: Vec<Result<Option<Frame>>> = (0..n)
            .into_par_iter()
            .map(|i| {
                task.check()?;
                if stop.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                match self.frame(b, i) {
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
        Ok((frames, Animation { audio: None, steps, ticks_per_second: f64::from(self.rate), looping: true, loop_from: 0 }))
    }

    /// 生成 YSMV（`.ymv`）的结构化检视报告（alpha 原值、`unk1`/`unk2`、预览截断说明、各帧彩色/透明 JPEG 大小统计与尾部字节）。
    #[must_use]
    pub fn inspect(&self, b: &[u8], shown_frames: usize) -> InspectReport {
        let mut rep = InspectReport::default();
        let mut hdr = MetaSection::new("engine", tr!("YSMV 影片头", "YSMV Movie Header"));
        let alpha_raw = u32_at(b, 12).unwrap_or(u32::from(self.alpha));
        hdr.push(tr!("画面尺寸", "Dimensions"), format!("{}×{}", self.width, self.height));
        hdr.push(tr!("帧数", "Frame count"), self.frames.len().to_string());
        hdr.push(tr!("帧率", "Frame rate"), format!("{} fps", self.rate));
        if self.rate > 0 {
            let secs = self.frames.len() as f64 / f64::from(self.rate);
            hdr.push(tr!("时长", "Duration"), format!("{secs:.3} s"));
        }
        if alpha_raw > 1 {
            let msg = trf!(
                "alpha 字段原始值为 {alpha_raw} (0x{alpha_raw:08X})，非 0/1（解码器按非 1 处理为无透明通道）",
                "Raw alpha field is {alpha_raw} (0x{alpha_raw:08X}), neither 0 nor 1 (treated as no alpha)"
            );
            hdr.push_warn(tr!("透明通道 (alpha)", "Alpha channel"), format!("{} (raw=0x{alpha_raw:08X})", self.alpha), Some(msg.clone()));
            rep.warnings.push(msg);
        } else {
            hdr.push(
                tr!("透明通道 (alpha)", "Alpha channel"),
                if self.alpha { tr!("有（灰度 JPEG 掩码，raw=1）", "Yes (grayscale JPEG mask, raw=1)") } else { tr!("无（raw=0）", "No (raw=0)") },
            );
        }
        hdr.push("unk1 (0x04)", format!("0x{:08X} ({})", self.unk1, self.unk1));
        hdr.push("unk2 (0x1C)", format!("0x{:08X} ({})", self.unk2, self.unk2));
        if shown_frames < self.frames.len() {
            let msg = trf!(
                "预览仅解码前 {shown_frames} / {} 帧（受 512 MiB 预览像素预算限制）；导出可得全部帧",
                "Preview capped at first {shown_frames} of {} frames (512 MiB preview budget); export for all frames",
                self.frames.len()
            );
            hdr.push_warn(tr!("预览截断", "Preview truncation"), &msg, None);
            rep.warnings.push(msg);
        }
        rep.color_summary = Some(if self.alpha { "RGBA/8 (JPEG RGB + JPEG L8 alpha)" } else { "RGB/8 (JPEG)" }.to_owned());
        rep.push_section(hdr);

        let mut unk = MetaSection::new("unknown", tr!("未解析 / 保留字节", "Unparsed / Reserved Bytes"));
        if self.unk1 != 0 {
            let msg = trf!("YSMV 头部 unk1=0x{:08X} ({}) 非零", "YSMV header unk1=0x{:08X} ({}) is non-zero", self.unk1, self.unk1);
            unk.push_warn("unk1 (0x04)", format!("0x{:08X} ({})", self.unk1, self.unk1), Some(msg.clone()));
            rep.warnings.push(msg);
        }
        if self.unk2 != 0 {
            let msg = trf!("YSMV 头部 unk2=0x{:08X} ({}) 非零", "YSMV header unk2=0x{:08X} ({}) is non-zero", self.unk2, self.unk2);
            unk.push_warn("unk2 (0x1C)", format!("0x{:08X} ({})", self.unk2, self.unk2), Some(msg.clone()));
            rep.warnings.push(msg);
        }

        if !self.frames.is_empty() {
            let mut fsec = MetaSection::new("frames", tr!("帧 JPEG 大小汇总", "Frame JPEG Size Summary"));
            let mut color_sum = 0u64;
            let mut color_min = usize::MAX;
            let mut color_max = 0usize;
            let mut alpha_sum = 0u64;
            let mut alpha_min = usize::MAX;
            let mut alpha_max = 0usize;
            let mut alpha_present = 0usize;
            let mut max_end = 32 + self.frames.len() * 12;
            for &(off, clen, alen) in &self.frames {
                color_sum += clen as u64;
                color_min = color_min.min(clen);
                color_max = color_max.max(clen);
                let used_a = if self.alpha { alen } else { 0 };
                if alen > 0 {
                    alpha_present += 1;
                    alpha_sum += alen as u64;
                    alpha_min = alpha_min.min(alen);
                    alpha_max = alpha_max.max(alen);
                }
                max_end = max_end.max(off.saturating_add(clen).saturating_add(used_a));
            }
            let n = self.frames.len() as u64;
            fsec.push(
                tr!("彩色 JPEG 总计 / 最小 / 均值 / 最大", "Color JPEG total / min / avg / max"),
                format!("{color_sum} B / {color_min} B / {} B / {color_max} B", color_sum / n.max(1)),
            );
            if alpha_present > 0 {
                fsec.push(
                    tr!("透明 JPEG 总计 / 最小 / 均值 / 最大", "Alpha JPEG total / min / avg / max"),
                    format!(
                        "{alpha_sum} B / {alpha_min} B / {} B / {alpha_max} B ({alpha_present}/{} 帧)",
                        alpha_sum / alpha_present as u64,
                        self.frames.len()
                    ),
                );
            }
            let list_cap = if self.frames.len() <= 64 { self.frames.len() } else { 16 };
            for (i, &(off, clen, alen)) in self.frames.iter().take(list_cap).enumerate() {
                fsec.push(trf!("帧 #{i}", "Frame #{i}"), format!("offset=0x{off:X}, color={clen} B, alpha={alen} B"));
            }
            if self.frames.len() > list_cap {
                fsec.push(
                    tr!("其余帧", "Remaining frames"),
                    trf!("共 {} 帧（已展示前 {list_cap} 帧）", "{} frames total (showing first {list_cap})", self.frames.len()),
                );
            }
            rep.push_section(fsec);

            if max_end < b.len() {
                let tail = &b[max_end..];
                let hex = hex_preview(tail, 32);
                if tail.iter().any(|&x| x != 0) {
                    let msg = trf!("YSMV 末帧后存在 {} B 非零尾部字节", "{} B non-zero trailing bytes after YSMV frames", tail.len());
                    unk.push_warn(tr!("尾部字节", "Trailing bytes"), hex, Some(msg.clone()));
                    rep.warnings.push(msg);
                } else {
                    unk.push(tr!("尾部字节", "Trailing bytes"), trf!("{} B 全零", "{} B all zeros", tail.len()));
                }
            }
        }
        rep.push_section(unk);
        rep
    }
}

/// 把一帧 RGBA8 像素编码成已异或掩码的彩色 JPEG（以及可选灰度透明通道 JPEG）。
fn encode_masked_frame(img: &Image, alpha: bool, quality: u8) -> Result<(Vec<u8>, Option<Vec<u8>>)> {
    let q = quality.clamp(1, 100);
    let n = (img.width as usize).checked_mul(img.height as usize).context(tr!("YSMV 画面尺寸溢出", "YSMV frame size overflows"))?;
    ensure!(n.checked_mul(4) == Some(img.rgba.len()), "{}", tr!("像素数据和尺寸不匹配", "pixel data does not match the size"));
    let mut rgb = Vec::with_capacity(n * 3);
    let mut gray = if alpha { Vec::with_capacity(n) } else { Vec::new() };
    for px in img.rgba.as_chunks::<4>().0 {
        rgb.extend_from_slice(&px[..3]);
        if alpha {
            gray.push(px[3]);
        }
    }
    let rgb_img = image::RgbImage::from_raw(img.width, img.height, rgb).context(tr!("像素数据和尺寸不匹配", "pixel data does not match the size"))?;
    let mut c_buf = Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut c_buf, q).encode_image(&rgb_img).context("YSMV JPEG")?;
    let color = xor_mask(&c_buf.into_inner());
    let mask = if alpha {
        let g_img = image::GrayImage::from_raw(img.width, img.height, gray).context(tr!("像素数据和尺寸不匹配", "pixel data does not match the size"))?;
        let mut a_buf = Cursor::new(Vec::new());
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut a_buf, q).encode_image(&g_img).context("YSMV alpha JPEG")?;
        Some(xor_mask(&a_buf.into_inner()))
    } else {
        None
    };
    Ok((color, mask))
}

/// 用已异或掩码的帧载荷组装成 `.ymv` 字节流。
pub fn encode_ymv_raw(width: u32, height: u32, rate: u32, alpha: bool, unk1: u32, unk2: u32, payloads: &[(Vec<u8>, Option<Vec<u8>>)]) -> Result<Vec<u8>> {
    ensure!(rate > 0, "{}", tr!("YSMV 帧率必须大于 0", "YSMV frame rate must be positive"));
    ensure!(width > 0 && height > 0, "{}", tr!("YSMV 画面宽高必须大于 0", "YSMV dimensions must be positive"));
    let count = u32::try_from(payloads.len()).context(tr!("YSMV 帧数过多", "too many YSMV frames"))?;
    let table_bytes = payloads.len().checked_mul(12).and_then(|n| n.checked_add(32)).context(tr!("YSMV 帧表过大", "YSMV frame table overflows"))?;
    let mut at = table_bytes;
    let mut offsets = Vec::with_capacity(payloads.len() * 4);
    let mut color_lens = Vec::with_capacity(payloads.len() * 4);
    let mut alpha_lens = Vec::with_capacity(payloads.len() * 4);
    for (c, a) in payloads {
        let a_len = if alpha { a.as_ref().map_or(0, Vec::len) } else { 0 };
        offsets.extend(u32::try_from(at).context(tr!("YSMV 文件过大", "YSMV file exceeds 4 GB"))?.to_le_bytes());
        color_lens.extend(u32::try_from(c.len()).context(tr!("YSMV 单帧过大", "YSMV frame exceeds 4 GB"))?.to_le_bytes());
        alpha_lens.extend(u32::try_from(a_len).context(tr!("YSMV 单帧过大", "YSMV frame exceeds 4 GB"))?.to_le_bytes());
        at = at.checked_add(c.len()).and_then(|x| x.checked_add(a_len)).context(tr!("YSMV 文件过大", "YSMV file exceeds 4 GB"))?;
    }
    let mut out = Vec::with_capacity(at);
    out.extend_from_slice(MAGIC);
    for v in [unk1, count, u32::from(alpha), width, height, rate, unk2] {
        out.extend(v.to_le_bytes());
    }
    out.extend(offsets);
    out.extend(color_lens);
    out.extend(alpha_lens);
    for (c, a) in payloads {
        out.extend(c);
        if alpha && let Some(a) = a {
            out.extend(a);
        }
    }
    Ok(out)
}

/// 从一批 RGBA8 帧直接编码为 `.ymv` 字节流。
#[cfg(test)]
pub fn encode_ymv(frames: &[Image], rate: u32, alpha: bool, quality: u8) -> Result<Vec<u8>> {
    let first = frames.first().context(tr!("YSMV 至少需要一帧", "YSMV requires at least one frame"))?;
    let (w, h) = (first.width, first.height);
    let mut payloads = Vec::with_capacity(frames.len());
    for img in frames {
        ensure!((img.width, img.height) == (w, h), "{}", trf!("YSMV 所有帧的尺寸必须一致（应当是 {w}×{h}）", "all YSMV frames must share size {w}×{h}"));
        payloads.push(encode_masked_frame(img, alpha, quality)?);
    }
    encode_ymv_raw(w, h, rate, alpha, 0, 0, &payloads)
}

/// 把 `.ymv` 导出成帧目录：`frames.toml` + `<stem>_0000.png`…。
pub fn export_dir(orig: &[u8], dir: &Path, stem: &str) -> Result<usize> {
    let m = Movie::parse(orig)?;
    let prefix = if stem.is_empty() { "frame" } else { stem };
    let mut entries = Vec::with_capacity(m.len());
    for i in 0..m.len() {
        let f = m.frame(orig, i)?;
        let img = Image { width: f.width, height: f.height, rgba: f.pixels };
        let file = format!("{prefix}_{i:04}.png");
        fsx::write(&dir.join(&file), &images::to_png(&img)?)?;
        entries.push(MovieFrame { png: file, source: Some(i) });
    }
    let manifest = MovieManifest {
        width: m.width,
        height: m.height,
        rate: m.rate,
        alpha: m.alpha,
        quality: default_quality(),
        unk1: m.unk1,
        unk2: m.unk2,
        frames: entries,
    };
    let text = format!(
        "# {}\n{}",
        tr!(
            "YSMV 影片帧清单：可增删改排 [[frame]]、修改 rate / alpha / quality 或替换 PNG；未改动且保留 source 的帧直接复用原 JPEG 数据",
            "YSMV movie manifest: add, remove, reorder [[frame]], edit rate / alpha / quality, or replace PNGs; unchanged frames keeping source reuse original JPEG bytes"
        ),
        toml::to_string_pretty(&manifest)?
    );
    fsx::write(&dir.join(MANIFEST), text.as_bytes())?;
    Ok(m.len())
}

/// 收集目录里的文件（拒绝子目录，不漏杂文件）。
fn dir_files(dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).with_context(|| trf!("无法读取 {}", "cannot read {}", dir.display()))? {
        let e = e.with_context(|| dir.display().to_string())?;
        let ft = e.file_type().with_context(|| e.path().display().to_string())?;
        ensure!(ft.is_file(), "{}", trf!("{} 里不应有子目录 {}", "{} must not contain subfolder {}", dir.display(), e.path().display()));
        out.push((e.file_name().to_string_lossy().into_owned(), e.path()));
    }
    out.sort_by_key(|a| a.0.to_lowercase());
    Ok(out)
}

/// 从帧目录（`frames.toml` + PNG）重建 `.ymv`；返回 `(字节, 与原文件一致)`。
pub fn rebuild_from_dir(orig: Option<&[u8]>, dir: &Path) -> Result<(Vec<u8>, bool)> {
    let parsed_orig = orig.map(Movie::parse).transpose()?;
    let files = dir_files(dir)?;
    ensure!(!files.is_empty(), "{}", trf!("{} 是空目录", "{} is empty", dir.display()));
    let manifest_path = dir.join(MANIFEST);
    ensure!(
        manifest_path.is_file(),
        "{}",
        trf!("{} 缺少 {MANIFEST}，请先导出帧目录再重建", "{} is missing {MANIFEST}; export the frame folder before rebuilding", dir.display())
    );
    let mut used: HashSet<String> = HashSet::new();
    used.insert(MANIFEST.to_owned());
    let text = fsx::read_text(&manifest_path)?;
    let manifest = toml::from_str::<MovieManifest>(&text).with_context(|| manifest_path.display().to_string())?;
    ensure!(!manifest.frames.is_empty(), "{}", tr!("frames.toml 至少需要一帧", "frames.toml must list at least one frame"));
    ensure!(manifest.rate > 0, "{}", tr!("YSMV 帧率必须大于 0", "YSMV frame rate must be positive"));

    let mut loaded: Vec<(Option<usize>, Image)> = Vec::with_capacity(manifest.frames.len());
    for entry in &manifest.frames {
        let rel = entry.png.replace('/', "\\");
        ensure!(!rel.contains('\\'), "{}", trf!("帧文件名 {} 不能包含路径分隔符", "frame file name {} must not contain path separators", entry.png));
        vnab_core::fsx::check_path_part(&rel).with_context(|| entry.png.clone())?;
        let p = dir.join(&rel);
        let raw = fsx::read(&p)?;
        ensure!(images::detect(&raw) == Some(images::Format::Png), "{}", trf!("{} 不是 PNG 文件", "{} is not a PNG file", p.display()));
        let img = images::decode(&raw).with_context(|| p.display().to_string())?;
        used.insert(rel.to_lowercase());
        loaded.push((entry.source, img));
    }
    let stray: Vec<String> = files.into_iter().filter(|(n, _)| !used.contains(&n.to_lowercase())).map(|(n, _)| n).collect();
    if !stray.is_empty() {
        bail!("{}", trf!("{} 里有多余的文件：{}", "{} contains unexpected files: {}", dir.display(), stray.join(", ")));
    }
    let (w, h) = match loaded.first() {
        Some((_, first)) => (first.width, first.height),
        None => bail!("{}", tr!("frames.toml 至少需要一帧", "frames.toml must list at least one frame")),
    };
    for (_, img) in &loaded {
        ensure!((img.width, img.height) == (w, h), "{}", trf!("YSMV 所有帧的尺寸必须一致（应当是 {w}×{h}）", "all YSMV frames must share size {w}×{h}"));
    }

    let mut payloads: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::with_capacity(loaded.len());
    let mut all_reused_in_order = parsed_orig.as_ref().is_some_and(|m| {
        m.len() == loaded.len()
            && m.width == w
            && m.height == h
            && m.rate == manifest.rate
            && m.alpha == manifest.alpha
            && m.unk1 == manifest.unk1
            && m.unk2 == manifest.unk2
    });
    for (pos, (src, img)) in loaded.iter().enumerate() {
        let reused = if let (Some(ob), Some(m), Some(idx)) = (orig, &parsed_orig, *src)
            && m.alpha == manifest.alpha
            && idx < m.len()
        {
            let orig_frame = m.frame(ob, idx)?;
            if orig_frame.width == img.width && orig_frame.height == img.height && orig_frame.pixels == img.rgba {
                let (c, a) = m.raw_frame(ob, idx)?;
                Some((c.to_vec(), a.map(<[u8]>::to_vec)))
            } else {
                None
            }
        } else {
            None
        };
        match reused {
            Some(pair) => {
                if *src != Some(pos) {
                    all_reused_in_order = false;
                }
                payloads.push(pair);
            }
            None => {
                all_reused_in_order = false;
                payloads.push(encode_masked_frame(img, manifest.alpha, manifest.quality)?);
            }
        }
    }
    if all_reused_in_order && let Some(ob) = orig {
        return Ok((ob.to_vec(), true));
    }
    let out = encode_ymv_raw(w, h, manifest.rate, manifest.alpha, manifest.unk1, manifest.unk2, &payloads)?;
    let same = orig.is_some_and(|ob| ob == out.as_slice());
    Ok((out, same))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// 造一个两帧的影片。
    pub fn sample() -> Vec<u8> {
        let jpeg = |v: u8, gray: bool| {
            let mut o = std::io::Cursor::new(Vec::new());
            if gray {
                image::GrayImage::from_pixel(8, 8, image::Luma([v])).write_to(&mut o, image::ImageFormat::Jpeg).unwrap();
            } else {
                image::RgbImage::from_pixel(8, 8, image::Rgb([v, v, v])).write_to(&mut o, image::ImageFormat::Jpeg).unwrap();
            }
            xor_mask(&o.into_inner())
        };
        let frames = [(jpeg(200, false), jpeg(128, true)), (jpeg(20, false), jpeg(0, true))];
        let mut b = MAGIC.to_vec();
        for v in [0u32, 2, 1, 8, 8, 30, 0] {
            b.extend(v.to_le_bytes());
        }
        let mut at = 32 + 24;
        let mut tables = [Vec::new(), Vec::new(), Vec::new()];
        for (c, a) in &frames {
            for (t, v) in tables.iter_mut().zip([at, c.len(), a.len()]) {
                t.extend((v as u32).to_le_bytes());
            }
            at += c.len() + a.len();
        }
        b.extend(tables.concat());
        for (c, a) in frames {
            b.extend(c);
            b.extend(a);
        }
        b
    }

    #[test]
    fn frames_decode() {
        let b = sample();
        let m = Movie::parse(&b).unwrap();
        assert_eq!((m.len(), m.width, m.rate, m.alpha), (2, 8, 30, true));
        let f = m.frame(&b, 0).unwrap();
        assert!(f.pixels[0].abs_diff(200) < 4 && f.pixels[3].abs_diff(128) < 4);
        let (frames, anim) = m.preview(&b, &vnab_core::Task::silent()).unwrap();
        assert_eq!((frames.len(), anim.steps.len()), (2, 2));
        assert!(Movie::parse(&b[..40]).is_err() && m.frame(&b[..100], 1).is_err());
        // 画面尺寸乘法溢出：报错不 panic。
        let overflow = Movie { unk1: 0, unk2: 0, width: u32::MAX, height: u32::MAX, rate: 30, alpha: false, frames: Vec::new() };
        assert!(overflow.preview(&b, &vnab_core::Task::silent()).is_err());
        // inspect 报告：unk1/unk2 非零、预览截断、JPEG 大小汇总与 alpha 原值异常告警。
        let mut b2 = b.clone();
        b2[4..8].copy_from_slice(&9u32.to_le_bytes()); // unk1
        b2[12..16].copy_from_slice(&2u32.to_le_bytes()); // alpha 原值 = 2
        b2[28..32].copy_from_slice(&7u32.to_le_bytes()); // unk2
        let m2 = Movie::parse(&b2).unwrap();
        let rep = m2.inspect(&b2, 1);
        assert!(rep.warnings.len() >= 4, "{:?}", rep.warnings);
        assert!(rep.sections.iter().any(|s| s.id == "frames"));
    }

    #[test]
    fn ymv_export_edit_and_rebuild_roundtrip() {
        let t = crate::samples::TempDir::new("ymv-roundtrip");
        let orig = sample();
        let dir = t.0.join("op");
        assert_eq!(export_dir(&orig, &dir, "op").unwrap(), 2);
        assert!(dir.join(MANIFEST).is_file());
        // 原样重建：完全逐字节复用原文件。
        let (rebuilt, same) = rebuild_from_dir(Some(&orig), &dir).unwrap();
        assert!(same && rebuilt == orig);
        // 改帧率、删一帧、新增一帧、调换顺序，且未改动帧复用原 JPEG 字节。
        let added = Image { width: 8, height: 8, rgba: [40u8, 120, 210, 200].repeat(64) };
        fsx::write(&dir.join("extra.png"), &images::to_png(&added).unwrap()).unwrap();
        let mut mf: MovieManifest = toml::from_str(&fsx::read_text(&dir.join(MANIFEST)).unwrap()).unwrap();
        mf.rate = 60;
        mf.frames = vec![mf.frames[1].clone(), MovieFrame { png: "extra.png".into(), source: None }];
        std::fs::remove_file(dir.join("op_0000.png")).unwrap();
        fsx::write(&dir.join(MANIFEST), toml::to_string_pretty(&mf).unwrap().as_bytes()).unwrap();
        let (edited, same) = rebuild_from_dir(Some(&orig), &dir).unwrap();
        assert!(!same);
        let pm = Movie::parse(&edited).unwrap();
        assert_eq!((pm.len(), pm.width, pm.height, pm.rate, pm.alpha), (2, 8, 8, 60, true));
        // 第 0 帧应逐字节复用原第 1 帧的原始 JPEG 切片。
        let orig_m = Movie::parse(&orig).unwrap();
        assert_eq!(pm.raw_frame(&edited, 0).unwrap(), orig_m.raw_frame(&orig, 1).unwrap());
        let f1 = pm.frame(&edited, 1).unwrap();
        assert!(f1.pixels[0].abs_diff(40) < 8 && f1.pixels[2].abs_diff(210) < 8 && f1.pixels[3].abs_diff(200) < 8);
        // 直接从帧数组编码（无透明通道）也成立。
        let plain = encode_ymv(&[added], 24, false, 90).unwrap();
        let pm2 = Movie::parse(&plain).unwrap();
        assert_eq!((pm2.len(), pm2.rate, pm2.alpha), (1, 24, false));
        // 多余文件报错。
        fsx::write(&dir.join("stray.png"), b"x").unwrap();
        assert!(rebuild_from_dir(Some(&orig), &dir).is_err());
        // 缺少 frames.toml 报错。
        std::fs::remove_file(dir.join("stray.png")).unwrap();
        std::fs::remove_file(dir.join(MANIFEST)).unwrap();
        assert!(rebuild_from_dir(Some(&orig), &dir).is_err());
    }
}
