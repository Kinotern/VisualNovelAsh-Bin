//! KiriKiri 2 / Z 预渲染位图字体（`.tft` — `TVP pre-rendered font\x1a`）。
//!
//! 解析文件头、字体名（UTF-16）、字号、粗体/斜体/抗锯齿灰度级标志、字形索引表、度量与 65 级抗锯齿位图，
//! 并生成包含代表字符（ASCII + 平假名/片假名 + 汉字抽样）的字形样本图与完整 [`InspectReport`]。

use std::io::Read as _;

use anyhow::{Context, Result, bail, ensure};
use flate2::read::ZlibDecoder;
use vnab_core::inspect::{InspectReport, MetaSection};

use crate::images::Image;

/// `.tft` 魔数前缀（22 字节）。
pub const MAGIC: &[u8; 22] = b"TVP pre-rendered font\x1a";

/// 字体样式标志位。
pub const FLAG_BOLD: u32 = 0x0001;
pub const FLAG_ITALIC: u32 = 0x0002;
pub const FLAG_UNDERLINE: u32 = 0x0004;
pub const FLAG_STRIKEOUT: u32 = 0x0008;
pub const FLAG_RLE_BITMAP: u32 = 0x0010;

/// 单个字形上限与样本图上限，防止畸形文件触发 OOM。
const MAX_GLYPHS: usize = 131_072;
const MAX_GLYPH_SIDE: u16 = 512;
const MAX_DECOMPRESSED: u64 = 64 << 20;

/// 判断开头字节是否为 KiriKiri `.tft` 预渲染字体。
#[must_use]
pub fn is_tft(head: &[u8]) -> bool {
    head.starts_with(MAGIC)
}

/// 单个字形的度量与 65 级灰度位图数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Glyph {
    /// Unicode 码位（UTF-16 码元或 UCS-4）。
    pub codepoint: u32,
    /// 位图在数据区内的原始偏移。
    pub offset: u32,
    /// 字形黑框宽（`BlackBoxW`）。
    pub width: u16,
    /// 字形黑框高（`BlackBoxH`）。
    pub height: u16,
    /// 基线偏移 X（`OriginX`）。
    pub origin_x: i16,
    /// 基线偏移 Y（`OriginY`）。
    pub origin_y: i16,
    /// 水平步进（v1 `IncX`）。
    pub inc_x: i16,
    /// 垂直步进（v1 `IncY`）。
    pub inc_y: i16,
    /// 步进宽度（`Inc`）。
    pub inc: i16,
    /// 解码后的灰度像素（每像素 `0..=gray_levels-1`，长度 `width * height`）。
    pub bitmap: Vec<u8>,
}

/// 解析后的 `.tft` 预渲染字体。
#[derive(Debug, Clone)]
pub struct Font {
    /// 格式版本（`0` = 16B 度量，`1` = 20B 度量）。
    pub version: u8,
    /// 字符索引单元字节数（标准为 `2` = UTF-16）。
    pub ch_size: u8,
    /// 字体名称（UTF-16 解码；原始离线格式未写名称时为空）。
    pub name: String,
    /// 标称字号（像素高；未写时按最大字形高度估算）。
    pub size: u32,
    /// 原始标志位（粗体 / 斜体 / 下划线 / 删除线 / 位图压缩等）。
    pub flags: u32,
    /// 抗锯齿灰度级数（标准 KiriKiri 为 65 级：`0..=64`）。
    pub gray_levels: u16,
    /// 压缩方式说明（如 `"zlib"`、`"zlib + 65-level RLE"`、`"raw"`）。
    pub compression: String,
    pub glyphs: Vec<Glyph>,
}

fn rd_u16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(*b.get(at..)?.first_chunk()?))
}

fn rd_i16(b: &[u8], at: usize) -> Option<i16> {
    Some(i16::from_le_bytes(*b.get(at..)?.first_chunk()?))
}

fn rd_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*b.get(at..)?.first_chunk()?))
}

fn rd_i32(b: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_le_bytes(*b.get(at..)?.first_chunk()?))
}

/// 判断字节切片开头是否像合法的 zlib 流头。
fn looks_like_zlib(b: &[u8]) -> bool {
    if b.len() < 2 {
        return false;
    }
    let (cmf, flg) = (b[0], b[1]);
    (cmf & 0x0F) == 8 && (cmf >> 4) <= 7 && (u16::from(cmf) * 256 + u16::from(flg)).is_multiple_of(31)
}

fn inflate_limited(src: &[u8]) -> Result<Vec<u8>> {
    let mut dec = ZlibDecoder::new(src).take(MAX_DECOMPRESSED + 1);
    let mut out = Vec::new();
    dec.read_to_end(&mut out).context(tr!("TFT zlib 解压失败", "failed to inflate TFT zlib stream"))?;
    ensure!(out.len() as u64 <= MAX_DECOMPRESSED, "{}", tr!("TFT 解压数据超过大小上限", "inflated TFT stream exceeds size limit"));
    Ok(out)
}

/// 解码单个字形的 65 级抗锯齿位图（支持原始字节与 65 级 RLE）。
fn decode_bitmap(atlas: &[u8], offset: u32, w: u16, h: u16, rle: bool, max_level: u8) -> Vec<u8> {
    let need = usize::from(w).saturating_mul(usize::from(h));
    if need == 0 {
        return Vec::new();
    }
    let Some(src) = atlas.get(offset as usize..) else {
        return vec![0; need];
    };
    if !rle {
        let mut out = vec![0u8; need];
        let take = need.min(src.len());
        for (dst, &b) in out[..take].iter_mut().zip(&src[..take]) {
            *dst = b.min(max_level);
        }
        return out;
    }
    let mut out = Vec::with_capacity(need);
    let mut pos = 0usize;
    while out.len() < need && pos < src.len() {
        let c = src[pos];
        pos += 1;
        if c <= max_level {
            out.push(c);
        } else if c == max_level.saturating_add(1) {
            // 显式重复 run: (count - 2, value)
            if pos + 1 >= src.len() {
                break;
            }
            let count = usize::from(src[pos]) + 2;
            let val = src[pos + 1].min(max_level);
            pos += 2;
            let take = count.min(need - out.len());
            out.resize(out.len() + take, val);
        } else {
            // 透明（0）短游程: c - (max_level + 1)
            let count = usize::from(c - max_level.saturating_add(1));
            let take = count.min(need - out.len());
            out.resize(out.len() + take, 0);
        }
    }
    out.resize(need, 0);
    out
}

struct GlyphTableSpec {
    count: usize,
    version: u8,
    ch_size: u8,
    rle: bool,
    max_level: u8,
}

/// 解析字形索引数组（`ChIndex`）与度量表（`ItemIndex`）。
fn read_glyph_tables(ch_buf: &[u8], item_buf: &[u8], atlas: &[u8], spec: GlyphTableSpec) -> Result<Vec<Glyph>> {
    let GlyphTableSpec { count, version, ch_size, rle, max_level } = spec;
    ensure!(count <= MAX_GLYPHS, "{}", trf!("TFT 字形数 {count} 超过上限 {MAX_GLYPHS}", "TFT glyph count {count} exceeds limit {MAX_GLYPHS}"));
    let item_stride: usize = if version == 0 { 16 } else { 20 };
    let ch_bytes = count.checked_mul(usize::from(ch_size)).context(tr!("TFT 字符索引大小溢出", "TFT character index size overflow"))?;
    let item_bytes = count.checked_mul(item_stride).context(tr!("TFT 字形表大小溢出", "TFT glyph table size overflow"))?;
    ensure!(ch_buf.len() >= ch_bytes, "{}", tr!("TFT 字符索引表截断", "truncated TFT character index table"));
    ensure!(item_buf.len() >= item_bytes, "{}", tr!("TFT 字形度量表截断", "truncated TFT glyph metric table"));

    let mut glyphs = Vec::with_capacity(count);
    for i in 0..count {
        let cp = match ch_size {
            1 => u32::from(ch_buf[i]),
            2 => u32::from(rd_u16(ch_buf, i * 2).unwrap_or(0)),
            4 => rd_u32(ch_buf, i * 4).unwrap_or(0),
            _ => 0,
        };
        let at = i * item_stride;
        let offset = rd_u32(item_buf, at).unwrap_or(0);
        let width = rd_u16(item_buf, at + 4).unwrap_or(0).min(MAX_GLYPH_SIDE);
        let height = rd_u16(item_buf, at + 6).unwrap_or(0).min(MAX_GLYPH_SIDE);
        let origin_x = rd_i16(item_buf, at + 8).unwrap_or(0);
        let origin_y = rd_i16(item_buf, at + 10).unwrap_or(0);
        let (inc_x, inc_y, inc) = if version == 0 {
            let inc = rd_i16(item_buf, at + 12).unwrap_or(0);
            (inc, 0, inc)
        } else {
            (rd_i16(item_buf, at + 12).unwrap_or(0), rd_i16(item_buf, at + 14).unwrap_or(0), rd_i16(item_buf, at + 16).unwrap_or(0))
        };
        let bitmap = decode_bitmap(atlas, offset, width, height, rle, max_level);
        glyphs.push(Glyph { codepoint: cp, offset, width, height, origin_x, origin_y, inc_x, inc_y, inc, bitmap });
    }
    Ok(glyphs)
}

impl Font {
    /// 解析 `.tft` 二进制文件（支持 zlib 压缩头+字形索引布局以及 KiriKiri2 原始偏移表布局）。
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() >= 28 && is_tft(bytes), "{}", tr!("不是有效的 KiriKiri .tft 预渲染字体文件", "not a valid KiriKiri .tft pre-rendered font"));
        let version = bytes[22];
        let ch_size = bytes[23];
        ensure!(version <= 1, "{}", trf!("不支持的 TFT 版本：{version}", "unsupported TFT version: {version}"));
        ensure!(matches!(ch_size, 1 | 2 | 4), "{}", trf!("不支持的 TFT 字符字节宽：{ch_size}", "unsupported TFT character unit size: {ch_size}"));

        // 1) zlib 压缩头 + 字形索引（紧接魔数后的直接 zlib 流，或 u32 压缩长 + u32 原长 + zlib 流）。
        if let Some(font) = Self::try_parse_zlib_layout(bytes, version, ch_size)? {
            return Ok(font);
        }

        // 2) KiriKiri2/Z 原始偏移表布局（offset 24 或 25 为 IndexCount / ChIndexOffset / ItemIndexOffset）。
        if let Some(font) = Self::try_parse_offset_layout(bytes, version, ch_size)? {
            return Ok(font);
        }

        bail!("{}", tr!("无法解析 TFT 预渲染字体结构", "unable to parse TFT pre-rendered font layout"))
    }

    fn try_parse_zlib_layout(bytes: &[u8], version: u8, ch_size: u8) -> Result<Option<Self>> {
        let (z_slice, tail_atlas): (&[u8], &[u8]) = if looks_like_zlib(&bytes[24..]) {
            (&bytes[24..], &[])
        } else if bytes.len() >= 34 {
            let comp_len = rd_u32(bytes, 24).context(tr!("TFT 压缩长度字段截断", "Truncated TFT compressed length"))? as usize;
            let end = 32usize.saturating_add(comp_len);
            if comp_len >= 6 && end <= bytes.len() && looks_like_zlib(&bytes[32..end]) {
                (&bytes[32..end], &bytes[end..])
            } else {
                return Ok(None);
            }
        } else {
            return Ok(None);
        };

        let inflated = inflate_limited(z_slice)?;
        if inflated.len() < 14 {
            return Ok(None);
        }
        let name_units = usize::from(rd_u16(&inflated, 0).context(tr!("TFT 字体名长度字段截断", "Truncated TFT font name length"))?);
        let name_bytes = name_units.saturating_mul(2);
        let hdr_after_name = 2usize.saturating_add(name_bytes);
        if hdr_after_name + 12 > inflated.len() {
            return Ok(None);
        }
        let name_u16: Vec<u16> = inflated[2..hdr_after_name].as_chunks::<2>().0.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
        let name = String::from_utf16_lossy(&name_u16).trim_end_matches('\0').to_owned();
        let raw_height = rd_i32(&inflated, hdr_after_name).context(tr!("TFT 字体高度字段截断", "Truncated TFT font height"))?;
        let size = raw_height.unsigned_abs();
        let flags = rd_u32(&inflated, hdr_after_name + 4).context(tr!("TFT 标志字段截断", "Truncated TFT flags"))?;
        let glyph_count = rd_u32(&inflated, hdr_after_name + 8).context(tr!("TFT 字形数字段截断", "Truncated TFT glyph count"))? as usize;

        let ch_start = hdr_after_name + 12;
        let item_stride: usize = if version == 0 { 16 } else { 20 };
        let ch_len = glyph_count.checked_mul(usize::from(ch_size)).context(tr!("TFT 字符索引大小溢出", "TFT character index size overflow"))?;
        let item_start = ch_start.checked_add(ch_len).context(tr!("TFT 字形表偏移溢出", "TFT glyph table offset overflow"))?;
        let item_len = glyph_count.checked_mul(item_stride).context(tr!("TFT 字形表大小溢出", "TFT glyph table size overflow"))?;
        let atlas_start = item_start.checked_add(item_len).context(tr!("TFT 位图区偏移溢出", "TFT atlas offset overflow"))?;
        if atlas_start > inflated.len() {
            return Ok(None);
        }

        let raw_gray = ((flags >> 8) & 0xFF) as u16;
        // KiriKiri PrerenderedFont 规范：flags 高字节为 0 表示默认 65 级抗锯齿表；非 0 须在 2..=256。
        let gray_levels = if raw_gray == 0 {
            65
        } else if (2..=256).contains(&raw_gray) {
            raw_gray
        } else {
            bail!("{}", trf!("TFT 灰度级数无效：{raw_gray}", "Invalid TFT gray levels: {raw_gray}"));
        };
        let max_level = u8::try_from(gray_levels.saturating_sub(1)).unwrap_or(64);
        let rle = (flags & FLAG_RLE_BITMAP) != 0;
        let atlas = if !tail_atlas.is_empty() && atlas_start == inflated.len() { tail_atlas } else { &inflated[atlas_start..] };
        let glyphs = read_glyph_tables(
            &inflated[ch_start..item_start],
            &inflated[item_start..atlas_start],
            atlas,
            GlyphTableSpec { count: glyph_count, version, ch_size, rle, max_level },
        )?;
        let compression = if rle { "zlib + 65-level RLE" } else { "zlib" }.to_owned();
        let size = if size > 0 { size } else { glyphs.iter().map(|g| u32::from(g.height)).max().unwrap_or(16) };
        Ok(Some(Self { version, ch_size, name, size, flags, gray_levels, compression, glyphs }))
    }

    fn try_parse_offset_layout(bytes: &[u8], version: u8, ch_size: u8) -> Result<Option<Self>> {
        let item_stride: usize = if version == 0 { 16 } else { 20 };
        for base in [24usize, 25usize] {
            if base == 25 && bytes.get(24).copied() != Some(0) {
                continue;
            }
            let (Some(count), Some(ch_off), Some(item_off)) = (rd_u32(bytes, base), rd_u32(bytes, base + 4), rd_u32(bytes, base + 8)) else {
                continue;
            };
            let (count, ch_off, item_off) = (count as usize, ch_off as usize, item_off as usize);
            if count == 0 || count > MAX_GLYPHS || ch_off < base + 12 || item_off < base + 12 {
                continue;
            }
            let Some(ch_end) = ch_off.checked_add(count.saturating_mul(usize::from(ch_size))) else { continue };
            let Some(item_end) = item_off.checked_add(count.saturating_mul(item_stride)) else { continue };
            if ch_end > bytes.len() || item_end > bytes.len() {
                continue;
            }
            let ch_slice = &bytes[ch_off..ch_end];
            // 校验 ChIndex 单调递增（KiriKiri 使用二分查找）。
            if ch_size == 2 {
                let mut prev = 0u16;
                let mut sorted = true;
                for (idx, chunk) in ch_slice.as_chunks::<2>().0.iter().enumerate() {
                    let cur = u16::from_le_bytes(*chunk);
                    if idx > 0 && cur < prev {
                        sorted = false;
                        break;
                    }
                    prev = cur;
                }
                if !sorted {
                    continue;
                }
            }
            let glyphs = read_glyph_tables(ch_slice, &bytes[item_off..item_end], bytes, GlyphTableSpec { count, version, ch_size, rle: true, max_level: 64 })?;
            let size = glyphs.iter().map(|g| u32::from(g.height)).max().unwrap_or(16);
            return Ok(Some(Self {
                version,
                ch_size,
                name: String::new(),
                size,
                flags: FLAG_RLE_BITMAP,
                gray_levels: 65,
                compression: "65-level RLE".to_owned(),
                glyphs,
            }));
        }
        Ok(None)
    }

    /// 选取有代表性的字形子集（ASCII + 平假名 + 片假名 + 汉字抽样，不足时用其余字形补足）。
    #[must_use]
    pub fn sample_glyph_indices(&self, limit: usize) -> Vec<usize> {
        let mut ascii = Vec::new();
        let mut hiragana = Vec::new();
        let mut katakana = Vec::new();
        let mut kanji = Vec::new();
        let mut other = Vec::new();

        for (i, g) in self.glyphs.iter().enumerate() {
            match g.codepoint {
                0x0021..=0x007E => ascii.push(i),
                0x3041..=0x3096 => hiragana.push(i),
                0x30A1..=0x30FA => katakana.push(i),
                0x4E00..=0x9FFF => kanji.push(i),
                _ => other.push(i),
            }
        }

        let mut picked = Vec::with_capacity(limit.min(self.glyphs.len()));
        let take_even = |dst: &mut Vec<usize>, src: &[usize], cap: usize| {
            if src.is_empty() || cap == 0 {
                return;
            }
            let n = src.len().min(cap);
            if n == src.len() {
                dst.extend_from_slice(src);
            } else {
                for k in 0..n {
                    let idx = k * src.len() / n;
                    dst.push(src[idx]);
                }
            }
        };

        let ascii_cap = limit.min(94);
        let hira_cap = limit.saturating_sub(ascii_cap).min(48);
        let kata_cap = limit.saturating_sub(ascii_cap + hira_cap).min(48);
        let kanji_cap = limit.saturating_sub(ascii_cap + hira_cap + kata_cap).min(66);

        take_even(&mut picked, &ascii, ascii_cap);
        take_even(&mut picked, &hiragana, hira_cap);
        take_even(&mut picked, &katakana, kata_cap);
        take_even(&mut picked, &kanji, kanji_cap);

        if picked.len() < limit {
            let rem = limit - picked.len();
            take_even(&mut picked, &other, rem);
        }
        if picked.len() < limit {
            // 仍有空位时按原始顺序补充尚未选中的汉字/假名。
            let mut seen = vec![false; self.glyphs.len()];
            for &idx in &picked {
                seen[idx] = true;
            }
            for (i, &used) in seen.iter().enumerate() {
                if !used {
                    picked.push(i);
                    if picked.len() >= limit {
                        break;
                    }
                }
            }
        }
        picked
    }

    /// 渲染包含代表字形的网格样本图（暗底高对比抗锯齿预览，供界面 `Body::Image` 直接呈现）。
    pub fn render_sample_sheet(&self) -> Result<Image> {
        let picked = self.sample_glyph_indices(256);
        ensure!(!picked.is_empty(), "{}", tr!("TFT 字体不包含任何字形", "TFT font contains no glyphs"));

        let max_w = picked.iter().map(|&i| u32::from(self.glyphs[i].width)).max().unwrap_or(16).max(self.size.min(64));
        let max_h = picked.iter().map(|&i| u32::from(self.glyphs[i].height)).max().unwrap_or(16).max(self.size.min(64));
        let pad: u32 = 6;
        let cell_w = (max_w + pad * 2).clamp(20, 112);
        let cell_h = (max_h + pad * 2).clamp(20, 112);
        let cols = (picked.len() as u32).clamp(1, 16);
        let rows = (picked.len() as u32).div_ceil(cols);
        let img_w = cols * cell_w + 1;
        let img_h = rows * cell_h + 1;

        let mut rgba = vec![0u8; (img_w as usize) * (img_h as usize) * 4];
        let bg: [u8; 4] = [24, 26, 32, 255];
        let grid: [u8; 4] = [44, 48, 60, 255];
        for y in 0..img_h {
            let is_hline = y % cell_h == 0;
            for x in 0..img_w {
                let col = if is_hline || x % cell_w == 0 { grid } else { bg };
                let at = ((y * img_w + x) as usize) * 4;
                rgba[at..at + 4].copy_from_slice(&col);
            }
        }

        let max_level = u32::from(self.gray_levels.saturating_sub(1)).max(1);
        for (slot, &gi) in picked.iter().enumerate() {
            let g = &self.glyphs[gi];
            let (gw, gh) = (u32::from(g.width), u32::from(g.height));
            if gw == 0 || gh == 0 || g.bitmap.is_empty() {
                continue;
            }
            let cx = (slot as u32) % cols;
            let cy = (slot as u32) / cols;
            let ox = cx * cell_w + 1 + cell_w.saturating_sub(gw) / 2;
            let oy = cy * cell_h + 1 + cell_h.saturating_sub(gh) / 2;
            for gy in 0..gh {
                let dy = oy + gy;
                if dy >= img_h {
                    break;
                }
                for gx in 0..gw {
                    let dx = ox + gx;
                    if dx >= img_w {
                        break;
                    }
                    let lv = u32::from(g.bitmap[(gy * gw + gx) as usize]).min(max_level);
                    if lv == 0 {
                        continue;
                    }
                    let a = (lv * 255 + max_level / 2) / max_level;
                    let inv = 255 - a;
                    let at = ((dy * img_w + dx) as usize) * 4;
                    rgba[at] = ((245 * a + u32::from(rgba[at]) * inv + 127) / 255) as u8;
                    rgba[at + 1] = ((248 * a + u32::from(rgba[at + 1]) * inv + 127) / 255) as u8;
                    rgba[at + 2] = ((255 * a + u32::from(rgba[at + 2]) * inv + 127) / 255) as u8;
                    rgba[at + 3] = 255;
                }
            }
        }

        Ok(Image { width: img_w, height: img_h, rgba })
    }

    /// 生成完整的预渲染字体检视报告。
    #[must_use]
    pub fn inspect_report(&self) -> InspectReport {
        let mut rep =
            InspectReport { color_summary: Some(trf!("{} 级抗锯齿灰度", "{}-level antialiased grayscale", self.gray_levels)), ..Default::default() };

        let mut sec = MetaSection::new("font_header", tr!("预渲染字体（.tft）", "Pre-rendered Font (.tft)"));
        if !self.name.is_empty() {
            sec.push(tr!("字体名称", "Font Name"), self.name.clone());
        }
        sec.push(tr!("格式版本", "Version"), format!("v{}", self.version));
        sec.push(
            tr!("字符单元", "Character Size"),
            match self.ch_size {
                2 => "2 B (UTF-16)".to_owned(),
                1 => "1 B".to_owned(),
                4 => "4 B (UCS-4)".to_owned(),
                n => format!("{n} B"),
            },
        );
        sec.push(tr!("字号", "Font Size"), format!("{} px", self.size));

        let mut flag_names = Vec::new();
        if self.flags & FLAG_BOLD != 0 {
            flag_names.push(tr!("粗体", "Bold"));
        }
        if self.flags & FLAG_ITALIC != 0 {
            flag_names.push(tr!("斜体", "Italic"));
        }
        if self.flags & FLAG_UNDERLINE != 0 {
            flag_names.push(tr!("下划线", "Underline"));
        }
        if self.flags & FLAG_STRIKEOUT != 0 {
            flag_names.push(tr!("删除线", "Strikeout"));
        }
        let flags_text = if flag_names.is_empty() { tr!("常规", "Regular").to_owned() } else { flag_names.join(" / ") };
        sec.push_detail(tr!("样式标志", "Style Flags"), flags_text, format!("0x{:08X} · {} gray levels", self.flags, self.gray_levels));
        sec.push(tr!("压缩方式", "Compression"), self.compression.clone());
        sec.push(tr!("字形总数", "Glyph Count"), self.glyphs.len().to_string());

        let (mut min_cp, mut max_cp) = (u32::MAX, 0u32);
        let (mut n_ascii, mut n_hira, mut n_kata, mut n_kanji, mut n_other) = (0usize, 0usize, 0usize, 0usize, 0usize);
        let (mut max_w, mut max_h) = (0u16, 0u16);
        for g in &self.glyphs {
            min_cp = min_cp.min(g.codepoint);
            max_cp = max_cp.max(g.codepoint);
            max_w = max_w.max(g.width);
            max_h = max_h.max(g.height);
            match g.codepoint {
                0x0020..=0x007E => n_ascii += 1,
                0x3040..=0x309F => n_hira += 1,
                0x30A0..=0x30FF => n_kata += 1,
                0x4E00..=0x9FFF => n_kanji += 1,
                _ => n_other += 1,
            }
        }
        if !self.glyphs.is_empty() {
            sec.push(tr!("码位范围", "Codepoint Range"), format!("U+{min_cp:04X} – U+{max_cp:04X}"));
            sec.push(
                tr!("字符分布", "Character Distribution"),
                trf!(
                    "ASCII {n_ascii} · 平假名 {n_hira} · 片假名 {n_kata} · 汉字 {n_kanji} · 其他 {n_other}",
                    "ASCII {n_ascii} · Hiragana {n_hira} · Katakana {n_kata} · Kanji {n_kanji} · Other {n_other}"
                ),
            );
            sec.push(tr!("最大字形框", "Max Glyph BlackBox"), format!("{max_w} × {max_h}"));
        }
        rep.push_section(sec);
        rep
    }
}

#[cfg(test)]
pub mod tests {
    use std::io::Write as _;

    use flate2::Compression;
    use flate2::write::ZlibEncoder;

    use super::*;

    /// 构造一份用于测试的合法 KiriKiri `.tft`（v1, UTF-16, zlib 压缩头+字形索引+65 级抗锯齿位图）。
    pub fn build_sample_tft(font_name: &str, version: u8, flags: u32, glyphs: &[(char, u16, u16, Vec<u8>)]) -> Vec<u8> {
        let mut payload = Vec::new();
        let utf16: Vec<u16> = font_name.encode_utf16().collect();
        payload.extend_from_slice(&(utf16.len() as u16).to_le_bytes());
        for u in utf16 {
            payload.extend_from_slice(&u.to_le_bytes());
        }
        payload.extend_from_slice(&16i32.to_le_bytes()); // 字体高度
        payload.extend_from_slice(&flags.to_le_bytes());
        payload.extend_from_slice(&(glyphs.len() as u32).to_le_bytes());

        // ChIndex (UTF-16LE)
        for &(ch, _, _, _) in glyphs {
            payload.extend_from_slice(&(ch as u16).to_le_bytes());
        }

        // ItemIndex 字形表 + 位图图集
        let mut atlas = Vec::new();
        for &(_, w, h, ref bmp) in glyphs {
            let off = atlas.len() as u32;
            atlas.extend_from_slice(bmp);
            payload.extend_from_slice(&off.to_le_bytes());
            payload.extend_from_slice(&w.to_le_bytes());
            payload.extend_from_slice(&h.to_le_bytes());
            payload.extend_from_slice(&0i16.to_le_bytes()); // origin_x
            payload.extend_from_slice(&(h as i16).to_le_bytes()); // origin_y
            if version == 0 {
                payload.extend_from_slice(&(w as i16).to_le_bytes()); // inc
                payload.extend_from_slice(&0u16.to_le_bytes());
            } else {
                payload.extend_from_slice(&(w as i16).to_le_bytes()); // inc_x
                payload.extend_from_slice(&0i16.to_le_bytes()); // inc_y
                payload.extend_from_slice(&(w as i16).to_le_bytes()); // inc
                payload.extend_from_slice(&0u16.to_le_bytes());
            }
        }
        payload.extend_from_slice(&atlas);

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&payload).unwrap();
        let compressed = enc.finish().unwrap();

        let mut out = Vec::with_capacity(24 + compressed.len());
        out.extend_from_slice(MAGIC);
        out.push(version);
        out.push(2); // sizeof(tjs_char) = 2
        out.extend_from_slice(&compressed);
        out
    }

    #[test]
    fn parse_synthetic_tft_and_render_sample_sheet() {
        // 4 个代表性字形：ASCII 'A'、平假名 'あ'、片假名 'ア'、汉字 '漢'，均为 8×8 65 级抗锯齿位图。
        let mut cross = vec![0u8; 64];
        for i in 1..7 {
            cross[i * 8 + 3] = 64;
            cross[i * 8 + 4] = 48;
            cross[3 * 8 + i] = 64;
        }
        let glyphs = vec![('A', 8, 8, cross.clone()), ('あ', 8, 8, cross.clone()), ('ア', 8, 8, cross.clone()), ('漢', 8, 8, cross)];
        let raw = build_sample_tft("MS Gothic", 1, FLAG_BOLD | (65 << 8), &glyphs);
        assert!(is_tft(&raw));
        assert!(raw.starts_with(b"TVP pre-rendered font\x1a\x01\x02"));

        let font = Font::parse(&raw).unwrap();
        assert_eq!(font.version, 1);
        assert_eq!(font.ch_size, 2);
        assert_eq!(font.name, "MS Gothic");
        assert_eq!(font.size, 16);
        assert_eq!(font.gray_levels, 65);
        assert_eq!(font.glyphs.len(), 4);
        assert_eq!(font.glyphs[0].codepoint, 'A' as u32);
        assert_eq!(font.glyphs[3].codepoint, '漢' as u32);

        let sheet = font.render_sample_sheet().unwrap();
        assert!(sheet.width > 64 && sheet.height >= 20);
        // 样本图必须包含被点亮的白色字形像素（区别于暗底背景）。
        let lit = sheet.rgba.as_chunks::<4>().0.iter().filter(|p| p[0] > 180 && p[1] > 180 && p[2] > 180).count();
        assert!(lit >= 32, "expected rendered glyph pixels, got {lit}");

        let rep = font.inspect_report();
        let hdr = rep.sections.iter().find(|s| s.id == "font_header").unwrap();
        assert!(hdr.rows.iter().any(|r| r.value == "MS Gothic"));
        assert!(hdr.rows.iter().any(|r| r.value == "v1"));
        assert!(hdr.rows.iter().any(|r| r.value == "4"));
        assert!(hdr.rows.iter().any(|r| r.value.contains("U+0041") && r.value.contains("U+6F22")));
        assert!(hdr.rows.iter().any(|r| r.value.contains("ASCII 1")));
    }

    #[test]
    fn parse_v0_rle_tft() {
        // RLE 编码一个 4×4 框：2 个透明像素 + 4 个满不透明(64)像素 + 其余透明。
        let rle_bmp = vec![67, 65, 2, 64, 75]; // 2 个 0 + 4 个 64 + 10 个 0 = 16 像素
        let raw = build_sample_tft("TestV0", 0, FLAG_ITALIC | FLAG_RLE_BITMAP, &[('X', 4, 4, rle_bmp)]);
        assert!(raw.starts_with(b"TVP pre-rendered font\x1a\x00\x02"));
        let font = Font::parse(&raw).unwrap();
        assert_eq!(font.version, 0);
        assert_eq!(font.compression, "zlib + 65-level RLE");
        assert_eq!(&font.glyphs[0].bitmap[..6], &[0, 0, 64, 64, 64, 64]);
        assert!(font.render_sample_sheet().is_ok());
    }
}
