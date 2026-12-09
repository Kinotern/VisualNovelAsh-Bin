//! 图片：TLG（引擎自己的，见 [`crate::tlg`]），以及引擎直接读的 PNG / JPG / BMP / GIF / WebP。种类只看内容，不看扩展名。

use std::collections::HashMap;
use std::io::Cursor;

use anyhow::{Context, Result, bail, ensure};
use image::ImageFormat;

use vnab_model::texture;

use crate::io::u32_at;
use crate::{tlg, tlgqoi};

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
    Tlg,
    TlgMux,
    TlgQoi,
    TlgRef,
    Png,
    Jpeg,
    Bmp,
    Gif,
    Webp,
    /// 压缩贴图的容器（Live2D 与独立贴图用；支持按原格式写回）。
    Ktx,
    /// Windows 图标（`.ico`）；只读。
    Ico,
    /// Windows 光标（`.cur`）；只读。
    Cur,
    Tiff,
    Tga,
    Dds,
    Qoi,
    Pnm,
    Hdr,
    Exr,
    Farbfeld,
    Psd,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Format::Tlg => "TLG",
            Format::TlgMux => "TLGmux",
            Format::TlgQoi => "TLGqoi",
            Format::TlgRef => "TLGref",
            Format::Png => "PNG",
            Format::Jpeg => "JPEG",
            Format::Bmp => "BMP",
            Format::Gif => "GIF",
            Format::Webp => "WebP",
            Format::Ktx => "KTX",
            Format::Ico => "ICO",
            Format::Cur => "CUR",
            Format::Tiff => "TIFF",
            Format::Tga => "TGA",
            Format::Dds => "DDS",
            Format::Qoi => "QOI",
            Format::Pnm => "PNM",
            Format::Hdr => "HDR",
            Format::Exr => "OpenEXR",
            Format::Farbfeld => "Farbfeld",
            Format::Psd => "PSD",
        }
    }

    fn library(self) -> Option<ImageFormat> {
        Some(match self {
            Format::Tlg | Format::TlgMux | Format::TlgQoi | Format::TlgRef | Format::Ktx | Format::Ico | Format::Cur | Format::Psd => return None,
            Format::Png => ImageFormat::Png,
            Format::Jpeg => ImageFormat::Jpeg,
            Format::Bmp => ImageFormat::Bmp,
            Format::Gif => ImageFormat::Gif,
            Format::Webp => ImageFormat::WebP,
            Format::Tiff => ImageFormat::Tiff,
            Format::Tga => ImageFormat::Tga,
            Format::Dds => ImageFormat::Dds,
            Format::Qoi => ImageFormat::Qoi,
            Format::Pnm => ImageFormat::Pnm,
            Format::Hdr => ImageFormat::Hdr,
            Format::Exr => ImageFormat::OpenExr,
            Format::Farbfeld => ImageFormat::Farbfeld,
        })
    }
}

/// 图标 / 光标解出的单帧（附带色深与光标热点）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconFrame {
    pub image: Image,
    pub bpp: u16,
    pub hotspot: Option<(u16, u16)>,
    pub png: bool,
}

/// 按开头的签名认格式（给开头 32–256 字节）。
pub fn detect(b: &[u8]) -> Option<Format> {
    Some(if tlg::is_tlg(b) {
        Format::Tlg
    } else if b.starts_with(tlgqoi::MUX) {
        Format::TlgMux
    } else if b.starts_with(tlgqoi::QOI) {
        Format::TlgQoi
    } else if b.starts_with(tlgqoi::REF) {
        Format::TlgRef
    } else if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Format::Png
    } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Format::Jpeg
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Format::Gif
    } else if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        Format::Webp
    } else if texture::is_ktx(b) {
        Format::Ktx
    } else if b.starts_with(b"BM") && b.get(6..10) == Some(&[0; 4]) && u32_at(b, 14).is_some_and(|n| matches!(n, 12 | 40 | 52 | 56 | 108 | 124)) {
        Format::Bmp
    } else if b.starts_with(b"II\x2A\x00") || b.starts_with(b"MM\x00\x2A") {
        Format::Tiff
    } else if b.starts_with(b"DDS ") && b.len() >= 128 {
        Format::Dds
    } else if b.starts_with(b"qoif") && b.len() >= 14 {
        Format::Qoi
    } else if b.starts_with(&[0x76, 0x2F, 0x31, 0x01]) {
        Format::Exr
    } else if b.starts_with(b"#?RADIANCE") || b.starts_with(b"#?RGBE") {
        Format::Hdr
    } else if b.starts_with(b"farbfeld") {
        Format::Farbfeld
    } else if b.starts_with(b"8BPS") {
        Format::Psd
    } else if matches!(b.get(0..2), Some(b"P1" | b"P2" | b"P3" | b"P4" | b"P5" | b"P6" | b"P7")) && b.get(2).is_some_and(u8::is_ascii_whitespace) {
        Format::Pnm
    } else {
        match vnab_core::pe_icon::detect_icon(b)? {
            vnab_core::pe_icon::IconKind::Ico => Format::Ico,
            vnab_core::pe_icon::IconKind::Cur => Format::Cur,
        }
    })
}

/// 解码 Windows `.ico` / `.cur` 中的全部图像条目。
pub fn decode_icon(b: &[u8]) -> Result<Vec<IconFrame>> {
    let (_, entries) = vnab_core::pe_icon::parse_icon(b)?;
    let mut out = Vec::with_capacity(entries.len());
    for e in entries {
        let (image, bpp, png) = match e.payload {
            vnab_core::pe_icon::IconPayload::Rgba { width, height, bpp, pixels } => (Image { width, height, rgba: pixels }, bpp, false),
            vnab_core::pe_icon::IconPayload::Png(data) => {
                let i = image::load_from_memory_with_format(data, ImageFormat::Png)
                    .context(tr!("无法解码内嵌 PNG 图标", "cannot decode embedded PNG icon"))?
                    .to_rgba8();
                (Image { width: i.width(), height: i.height(), rgba: i.into_raw() }, 32, true)
            }
        };
        out.push(IconFrame { image, bpp, hotspot: e.hotspot, png });
    }
    Ok(out)
}

/// 尺寸（不解像素）。
pub fn size(b: &[u8]) -> Option<(u32, u32)> {
    let f = detect(b)?;
    match f.library() {
        None if f == Format::Ktx => texture::ktx_info(b).map(|i| (i.1, i.2)),
        None if matches!(f, Format::Ico | Format::Cur) => {
            let (_, entries) = vnab_core::pe_icon::parse_icon(b).ok()?;
            entries.iter().max_by_key(|e| u64::from(e.width) * u64::from(e.height)).map(|e| (e.width, e.height))
        }
        None if f == Format::Psd => {
            let h = u32::from_be_bytes(*b.get(14..)?.first_chunk()?);
            let w = u32::from_be_bytes(*b.get(18..)?.first_chunk()?);
            (w > 0 && h > 0).then_some((w, h))
        }
        None if matches!(f, Format::TlgMux | Format::TlgQoi | Format::TlgRef) => tlgqoi::header(b).ok().map(|h| (h.width, h.height)),
        None => tlg::header(b).ok().map(|h| (h.width, h.height)),
        Some(f) => image::ImageReader::with_format(Cursor::new(b), f).into_dimensions().ok(),
    }
}

/// 解码。
pub fn decode(b: &[u8]) -> Result<Image> {
    let f = detect(b).context(tr!("不是支持的图片格式", "not a known image"))?;
    match f.library() {
        None if f == Format::Ktx => {
            let i = texture::decode_ktx(b)?;
            Ok(Image { width: i.width, height: i.height, rgba: i.rgba })
        }
        None if matches!(f, Format::Ico | Format::Cur) => {
            let frames = decode_icon(b)?;
            frames
                .into_iter()
                .max_by_key(|fr| u64::from(fr.image.width) * u64::from(fr.image.height))
                .map(|fr| fr.image)
                .context(tr!("图标文件没有图像条目", "icon file contains no images"))
        }
        None if f == Format::Psd => {
            let doc = vnab_kit::psd::read(b)?;
            let rgba = doc.composite.context(tr!("PSD 缺少合成图像", "PSD has no composite image"))?;
            Ok(Image { width: doc.width, height: doc.height, rgba })
        }
        None if matches!(f, Format::TlgMux | Format::TlgQoi) => tlgqoi::decode(b),
        None if f == Format::TlgRef => bail!("{}", tr!("TLGref 需要游戏封包中的目标图片", "TLGref needs its target image in the game archives")),
        None => Ok(tlg::decode(b)?.image),
        Some(lib) => {
            let i = image::load_from_memory_with_format(b, lib).with_context(|| trf!("无法解码 {}", "cannot decode {}", f.name()))?.to_rgba8();
            Ok(Image { width: i.width(), height: i.height(), rgba: i.into_raw() })
        }
    }
}

/// 解码图像为单帧或多帧（支持动图 GIF、动态 WebP 与 APNG 保留每帧延迟）。
pub fn decode_frames(b: &[u8]) -> Result<Vec<vnab_core::browse::Frame>> {
    use image::AnimationDecoder as _;
    let collect = |iter: image::Frames<'_>| -> Result<Vec<vnab_core::browse::Frame>> {
        let mut out = Vec::new();
        for item in iter {
            let f = item?;
            let (num, den) = f.delay().numer_denom_ms();
            let delay_ms = if den > 0 { (f64::from(num) / f64::from(den)).round().max(1.0) as u32 } else { num };
            let buf = f.into_buffer();
            let (width, height) = buf.dimensions();
            out.push(vnab_core::browse::Frame { width, height, channels: 4, pixels: buf.into_raw(), delay_ms });
        }
        Ok(out)
    };
    if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        let dec = image::codecs::gif::GifDecoder::new(Cursor::new(b))?;
        let frames = collect(dec.into_frames())?;
        if !frames.is_empty() {
            return Ok(frames);
        }
    } else if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        if let Ok(dec) = image::codecs::webp::WebPDecoder::new(Cursor::new(b))
            && dec.has_animation()
        {
            let frames = collect(dec.into_frames())?;
            if !frames.is_empty() {
                return Ok(frames);
            }
        }
    } else if b.starts_with(b"\x89PNG\r\n\x1A\n")
        && let Ok(dec) = image::codecs::png::PngDecoder::new(Cursor::new(b))
        && dec.is_apng().unwrap_or(false)
        && let Ok(apng) = dec.apng()
    {
        let frames = collect(apng.into_frames())?;
        if !frames.is_empty() {
            return Ok(frames);
        }
    }
    let i = decode(b)?;
    Ok(vec![vnab_core::browse::Frame { width: i.width, height: i.height, channels: 4, pixels: i.rgba, delay_ms: 0 }])
}

fn check(i: &Image) -> Result<()> {
    let n = (i.width as usize).checked_mul(i.height as usize).and_then(|n| n.checked_mul(4));
    ensure!(n == Some(i.rgba.len()), "{}", tr!("像素数据和尺寸不匹配", "pixel data does not match the size"));
    Ok(())
}

/// 编码为 RGBA8 PNG。
pub fn to_png(i: &Image) -> Result<Vec<u8>> {
    check(i)?;
    write_png(i, png::ColorType::Rgba, png::BitDepth::Eight, &i.rgba, None)
}

fn write_png(i: &Image, color: png::ColorType, depth: png::BitDepth, data: &[u8], palette: Option<(Vec<u8>, Vec<u8>)>) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, i.width, i.height);
    enc.set_color(color);
    enc.set_depth(depth);
    if let Some((colors, alpha)) = palette {
        enc.set_palette(colors);
        if !alpha.is_empty() {
            enc.set_trns(alpha);
        }
    }
    let mut w = enc.write_header()?;
    w.write_image_data(data)?;
    w.finish()?;
    Ok(out)
}

/// PNG 的一块（连长度、类型、校验）。
struct Chunk<'a> {
    kind: [u8; 4],
    raw: &'a [u8],
}

/// PNG 的各块（到 IEND 为止）和 IEND 后面多出来的字节。块表坏了报错。
fn chunks(b: &[u8]) -> Result<(Vec<Chunk<'_>>, &[u8])> {
    let bad = || tr!("PNG 的块表已损坏", "the PNG chunk list is damaged");
    ensure!(b.starts_with(b"\x89PNG\r\n\x1a\n"), "{}", tr!("不是 PNG", "not a PNG"));
    let mut out = Vec::new();
    let mut at = 8usize;
    loop {
        let head = b.get(at..at + 8).with_context(bad)?;
        let n = u32::from_be_bytes(*head.first_chunk::<4>().with_context(bad)?) as usize;
        let raw = b.get(at..n.checked_add(12).and_then(|n| n.checked_add(at)).with_context(bad)?).with_context(bad)?;
        let kind: [u8; 4] = *head.get(4..8).and_then(|k| k.first_chunk::<4>()).with_context(bad)?;
        out.push(Chunk { kind, raw });
        at += raw.len();
        if &kind == b"IEND" {
            return Ok((out, b.get(at..).unwrap_or_default()));
        }
    }
}

/// PNG 的 oFFs（引擎读图时给出的 `offs_x`、`offs_y`；单位不管，引擎也不管）。没有的给 None；块表坏了报错。
pub fn png_offset(b: &[u8]) -> Result<Option<(i64, i64)>> {
    for c in chunks(b)?.0 {
        if &c.kind == b"oFFs" {
            let body = c.raw.get(8..c.raw.len() - 4).unwrap_or_default();
            ensure!(body.len() == 9, "{}", tr!("PNG 的 oFFs 块长度不对", "bad PNG oFFs chunk length"));
            let int = |k: usize| body.get(k..k + 4).and_then(|x| x.first_chunk::<4>()).map(|x| i64::from(i32::from_be_bytes(*x))).unwrap_or_default();
            return Ok(Some((int(0), int(4))));
        }
    }
    Ok(None)
}

/// PNG（可选写入 `oFFs` 像素偏移块，单位为像素）。
pub fn png_with_offset(i: &Image, offset: Option<(i32, i32)>) -> Result<Vec<u8>> {
    let base = to_png(i)?;
    let Some((x, y)) = offset else { return Ok(base) };
    let mut body = Vec::with_capacity(9);
    body.extend_from_slice(&x.to_be_bytes());
    body.extend_from_slice(&y.to_be_bytes());
    body.push(0); // 0 = 像素单位
    let mut crc = flate2::Crc::new();
    crc.update(b"oFFs");
    crc.update(&body);
    let mut chunk = Vec::with_capacity(21);
    chunk.extend_from_slice(&(body.len() as u32).to_be_bytes());
    chunk.extend_from_slice(b"oFFs");
    chunk.extend_from_slice(&body);
    chunk.extend_from_slice(&crc.sum().to_be_bytes());
    // 插在 IHDR（前 33 字节：8 字节签名 + 25 字节 IHDR）之后。
    ensure!(base.len() >= 33, "{}", tr!("PNG 数据不完整", "PNG data is incomplete"));
    let mut out = Vec::with_capacity(base.len() + chunk.len());
    out.extend_from_slice(&base[..33]);
    out.extend_from_slice(&chunk);
    out.extend_from_slice(&base[33..]);
    Ok(out)
}

/// 按给定调色板位深打包索引行（每行补齐到字节）。
fn pack_indexed_rows(index: &[u8], width: usize, height: usize, depth: usize) -> Vec<u8> {
    let mut data = Vec::with_capacity((width * depth).div_ceil(8) * height);
    for row in index.chunks(width.max(1)) {
        let mut byte = 0u8;
        let mut used = 0;
        for &v in row {
            byte |= v << (8 - depth - used);
            used += depth;
            if used == 8 {
                data.push(byte);
                (byte, used) = (0, 0);
            }
        }
        if used > 0 {
            data.push(byte);
        }
    }
    data
}

/// 调色板 PNG 写回：尺寸未变且所有像素都在原调色板内时原样保留调色板与同色序号（兼容领域图）；
/// 否则按 `vnab_kit::palette` 自动重建/量化调色板，或在含丰富半透明色时平滑升级为 RGBA8。
fn write_indexed(i: &Image, old: &[u8], info: &png::Info<'_>) -> Result<Vec<u8>> {
    let mut dec = png::Decoder::new(Cursor::new(old));
    dec.set_transformations(png::Transformations::IDENTITY);
    let mut r = dec.read_info()?;
    let mut buf = vec![0; r.output_buffer_size().context(tr!("PNG 太大", "PNG too large"))?];
    let frame = r.next_frame(&mut buf)?;
    let colors = info.palette.as_deref().context(tr!("调色板 PNG 没有调色板", "indexed PNG without a palette"))?.to_vec();
    let alpha = info.trns.as_deref().unwrap_or_default().to_vec();
    let entries: Vec<[u8; 4]> = colors.as_chunks::<3>().0.iter().enumerate().map(|(n, c)| [c[0], c[1], c[2], alpha.get(n).copied().unwrap_or(255)]).collect();
    let first: HashMap<[u8; 4], u8> = entries.iter().enumerate().rev().filter_map(|(n, c)| Some((*c, u8::try_from(n).ok()?))).collect();

    let depth = frame.bit_depth as usize;
    let same_dims = (frame.width, frame.height) == (i.width, i.height);
    let px = i.rgba.as_chunks::<4>().0;
    let mut missing = 0usize;
    let mut index = Vec::with_capacity(px.len());
    if same_dims {
        let mut before: Vec<u8> = Vec::with_capacity(px.len());
        for row in buf.chunks(frame.line_size.max(1)).take(frame.height as usize) {
            let all = row.iter().flat_map(|&v| (1..=8 / depth).map(move |n| ((usize::from(v) >> (8 - n * depth)) & ((1 << depth) - 1)) as u8));
            before.extend(all.take(frame.width as usize));
        }
        for (n, p) in px.iter().enumerate() {
            let same = before.get(n).copied().filter(|&o| entries.get(usize::from(o)) == Some(p));
            match same.or_else(|| first.get(p).copied()) {
                Some(idx) => index.push(idx),
                None => {
                    missing += 1;
                    break;
                }
            }
        }
    } else {
        for p in px {
            match first.get(p).copied() {
                Some(idx) => index.push(idx),
                None => {
                    missing += 1;
                    break;
                }
            }
        }
    }
    if missing == 0 {
        let data = pack_indexed_rows(&index, i.width as usize, i.height as usize, depth);
        return write_png(i, png::ColorType::Indexed, frame.bit_depth, &data, Some((colors, alpha)));
    }

    // 存在原调色板未包含的颜色：若全不透明则通过 vnab_kit::palette 确定性中位切分重建调色板；
    // 若含透明像素且去重后不超过 256 色则按精确 RGBA 调色板写回，否则升级为 RGBA8 避免失真。
    let max_orig = 1usize << depth;
    let opaque = px.iter().all(|p| p[3] == 255);
    if opaque {
        let pal = vnab_kit::palette::build_palette(&i.rgba, 256);
        let mapped = vnab_kit::palette::map_to_palette(&i.rgba, &pal);
        let (out_depth, out_bits) = if pal.len() <= max_orig { (frame.bit_depth, depth) } else { (png::BitDepth::Eight, 8) };
        let plte: Vec<u8> = pal.iter().flat_map(|c| *c).collect();
        let data = pack_indexed_rows(&mapped, i.width as usize, i.height as usize, out_bits);
        return write_png(i, png::ColorType::Indexed, out_depth, &data, Some((plte, Vec::new())));
    }

    let mut uniq: Vec<[u8; 4]> = Vec::new();
    let mut map: HashMap<[u8; 4], u8> = HashMap::new();
    let mut fits = true;
    for &p in px {
        if let std::collections::hash_map::Entry::Vacant(e) = map.entry(p) {
            if uniq.len() >= 256 {
                fits = false;
                break;
            }
            e.insert(uniq.len() as u8);
            uniq.push(p);
        }
    }
    if fits {
        let (out_depth, out_bits) = if uniq.len() <= max_orig { (frame.bit_depth, depth) } else { (png::BitDepth::Eight, 8) };
        let plte: Vec<u8> = uniq.iter().flat_map(|c| [c[0], c[1], c[2]]).collect();
        let mut trns: Vec<u8> = uniq.iter().map(|c| c[3]).collect();
        while trns.last() == Some(&255) {
            trns.pop();
        }
        let mapped: Vec<u8> = px.iter().map(|p| map.get(p).copied().unwrap_or(0)).collect();
        let data = pack_indexed_rows(&mapped, i.width as usize, i.height as usize, out_bits);
        return write_png(i, png::ColorType::Indexed, out_depth, &data, Some((plte, trns)));
    }

    write_png(i, png::ColorType::Rgba, png::BitDepth::Eight, &i.rgba, None)
}

/// PNG 写回：保留原颜色类型、位深与附加块；独立 PNG 允许调整尺寸，调色板 PNG 支持自动量化/升级。
fn png_like(i: &Image, old: &[u8]) -> Result<Vec<u8>> {
    let dec = png::Decoder::new(Cursor::new(old));
    let r = dec.read_info()?;
    let info = r.info();
    let (color, depth) = (info.color_type, info.bit_depth);
    let px = i.rgba.as_chunks::<4>().0;
    let opaque = px.iter().all(|p| p[3] == 255);
    let gray = px.iter().all(|p| p[0] == p[1] && p[1] == p[2]);
    let unfit =
        |what: &str| trf!("原图是{what}，修改后的图片无法装入原格式（有别的颜色或透明度）", "the original is {what}; the edited picture does not fit it");
    let color_key = color != png::ColorType::Indexed && info.trns.is_some();
    ensure!(!color_key, "{}", tr!("原图带透明色键（tRNS），不支持写回", "the original has a colour key (tRNS); writing back is not supported"));
    let eight = depth == png::BitDepth::Eight;
    let new = match color {
        png::ColorType::Indexed => write_indexed(i, old, info)?,
        _ if !eight => bail!("{}", trf!("原图是 {} 位深的 PNG，不支持写回", "the original is a {}-bit PNG; writing back is not supported", depth as u8)),
        png::ColorType::Grayscale => {
            ensure!(gray && opaque, "{}", unfit(tr!("灰度图", "grayscale")));
            write_png(i, color, depth, &px.iter().map(|p| p[0]).collect::<Vec<_>>(), None)?
        }
        png::ColorType::GrayscaleAlpha => {
            ensure!(gray, "{}", unfit(tr!("灰度图", "grayscale")));
            write_png(i, color, depth, &px.iter().flat_map(|p| [p[0], p[3]]).collect::<Vec<_>>(), None)?
        }
        png::ColorType::Rgb => {
            ensure!(opaque, "{}", unfit(tr!("不透明的图", "opaque")));
            write_png(i, color, depth, &px.iter().flat_map(|p| [p[0], p[1], p[2]]).collect::<Vec<_>>(), None)?
        }
        png::ColorType::Rgba => write_png(i, color, depth, &i.rgba, None)?,
    };
    // 新文件的 IHDR、PLTE、tRNS、IDAT、IEND，其余各块按原来的位置插回：PLTE 前、PLTE 和 IDAT 之间、IDAT 后。
    let (fresh, _) = chunks(&new)?;
    let (was, tail) = chunks(old)?;
    let own = |k: &[u8; 4]| matches!(k, b"IHDR" | b"PLTE" | b"tRNS" | b"IDAT" | b"IEND");
    let (mut early, mut middle, mut late) = (Vec::new(), Vec::new(), Vec::new());
    let (mut plte, mut idat) = (false, false);
    for c in &was {
        match &c.kind {
            b"PLTE" => plte = true,
            b"IDAT" => idat = true,
            k if own(k) => {}
            _ if idat => late.push(c.raw),
            _ if plte => middle.push(c.raw),
            _ => early.push(c.raw),
        }
    }
    let pick = |k: &[&[u8; 4]]| fresh.iter().filter(|c| k.contains(&&c.kind)).map(|c| c.raw).collect::<Vec<_>>();
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    for part in [pick(&[b"IHDR"]), early, pick(&[b"PLTE", b"tRNS"]), middle, pick(&[b"IDAT"]), late, pick(&[b"IEND"])] {
        part.iter().for_each(|raw| out.extend_from_slice(raw));
    }
    out.extend_from_slice(tail);
    Ok(out)
}

/// 编码 8 位调色板 BMP（BITMAPINFOHEADER + 256 色 BGRA 调色板 + 自底向上 4 字节对齐像素行）。
fn write_bmp8(i: &Image) -> Result<Vec<u8>> {
    ensure!(
        i.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255),
        "{}",
        tr!("原图是 8 位调色板 BMP，改后的图有透明度", "the original is an 8-bit paletted BMP; the edited picture has transparency")
    );
    let pal = vnab_kit::palette::build_palette(&i.rgba, 256);
    let indices = vnab_kit::palette::map_to_palette(&i.rgba, &pal);
    let w = usize::try_from(i.width)?;
    let h = usize::try_from(i.height)?;
    let stride = w.div_ceil(4) * 4;
    let pixel_bytes = stride.checked_mul(h).context(tr!("BMP 尺寸溢出", "BMP size overflow"))?;
    let data_offset = 14usize + 40 + 256 * 4;
    let file_size = u32::try_from(data_offset.checked_add(pixel_bytes).context(tr!("BMP 尺寸溢出", "BMP size overflow"))?)?;
    let image_size = u32::try_from(pixel_bytes)?;
    let mut out = Vec::with_capacity(data_offset + pixel_bytes);
    // BITMAPFILEHEADER（14 字节）
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&file_size.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(data_offset as u32).to_le_bytes());
    // BITMAPINFOHEADER（40 字节）
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&i32::try_from(i.width)?.to_le_bytes());
    out.extend_from_slice(&i32::try_from(i.height)?.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&image_size.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&256u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    // 256 项 BGRA 调色板
    for idx in 0..256 {
        if let Some(&[r, g, b]) = pal.get(idx) {
            out.extend_from_slice(&[b, g, r, 0]);
        } else {
            out.extend_from_slice(&[0, 0, 0, 0]);
        }
    }
    // 自底向上按 4 字节对齐填充行
    let pad = stride - w;
    for y in (0..h).rev() {
        let row = indices.get(y * w..(y + 1) * w).context(tr!("BMP 索引数据不足", "BMP index data truncated"))?;
        out.extend_from_slice(row);
        out.extend(std::iter::repeat_n(0u8, pad));
    }
    Ok(out)
}

/// BMP 的位数：BITMAPCOREHEADER（12 字节）在偏移 24，其余的头在 28；压缩方式在 30（core 头没有）。
fn bmp_bits(b: &[u8]) -> Result<(u32, u16, u32)> {
    let bad = || tr!("BMP 文件头已损坏", "damaged BMP header");
    let header = u32_at(b, 14).with_context(bad)?;
    let u16_at = |at: usize| b.get(at..at + 2).and_then(|x| x.first_chunk::<2>()).map(|x| u16::from_le_bytes(*x)).with_context(bad);
    Ok(if header == 12 { (header, u16_at(24)?, 0) } else { (header, u16_at(28)?, u32_at(b, 30).with_context(bad)?) })
}

/// 改过的图编回原来的格式（`old` 是原成员，定格式和头）。GIF 不写回。
pub fn encode_like(i: &Image, old: &[u8]) -> Result<Vec<u8>> {
    let f = detect(old).context(tr!("原来的成员不是图片", "the original member is not an image"))?;
    check(i)?;
    match f {
        Format::Tlg => tlg::encode_like(i, old),
        Format::Png => png_like(i, old),
        Format::Ktx => texture::encode_ktx_like(&texture::Image { width: i.width, height: i.height, rgba: i.rgba.clone() }, old),
        Format::TlgMux
        | Format::TlgQoi
        | Format::TlgRef
        | Format::Gif
        | Format::Ico
        | Format::Cur
        | Format::Tiff
        | Format::Tga
        | Format::Dds
        | Format::Qoi
        | Format::Pnm
        | Format::Hdr
        | Format::Exr
        | Format::Farbfeld
        | Format::Psd => {
            bail!("{}", trf!("{} 不支持写回", "{} cannot be written back", f.name()))
        }
        Format::Jpeg | Format::Bmp | Format::Webp => {
            let buf =
                image::RgbaImage::from_raw(i.width, i.height, i.rgba.clone()).context(tr!("像素数据和尺寸不匹配", "pixel data does not match the size"))?;
            let img = image::DynamicImage::ImageRgba8(buf);
            let mut out = Cursor::new(Vec::new());
            match f {
                // 支持不压缩的 8 位调色板、24 位、32 位 BMP（BITMAPINFOHEADER 系）；16 位、压缩或 core 头报错。
                Format::Bmp => match bmp_bits(old)? {
                    (h, 8, 0) if h >= 40 => return write_bmp8(i),
                    (h, 24, 0) if h >= 40 => {
                        ensure!(
                            i.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255),
                            "{}",
                            tr!("原图是 24 位 BMP，改后的图有透明度", "the original is a 24-bit BMP; the edited picture has transparency")
                        );
                        image::DynamicImage::ImageRgb8(img.to_rgb8()).write_to(&mut out, ImageFormat::Bmp)?;
                    }
                    (h, 32, 0 | 3) if h >= 40 => img.write_to(&mut out, ImageFormat::Bmp)?,
                    (h, bits, c) => bail!(
                        "{}",
                        trf!(
                            "原图是 {bits} 位的 BMP（头 {h} 字节、压缩方式 {c}），不支持写回",
                            "the original is a {bits}-bit BMP (header {h} bytes, compression {c}); writing back is not supported"
                        )
                    ),
                },
                // 无损。
                Format::Webp => img.write_to(&mut out, ImageFormat::WebP)?,
                _ => image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 100).encode_image(&img.to_rgb8())?,
            }
            Ok(out.into_inner())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture() -> Image {
        Image { width: 3, height: 4, rgba: (0..48u8).map(|i| if i % 4 == 3 { 255 - i } else { i * 5 }).collect() }
    }

    fn opaque() -> Image {
        let mut p = picture();
        p.rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|x| x[3] = 255);
        p
    }

    #[test]
    fn formats_round_trip() {
        let p = picture();
        let b = tlg::encode5(&p, 4).unwrap();
        assert_eq!((detect(&b[..32]), size(&b)), (Some(Format::Tlg), Some((3, 4))));
        assert_eq!(decode(&encode_like(&p, &b).unwrap()).unwrap(), p);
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
        let mut o = Cursor::new(Vec::new());
        img.write_to(&mut o, ImageFormat::Gif).unwrap();
        let gif = o.into_inner();
        assert_eq!((detect(&gif), size(&gif)), (Some(Format::Gif), Some((3, 4))));
        assert!(decode(&gif).is_ok() && encode_like(&p, &gif).is_err());
        let mut o = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img).to_rgb8().write_to(&mut o, ImageFormat::Jpeg).unwrap();
        let jpg = o.into_inner();
        assert_eq!(decode(&encode_like(&p, &jpg).unwrap()).unwrap().rgba.len(), 48);
        assert!(decode(b"nope").is_err() && detect(b"BMx").is_none() && encode_like(&p, b"nope").is_err());
        assert!(decode(&b[..40]).is_err() && decode(&png[..50]).is_err());
        let short = Image { width: 4, ..p };
        assert!(to_png(&short).is_err() && encode_like(&short, &png).is_err() && encode_like(&short, &b).is_err());
    }

    /// 颜色类型、位深、附加块照原来的；装不下、尺寸变了、块表坏了报错。
    #[test]
    fn png_keeps_type_and_chunks() {
        let o = opaque();
        let rgb: Vec<u8> = o.rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
        let rgb = write_png(&o, png::ColorType::Rgb, png::BitDepth::Eight, &rgb, None).unwrap();
        // 位移块：X=1、Y=2、单位 0；IDAT 后面再接一个 tEXt。解码器忽略校验不对的附加块。
        let off = b"\0\0\0\x09oFFs\0\0\0\x01\0\0\0\x02\0CRC!";
        let text = b"\0\0\0\x03tEXta\0bCRC!";
        let end = rgb.len() - 12;
        let old = [&rgb[..33], off, &rgb[33..end], text, &rgb[end..], b"tail"].concat();
        let new = encode_like(&o, &old).unwrap();
        assert_eq!((new[25], &new[33..33 + off.len()]), (2, &off[..]));
        assert!(new.ends_with(&[text.as_slice(), &rgb[end..], b"tail"].concat()));
        assert_eq!(decode(&new).unwrap(), o);
        assert_eq!(png_offset(&old).unwrap(), Some((1, 2)));
        assert_eq!(png_offset(&rgb).unwrap(), None);
        assert!(encode_like(&picture(), &old).is_err());
        assert!(chunks(&old[..40]).is_err() && png_offset(&old[..40]).is_err());
        // 独立 PNG 允许调整尺寸并保留附加块。
        let big = Image { width: 4, height: 3, rgba: vec![255; 48] };
        let resized = encode_like(&big, &old).unwrap();
        assert_eq!(decode(&resized).unwrap(), big);
        assert_eq!(png_offset(&resized).unwrap(), Some((1, 2)));
        // png_with_offset 写出可解析的 oFFs 块。
        let with_off = png_with_offset(&o, Some((-12, 34))).unwrap();
        assert_eq!(png_offset(&with_off).unwrap(), Some((-12, 34)));
        assert_eq!(decode(&with_off).unwrap(), o);

        let mut gray = opaque();
        gray.rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|p| *p = [p[0], p[0], p[0], 255]);
        let old = write_png(&gray, png::ColorType::Grayscale, png::BitDepth::Eight, &gray.rgba.iter().step_by(4).copied().collect::<Vec<_>>(), None).unwrap();
        assert_eq!(encode_like(&gray, &old).unwrap()[25], 0);
        assert!(encode_like(&o, &old).is_err());
        let ga: Vec<u8> = picture().rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[3]]).collect();
        let old = write_png(&gray, png::ColorType::GrayscaleAlpha, png::BitDepth::Eight, &ga, None).unwrap();
        let back = decode(&old).unwrap();
        assert_eq!(decode(&encode_like(&back, &old).unwrap()).unwrap(), back);
        // 16 位的不写。
        let deep = write_png(&gray, png::ColorType::Grayscale, png::BitDepth::Sixteen, &[0; 24], None).unwrap();
        assert!(encode_like(&decode(&deep).unwrap(), &deep).is_err());
    }

    /// 调色板：同色的两个号（1、2）各自不变，位深照原来的 2 位；不在调色板里的颜色报错。
    #[test]
    fn png_keeps_palette() {
        let mut old = Vec::new();
        let mut e = png::Encoder::new(&mut old, 5, 2);
        e.set_color(png::ColorType::Indexed);
        e.set_depth(png::BitDepth::Two);
        e.set_palette(vec![0, 0, 0, 9, 9, 9, 9, 9, 9, 7, 7, 7]);
        e.set_trns(vec![0]);
        let mut w = e.write_header().unwrap();
        w.write_image_data(&[0b00_01_10_11, 0b01_00_00_00, 0b10_10_00_00, 0b11_00_00_00]).unwrap();
        w.finish().unwrap();
        let mut p = decode(&old).unwrap();
        let indices = |b: &[u8]| {
            let mut d = png::Decoder::new(Cursor::new(b.to_vec()));
            d.set_transformations(png::Transformations::IDENTITY);
            let mut r = d.read_info().unwrap();
            let mut v = vec![0; r.output_buffer_size().unwrap()];
            r.next_frame(&mut v).unwrap();
            v
        };
        let new = encode_like(&p, &old).unwrap();
        assert_eq!((new[24], new[25], indices(&new)), (2, 3, indices(&old)));
        p.rgba[..4].copy_from_slice(&[9, 9, 9, 255]);
        let new = encode_like(&p, &old).unwrap();
        assert_eq!((decode(&new).unwrap(), indices(&new)[0] >> 6), (p.clone(), 1));
        // 新增原调色板未包含的颜色：自动重建调色板并无损还原像素。
        p.rgba[..4].copy_from_slice(&[200, 9, 9, 255]);
        let reindexed = encode_like(&p, &old).unwrap();
        assert_eq!(decode(&reindexed).unwrap(), p);
    }

    /// BMP：8 位调色板、24 位、32 位均支持写回；16 位、core 头报错。
    #[test]
    fn bmp_bits_by_header() {
        let p = opaque();
        let img = image::RgbImage::from_raw(3, 4, p.rgba.as_chunks::<4>().0.iter().flat_map(|x| [x[0], x[1], x[2]]).collect()).unwrap();
        let mut o = Cursor::new(Vec::new());
        img.write_to(&mut o, ImageFormat::Bmp).unwrap();
        let b = o.into_inner();
        assert_eq!(bmp_bits(&b).unwrap().1, 24);
        assert_eq!(decode(&encode_like(&p, &b).unwrap()).unwrap(), p);
        assert!(encode_like(&picture(), &b).is_err());
        // 8 位调色板 BMP 写回并无损解码。
        let mut eight = b.clone();
        eight[28] = 8;
        let bmp8 = encode_like(&p, &eight).unwrap();
        assert_eq!(bmp_bits(&bmp8).unwrap().1, 8);
        assert_eq!(decode(&bmp8).unwrap(), p);
        assert!(encode_like(&picture(), &eight).is_err());
        // 16 位与 core 头拒绝。
        let mut sixteen = b.clone();
        sixteen[28] = 16;
        assert!(encode_like(&p, &sixteen).is_err());
        let mut core = b.clone();
        core[14] = 12;
        core[24] = 24;
        assert_eq!(bmp_bits(&core).unwrap(), (12, 24, 0));
        assert!(encode_like(&p, &core).is_err());
    }

    /// 独立 `.ktx` 按原压缩格式写回。
    #[test]
    fn ktx_write_back_round_trips() {
        // 构造一个合法的 4×4 RGBA8888 KTX1（glInternalFormat = 0x8058 = GL_RGBA8, glFormat = 0x1908 = GL_RGBA, glType = 0x1401 = GL_UNSIGNED_BYTE）。
        let mut ktx = Vec::new();
        ktx.extend_from_slice(b"\xABKTX 11\xBB\r\n\x1A\n");
        for v in [
            0x0403_0201u32, // endianness
            0x1401,         // glType (UNSIGNED_BYTE)
            1,              // glTypeSize
            0x1908,         // glFormat (RGBA)
            0x8058,         // glInternalFormat (RGBA8)
            0x1908,         // glBaseInternalFormat
            4,              // pixelWidth
            4,              // pixelHeight
            0,              // pixelDepth
            0,              // numberOfArrayElements
            1,              // numberOfFaces
            1,              // numberOfMipmapLevels
            0,              // bytesOfKeyValueData
            64,             // imageSize
        ] {
            ktx.extend_from_slice(&v.to_le_bytes());
        }
        ktx.extend([10, 20, 30, 255].repeat(16));
        assert_eq!(detect(&ktx), Some(Format::Ktx));
        let edited = Image { width: 4, height: 4, rgba: [40, 50, 60, 255].repeat(16) };
        let back = encode_like(&edited, &ktx).unwrap();
        assert_eq!(detect(&back), Some(Format::Ktx));
        assert_eq!(decode(&back).unwrap(), edited);
    }
}
