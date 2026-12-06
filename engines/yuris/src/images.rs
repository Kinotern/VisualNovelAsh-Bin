//! 图片：YCG（引擎自己的），以及引擎直接读的 PNG / JPG / BMP / GIF / WebP。种类只看内容，不看扩展名。
//!
//! YCG（555 版 exe 0x4251A0）：
//!
//! ```text
//! 'YCG\0'  u32 宽  u32 高  u32 位深(32)  u32 方法  …  @32 原长1  @36 存长1  …  @48 原长2  @52 存长2  @56 数据
//! 方法：0 原样、1 zlib、2 Snappy、3 WebP。像素 BGRA，上下两段分开存（两个线程各解一段）。
//! ```

use std::io::{Cursor, Read, Write};

use anyhow::{Context, Result, bail, ensure};
use image::ImageFormat;
use vnab_core::inspect::{InspectReport, MetaSection, hex_preview};

use crate::io::u32_at;

/// RGBA8 图片。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// 图片的格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Ycg,
    Png,
    Jpeg,
    Bmp,
    Gif,
    Webp,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Format::Ycg => "YCG",
            Format::Png => "PNG",
            Format::Jpeg => "JPEG",
            Format::Bmp => "BMP",
            Format::Gif => "GIF",
            Format::Webp => "WebP",
        }
    }

    fn library(self) -> Option<ImageFormat> {
        Some(match self {
            Format::Ycg => return None,
            Format::Png => ImageFormat::Png,
            Format::Jpeg => ImageFormat::Jpeg,
            Format::Bmp => ImageFormat::Bmp,
            Format::Gif => ImageFormat::Gif,
            Format::Webp => ImageFormat::WebP,
        })
    }
}

/// 按开头的签名认格式。
pub fn detect(b: &[u8]) -> Option<Format> {
    Some(if b.starts_with(b"YCG\0") {
        Format::Ycg
    } else if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Format::Png
    } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Format::Jpeg
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Format::Gif
    } else if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        Format::Webp
    } else if b.starts_with(b"BM") && b.get(6..10) == Some(&[0; 4]) && u32_at(b, 14).is_some_and(|n| matches!(n, 12 | 40 | 52 | 56 | 108 | 124)) {
        Format::Bmp
    } else {
        return None;
    })
}

/// 尺寸（不解像素）。
pub fn size(b: &[u8]) -> Option<(u32, u32)> {
    let f = detect(b)?;
    match f.library() {
        None => Some((u32_at(b, 4)?, u32_at(b, 8)?)),
        Some(f) => image::ImageReader::with_format(Cursor::new(b), f).into_dimensions().ok(),
    }
}

/// 解码。
pub fn decode(b: &[u8]) -> Result<Image> {
    let f = detect(b).context(tr!("不是支持的图片格式", "not a known image"))?;
    match f.library() {
        None => decode_ycg(b),
        Some(lib) => {
            let i = image::load_from_memory_with_format(b, lib).with_context(|| trf!("{} 解不开", "cannot decode {}", f.name()))?.to_rgba8();
            Ok(Image { width: i.width(), height: i.height(), rgba: i.into_raw() })
        }
    }
}

/// 一段像素解出来。
fn strip(b: &[u8], method: u32, raw: usize) -> Result<Vec<u8>> {
    let out = match method {
        0 => b.to_vec(),
        1 => {
            let mut out = Vec::with_capacity(raw);
            flate2::read::ZlibDecoder::new(b).take(raw as u64 + 1).read_to_end(&mut out).context("YCG zlib")?;
            out
        }
        2 => {
            ensure!(snap::raw::decompress_len(b).ok() == Some(raw), "YCG Snappy");
            snap::raw::Decoder::new().decompress_vec(b).context("YCG Snappy")?
        }
        // WebP：解出来已经是 RGBA，decode_ycg 不再交换通道。
        3 => image::load_from_memory_with_format(b, ImageFormat::WebP).context("YCG WebP")?.to_rgba8().into_raw(),
        m => bail!("{}", trf!("未知的 YCG 方法 {m}", "unknown YCG method {m}")),
    };
    ensure!(
        out.len() == raw,
        "{}",
        if vnab_core::i18n::zh() {
            format!("YCG 解出 {} 字节，应当是 {raw}", out.len())
        } else {
            format!("YCG decoded to {}, expected {raw}", vnab_core::log::items(out.len(), "", "bytes"))
        }
    );
    Ok(out)
}

struct Ycg {
    width: u32,
    height: u32,
    method: u32,
    /// 上半段的原长。
    split: usize,
}

fn ycg_head(b: &[u8]) -> Result<Ycg> {
    let at = |n| u32_at(b, n).context(tr!("YCG 头不完整", "truncated YCG header"));
    let (width, height) = (at(4)?, at(8)?);
    // 引擎的上限（0x4251A0）。
    ensure!(width <= 0x2000 && height <= 0x2000, "{}", trf!("YCG 太大：{width}×{height}", "YCG too large: {width}×{height}"));
    ensure!(at(12)? == 32, "{}", trf!("不支持 {} 位的 YCG", "unsupported YCG depth {}", at(12)?));
    Ok(Ycg { width, height, method: at(16)?, split: at(32)? as usize })
}

/// YCG 的像素怎么存的（头里的方法，0x4251A0）：原样是空，其余是算法名。不是 YCG、方法不认识的是 None。
pub fn ycg_method(b: &[u8]) -> Option<&'static str> {
    if detect(b) != Some(Format::Ycg) {
        return None;
    }
    match ycg_head(b).ok()?.method {
        0 => Some(""),
        1 => Some("zlib"),
        2 => Some("Snappy"),
        3 => Some("WebP"),
        _ => None,
    }
}

/// 生成 YU-RIS 图像（YCG 或标准 PNG/JPG/BMP/GIF/WebP）的结构化检视报告。
#[must_use]
pub fn inspect(name: &str, b: &[u8]) -> Option<InspectReport> {
    match detect(b)? {
        Format::Ycg => {
            if b.len() < 56 {
                return None;
            }
            let width = u32_at(b, 4)?;
            let height = u32_at(b, 8)?;
            let bpp = u32_at(b, 12)?;
            let method = u32_at(b, 16)?;
            let raw1 = u32_at(b, 32)? as usize;
            let packed1 = u32_at(b, 36)? as usize;
            let raw2 = u32_at(b, 48)? as usize;
            let packed2 = u32_at(b, 52)? as usize;

            let mut rep = InspectReport::default();
            let mut hdr = MetaSection::new("engine", tr!("YCG 图像头", "YCG Image Header"));
            hdr.push(tr!("尺寸", "Dimensions"), format!("{width}×{height}"));
            hdr.push(tr!("位深", "Bit depth"), format!("{bpp} bpp"));
            let method_desc = match method {
                0 => tr!("0（未压缩）", "0 (Uncompressed)").to_owned(),
                1 => "1 (zlib)".to_owned(),
                2 => "2 (Snappy)".to_owned(),
                3 => "3 (WebP)".to_owned(),
                other => trf!("{other}（未知）", "{other} (unknown)"),
            };
            hdr.push(tr!("压缩方法", "Method"), method_desc);
            hdr.push(tr!("上半段（条带 1）", "Upper strip (strip 1)"), format!("raw={raw1} B, packed={packed1} B"));
            hdr.push(tr!("下半段（条带 2）", "Lower strip (strip 2)"), format!("raw={raw2} B, packed={packed2} B"));
            rep.color_summary = Some(if method == 3 { "RGBA/8 (WebP strips)" } else { "BGRA/8" }.to_owned());
            rep.push_section(hdr);

            let mut unk = MetaSection::new("unknown", tr!("未解析 / 保留字节", "Unparsed / Reserved Bytes"));
            for (label, s, e) in [("0x14..0x20 (20..32)", 20usize, 32usize), ("0x28..0x30 (40..48)", 40usize, 48usize)] {
                if let Some(slice) = b.get(s..e)
                    && slice.iter().any(|&x| x != 0)
                {
                    let hex = hex_preview(slice, 16);
                    let msg = trf!("YCG 头部 {} 存在非零未解析字节（{} B）", "Non-zero unparsed bytes at YCG header {} ({} B)", label, slice.len());
                    unk.push_warn(label, hex, Some(msg.clone()));
                    rep.warnings.push(msg);
                }
            }
            let total_px = (width as usize).saturating_mul(height as usize).saturating_mul(4);
            let used = if method == 0 { 56usize.saturating_add(total_px) } else { 56usize.saturating_add(packed1).saturating_add(packed2) };
            if used < b.len() {
                let tail = &b[used..];
                let hex = hex_preview(tail, 32);
                if tail.iter().any(|&x| x != 0) {
                    let msg = trf!("YCG 像素条带后存在 {} B 非零尾部字节", "{} B non-zero trailing bytes after YCG strips", tail.len());
                    unk.push_warn(tr!("尾部字节", "Trailing bytes"), hex, Some(msg.clone()));
                    rep.warnings.push(msg);
                } else {
                    unk.push(tr!("尾部字节", "Trailing bytes"), trf!("{} B 全零", "{} B all zeros", tail.len()));
                }
            }
            rep.push_section(unk);
            Some(rep)
        }
        _ => vnab_core::media::inspect_media(name, b),
    }
}

fn decode_ycg(b: &[u8]) -> Result<Image> {
    let h = ycg_head(b)?;
    let total = (h.width as usize).checked_mul(h.height as usize).and_then(|n| n.checked_mul(4)).context(tr!("YCG 尺寸溢出", "YCG dimensions overflow"))?;
    let body = b.get(56..).unwrap_or_default();
    let mut px = if h.method == 0 {
        strip(body.get(..total).context(tr!("YCG 数据不够", "YCG data is short"))?, 0, total)?
    } else {
        let n = |at| u32_at(b, at).map(|v| v as usize).context(tr!("YCG 头不完整", "truncated YCG header"));
        let (p1, r2, p2) = (n(36)?, n(48)?, n(52)?);
        ensure!(h.split.checked_add(r2) == Some(total), "{}", tr!("YCG 两段的长度和图的大小不匹配", "YCG strip lengths do not match the picture"));
        let a = body.get(..p1).context(tr!("YCG 数据不够", "YCG data is short"))?;
        let end = p1.checked_add(p2).context(tr!("YCG 数据不够", "YCG data is short"))?;
        let c = body.get(p1..end).context(tr!("YCG 数据不够", "YCG data is short"))?;
        let mut px = strip(a, h.method, h.split)?;
        if r2 > 0 {
            px.extend(strip(c, h.method, r2)?);
        }
        px
    };
    if h.method != 3 {
        px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
    }
    Ok(Image { width: h.width, height: h.height, rgba: px })
}

/// 把一条 RGBA 像素段编码成无损 WebP。
fn encode_webp_strip(width: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    if rgba.is_empty() {
        return Ok(Vec::new());
    }
    let row = (width as usize).checked_mul(4).filter(|&r| r > 0).context(tr!("YCG 尺寸溢出", "YCG dimensions overflow"))?;
    ensure!(rgba.len().is_multiple_of(row), "{}", tr!("YCG 分段不对", "bad YCG split"));
    let height = u32::try_from(rgba.len() / row).context(tr!("YCG 尺寸溢出", "YCG dimensions overflow"))?;
    let img = image::RgbaImage::from_raw(width, height, rgba.to_vec()).context(tr!("像素数据和尺寸不匹配", "pixel data does not match the size"))?;
    let mut o = Cursor::new(Vec::new());
    img.write_to(&mut o, ImageFormat::WebP).context("YCG WebP")?;
    Ok(o.into_inner())
}

/// 编成 YCG：保持原头的压缩方法（0 原样、1 zlib、2 Snappy、3 无损 WebP），更新头里的宽高与两段长度。
fn encode_ycg(i: &Image, old: &[u8]) -> Result<Vec<u8>> {
    let h = ycg_head(old)?;
    ensure!(i.width <= 0x2000 && i.height <= 0x2000, "{}", trf!("YCG 太大：{}×{}", "YCG too large: {}×{}", i.width, i.height));
    let expected = (i.width as usize).checked_mul(i.height as usize).and_then(|n| n.checked_mul(4));
    ensure!(expected == Some(i.rgba.len()), "{}", tr!("像素数据和尺寸不匹配", "pixel data does not match the size"));
    let mut out = old.get(..56).context(tr!("YCG 头不完整", "truncated YCG header"))?.to_vec();
    let mut put = |at: usize, v: usize| -> Result<()> {
        if let Some(d) = out.get_mut(at..at + 4) {
            d.copy_from_slice(&u32::try_from(v)?.to_le_bytes());
        }
        Ok(())
    };
    put(4, i.width as usize)?;
    put(8, i.height as usize)?;
    let row = (i.width as usize).checked_mul(4).context(tr!("YCG 尺寸溢出", "YCG dimensions overflow"))?;
    let mut split = if (i.width, i.height) == (h.width, h.height) { h.split } else { i.height as usize / 2 * row };
    if split == 0 && !i.rgba.is_empty() && row > 0 {
        split = row;
    }
    let method = match h.method {
        0..=2 => h.method,
        3 if row > 0 && split.is_multiple_of(row) => 3,
        _ => 1,
    };
    if method == 3 {
        let (a, c) = i.rgba.split_at_checked(split).context(tr!("YCG 分段不对", "bad YCG split"))?;
        let (wa, wc) = (encode_webp_strip(i.width, a)?, encode_webp_strip(i.width, c)?);
        for (at, v) in [(16, 3), (32, a.len()), (36, wa.len()), (48, c.len()), (52, wc.len())] {
            put(at, v)?;
        }
        out.extend(wa);
        out.extend(wc);
        return Ok(out);
    }
    let mut px = i.rgba.clone();
    px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
    let (a, c) = px.split_at_checked(split).context(tr!("YCG 分段不对", "bad YCG split"))?;
    if method == 0 {
        for (at, v) in [(32, a.len()), (36, a.len()), (48, c.len()), (52, c.len())] {
            put(at, v)?;
        }
        out.extend(px);
        return Ok(out);
    }
    let pack = |b: &[u8]| -> Result<Vec<u8>> {
        if method == 2 {
            if b.is_empty() {
                return Ok(Vec::new());
            }
            return snap::raw::Encoder::new().compress_vec(b).context("YCG Snappy");
        }
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        e.write_all(b)?;
        Ok(e.finish()?)
    };
    let (za, zc) = (pack(a)?, pack(c)?);
    for (at, v) in [(16, method as usize), (32, a.len()), (36, za.len()), (48, c.len()), (52, zc.len())] {
        put(at, v)?;
    }
    out.extend(za);
    out.extend(zc);
    Ok(out)
}

/// 编码为 RGBA8 PNG。
pub fn to_png(i: &Image) -> Result<Vec<u8>> {
    let expected = (i.width as usize).checked_mul(i.height as usize).and_then(|n| n.checked_mul(4));
    ensure!(expected == Some(i.rgba.len()), "{}", tr!("像素数据和尺寸不匹配", "pixel data does not match the size"));
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, i.width, i.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header()?;
    w.write_image_data(&i.rgba)?;
    w.finish()?;
    Ok(out)
}

/// BMP 的位深：`BITMAPCOREHEADER`（DIB 头长 12）在偏移 24，其余 DIB 头在偏移 28。
fn bmp_bpp(b: &[u8]) -> Option<u16> {
    let off = if u32_at(b, 14)? == 12 { 24 } else { 28 };
    Some(u16::from_le_bytes(b.get(off..off + 2)?.try_into().ok()?))
}

/// 8 位索引色 BMP 编码（尽可能保原调色板，新颜色超出时经 `vnab_kit::palette` 重建 256 色表）。
fn encode_bmp8(i: &Image, old: &[u8]) -> Result<Vec<u8>> {
    let mut base_pal = Vec::new();
    if let Some(dib_len) = u32_at(old, 14).filter(|&n| n >= 40) {
        let pal_start = 14 + dib_len as usize;
        let used = u32_at(old, 46).unwrap_or(0) as usize;
        let n_colors = if used == 0 { 256 } else { used.min(256) };
        if let Some(raw) = old.get(pal_start..pal_start + n_colors * 4) {
            base_pal.extend(raw.as_chunks::<4>().0.iter().map(|&[b, g, r, _]| [r, g, b]));
        }
    }
    let (palette, indices) = if !base_pal.is_empty()
        && let Some(idx) = vnab_kit::palette::exact_indices(&i.rgba, &base_pal)
    {
        (base_pal, idx)
    } else {
        let pal = vnab_kit::palette::build_palette(&i.rgba, 256);
        let idx = vnab_kit::palette::map_to_palette(&i.rgba, &pal);
        (pal, idx)
    };
    let stride = (i.width as usize).next_multiple_of(4);
    let img_bytes = stride.checked_mul(i.height as usize).context(tr!("BMP 尺寸溢出", "BMP dimensions overflow"))?;
    let pal_bytes = palette.len() * 4;
    let data_off = 54 + pal_bytes;
    let total = data_off.checked_add(img_bytes).context(tr!("BMP 尺寸溢出", "BMP dimensions overflow"))?;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"BM");
    out.extend(u32::try_from(total)?.to_le_bytes());
    out.extend([0u8; 4]);
    out.extend(u32::try_from(data_off)?.to_le_bytes());
    out.extend(40u32.to_le_bytes());
    out.extend(i32::try_from(i.width)?.to_le_bytes());
    out.extend(i32::try_from(i.height)?.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(8u16.to_le_bytes());
    out.extend(0u32.to_le_bytes());
    out.extend(u32::try_from(img_bytes)?.to_le_bytes());
    out.extend([0u8; 8]);
    out.extend(u32::try_from(palette.len())?.to_le_bytes());
    out.extend(0u32.to_le_bytes());
    for [r, g, b] in palette {
        out.extend([b, g, r, 0]);
    }
    let w = i.width as usize;
    for y in (0..i.height as usize).rev() {
        let row = indices.get(y * w..(y + 1) * w).unwrap_or_default();
        out.extend_from_slice(row);
        out.resize(out.len() + (stride - row.len()), 0);
    }
    Ok(out)
}

/// 改过的图编回原来的格式（`old` 是原成员，定格式和头）。GIF 不写回。
pub fn encode_like(i: &Image, old: &[u8]) -> Result<Vec<u8>> {
    let f = detect(old).context(tr!("原来的成员不是图片", "the original member is not an image"))?;
    match f {
        Format::Ycg => encode_ycg(i, old),
        Format::Png => to_png(i),
        Format::Gif => bail!("{}", tr!("GIF 不支持写回", "GIF cannot be written back")),
        Format::Bmp if bmp_bpp(old) == Some(8) => encode_bmp8(i, old),
        Format::Jpeg | Format::Bmp | Format::Webp => {
            let buf =
                image::RgbaImage::from_raw(i.width, i.height, i.rgba.clone()).context(tr!("像素数据和尺寸不匹配", "pixel data does not match the size"))?;
            let img = image::DynamicImage::ImageRgba8(buf);
            let mut out = Cursor::new(Vec::new());
            match f {
                // 原来没有透明度的 BMP 写成 24 位。
                Format::Bmp if bmp_bpp(old).is_some_and(|bpp| bpp != 32) => {
                    image::DynamicImage::ImageRgb8(img.to_rgb8()).write_to(&mut out, ImageFormat::Bmp)?;
                }
                Format::Bmp => img.write_to(&mut out, ImageFormat::Bmp)?,
                // 无损。
                Format::Webp => img.write_to(&mut out, ImageFormat::WebP)?,
                _ => image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 100).encode_image(&img.to_rgb8())?,
            }
            Ok(out.into_inner())
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn picture() -> Image {
        Image { width: 3, height: 4, rgba: (0..48u8).map(|i| if i % 4 == 3 { 255 - i } else { i * 5 }).collect() }
    }

    /// 造一个 YCG。
    pub fn ycg(i: &Image, method: u32) -> Vec<u8> {
        let mut b = vec![0u8; 56];
        b[..4].copy_from_slice(b"YCG\0");
        for (at, v) in [(4, i.width), (8, i.height), (12, 32), (16, method), (32, i.width * 8)] {
            b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        encode_ycg(i, &b).unwrap()
    }

    #[test]
    fn formats_round_trip() {
        let p = picture();
        // 0 原样、1 zlib、2 Snappy、3 无损 WebP 均保留原方法且支持改尺寸无损往返。
        for m in [0u32, 1, 2, 3] {
            let b = ycg(&p, m);
            assert_eq!(u32_at(&b, 16), Some(m), "method {m}");
            assert_eq!(decode(&b).unwrap(), p, "method {m}");
            assert_eq!((detect(&b), size(&b)), (Some(Format::Ycg), Some((3, 4))));
            assert_eq!(encode_like(&p, &b).unwrap(), b, "method {m}");
            let mut other = p.clone();
            other.width = 2;
            other.rgba.truncate(32);
            let resized = encode_like(&other, &b).unwrap();
            assert_eq!(u32_at(&resized, 16), Some(m), "resized method {m}");
            assert_eq!(decode(&resized).unwrap(), other, "resized method {m}");
            // 1 行高图片也正常编码（上半段覆盖整图，下半段为空）。
            let one_row = Image { width: 3, height: 1, rgba: p.rgba[..12].to_vec() };
            let r1 = encode_like(&one_row, &b).unwrap();
            assert_eq!(u32_at(&r1, 16), Some(m), "1-row method {m}");
            assert_eq!(decode(&r1).unwrap(), one_row, "1-row method {m}");
        }
        let png = to_png(&p).unwrap();
        assert_eq!((decode(&png).unwrap(), size(&png)), (p.clone(), Some((3, 4))));
        let img = image::RgbaImage::from_raw(3, 4, p.rgba.clone()).unwrap();
        for f in [ImageFormat::WebP, ImageFormat::Bmp] {
            let mut o = Cursor::new(Vec::new());
            img.write_to(&mut o, f).unwrap();
            let b = o.into_inner();
            assert_eq!(decode(&b).unwrap(), p, "{f:?}");
            assert_eq!(decode(&encode_like(&p, &b).unwrap()).unwrap(), p, "{f:?}");
        }
        assert!(decode(b"nope").is_err() && detect(b"BMx").is_none());
        assert!(decode(&ycg(&p, 1)[..60]).is_err());
        // 分段超出了像素：报错。
        let mut bad = ycg(&p, 1);
        bad[32..36].copy_from_slice(&1000u32.to_le_bytes());
        assert!(encode_like(&p, &bad).is_err());

        // YCG method 0 改尺寸时同步更新头里 @32/@36/@48/@52 的两段长度。
        let raw0 = ycg(&p, 0);
        let mut smaller = p.clone();
        smaller.width = 2;
        smaller.rgba.truncate(32);
        let resized = encode_like(&smaller, &raw0).unwrap();
        assert_eq!((u32_at(&resized, 32), u32_at(&resized, 36), u32_at(&resized, 48), u32_at(&resized, 52)), (Some(16), Some(16), Some(16), Some(16)));
        assert_eq!(decode(&resized).unwrap(), smaller);
        // 尺寸越界或像素长度不匹配：encode_ycg 报错。
        let oversized = Image { width: 0x2001, height: 1, rgba: vec![0; 0x2001 * 4] };
        assert!(encode_like(&oversized, &raw0).is_err());
        let short_px = Image { width: 3, height: 4, rgba: vec![0; 10] };
        assert!(encode_like(&short_px, &raw0).is_err());
        // BITMAPCOREHEADER（DIB 头长 12）从偏移 24 读取位深，24 位 BMP 仍编回 24 位而非 32 位。
        let mut core_bmp = vec![0u8; 26 + 3 * 4];
        core_bmp[..2].copy_from_slice(b"BM");
        core_bmp[10..14].copy_from_slice(&26u32.to_le_bytes());
        core_bmp[14..18].copy_from_slice(&12u32.to_le_bytes());
        core_bmp[18..20].copy_from_slice(&2u16.to_le_bytes());
        core_bmp[20..22].copy_from_slice(&2u16.to_le_bytes());
        core_bmp[22..24].copy_from_slice(&1u16.to_le_bytes());
        core_bmp[24..26].copy_from_slice(&24u16.to_le_bytes());
        assert_eq!(bmp_bpp(&core_bmp), Some(24));
        let re_bmp = encode_like(&Image { width: 2, height: 2, rgba: vec![255; 16] }, &core_bmp).unwrap();
        assert_eq!(bmp_bpp(&re_bmp), Some(24));
        // 8 位索引色 BMP：原色保留调色板，新颜色自动重建 256 色表。
        let base8 = encode_bmp8(&Image { width: 2, height: 2, rgba: vec![10, 20, 30, 255, 40, 50, 60, 255, 10, 20, 30, 255, 40, 50, 60, 255] }, &[]).unwrap();
        assert_eq!(bmp_bpp(&base8), Some(8));
        let new8 = Image { width: 2, height: 2, rgba: vec![200, 10, 20, 255, 30, 210, 40, 255, 50, 60, 220, 255, 240, 240, 10, 255] };
        let rebuilt8 = encode_like(&new8, &base8).unwrap();
        assert_eq!(bmp_bpp(&rebuilt8), Some(8));
        assert_eq!(decode(&rebuilt8).unwrap(), new8);
        // YCG inspect 报告：bpp、条带大小、20..32 与 40..48 非零未解析字节及尾部字节告警。
        let mut ycg_dirty = ycg(&p, 1);
        ycg_dirty[24] = 0x55;
        ycg_dirty[44] = 0x66;
        ycg_dirty.extend_from_slice(&[0x77, 0x88]);
        let rep = inspect("a.ycg", &ycg_dirty).unwrap();
        assert_eq!(rep.warnings.len(), 3, "{:?}", rep.warnings);
    }
}
