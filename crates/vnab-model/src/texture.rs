//! 贴图：KTX 1 容器（BC1、BC2、BC3、BC7、RGBA8）、缩小用的各级（每级一半）。

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use vnab_core::inspect::{InspectReport, MetaSection, hex_preview};
use vnab_core::{tr, trf};

/// 一张 RGBA 图。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

const KTX: &[u8] = b"\xABKTX 11\xBB\r\n\x1A\n";
/// 一边最大多少像素（防坏数据）。
const MAX_SIDE: u32 = 1 << 15;

pub fn is_ktx(b: &[u8]) -> bool {
    b.starts_with(KTX)
}

/// KTX1 完整文件头信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KtxHeader {
    pub big_endian: bool,
    pub gl_type: u32,
    pub gl_type_size: u32,
    pub gl_format: u32,
    pub gl_internal_format: u32,
    pub gl_base_internal_format: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub array_elements: u32,
    pub faces: u32,
    pub mipmaps: u32,
    pub kv_len: u32,
}

/// 解析 KTX1 文件头（同时支持小端与大端字节序）。
pub fn ktx_header(b: &[u8]) -> Option<KtxHeader> {
    if !is_ktx(b) || b.len() < 64 {
        return None;
    }
    let big_endian = match word(b, 12)? {
        0x0403_0201 => false,
        0x0102_0304 => true,
        _ => return None,
    };
    let rd = |at: usize| -> Option<u32> {
        let chunk = *b.get(at..)?.first_chunk::<4>()?;
        Some(if big_endian { u32::from_be_bytes(chunk) } else { u32::from_le_bytes(chunk) })
    };
    Some(KtxHeader {
        big_endian,
        gl_type: rd(16)?,
        gl_type_size: rd(20)?,
        gl_format: rd(24)?,
        gl_internal_format: rd(28)?,
        gl_base_internal_format: rd(32)?,
        width: rd(36)?,
        height: rd(40)?,
        depth: rd(44)?,
        array_elements: rd(48)?,
        faces: rd(52)?,
        mipmaps: rd(56)?,
        kv_len: rd(60)?,
    })
}

/// KTX 的头：(内部格式, 宽, 高)。
pub fn ktx_info(b: &[u8]) -> Option<(u32, u32, u32)> {
    let h = ktx_header(b)?;
    if h.big_endian {
        return None;
    }
    Some((h.gl_internal_format, h.width, h.height))
}

fn word(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*b.get(at..)?.first_chunk()?))
}

fn word_endian(b: &[u8], at: usize, big_endian: bool) -> Option<u32> {
    let chunk = *b.get(at..)?.first_chunk::<4>()?;
    Some(if big_endian { u32::from_be_bytes(chunk) } else { u32::from_le_bytes(chunk) })
}

/// 内部格式的名字。
pub fn format_name(f: u32) -> String {
    match f {
        0x83F0 | 0x83F1 => "BC1".into(),
        0x83F2 => "BC2".into(),
        0x83F3 => "BC3".into(),
        0x8E8C | 0x8E8D => "BC7".into(),
        0x1908 | 0x8058 | 0x8C43 => "RGBA8".into(),
        f => format!("0x{f:04X}"),
    }
}

fn gl_internal_format_label(f: u32) -> String {
    match f {
        0x83F0 => "BC1 / GL_COMPRESSED_RGB_S3TC_DXT1 (0x83F0)".into(),
        0x83F1 => "BC1 / GL_COMPRESSED_RGBA_S3TC_DXT1 (0x83F1)".into(),
        0x83F2 => "BC2 / GL_COMPRESSED_RGBA_S3TC_DXT3 (0x83F2)".into(),
        0x83F3 => "BC3 / GL_COMPRESSED_RGBA_S3TC_DXT5 (0x83F3)".into(),
        0x8E8C => "BC7 / GL_COMPRESSED_RGBA_BPTC_UNORM (0x8E8C)".into(),
        0x8E8D => "BC7 / GL_COMPRESSED_SRGB_ALPHA_BPTC_UNORM (0x8E8D)".into(),
        0x1908 => "RGBA8 / GL_RGBA (0x1908)".into(),
        0x8058 => "RGBA8 / GL_RGBA8 (0x8058)".into(),
        0x8C43 => "RGBA8 / GL_SRGB8_ALPHA8 (0x8C43)".into(),
        0x1907 => "RGB8 / GL_RGB (0x1907)".into(),
        0x8051 => "RGB8 / GL_RGB8 (0x8051)".into(),
        0x8C41 => "RGB8 / GL_SRGB8 (0x8C41)".into(),
        f => format!("0x{f:04X}"),
    }
}

fn gl_base_format_name(f: u32) -> String {
    match f {
        0 => "0 (compressed)".into(),
        0x1903 => "GL_RED (0x1903)".into(),
        0x1906 => "GL_ALPHA (0x1906)".into(),
        0x1907 => "GL_RGB (0x1907)".into(),
        0x1908 => "GL_RGBA (0x1908)".into(),
        0x1909 => "GL_LUMINANCE (0x1909)".into(),
        0x190A => "GL_LUMINANCE_ALPHA (0x190A)".into(),
        0x80E0 => "GL_BGR (0x80E0)".into(),
        0x80E1 => "GL_BGRA (0x80E1)".into(),
        0x8227 => "GL_RG (0x8227)".into(),
        f => format!("0x{f:04X}"),
    }
}

fn gl_type_name(t: u32) -> String {
    match t {
        0 => "0 (compressed)".into(),
        0x1400 => "GL_BYTE (0x1400)".into(),
        0x1401 => "GL_UNSIGNED_BYTE (0x1401)".into(),
        0x1402 => "GL_SHORT (0x1402)".into(),
        0x1403 => "GL_UNSIGNED_SHORT (0x1403)".into(),
        0x1404 => "GL_INT (0x1404)".into(),
        0x1405 => "GL_UNSIGNED_INT (0x1405)".into(),
        0x1406 => "GL_FLOAT (0x1406)".into(),
        0x140B => "GL_HALF_FLOAT (0x140B)".into(),
        t => format!("0x{t:04X}"),
    }
}

/// 解析 KTX1 文件头、Mipmap 层级尺寸以及全部键值对元数据，返回结构化检视报告。
pub fn inspect_ktx(bytes: &[u8]) -> Option<InspectReport> {
    let h = ktx_header(bytes)?;
    let mut rep = InspectReport::default();
    let fmt = format_name(h.gl_internal_format);
    rep.color_summary = Some(format!("KTX1 {fmt}"));

    let mut hdr = MetaSection::new("image_header", tr!("KTX1 贴图头", "KTX1 Texture Header"));
    if h.big_endian {
        let msg = tr!("大端 KTX1 贴图（解码器仅支持小端）", "Big-endian KTX1 texture (decoder supports little-endian only)").to_owned();
        hdr.push_warn("Endianness", "Big-Endian (0x01020304)", Some(msg.clone()));
        rep.warnings.push(msg);
    } else {
        hdr.push("Endianness", "Little-Endian (0x04030201)");
    }
    hdr.push("glInternalFormat", gl_internal_format_label(h.gl_internal_format));
    hdr.push("glBaseInternalFormat", gl_base_format_name(h.gl_base_internal_format));
    hdr.push("glFormat", gl_base_format_name(h.gl_format));
    hdr.push("glType", gl_type_name(h.gl_type));
    hdr.push("glTypeSize", h.gl_type_size.to_string());
    let dims = if h.depth > 0 { format!("{}×{}×{}", h.width, h.height, h.depth) } else { format!("{}×{}", h.width, h.height) };
    hdr.push(tr!("尺寸", "Dimensions"), dims);

    // 扫描各 Mipmap 层字节大小。
    let levels = h.mipmaps.max(1) as usize;
    let kv_end = 64usize.checked_add(h.kv_len as usize);
    let mut mip_sizes = Vec::new();
    let mut mip_truncated = false;
    if let Some(mut at) = kv_end {
        if at <= bytes.len() {
            let (mut lw, mut lh) = (h.width, h.height);
            for lvl in 0..levels {
                if let Some(sz) = word_endian(bytes, at, h.big_endian) {
                    mip_sizes.push(format!("#{lvl} ({lw}×{lh}): {sz} B"));
                    let face_mul = if h.faces > 1 && h.array_elements == 0 { h.faces as usize } else { 1 };
                    let per_face = (sz as usize).next_multiple_of(4);
                    let Some(step) = per_face.checked_mul(face_mul) else {
                        mip_truncated = true;
                        break;
                    };
                    let Some(next) = at.checked_add(4).and_then(|x| x.checked_add(step)) else {
                        mip_truncated = true;
                        break;
                    };
                    if next > bytes.len() {
                        mip_truncated = true;
                    }
                    at = next;
                    lw = (lw / 2).max(1);
                    lh = (lh / 2).max(1);
                } else {
                    mip_truncated = true;
                    break;
                }
            }
        } else {
            mip_truncated = true;
        }
    } else {
        mip_truncated = true;
    }
    let mip_label = if h.mipmaps == 0 { "0 (auto / 1)".to_owned() } else { h.mipmaps.to_string() };
    if mip_sizes.is_empty() {
        hdr.push("MipmapLevels", mip_label);
    } else {
        hdr.push_detail("MipmapLevels", mip_label, mip_sizes.join(", "));
    }
    if mip_truncated {
        let msg = tr!("KTX1 Mipmap 数据区长度不足或已截断", "KTX1 mipmap payload is truncated").to_owned();
        hdr.push_warn("MipmapPayload", tr!("截断", "Truncated"), Some(msg.clone()));
        rep.warnings.push(msg);
    }
    if h.faces == 6 {
        hdr.push_detail("Faces", "6", "Cubemap");
    } else {
        hdr.push("Faces", h.faces.to_string());
    }
    if h.array_elements > 0 {
        hdr.push("ArrayElements", h.array_elements.to_string());
    }
    if h.depth > 0 {
        hdr.push("Depth", h.depth.to_string());
    }
    hdr.push("KeyValueBytes", format!("{} B", h.kv_len));
    rep.push_section(hdr);

    // 解析全部 KTX1 键值对元数据（不限于 KTXorientation）。
    if h.kv_len > 0 {
        let mut tags = MetaSection::new("tags", tr!("KTX1 元数据键值", "KTX1 Key-Value Metadata"));
        match bytes.get(64..).and_then(|d| d.get(..h.kv_len as usize)) {
            Some(mut kv) => {
                while !kv.is_empty() {
                    let Some(n) = word_endian(kv, 0, h.big_endian).map(|v| v as usize) else {
                        let msg = tr!("KTX1 键值段头截断", "Truncated KTX1 key-value header").to_owned();
                        tags.push_warn("KV", tr!("截断", "Truncated"), Some(msg.clone()));
                        rep.warnings.push(msg);
                        break;
                    };
                    let Some(item) = kv.get(4..).and_then(|d| d.get(..n)) else {
                        let msg = trf!("KTX1 键值项声明 {n} 字节但数据不足", "KTX1 key-value entry declares {n} bytes beyond buffer");
                        tags.push_warn("KV", tr!("截断", "Truncated"), Some(msg.clone()));
                        rep.warnings.push(msg);
                        break;
                    };
                    if let Some(at) = item.iter().position(|&c| c == 0) {
                        let key = String::from_utf8_lossy(&item[..at]).into_owned();
                        let raw_val = &item[at + 1..];
                        let stripped = raw_val.strip_suffix(b"\0").unwrap_or(raw_val);
                        let text = std::str::from_utf8(stripped).ok().filter(|s| s.chars().all(|c| !c.is_control() || matches!(c, '\t' | '\n' | '\r')));
                        match text {
                            Some(s) => {
                                tags.push_detail(key, s, format!("{} B", raw_val.len()));
                            }
                            None => {
                                tags.push_detail(key, hex_preview(raw_val, 32), format!("{} B (binary)", raw_val.len()));
                            }
                        }
                    } else {
                        let msg = tr!("KTX1 键值项缺少 NUL 分隔符", "KTX1 key-value entry missing NUL terminator").to_owned();
                        tags.push_warn("KV", hex_preview(item, 24), Some(msg.clone()));
                        rep.warnings.push(msg);
                    }
                    let advance = 4usize.saturating_add(n).next_multiple_of(4);
                    kv = kv.get(advance..).unwrap_or_default();
                }
            }
            None => {
                let msg = trf!("KTX1 键值区声明 {} 字节超出文件长度", "KTX1 key-value section declares {} bytes beyond EOF", h.kv_len);
                tags.push_warn("KeyValueData", tr!("截断", "Truncated"), Some(msg.clone()));
                rep.warnings.push(msg);
            }
        }
        rep.push_section(tags);
    }

    Some(rep)
}

/// 最大的一级解成 RGBA。
pub fn decode_ktx(b: &[u8]) -> Result<Image> {
    decode_ktx_inner(b, 0, 0).map(|(img, _, _, _)| img)
}

/// 解码 KTX 并尽量跳过前 `skip` 级高分辨率 Mipmap（当文件自带多级 Mipmap 时直接跳至对应层级解码，
/// 避免先解完最大层级再缩小丢弃）。返回 `(解出的该级图像, 实际跳过的级数)`。
pub fn decode_ktx_skip(b: &[u8], skip: usize) -> Result<(Image, usize)> {
    decode_ktx_inner(b, skip, 0).map(|(img, skipped, _, _)| (img, skipped))
}

fn decode_ktx_inner(b: &[u8], skip: usize, min_side: u32) -> Result<(Image, usize, u32, u32)> {
    ensure!(is_ktx(b), "not a KTX file");
    let field = |at: usize| word(b, at).context("KTX: truncated");
    ensure!(field(12)? == 0x0403_0201, "KTX: big-endian files are not supported");
    let (format, orig_w, orig_h) = (field(28)?, field(36)?, field(40)?);
    ensure!((1..=MAX_SIDE).contains(&orig_w) && (1..=MAX_SIDE).contains(&orig_h), "KTX: bad size {orig_w}x{orig_h}");
    // 只认二维、单张的（不是三维、不是数组、不是立方体）。
    let (depth, arrays, faces) = (field(44)?, field(48)?, field(52)?);
    ensure!(depth == 0 && arrays == 0 && faces == 1, "KTX: depth {depth}, {arrays} array elements, {faces} faces (only plain 2D textures)");
    let num_levels = field(56)?.max(1) as usize;
    let keys = field(60)? as usize;
    let kv = b.get(64..).and_then(|d| d.get(..keys)).context("KTX: truncated")?;
    // 方向：只认默认的从上往下（`S=r,T=d`）；没写的照默认。
    if let Some(o) = key_value(kv, b"KTXorientation")? {
        ensure!(o == b"S=r,T=d", "KTX: orientation {} is not supported", String::from_utf8_lossy(o));
    }
    let mut target_level = 0usize;
    let (mut w, mut h) = (orig_w, orig_h);
    while target_level < skip && target_level + 1 < num_levels && w > min_side && h > min_side {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
        target_level += 1;
    }
    let mut at = 64usize.checked_add(keys).context("KTX: truncated")?;
    for _ in 0..target_level {
        let n = field(at)? as usize;
        let end = at.checked_add(4).and_then(|x| x.checked_add(n)).context("KTX: truncated")?;
        ensure!(end <= b.len(), "KTX: truncated");
        at = at.checked_add(4).and_then(|x| x.checked_add(n.next_multiple_of(4))).context("KTX: truncated")?;
    }
    let size = field(at)? as usize;
    let data = b.get(at + 4..).and_then(|d| d.get(..size)).context("KTX: truncated")?;
    let rgba = match format {
        // 没有透明度的 BC1（GL_COMPRESSED_RGB_S3TC_DXT1）：解出来“透明的黑”其实是不透明的黑。
        0x83F0 => {
            let mut px = blocks(data, w, h, 8, bcdec_rs::bc1)?;
            px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
            px
        }
        0x83F1 => blocks(data, w, h, 8, bcdec_rs::bc1)?,
        0x83F2 => blocks(data, w, h, 16, bcdec_rs::bc2)?,
        0x83F3 => blocks(data, w, h, 16, bcdec_rs::bc3)?,
        0x8E8C | 0x8E8D => blocks(data, w, h, 16, bcdec_rs::bc7)?,
        0x1908 | 0x8058 | 0x8C43 => {
            // 每个通道一个字节（GL_UNSIGNED_BYTE、GL_RGBA）。
            ensure!(field(16)? == 0x1401 && field(24)? == 0x1908, "KTX: RGBA8 with type 0x{:04X} format 0x{:04X}", field(16)?, field(24)?);
            ensure!(size == w as usize * h as usize * 4, "KTX: {size} bytes for {w}x{h} RGBA8");
            data.to_vec()
        }
        f => bail!("KTX: format {}", format_name(f)),
    };
    Ok((Image { width: w, height: h, rgba }, target_level, orig_w, orig_h))
}

/// 改过的图编成和 `old` 一样的 KTX：头、键值数据照旧，格式、级数一样（各级从新图每次缩一半，2×2 平均），
/// 块压缩的用 [`crate::bcn`] 编。尺寸必须和原来一样。
pub fn encode_ktx_like(img: &Image, old: &[u8]) -> Result<Vec<u8>> {
    ensure!(is_ktx(old), "not a KTX file");
    let field = |at: usize| word(old, at).context("KTX: truncated");
    ensure!(field(12)? == 0x0403_0201, "KTX: big-endian files are not supported");
    let (format, w, h) = (field(28)?, field(36)?, field(40)?);
    ensure!((img.width, img.height) == (w, h), "KTX: the picture is {}×{}, the texture {w}×{h} (the size must stay)", img.width, img.height);
    ensure!(img.rgba.len() == w as usize * h as usize * 4, "KTX: the picture data is not {w}×{h} RGBA");
    let (depth, arrays, faces) = (field(44)?, field(48)?, field(52)?);
    ensure!(depth == 0 && arrays == 0 && faces == 1, "KTX: depth {depth}, {arrays} array elements, {faces} faces (only plain 2D textures)");
    let levels = field(56)?.max(1) as usize;
    let keys = field(60)? as usize;
    // 原文件：头、键值、各级（长度 + 数据，补到 4 字节），正好到文件尾。
    let mut at = 64 + keys;
    for _ in 0..levels {
        let n = word(old, at).context("KTX: truncated")? as usize;
        at = (at + 4 + n).next_multiple_of(4);
    }
    ensure!(at == old.len(), "KTX: {} bytes after the last level", old.len().saturating_sub(at));
    let encode = |i: &Image| -> Result<Vec<u8>> {
        Ok(match format {
            0x83F0 => compress(i, |b| crate::bcn::bc1(b, false)),
            0x83F1 => compress(i, |b| crate::bcn::bc1(b, true)),
            0x83F2 => compress(i, crate::bcn::bc2),
            0x83F3 => compress(i, crate::bcn::bc3),
            0x8E8C | 0x8E8D => compress(i, crate::bcn::bc7),
            0x1908 | 0x8058 | 0x8C43 => {
                ensure!(field(16)? == 0x1401 && field(24)? == 0x1908, "KTX: RGBA8 with type 0x{:04X} format 0x{:04X}", field(16)?, field(24)?);
                i.rgba.clone()
            }
            f => bail!("KTX: format {}", format_name(f)),
        })
    };
    let mut out = old[..64 + keys].to_vec();
    let mut level = img.clone();
    for k in 0..levels {
        if k > 0 {
            level = half(&level);
        }
        let data = encode(&level)?;
        out.extend(u32::try_from(data.len())?.to_le_bytes());
        out.extend(&data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    Ok(out)
}

/// 按 4×4 块编（边上不满的块重复最后一行、列）；预分配整块缓冲，无逐块堆分配。
fn compress<const N: usize>(i: &Image, f: impl Fn(&crate::bcn::Block) -> [u8; N] + Sync) -> Vec<u8> {
    let (w, h) = (i.width as usize, i.height as usize);
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let (bw, bh) = (w.div_ceil(4), h.div_ceil(4));
    let mut out = vec![0u8; bw * bh * N];
    out.par_chunks_mut(bw * N).enumerate().for_each(|(by, line)| {
        for (bx, slot) in line.as_chunks_mut::<N>().0.iter_mut().enumerate() {
            let block: crate::bcn::Block = std::array::from_fn(|k| {
                let (x, y) = ((bx * 4 + k % 4).min(w - 1), (by * 4 + k / 4).min(h - 1));
                let at = (y * w + x) * 4;
                [i.rgba[at], i.rgba[at + 1], i.rgba[at + 2], i.rgba[at + 3]]
            });
            *slot = f(&block);
        }
    });
    out
}

/// 键值数据里一个键的值（去掉末尾的 NUL）。每项：长度（u32）、`键\0值`、补到 4 字节。
fn key_value<'a>(mut kv: &'a [u8], key: &[u8]) -> Result<Option<&'a [u8]>> {
    while !kv.is_empty() {
        let n = word(kv, 0).context("KTX: truncated key/value data")? as usize;
        let item = kv.get(4..4 + n).context("KTX: truncated key/value data")?;
        let at = item.iter().position(|c| *c == 0).context("KTX: key without NUL")?;
        if &item[..at] == key {
            let v = &item[at + 1..];
            return Ok(Some(v.strip_suffix(b"\0").unwrap_or(v)));
        }
        kv = kv.get((4 + n).next_multiple_of(4)..).unwrap_or_default();
    }
    Ok(None)
}

/// 4×4 的块压缩。
fn blocks(data: &[u8], w: u32, h: u32, size: usize, decode: fn(&[u8], &mut [u8], usize)) -> Result<Vec<u8>> {
    let (w, h) = (w as usize, h as usize);
    let (bw, bh) = (w.div_ceil(4), h.div_ceil(4));
    ensure!(data.len() == bw * bh * size, "KTX: {} bytes for {bw}x{bh} blocks of {size}", data.len());
    let mut out = vec![0u8; w * h * 4];
    out.par_chunks_mut(w * 16).zip(data.par_chunks(bw * size)).for_each(|(rows, line)| {
        let mut px = [0u8; 64];
        for (x, block) in line.chunks_exact(size).enumerate() {
            decode(block, &mut px, 16);
            let n = w.saturating_sub(x * 4).min(4) * 4;
            for (row, src) in rows.chunks_exact_mut(w * 4).zip(px.as_chunks::<16>().0) {
                if let (Some(d), Some(s)) = (row.get_mut(x * 16..x * 16 + n), src.get(..n)) {
                    d.copy_from_slice(s);
                }
            }
        }
    });
    Ok(out)
}

/// 绘制用的贴图：各级都是预乘的 RGBA。
#[derive(Debug, Clone, Default)]
pub struct Texture {
    pub levels: Vec<Image>,
    /// 原来的大小（最大的几级可能没留）。
    pub width: u32,
    pub height: u32,
}

impl Texture {
    /// `straight`：原图没有预乘。`skip`：丢掉最大的几级（缩小着画的时候用不到）。
    pub fn new(img: Image, straight: bool, skip: usize) -> Self {
        let (width, height) = (img.width, img.height);
        Self::from_base(img, width, height, straight, skip)
    }

    /// 直接从 KTX 字节构建贴图：当 `skip > 0` 且 KTX 自带多级 Mipmap 时直接跳至对应层级解码，
    /// 跳过被丢弃的高分辨率块解压、预乘与缩图，同时保留原图尺寸供 [`Self::level`] 计算。
    pub fn from_ktx(b: &[u8], straight: bool, skip: usize) -> Result<Self> {
        let (img, skipped, orig_w, orig_h) = decode_ktx_inner(b, skip, 16)?;
        Ok(Self::from_base(img, orig_w, orig_h, straight, skip.saturating_sub(skipped)))
    }

    fn from_base(mut img: Image, width: u32, height: u32, straight: bool, skip: usize) -> Self {
        let mut k = 0usize;
        let (mut tw, mut th) = (img.width, img.height);
        while k < skip && tw > 16 && th > 16 {
            tw = (tw / 2).max(1);
            th = (th / 2).max(1);
            k += 1;
        }
        let first = if k > 0 {
            downsample_pow2(&img, k, straight)
        } else {
            if straight {
                premultiply(&mut img.rgba);
            }
            img
        };
        let mut levels = vec![first];
        while let Some(last) = levels.last().filter(|l| l.width > 16 && l.height > 16) {
            levels.push(half(last));
        }
        Self { levels, width, height }
    }

    /// 双线性取样（u、v 是 0–1，超出按边上的算）。
    #[inline]
    pub fn sample(&self, level: usize, u: f32, v: f32) -> [f32; 4] {
        let Some(l) = self.levels.get(level.min(self.levels.len().saturating_sub(1))) else { return [0.0; 4] };
        if l.width == 0 || l.height == 0 || l.rgba.is_empty() {
            return [0.0; 4];
        }
        let (w, h) = (l.width as i32, l.height as i32);
        let x = (u * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
        let y = (v * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let (x0, y0) = (x as i32, y as i32);
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let px = |x: i32, y: i32| -> [f32; 4] {
            let at = (y as usize * l.width as usize + x as usize) * 4;
            match l.rgba.get(at..at + 4) {
                Some(p) => [f32::from(p[0]), f32::from(p[1]), f32::from(p[2]), f32::from(p[3])],
                None => [0.0; 4],
            }
        };
        let (a, b, c, d) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
        let (wa, wb, wc, wd) = ((1.0 - fx) * (1.0 - fy), fx * (1.0 - fy), (1.0 - fx) * fy, fx * fy);
        std::array::from_fn(|i| (a[i] * wa + b[i] * wb + c[i] * wc + d[i] * wd) * (1.0 / 255.0))
    }

    /// 双线性取样仅采透明度通道（0–1），供遮罩光栅化快路径使用。
    #[inline]
    pub fn sample_alpha(&self, level: usize, u: f32, v: f32) -> f32 {
        let Some(l) = self.levels.get(level.min(self.levels.len().saturating_sub(1))) else { return 0.0 };
        if l.width == 0 || l.height == 0 || l.rgba.is_empty() {
            return 0.0;
        }
        let (w, h) = (l.width as i32, l.height as i32);
        let x = (u * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
        let y = (v * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let (x0, y0) = (x as i32, y as i32);
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let alpha = |x: i32, y: i32| -> f32 {
            let at = (y as usize * l.width as usize + x as usize) * 4 + 3;
            l.rgba.get(at).map_or(0.0, |&a| f32::from(a))
        };
        let (a, b, c, d) = (alpha(x0, y0), alpha(x1, y0), alpha(x0, y1), alpha(x1, y1));
        let (wa, wb, wc, wd) = ((1.0 - fx) * (1.0 - fy), fx * (1.0 - fy), (1.0 - fx) * fy, fx * fy);
        (a * wa + b * wb + c * wc + d * wd) * (1.0 / 255.0)
    }

    /// 每个输出像素走过 `step` 个原图像素时用哪一级。
    pub fn level(&self, step: f32) -> usize {
        let Some(first) = self.levels.first() else { return 0 };
        let step = step * first.width as f32 / self.width.max(1) as f32;
        if step.is_finite() && step > 1.5 { (step.log2().round() as usize).min(self.levels.len().saturating_sub(1)) } else { 0 }
    }
}

/// 粗粒度分块（每块 4096 像素 = 16 KB）并行预乘，避免 4K 贴图按单像素拆出 1677 万个 Rayon 任务。
fn premultiply(rgba: &mut [u8]) {
    const CHUNK: usize = 4 * 4096;
    let work = |chunk: &mut [u8]| {
        for p in chunk.as_chunks_mut::<4>().0 {
            let a = u32::from(p[3]);
            if a == 255 {
                continue;
            }
            if a == 0 {
                p[0] = 0;
                p[1] = 0;
                p[2] = 0;
            } else {
                p[0] = ((u32::from(p[0]) * a + 127) / 255) as u8;
                p[1] = ((u32::from(p[1]) * a + 127) / 255) as u8;
                p[2] = ((u32::from(p[2]) * a + 127) / 255) as u8;
            }
        }
    };
    if rgba.len() >= CHUNK * 2 {
        rgba.par_chunks_mut(CHUNK).for_each(work);
    } else {
        work(rgba);
    }
}

/// 单趟 `2^k × 2^k` 盒式缩图（并融合可选预乘），跳过被 `skip` 丢弃的中间高分辨率 `half()` 层级。
fn downsample_pow2(i: &Image, k: usize, straight: bool) -> Image {
    let (sw, sh) = (i.width as usize, i.height as usize);
    if sw == 0 || sh == 0 {
        return Image::default();
    }
    let step = 1usize << k;
    let (mut tw, mut th) = (sw, sh);
    for _ in 0..k {
        tw = (tw / 2).max(1);
        th = (th / 2).max(1);
    }
    let row = sw * 4;
    let valid = i.rgba.len() >= sh * row;
    let area = (step * step) as u64;
    let half_area = area / 2;
    let mut rgba = vec![0u8; tw * th * 4];
    let fill_row = |(y, out): (usize, &mut [u8])| {
        let base_y = y * step;
        for (x, dst) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let base_x = x * step;
            let (mut sr, mut sg, mut sb, mut sa) = (0u64, 0u64, 0u64, 0u64);
            let fast_x = valid && base_x + step <= sw;
            for dy in 0..step {
                let sy = (base_y + dy).min(sh - 1);
                let src_row = if valid { &i.rgba[sy * row..(sy + 1) * row] } else { i.rgba.get(sy * row..(sy + 1) * row).unwrap_or_default() };
                if fast_x {
                    let span = &src_row[base_x * 4..(base_x + step) * 4];
                    for p in span.as_chunks::<4>().0 {
                        let (r, g, b, a) = (u64::from(p[0]), u64::from(p[1]), u64::from(p[2]), u64::from(p[3]));
                        if straight {
                            if a == 255 {
                                sr += r;
                                sg += g;
                                sb += b;
                                sa += 255;
                            } else if a > 0 {
                                sr += (r * a + 127) / 255;
                                sg += (g * a + 127) / 255;
                                sb += (b * a + 127) / 255;
                                sa += a;
                            }
                        } else {
                            sr += r;
                            sg += g;
                            sb += b;
                            sa += a;
                        }
                    }
                } else {
                    for dx in 0..step {
                        let sx = (base_x + dx).min(sw - 1) * 4;
                        let get = |o: usize| u64::from(src_row.get(sx + o).copied().unwrap_or(0));
                        let (r, g, b, a) = (get(0), get(1), get(2), get(3));
                        if straight {
                            if a == 255 {
                                sr += r;
                                sg += g;
                                sb += b;
                                sa += 255;
                            } else if a > 0 {
                                sr += (r * a + 127) / 255;
                                sg += (g * a + 127) / 255;
                                sb += (b * a + 127) / 255;
                                sa += a;
                            }
                        } else {
                            sr += r;
                            sg += g;
                            sb += b;
                            sa += a;
                        }
                    }
                }
            }
            dst[0] = ((sr + half_area) / area) as u8;
            dst[1] = ((sg + half_area) / area) as u8;
            dst[2] = ((sb + half_area) / area) as u8;
            dst[3] = ((sa + half_area) / area) as u8;
        }
    };
    if tw * th >= 4096 {
        rgba.par_chunks_mut(tw * 4).enumerate().for_each(fill_row);
    } else {
        rgba.chunks_exact_mut(tw * 4).enumerate().for_each(fill_row);
    }
    Image { width: tw as u32, height: th as u32, rgba }
}

/// 缩小一半（1px 维度钳制到末行/末列，避免除以 2 变暗）。
fn half(i: &Image) -> Image {
    let (sw, sh) = (i.width as usize, i.height as usize);
    if sw == 0 || sh == 0 {
        return Image::default();
    }
    let (w, h) = ((sw / 2).max(1), (sh / 2).max(1));
    let row = sw * 4;
    let mut rgba = vec![0u8; w * h * 4];
    let fill_row = |(y, out): (usize, &mut [u8])| {
        let y0 = (y * 2).min(sh - 1);
        let y1 = (y * 2 + 1).min(sh - 1);
        let a = i.rgba.get(y0 * row..(y0 + 1) * row).unwrap_or_default();
        let b = i.rgba.get(y1 * row..(y1 + 1) * row).unwrap_or_default();
        for (x, p) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x0 = (x * 2).min(sw - 1) * 4;
            let x1 = (x * 2 + 1).min(sw - 1) * 4;
            for (c, d) in p.iter_mut().enumerate() {
                let get = |s: &[u8], k: usize| u32::from(s.get(k).copied().unwrap_or(0));
                *d = ((get(a, x0 + c) + get(a, x1 + c) + get(b, x0 + c) + get(b, x1 + c) + 2) / 4) as u8;
            }
        }
    };
    if w * h >= 4096 {
        rgba.par_chunks_mut(w * 4).enumerate().for_each(fill_row);
    } else {
        rgba.chunks_exact_mut(w * 4).enumerate().for_each(fill_row);
    }
    Image { width: w as u32, height: h as u32, rgba }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// 一张 RGBA8 的 KTX。
    pub fn ktx(i: &Image) -> Vec<u8> {
        let mut b = KTX.to_vec();
        for v in [0x0403_0201, 0x1401, 1, 0x1908, 0x8058, 0x1908, i.width, i.height, 0, 0, 1, 1, 0] {
            b.extend(u32::to_le_bytes(v));
        }
        b.extend((i.rgba.len() as u32).to_le_bytes());
        b.extend(&i.rgba);
        b
    }

    #[test]
    fn plain_and_blocks() {
        let i = Image { width: 2, height: 1, rgba: vec![1, 2, 3, 4, 5, 6, 7, 8] };
        assert_eq!(decode_ktx(&ktx(&i)).unwrap(), i);
        // BC1：两个端点相同的块。
        let mut b = ktx(&Image { width: 5, height: 4, rgba: [[0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0]; 2].concat() });
        b[28..32].copy_from_slice(&0x83F1u32.to_le_bytes());
        let out = decode_ktx(&b).unwrap();
        assert!((out.width, out.height, out.rgba.len()) == (5, 4, 80) && out.rgba.iter().all(|x| *x == 255));
        assert!(decode_ktx(&b[..70]).is_err() && ktx_info(b"no").is_none());
        // 三色模式的块、索引 3：RGBA 的 BC1 是透明的黑，RGB 的 BC1 是不透明的黑。
        let mut b = ktx(&Image { width: 4, height: 4, rgba: vec![0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF] });
        b[28..32].copy_from_slice(&0x83F1u32.to_le_bytes());
        assert_eq!(decode_ktx(&b).unwrap().rgba[..4], [0, 0, 0, 0]);
        b[28..32].copy_from_slice(&0x83F0u32.to_le_bytes());
        assert_eq!(decode_ktx(&b).unwrap().rgba[..4], [0, 0, 0, 255]);
        // 立方体、数组、数据长度不对、方向不是默认的：报错。
        let plain = ktx(&i);
        for (at, v) in [(52, 6u32), (48, 2), (44, 1)] {
            let mut x = plain.clone();
            x[at..at + 4].copy_from_slice(&v.to_le_bytes());
            assert!(decode_ktx(&x).is_err(), "{at}");
        }
        let mut short = ktx(&Image { width: 2, height: 1, rgba: vec![1, 2, 3, 4] });
        short[40..44].copy_from_slice(&1u32.to_le_bytes());
        assert!(decode_ktx(&short).is_err());
        let mut kv = b"KTXorientation\0S=r,T=u\0".to_vec();
        kv.splice(0..0, (kv.len() as u32).to_le_bytes());
        kv.resize(kv.len().next_multiple_of(4), 0);
        let mut up = plain[..60].to_vec();
        up.extend((kv.len() as u32).to_le_bytes());
        up.extend(&kv);
        up.extend(&plain[64..]);
        assert!(format!("{:#}", decode_ktx(&up).unwrap_err()).contains("orientation"));
    }

    /// 改过的图编回原来的 KTX：RGBA8 原样；BC7 两级（第二级是缩一半的）；尺寸不对报错。
    #[test]
    fn encode_like_the_original() {
        let red = Image { width: 8, height: 8, rgba: [255, 0, 0, 255].repeat(64) };
        let blue = Image { width: 8, height: 8, rgba: [0, 0, 255, 255].repeat(64) };
        let plain = ktx(&red);
        assert_eq!(decode_ktx(&encode_ktx_like(&blue, &plain).unwrap()).unwrap(), blue);
        // BC7，两级：8×8（4 块）+ 4×4（1 块）。
        let mut bc7 = plain[..64].to_vec();
        bc7[16..20].copy_from_slice(&0u32.to_le_bytes());
        bc7[24..28].copy_from_slice(&0u32.to_le_bytes());
        bc7[28..32].copy_from_slice(&0x8E8Cu32.to_le_bytes());
        bc7[56..60].copy_from_slice(&2u32.to_le_bytes());
        for n in [64u32, 16] {
            bc7.extend(n.to_le_bytes());
            bc7.extend(vec![0u8; n as usize]);
        }
        let out = encode_ktx_like(&blue, &bc7).unwrap();
        assert_eq!(out.len(), bc7.len());
        let back = decode_ktx(&out).unwrap();
        assert!(back.rgba.iter().zip(&blue.rgba).all(|(a, b)| a.abs_diff(*b) <= 2));
        assert!(encode_ktx_like(&Image { width: 4, height: 8, rgba: vec![0; 128] }, &plain).is_err());
        assert!(encode_ktx_like(&blue, &bc7[..bc7.len() - 4]).is_err());
    }

    #[test]
    fn levels_and_sampling() {
        let i = Image { width: 64, height: 64, rgba: [200, 100, 50, 128].repeat(64 * 64) };
        let t = Texture::new(i.clone(), true, 0);
        assert_eq!(t.levels.len(), 3);
        let p = t.sample(0, 0.5, 0.5);
        assert!((p[0] - 100.0 / 255.0).abs() < 0.01 && (p[3] - 128.0 / 255.0).abs() < 0.01);
        assert_eq!((t.level(1.0), t.level(2.0), t.level(100.0)), (0, 1, 2));
        let t = Texture::new(i, true, 1);
        assert_eq!((t.levels[0].width, t.level(2.0), t.level(4.0)), (32, 0, 1));
        // 非方 1px 贴图 Mipmap 缩小不除以 2 变暗。
        let strip_h = half(&Image { width: 8, height: 1, rgba: [200, 100, 50, 255].repeat(8) });
        assert_eq!((strip_h.width, strip_h.height), (4, 1));
        assert!(strip_h.rgba.as_chunks::<4>().0.iter().all(|&p| p == [200, 100, 50, 255]));
        let strip_v = half(&Image { width: 1, height: 8, rgba: [200, 100, 50, 255].repeat(8) });
        assert_eq!((strip_v.width, strip_v.height), (1, 4));
        assert!(strip_v.rgba.as_chunks::<4>().0.iter().all(|&p| p == [200, 100, 50, 255]));
        // 空贴图采样不 panic。
        let empty = Texture { levels: vec![Image::default()], width: 0, height: 0 };
        assert_eq!(empty.sample(0, 0.5, 0.5), [0.0; 4]);
        assert_eq!(empty.sample_alpha(0, 0.5, 0.5), 0.0);
    }

    #[test]
    fn ktx_skip_and_coarse_downsample() {
        // 构造 3 级 RGBA8 KTX：64×64（红）、32×32（绿）、16×16（蓝），验证跳过 mip0 时直接解码目标层级。
        let m0 = Image { width: 64, height: 64, rgba: [200, 0, 0, 128].repeat(64 * 64) };
        let m1 = Image { width: 32, height: 32, rgba: [0, 200, 0, 128].repeat(32 * 32) };
        let m2 = Image { width: 16, height: 16, rgba: [0, 0, 200, 128].repeat(16 * 16) };
        let mut raw = KTX.to_vec();
        for v in [0x0403_0201, 0x1401, 1, 0x1908, 0x8058, 0x1908, 64, 64, 0, 0, 1, 3, 0] {
            raw.extend(u32::to_le_bytes(v));
        }
        for m in [&m0, &m1, &m2] {
            raw.extend((m.rgba.len() as u32).to_le_bytes());
            raw.extend(&m.rgba);
        }
        let (img1, skipped1) = decode_ktx_skip(&raw, 1).unwrap();
        assert_eq!((skipped1, img1.width, img1.height, &img1.rgba[..4]), (1, 32, 32, &[0, 200, 0, 128][..]));
        let (img2, skipped2) = decode_ktx_skip(&raw, 5).unwrap();
        assert_eq!((skipped2, img2.width, img2.height, &img2.rgba[..4]), (2, 16, 16, &[0, 0, 200, 128][..]));

        // Texture::from_ktx 保留原始 64×64 尺寸，直接从 mip1（绿色）起构链并预乘。
        let t1 = Texture::from_ktx(&raw, true, 1).unwrap();
        assert_eq!((t1.width, t1.height, t1.levels.len(), t1.levels[0].width), (64, 64, 2, 32));
        assert_eq!(&t1.levels[0].rgba[..4], &[0, 100, 0, 128]);
        assert_eq!((t1.level(2.0), t1.level(4.0)), (0, 1));

        // 只有 2 级但 skip = 2：直接从 mip1（32×32）解码，再单趟缩到 16×16。
        let mut two = KTX.to_vec();
        for v in [0x0403_0201, 0x1401, 1, 0x1908, 0x8058, 0x1908, 64, 64, 0, 0, 1, 2, 0] {
            two.extend(u32::to_le_bytes(v));
        }
        for m in [&m0, &m1] {
            two.extend((m.rgba.len() as u32).to_le_bytes());
            two.extend(&m.rgba);
        }
        let t2 = Texture::from_ktx(&two, true, 2).unwrap();
        assert_eq!((t2.width, t2.height, t2.levels.len(), t2.levels[0].width), (64, 64, 1, 16));
        assert_eq!(&t2.levels[0].rgba[..4], &[0, 100, 0, 128]);

        // 128×128 大图触发并行粗粒度预乘与单趟 4×4 缩图（skip = 2 -> 32×32 起）。
        let big = Image { width: 128, height: 128, rgba: [200, 100, 50, 128].repeat(128 * 128) };
        let tb0 = Texture::new(big.clone(), true, 0);
        assert_eq!((tb0.levels.len(), tb0.levels[0].width, &tb0.levels[0].rgba[..4]), (4, 128, &[100, 50, 25, 128][..]));
        let tb2 = Texture::new(big, true, 2);
        assert_eq!((tb2.width, tb2.height, tb2.levels.len(), tb2.levels[0].width), (128, 128, 2, 32));
        assert_eq!(&tb2.levels[0].rgba[..4], &[100, 50, 25, 128]);
    }

    #[test]
    fn inspect_ktx_header_and_all_kv_pairs() {
        let mut raw = KTX.to_vec();
        let mut kv = Vec::new();
        for entry in [b"KTXorientation\0S=r,T=d\0".as_slice(), b"KTXwriter\0vnab-test\0".as_slice(), b"CustomBin\0\x01\x02\x03\xFF".as_slice()] {
            kv.extend((entry.len() as u32).to_le_bytes());
            kv.extend(entry);
            kv.resize(kv.len().next_multiple_of(4), 0);
        }
        // BC7 8x8，2 级 Mipmap，1 个面，glTypeSize=1，glBaseInternalFormat=GL_RGBA(0x1908)
        for v in [0x0403_0201, 0, 1, 0, 0x8E8C, 0x1908, 8, 8, 0, 0, 1, 2, kv.len() as u32] {
            raw.extend(u32::to_le_bytes(v));
        }
        raw.extend(&kv);
        for sz in [64u32, 16] {
            raw.extend(sz.to_le_bytes());
            raw.extend(vec![0u8; sz as usize]);
        }

        let rep = inspect_ktx(&raw).unwrap();
        assert_eq!(rep.color_summary.as_deref(), Some("KTX1 BC7"));
        assert!(rep.warnings.is_empty());
        let hdr = rep.sections.iter().find(|s| s.id == "image_header").unwrap();
        assert!(hdr.rows.iter().any(|r| r.key == "glTypeSize" && r.value == "1"));
        assert!(hdr.rows.iter().any(|r| r.key == "glInternalFormat" && r.value.contains("0x8E8C")));
        assert!(hdr.rows.iter().any(|r| r.key == "glBaseInternalFormat" && r.value.contains("0x1908")));
        assert!(hdr.rows.iter().any(|r| r.key == "MipmapLevels" && r.value == "2"));
        assert!(hdr.rows.iter().any(|r| r.key == "Faces" && r.value == "1"));

        let tags = rep.sections.iter().find(|s| s.id == "tags").unwrap();
        assert!(tags.rows.iter().any(|r| r.key == "KTXorientation" && r.value == "S=r,T=d"));
        assert!(tags.rows.iter().any(|r| r.key == "KTXwriter" && r.value == "vnab-test"));
        assert!(tags.rows.iter().any(|r| r.key == "CustomBin" && r.value == "01 02 03 FF"));
        assert!(inspect_ktx(b"not-ktx").is_none());
    }
}
