//! 通用媒体二进制元数据检视器（零引擎耦合、纯只读）：
//! 完整扫描 PNG / APNG、JPEG、GIF、WebP、BMP、TGA、ICO / CUR、PSD、WAV、OGG 等标准文件的
//! 文件头、全部块（chunks）、调色板、DPI、色彩描述、EXIF / XMP / ICC / 文本标签、参考线与未知保留块。

use std::io::Read as _;

use vnab_core::inspect::{CanvasGuide, GuideKind, InspectReport, MetaSection, hex_preview};

fn u16_be(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_be_bytes(*b.get(i..)?.first_chunk()?))
}
fn u32_be(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes(*b.get(i..)?.first_chunk()?))
}
fn u16_le(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(*b.get(i..)?.first_chunk()?))
}
fn u32_le(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*b.get(i..)?.first_chunk()?))
}
fn i32_le(b: &[u8], i: usize) -> Option<i32> {
    Some(i32::from_le_bytes(*b.get(i..)?.first_chunk()?))
}

fn rd_u16_be(b: &[u8], i: usize) -> u16 {
    u16::from_be_bytes([b[i], b[i + 1]])
}
fn rd_u32_be(b: &[u8], i: usize) -> u32 {
    u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}
fn rd_i32_be(b: &[u8], i: usize) -> i32 {
    i32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}
fn rd_u16_le(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn rd_u32_le(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

fn inflate_zlib_limited(data: &[u8], max_out: usize) -> Option<Vec<u8>> {
    let mut dec = flate2::read::ZlibDecoder::new(data);
    let mut out = Vec::new();
    dec.by_ref().take(max_out as u64).read_to_end(&mut out).ok()?;
    Some(out)
}

/// 按文件字节魔数自动识别并产出完整结构化检视报告；不认识的格式返回 `None`。
#[must_use]
pub fn inspect_bytes(name: &str, bytes: &[u8]) -> Option<InspectReport> {
    if bytes.starts_with(b"\x89PNG\r\n\x1A\n") {
        inspect_png(bytes)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        inspect_jpeg(bytes)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        inspect_gif(bytes)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        inspect_webp(bytes)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
        crate::audio::inspect_wav(bytes, None)
    } else if bytes.starts_with(b"OggS") && !vnab_core::media::is_ogg_video(bytes) {
        crate::audio::inspect_ogg(bytes)
    } else if bytes.starts_with(b"BM") && bytes.len() >= 26 {
        inspect_bmp(bytes)
    } else if bytes.starts_with(b"8BPS") {
        inspect_psd(bytes)
    } else if vnab_core::pe_icon::detect_icon(bytes).is_some() {
        inspect_ico(bytes)
    } else if bytes.starts_with(b"II\x2A\x00") || bytes.starts_with(b"MM\x00\x2A") || bytes.starts_with(b"II\x2B\x00") || bytes.starts_with(b"MM\x00\x2B") {
        inspect_tiff(bytes)
    } else if bytes.starts_with(b"DDS ") && bytes.len() >= 128 {
        inspect_dds(bytes)
    } else if bytes.starts_with(b"qoif") && bytes.len() >= 14 {
        inspect_qoi(bytes)
    } else if bytes.starts_with(&[0x76, 0x2F, 0x31, 0x01]) && bytes.len() >= 8 {
        inspect_exr(bytes)
    } else if bytes.starts_with(b"#?RADIANCE") || bytes.starts_with(b"#?RGBE") {
        inspect_hdr(bytes)
    } else if bytes.starts_with(b"farbfeld") && bytes.len() >= 16 {
        inspect_farbfeld(bytes)
    } else if bytes.starts_with(b"\xABKTX 11\xBB\r\n\x1A\n") || bytes.starts_with(b"\xABKTX 20\xBB\r\n\x1A\n") {
        inspect_ktx(bytes)
    } else if matches!(bytes.get(0..2), Some(b"P1" | b"P2" | b"P3" | b"P4" | b"P5" | b"P6" | b"P7")) && bytes.get(2).is_some_and(u8::is_ascii_whitespace) {
        inspect_pnm(bytes)
    } else if (bytes.len() >= 26 && &bytes[bytes.len() - 18..] == b"TRUEVISION-XFILE.\0") || (name.to_ascii_lowercase().ends_with(".tga") && bytes.len() >= 18)
    {
        inspect_tga(bytes)
    } else {
        None
    }
}

/// 完整解析 PNG / APNG 所有块：`IHDR`/`PLTE`/`tRNS`/`pHYs`/`gAMA`/`cHRM`/`sRGB`/`iCCP`/`oFFs`/`bKGD`/`tIME`/`tEXt`/`iTXt`/`zTXt`/`acTL`/`fcTL` 及未知块。
#[must_use]
pub fn inspect_png(bytes: &[u8]) -> Option<InspectReport> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1A\n") {
        return None;
    }
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("image_header", tr!("PNG 文件头（IHDR）", "PNG Header (IHDR)"));
    let mut chunks = MetaSection::new("chunks", tr!("PNG 数据块列表", "PNG Chunks"));
    let mut texts = MetaSection::new("tags", tr!("PNG 文本与色彩元数据", "PNG Text & Color Metadata"));
    let mut xmp_sec = MetaSection::new("xmp", tr!("XMP 元数据（Adobe XMP）", "XMP Metadata (Adobe XMP)"));
    let mut anim = MetaSection::new("animation", tr!("APNG 动画控制", "APNG Animation"));

    let mut palette_rgb: Option<Vec<[u8; 3]>> = None;
    let mut trns_alpha: Option<Vec<u8>> = None;
    let mut color_type = 6u8;
    let mut idat_count = 0usize;
    let mut idat_bytes = 0usize;
    let mut fdat_count = 0usize;
    let mut fctl_count = 0usize;
    let mut pos = 8usize;
    let mut saw_iend = false;

    while pos + 12 <= bytes.len() {
        let len = u32_be(bytes, pos)? as usize;
        let tag = &bytes[pos + 4..pos + 8];
        let body_start = pos + 8;
        let body_end = body_start.saturating_add(len);
        if body_end + 4 > bytes.len() {
            chunks.push_warn(String::from_utf8_lossy(tag).into_owned(), format!("offset 0x{pos:X}, declared {len} B (truncated)"), None);
            rep.warnings.push(tr!("PNG 数据块被截断", "Truncated PNG chunk").to_owned());
            break;
        }
        let body = &bytes[body_start..body_end];
        let tag_str = String::from_utf8_lossy(tag).into_owned();
        match tag {
            b"IHDR" if body.len() >= 13 => {
                let w = rd_u32_be(body, 0);
                let h = rd_u32_be(body, 4);
                let depth = body[8];
                color_type = body[9];
                let comp = body[10];
                let filt = body[11];
                let inter = body[12];
                let ct_name = match color_type {
                    0 => tr!("灰度 (0)", "Grayscale (0)"),
                    2 => "RGB (2)",
                    3 => tr!("索引调色板 (3)", "Indexed (3)"),
                    4 => tr!("灰度 + Alpha (4)", "Grayscale + Alpha (4)"),
                    6 => "RGBA (6)",
                    _ => tr!("未知色彩类型", "Unknown color type"),
                };
                hdr.push(tr!("尺寸", "Dimensions"), format!("{w}×{h}"));
                hdr.push(tr!("色彩类型", "Color type"), ct_name);
                hdr.push(tr!("位深", "Bit depth"), format!("{depth} bit"));
                hdr.push(tr!("压缩 / 滤波", "Compression / Filter"), format!("{comp} / {filt}"));
                hdr.push(tr!("隔行扫描", "Interlace"), if inter == 1 { "Adam7 (1)" } else { tr!("无 (0)", "None (0)") });
                rep.color_summary = Some(format!("{ct_name} · {depth}-bit"));
                chunks.push("IHDR", format!("13 B @ 0x{pos:X}"));
            }
            b"IHDR" => {
                chunks.push_warn("IHDR", format!("{} B @ 0x{pos:X} (truncated, expected 13 B)", body.len()), None);
                rep.warnings.push(tr!("PNG IHDR 块截断", "Truncated PNG IHDR chunk").to_owned());
            }
            b"PLTE" => {
                let entries = body.len() / 3;
                let mut pal = Vec::with_capacity(entries);
                for &c in body.as_chunks::<3>().0 {
                    pal.push(c);
                }
                palette_rgb = Some(pal);
                hdr.push(tr!("调色板项数", "Palette entries"), entries.to_string());
                chunks.push("PLTE", format!("{} B ({entries} entries)", body.len()));
            }
            b"tRNS" => {
                if color_type == 3 {
                    trns_alpha = Some(body.to_vec());
                    hdr.push(tr!("透明索引表 (tRNS)", "Alpha palette (tRNS)"), format!("{} entries", body.len()));
                } else {
                    texts.push("tRNS", hex_preview(body, 16));
                }
                chunks.push("tRNS", format!("{} B", body.len()));
            }
            b"pHYs" if body.len() >= 9 => {
                let x = rd_u32_be(body, 0);
                let y = rd_u32_be(body, 4);
                let unit = body[8];
                if unit == 1 && x > 0 && y > 0 {
                    let dx = f64::from(x) * 0.0254;
                    let dy = f64::from(y) * 0.0254;
                    rep.dpi = Some((dx, dy));
                    texts.push(tr!("分辨率 (pHYs)", "Resolution (pHYs)"), format!("{dx:.1} × {dy:.1} DPI ({x}×{y} px/m)"));
                } else {
                    texts.push(tr!("像素宽高比 (pHYs)", "Pixel aspect (pHYs)"), format!("{x}:{y} (unit={unit})"));
                }
                chunks.push("pHYs", format!("9 B ({x}×{y}, unit={unit})"));
            }
            b"pHYs" => {
                chunks.push_warn("pHYs", format!("{} B (truncated, expected 9 B)", body.len()), None);
            }
            b"oFFs" if body.len() >= 9 => {
                let ox = rd_i32_be(body, 0);
                let oy = rd_i32_be(body, 4);
                let unit = if body[8] == 1 { "μm" } else { "px" };
                texts.push(tr!("画布偏移 (oFFs)", "Image offset (oFFs)"), format!("({ox}, {oy}) {unit}"));
                rep.guides.push(CanvasGuide {
                    label: format!("oFFs ({ox}, {oy}) {unit}"),
                    left: i64::from(ox),
                    top: i64::from(oy),
                    width: 0,
                    height: 0,
                    kind: GuideKind::Origin,
                });
                chunks.push("oFFs", format!("9 B ({ox}, {oy} {unit})"));
            }
            b"oFFs" => {
                chunks.push_warn("oFFs", format!("{} B (truncated, expected 9 B)", body.len()), None);
            }
            b"gAMA" if body.len() >= 4 => {
                let g = f64::from(rd_u32_be(body, 0)) / 100_000.0;
                texts.push("Gamma (gAMA)", format!("{g:.5} (1/{:.2})", if g > 0.0 { 1.0 / g } else { 0.0 }));
                chunks.push("gAMA", "4 B");
            }
            b"gAMA" => {
                chunks.push_warn("gAMA", format!("{} B (truncated, expected 4 B)", body.len()), None);
            }
            b"sRGB" if !body.is_empty() => {
                let intent = match body[0] {
                    0 => "Perceptual (0)",
                    1 => "Relative colorimetric (1)",
                    2 => "Saturation (2)",
                    3 => "Absolute colorimetric (3)",
                    n => {
                        texts.push("sRGB", format!("unknown intent {n}"));
                        ""
                    }
                };
                if !intent.is_empty() {
                    texts.push("sRGB", intent);
                }
                chunks.push("sRGB", "1 B");
            }
            b"sRGB" => {
                chunks.push_warn("sRGB", "0 B (truncated, expected 1 B)", None);
            }
            b"iCCP" => {
                if let Some(nul) = body.iter().position(|&b| b == 0)
                    && let Some(&method) = body.get(nul + 1)
                {
                    let pname = String::from_utf8_lossy(&body[..nul]).into_owned();
                    let comp_len = body.len().saturating_sub(nul + 2);
                    texts.push(tr!("ICC 色彩配置 (iCCP)", "ICC Profile (iCCP)"), format!("{pname} (method={method}, {comp_len} B zlib)"));
                    chunks.push("iCCP", format!("{} B", body.len()));
                } else {
                    chunks.push_warn("iCCP", format!("{} B (truncated header)", body.len()), None);
                }
            }
            b"cHRM" if body.len() >= 32 => {
                let vals: Vec<String> = (0..8).map(|i| format!("{:.4}", f64::from(rd_u32_be(body, i * 4)) / 100_000.0)).collect();
                texts.push("cHRM", format!("W({},{}) R({},{}) G({},{}) B({},{})", vals[0], vals[1], vals[2], vals[3], vals[4], vals[5], vals[6], vals[7]));
                chunks.push("cHRM", "32 B");
            }
            b"cHRM" => {
                chunks.push_warn("cHRM", format!("{} B (truncated, expected 32 B)", body.len()), None);
            }
            b"bKGD" => {
                texts.push(tr!("背景色 (bKGD)", "Background (bKGD)"), hex_preview(body, 12));
                chunks.push("bKGD", format!("{} B", body.len()));
            }
            b"tIME" if body.len() >= 7 => {
                let yr = rd_u16_be(body, 0);
                texts.push(
                    tr!("修改时间 (tIME)", "Modified (tIME)"),
                    format!("{yr:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC", body[2], body[3], body[4], body[5], body[6]),
                );
                chunks.push("tIME", "7 B");
            }
            b"tIME" => {
                chunks.push_warn("tIME", format!("{} B (truncated, expected 7 B)", body.len()), None);
            }
            b"eXIf" => {
                parse_exif_into(body, &mut texts, &mut rep);
                chunks.push("eXIf", format!("{} B", body.len()));
            }
            b"tEXt" => {
                if let Some(nul) = body.iter().position(|&b| b == 0) {
                    let k = String::from_utf8_lossy(&body[..nul]).into_owned();
                    let v = String::from_utf8_lossy(&body[nul + 1..]).into_owned();
                    push_png_text_chunk("tEXt", &k, &v, &mut texts, &mut xmp_sec, &mut rep);
                }
                chunks.push("tEXt", format!("{} B", body.len()));
            }
            b"zTXt" => {
                if let Some(nul) = body.iter().position(|&b| b == 0)
                    && let Some(z) = body.get(nul + 2..)
                {
                    let k = String::from_utf8_lossy(&body[..nul]).into_owned();
                    let decoded =
                        inflate_zlib_limited(z, 256 << 10).map(|d| String::from_utf8_lossy(&d).into_owned()).unwrap_or_else(|| format!("<zlib {} B>", z.len()));
                    push_png_text_chunk("zTXt", &k, &decoded, &mut texts, &mut xmp_sec, &mut rep);
                    chunks.push("zTXt", format!("{} B", body.len()));
                } else {
                    chunks.push_warn("zTXt", format!("{} B (truncated)", body.len()), None);
                }
            }
            b"iTXt" => {
                if let Some(nul) = body.iter().position(|&b| b == 0)
                    && let Some(&flag) = body.get(nul + 1)
                    && let Some(after_m) = body.get(nul + 3..)
                {
                    let k = String::from_utf8_lossy(&body[..nul]).into_owned();
                    if let Some(lang_end) = after_m.iter().position(|&b| b == 0)
                        && let Some(after_lang) = after_m.get(lang_end + 1..)
                        && let Some(tk_end) = after_lang.iter().position(|&b| b == 0)
                        && let Some(val_bytes) = after_lang.get(tk_end + 1..)
                    {
                        let val = if flag == 1 {
                            inflate_zlib_limited(val_bytes, 256 << 10)
                                .map(|d| String::from_utf8_lossy(&d).into_owned())
                                .unwrap_or_else(|| format!("<zlib {} B>", val_bytes.len()))
                        } else {
                            String::from_utf8_lossy(val_bytes).into_owned()
                        };
                        push_png_text_chunk("iTXt", &k, &val, &mut texts, &mut xmp_sec, &mut rep);
                        chunks.push("iTXt", format!("{} B", body.len()));
                    } else {
                        chunks.push_warn("iTXt", format!("{} B (truncated)", body.len()), None);
                    }
                } else {
                    chunks.push_warn("iTXt", format!("{} B (truncated)", body.len()), None);
                }
            }
            b"acTL" if body.len() >= 8 => {
                let nframes = rd_u32_be(body, 0);
                let nplays = rd_u32_be(body, 4);
                anim.push(tr!("APNG 帧数", "APNG frames"), nframes.to_string());
                anim.push(tr!("循环次数", "Loop count"), if nplays == 0 { tr!("无限 (0)", "Infinite (0)").to_owned() } else { nplays.to_string() });
                chunks.push("acTL", format!("8 B ({nframes} frames, plays={nplays})"));
            }
            b"acTL" => {
                chunks.push_warn("acTL", format!("{} B (truncated, expected 8 B)", body.len()), None);
            }
            b"fcTL" if body.len() >= 26 => {
                fctl_count += 1;
                if fctl_count <= 32 {
                    let seq = rd_u32_be(body, 0);
                    let w = rd_u32_be(body, 4);
                    let h = rd_u32_be(body, 8);
                    let x = rd_u32_be(body, 12);
                    let y = rd_u32_be(body, 16);
                    let d_num = rd_u16_be(body, 20);
                    let d_den = match rd_u16_be(body, 22) {
                        0 => 100, // APNG 规范：分母 0 定义为 1/100 秒
                        d => d,
                    };
                    let disp = body[24];
                    let blend = body[25];
                    anim.push(
                        format!("fcTL #{seq}"),
                        format!("{w}×{h} @ ({x},{y}) · {:.1} ms · disp={disp} · blend={blend}", f64::from(d_num) * 1000.0 / f64::from(d_den)),
                    );
                }
            }
            b"fcTL" => {
                chunks.push_warn("fcTL", format!("{} B (truncated, expected 26 B)", body.len()), None);
            }
            b"fdAT" => {
                fdat_count += 1;
            }
            b"IDAT" => {
                idat_count += 1;
                idat_bytes += body.len();
            }
            b"IEND" => {
                chunks.push("IEND", format!("0 B @ 0x{pos:X}"));
                saw_iend = true;
                pos = body_end + 4;
                break;
            }
            _ => {
                chunks.push_detail(&tag_str, format!("{} B @ 0x{pos:X}", body.len()), hex_preview(body, 24));
            }
        }
        pos = body_end + 4;
    }
    if idat_count > 0 {
        chunks.push("IDAT", format!("{idat_count} chunks · {idat_bytes} B"));
    }
    if fctl_count > 0 || fdat_count > 0 {
        chunks.push("fcTL / fdAT", format!("{fctl_count} fcTL · {fdat_count} fdAT"));
    }
    if saw_iend && pos < bytes.len() {
        let extra = bytes.len() - pos;
        chunks.push_warn(tr!("IEND 后附加字节", "Trailing bytes after IEND"), format!("{extra} B"), Some(hex_preview(&bytes[pos..], 24)));
    }
    if let Some(pal) = palette_rgb {
        let rgba: Vec<[u8; 4]> =
            pal.into_iter().enumerate().map(|(i, [r, g, b])| [r, g, b, trns_alpha.as_ref().and_then(|t| t.get(i).copied()).unwrap_or(255)]).collect();
        rep.palette = Some(rgba);
    }
    rep.push_section(hdr);
    rep.push_section(texts);
    rep.push_section(xmp_sec);
    rep.push_section(anim);
    rep.push_section(chunks);
    Some(rep)
}

/// 解析 PNG 文本块（`tEXt`/`zTXt`/`iTXt`）：
/// - Adobe XMP（`XML:com.adobe.xmp` 或 XMP XML 包）交由结构化 XMP 解析器拆解为独立分组；
/// - ImageMagick `Raw profile type <kind>` 十六进制块解码后按 EXIF / XMP 结构化解析，其余以字节摘要+悬停十六进制呈现；
/// - 普通文本块保留完整语义（超长或多行时在主行折叠单行并在悬停详情里保留全文）。
fn push_png_text_chunk(kind: &str, key: &str, val: &str, texts: &mut MetaSection, xmp_sec: &mut MetaSection, rep: &mut InspectReport) {
    if key.eq_ignore_ascii_case("XML:com.adobe.xmp") || crate::xmp::looks_like_xmp(val) {
        if !crate::xmp::parse_xmp_into(val, xmp_sec, rep) {
            texts.push_detail(format!("{kind}/{key}"), format!("XMP ({} B)", val.len()), crate::xmp::collapse_line(val, 400));
        }
        return;
    }
    if let Some(raw_kind) = key.strip_prefix("Raw profile type ").or_else(|| key.strip_prefix("raw profile type "))
        && let Some(raw) = decode_raw_profile_hex(val)
    {
        if raw_kind.eq_ignore_ascii_case("exif") {
            let tiff = raw.strip_prefix(b"Exif\0\0").unwrap_or(&raw);
            parse_exif_into(tiff, texts, rep);
            return;
        }
        if raw_kind.eq_ignore_ascii_case("xmp") {
            let text = String::from_utf8_lossy(&raw);
            if crate::xmp::parse_xmp_into(&text, xmp_sec, rep) {
                return;
            }
        }
        texts.push_detail(format!("{kind}/{key}"), format!("{raw_kind} ({} B)", raw.len()), hex_preview(&raw, 32));
        return;
    }
    let trimmed = val.trim();
    let compact = crate::xmp::collapse_line(trimmed, 140);
    if compact != trimmed {
        texts.push_detail(format!("{kind}/{key}"), compact, trimmed);
    } else {
        texts.push(format!("{kind}/{key}"), trimmed);
    }
}

/// 解码 ImageMagick 在 PNG `tEXt`/`zTXt` 中写入的 `Raw profile type <kind>` 十六进制载荷。
fn decode_raw_profile_hex(text: &str) -> Option<Vec<u8>> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let _kind = lines.next()?;
    let declared: usize = lines.next()?.parse().ok()?;
    let hex_chars: Vec<u8> = lines.flat_map(|l| l.bytes()).filter(|b| !b.is_ascii_whitespace()).collect();
    if hex_chars.len() < 2 || !hex_chars.len().is_multiple_of(2) {
        return None;
    }
    let hex_val = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    let mut out = Vec::with_capacity(declared.min(hex_chars.len() / 2));
    for pair in hex_chars.as_chunks::<2>().0 {
        let hi = hex_val(pair[0])?;
        let lo = hex_val(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

/// 扫描 JPEG 全部标记段：`SOF0/1/2`、`APP0`(JFIF)、`APP1`(EXIF/XMP)、`APP2`(ICC)、`COM`、`DQT`/`DHT`。
#[must_use]
pub fn inspect_jpeg(bytes: &[u8]) -> Option<InspectReport> {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("image_header", tr!("JPEG 编码参数", "JPEG Coding Parameters"));
    let mut tags = MetaSection::new("tags", tr!("JPEG 元数据（JFIF / EXIF / ICC / COM）", "JPEG Metadata (JFIF / EXIF / ICC / COM)"));
    let mut xmp_sec = MetaSection::new("xmp", tr!("XMP 元数据（Adobe XMP）", "XMP Metadata (Adobe XMP)"));
    let mut segs = MetaSection::new("chunks", tr!("JPEG 标记段", "JPEG Segments"));
    let mut pos = 2usize;
    let mut dqt = 0usize;
    let mut dht = 0usize;
    while pos + 2 <= bytes.len() {
        if bytes[pos] != 0xFF {
            pos += 1;
            continue;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;
        if marker == 0xD9 {
            segs.push("EOI (FFD9)", format!("@ 0x{:X}", pos - 2));
            break;
        }
        if marker == 0x00 || (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
            continue;
        }
        if marker == 0xDA {
            match u16_be(bytes, pos) {
                Some(slen) => {
                    segs.push("SOS (FFDA)", format!("header {slen} B @ 0x{:X}", pos - 2));
                }
                None => {
                    segs.push_warn("SOS (FFDA)", format!("truncated @ 0x{:X}", pos - 2), None);
                }
            }
            break;
        }
        let Some(slen) = u16_be(bytes, pos).map(usize::from) else {
            segs.push_warn(format!("FF{marker:02X}"), "truncated segment length", None);
            break;
        };
        if slen < 2 || pos + slen > bytes.len() {
            segs.push_warn(format!("FF{marker:02X}"), format!("truncated segment ({slen} B)"), None);
            break;
        }
        let body = &bytes[pos + 2..pos + slen];
        match marker {
            0xC0..=0xC3 if body.len() >= 6 => {
                let kind = match marker {
                    0xC0 => "Baseline DCT (SOF0)",
                    0xC1 => "Extended Sequential (SOF1)",
                    0xC2 => "Progressive DCT (SOF2)",
                    _ => "Lossless (SOF3)",
                };
                let prec = body[0];
                let h = rd_u16_be(body, 1);
                let w = rd_u16_be(body, 3);
                let comps = body[5] as usize;
                let sub = if comps == 3 && body.len() >= 15 {
                    let y_h = body[7] >> 4;
                    let y_v = body[7] & 0x0F;
                    match (y_h, y_v) {
                        (1, 1) => "4:4:4",
                        (2, 1) => "4:2:2",
                        (2, 2) => "4:2:0",
                        (1, 2) => "4:4:0",
                        _ => "custom",
                    }
                } else if comps == 1 {
                    "Grayscale"
                } else {
                    ""
                };
                hdr.push(tr!("编码模式", "Coding mode"), kind);
                hdr.push(tr!("尺寸", "Dimensions"), format!("{w}×{h}"));
                hdr.push(tr!("采样精度 / 分量", "Precision / Components"), format!("{prec}-bit · {comps} ch"));
                if !sub.is_empty() {
                    hdr.push(tr!("色度子采样", "Chroma subsampling"), sub);
                }
                rep.color_summary = Some(if sub.is_empty() { format!("{comps} ch · {prec}-bit") } else { format!("YCbCr {sub} · {prec}-bit") });
                segs.push(format!("SOF (FF{marker:02X})"), format!("{slen} B"));
            }
            0xC0..=0xC3 => {
                segs.push_warn(format!("SOF (FF{marker:02X})"), format!("{} B (truncated)", body.len()), None);
            }
            0xE0 if body.starts_with(b"JFIF\0") && body.len() >= 14 => {
                let v_maj = body[5];
                let v_min = body[6];
                let units = body[7];
                let xd = rd_u16_be(body, 8);
                let yd = rd_u16_be(body, 10);
                let u_str = match units {
                    1 => {
                        if xd > 0 && yd > 0 {
                            rep.dpi = Some((f64::from(xd), f64::from(yd)));
                        }
                        "DPI"
                    }
                    2 => {
                        if xd > 0 && yd > 0 {
                            rep.dpi = Some((f64::from(xd) * 2.54, f64::from(yd) * 2.54));
                        }
                        "px/cm"
                    }
                    _ => "aspect",
                };
                tags.push("JFIF", format!("v{v_maj}.{v_min:02} · {xd}×{yd} {u_str}"));
                segs.push("APP0 (JFIF)", format!("{slen} B"));
            }
            0xE1 => {
                if let Some(exif) = body.strip_prefix(b"Exif\0\0") {
                    parse_exif_into(exif, &mut tags, &mut rep);
                    segs.push("APP1 (Exif)", format!("{slen} B"));
                } else if let Some(xmp) = body.strip_prefix(b"http://ns.adobe.com/xap/1.0/\0") {
                    let text = String::from_utf8_lossy(xmp);
                    if !crate::xmp::parse_xmp_into(&text, &mut xmp_sec, &mut rep) {
                        tags.push_detail("XMP", format!("{} B", xmp.len()), crate::xmp::collapse_line(&text, 400));
                    }
                    segs.push("APP1 (XMP)", format!("{slen} B"));
                } else {
                    segs.push("APP1", format!("{slen} B"));
                }
            }
            0xE2 if body.starts_with(b"ICC_PROFILE\0") && body.len() >= 14 => {
                let seq = body[12];
                let total = body[13];
                tags.push(tr!("ICC 色彩配置", "ICC Profile"), format!("part {seq}/{total} ({} B)", body.len() - 14));
                segs.push("APP2 (ICC)", format!("{slen} B"));
            }
            0xE2 if body.starts_with(b"ICC_PROFILE\0") => {
                segs.push_warn("APP2 (ICC)", format!("{} B (truncated)", body.len()), None);
            }
            0xEE if body.starts_with(b"Adobe") && body.len() >= 12 => {
                let tr_code = body[11];
                let tr_name = match tr_code {
                    0 => "RGB / CMYK (0)",
                    1 => "YCbCr (1)",
                    2 => "YCCK (2)",
                    _ => "Unknown",
                };
                tags.push("Adobe APP14", format!("transform = {tr_name}"));
                segs.push("APP14 (Adobe)", format!("{slen} B"));
            }
            0xFE => {
                tags.push(tr!("注释 (COM)", "Comment (COM)"), String::from_utf8_lossy(body).trim().to_owned());
                segs.push("COM", format!("{slen} B"));
            }
            0xDB => dqt += 1,
            0xC4 => dht += 1,
            _ => {
                segs.push(format!("FF{marker:02X}"), format!("{slen} B"));
            }
        }
        pos += slen;
    }
    if dqt > 0 || dht > 0 {
        segs.push("DQT / DHT", format!("{dqt} quant tables · {dht} Huffman tables"));
    }
    rep.push_section(hdr);
    rep.push_section(tags);
    rep.push_section(xmp_sec);
    rep.push_section(segs);
    Some(rep)
}

/// 轻量只读 TIFF/EXIF IFD0 解析（方向、设备、软件、时间、分辨率）。
fn parse_exif_into(tiff: &[u8], tags: &mut MetaSection, rep: &mut InspectReport) {
    if tiff.len() < 8 {
        return;
    }
    let le = match &tiff[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return,
    };
    let r16 = |o: usize| if le { u16_le(tiff, o) } else { u16_be(tiff, o) };
    let r32 = |o: usize| if le { u32_le(tiff, o) } else { u32_be(tiff, o) };
    if r16(2) != Some(42) {
        return;
    }
    let Some(ifd) = r32(4).map(|x| x as usize) else { return };
    let Some(count) = r16(ifd).map(usize::from) else { return };
    let (mut xres, mut yres) = (None, None);
    for i in 0..count.min(64) {
        let e = ifd + 2 + i * 12;
        if e + 12 > tiff.len() {
            break;
        }
        let (Some(tag), Some(typ), Some(cnt), Some(val_off)) = (r16(e), r16(e + 2), r32(e + 4).map(|x| x as usize), r32(e + 8).map(|x| x as usize)) else {
            break;
        };
        let read_str = || -> Option<String> {
            let bytes = if cnt <= 4 { tiff.get(e + 8..e + 8 + cnt)? } else { tiff.get(val_off..val_off.checked_add(cnt)?)? };
            let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
            Some(String::from_utf8_lossy(&bytes[..end]).trim().to_owned())
        };
        let read_rat = || -> Option<f64> {
            let n = r32(val_off)?;
            let d = r32(val_off + 4)?;
            (d > 0).then(|| f64::from(n) / f64::from(d))
        };
        match tag {
            0x010F if typ == 2 => {
                if let Some(s) = read_str().filter(|s| !s.is_empty()) {
                    tags.push("EXIF/Make", s);
                }
            }
            0x0110 if typ == 2 => {
                if let Some(s) = read_str().filter(|s| !s.is_empty()) {
                    tags.push("EXIF/Model", s);
                }
            }
            0x0112 if typ == 3 => {
                if let Some(ori) = r16(e + 8) {
                    tags.push("EXIF/Orientation", ori.to_string());
                }
            }
            0x011A if typ == 5 => xres = read_rat(),
            0x011B if typ == 5 => yres = read_rat(),
            0x0131 if typ == 2 => {
                if let Some(s) = read_str().filter(|s| !s.is_empty()) {
                    tags.push("EXIF/Software", s);
                }
            }
            0x0132 if typ == 2 => {
                if let Some(s) = read_str().filter(|s| !s.is_empty()) {
                    tags.push("EXIF/DateTime", s);
                }
            }
            _ => {}
        }
    }
    if let (Some(x), Some(y)) = (xres, yres)
        && x > 0.0
        && y > 0.0
    {
        tags.push("EXIF/DPI", format!("{x:.1} × {y:.1}"));
        if rep.dpi.is_none() {
            rep.dpi = Some((x, y));
        }
    }
}

/// 扫描 GIF87a / GIF89a 文件头、全局调色板、NETSCAPE 循环、帧数、处置与注释扩展。
#[must_use]
pub fn inspect_gif(bytes: &[u8]) -> Option<InspectReport> {
    if !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) || bytes.len() < 13 {
        return None;
    }
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("image_header", tr!("GIF 文件头", "GIF Header"));
    let mut anim = MetaSection::new("animation", tr!("GIF 帧与扩展", "GIF Frames & Extensions"));
    let ver = std::str::from_utf8(&bytes[..6]).unwrap_or("GIF");
    let w = u16_le(bytes, 6)?;
    let h = u16_le(bytes, 8)?;
    let packed = bytes[10];
    let has_gct = (packed & 0x80) != 0;
    let color_res = ((packed >> 4) & 7) + 1;
    let gct_size = if has_gct { 1usize << ((packed & 7) + 1) } else { 0 };
    let bg_idx = bytes[11];
    hdr.push(tr!("版本", "Version"), ver);
    hdr.push(tr!("逻辑画布", "Logical screen"), format!("{w}×{h}"));
    hdr.push(tr!("颜色精度", "Color resolution"), format!("{color_res} bit"));
    hdr.push(tr!("全局调色板", "Global color table"), if has_gct { format!("{gct_size} 色（背景索引 {bg_idx}）") } else { tr!("无", "None").to_owned() });
    rep.color_summary = Some(format!("Indexed · {gct_size} colors"));

    let mut pos = 13usize;
    if has_gct && pos + gct_size * 3 <= bytes.len() {
        let pal: Vec<[u8; 4]> = bytes[pos..pos + gct_size * 3].as_chunks::<3>().0.iter().map(|c| [c[0], c[1], c[2], 255]).collect();
        rep.palette = Some(pal);
        pos += gct_size * 3;
    }
    let skip_sub = |p: &mut usize| {
        while *p < bytes.len() {
            let n = usize::from(bytes[*p]);
            *p += 1;
            if n == 0 {
                break;
            }
            *p = (*p + n).min(bytes.len());
        }
    };
    let mut frames = 0usize;
    let mut loop_count: Option<u16> = None;
    let mut last_gce: Option<(u16, u8, Option<u8>)> = None;
    let mut comments = Vec::new();
    while pos < bytes.len() {
        match bytes[pos] {
            0x3B => break,
            0x21 if pos + 2 <= bytes.len() => {
                let label = bytes[pos + 1];
                pos += 2;
                match label {
                    0xF9 if pos + 6 <= bytes.len() && bytes[pos] == 4 => {
                        let pf = bytes[pos + 1];
                        let disp = (pf >> 2) & 7;
                        let delay = rd_u16_le(bytes, pos + 2) * 10;
                        let trans = ((pf & 1) != 0).then_some(bytes[pos + 4]);
                        last_gce = Some((delay, disp, trans));
                        pos += 6;
                    }
                    0xFF if pos + 12 <= bytes.len() => {
                        let blen = usize::from(bytes[pos]);
                        let app = bytes.get(pos + 1..pos + 1 + blen).unwrap_or_default();
                        pos += 1 + blen;
                        if (app.starts_with(b"NETSCAPE2.0") || app.starts_with(b"ANIMEXTS1.0")) && bytes.get(pos) == Some(&3) && bytes.get(pos + 1) == Some(&1)
                        {
                            loop_count = u16_le(bytes, pos + 2);
                        }
                        skip_sub(&mut pos);
                    }
                    0xFE => {
                        let mut cbuf = Vec::new();
                        while pos < bytes.len() {
                            let n = usize::from(bytes[pos]);
                            pos += 1;
                            if n == 0 {
                                break;
                            }
                            cbuf.extend_from_slice(bytes.get(pos..pos + n).unwrap_or_default());
                            pos = (pos + n).min(bytes.len());
                        }
                        comments.push(String::from_utf8_lossy(&cbuf).trim().to_owned());
                    }
                    _ => skip_sub(&mut pos),
                }
            }
            0x2C if pos + 10 <= bytes.len() => {
                let fx = rd_u16_le(bytes, pos + 1);
                let fy = rd_u16_le(bytes, pos + 3);
                let fw = rd_u16_le(bytes, pos + 5);
                let fh = rd_u16_le(bytes, pos + 7);
                let fp = bytes[pos + 9];
                pos += 10;
                if (fp & 0x80) != 0 {
                    let lct = 1usize << ((fp & 7) + 1);
                    pos = (pos + lct * 3).min(bytes.len());
                }
                if pos < bytes.len() {
                    pos += 1; // LZW 最小码宽
                    skip_sub(&mut pos);
                }
                frames += 1;
                if frames <= 24 {
                    let gce_s = match last_gce.take() {
                        Some((ms, disp, tr)) => format!(" · {ms} ms · disp={disp}{}", tr.map(|t| format!(" · trans={t}")).unwrap_or_default()),
                        None => String::new(),
                    };
                    anim.push(format!("Frame #{}", frames - 1), format!("{fw}×{fh} @ ({fx},{fy}){gce_s}"));
                } else {
                    last_gce = None;
                }
            }
            _ => pos += 1,
        }
    }
    hdr.push(tr!("总帧数", "Total frames"), frames.to_string());
    if let Some(lc) = loop_count {
        hdr.push(tr!("循环次数 (NETSCAPE2.0)", "Loop count (NETSCAPE2.0)"), if lc == 0 { tr!("无限 (0)", "Infinite (0)").to_owned() } else { lc.to_string() });
    }
    for (i, c) in comments.into_iter().enumerate() {
        if !c.is_empty() {
            anim.push(format!("Comment #{i}"), c);
        }
    }
    rep.push_section(hdr);
    rep.push_section(anim);
    Some(rep)
}

/// 扫描 WebP（RIFF WEBP：`VP8 `/`VP8L`/`VP8X`/`ANIM`/`ANMF`/`ICCP`/`EXIF`/`XMP `）。
#[must_use]
pub fn inspect_webp(bytes: &[u8]) -> Option<InspectReport> {
    if !bytes.starts_with(b"RIFF") || bytes.get(8..12) != Some(b"WEBP") {
        return None;
    }
    let riff = u32_le(bytes, 4)? as usize;
    let end = riff.checked_add(8)?.min(bytes.len());
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("image_header", tr!("WebP 文件头", "WebP Header"));
    let mut chunks = MetaSection::new("chunks", tr!("WebP RIFF 块", "WebP RIFF Chunks"));
    let mut tags = MetaSection::new("tags", tr!("WebP 元数据", "WebP Metadata"));
    let mut xmp_sec = MetaSection::new("xmp", tr!("XMP 元数据（Adobe XMP）", "XMP Metadata (Adobe XMP)"));
    let mut anmf = 0usize;
    let mut pos = 12usize;
    while pos + 8 <= end {
        let id = &bytes[pos..pos + 4];
        let len = u32_le(bytes, pos + 4)? as usize;
        let body = &bytes[pos + 8..(pos + 8 + len).min(end)];
        let id_s = String::from_utf8_lossy(id).into_owned();
        if id != b"ANMF" {
            chunks.push(&id_s, format!("{len} B @ 0x{pos:X}"));
        }
        match id {
            b"VP8 " => {
                hdr.push(tr!("编码方式", "Compression"), "VP8 (Lossy)");
                rep.color_summary = Some("YUV420 (VP8 Lossy)".to_owned());
            }
            b"VP8L" if body.len() >= 5 && body[0] == 0x2F => {
                let bits = rd_u32_le(body, 1);
                let w = (bits & 0x3FFF) + 1;
                let h = ((bits >> 14) & 0x3FFF) + 1;
                let alpha = ((bits >> 28) & 1) != 0;
                hdr.push(tr!("编码方式", "Compression"), "VP8L (Lossless)");
                hdr.push(tr!("尺寸", "Dimensions"), format!("{w}×{h}"));
                hdr.push("Alpha", if alpha { tr!("有", "Yes") } else { tr!("无", "No") });
                rep.color_summary = Some(if alpha { "RGBA/8 (VP8L)" } else { "RGB/8 (VP8L)" }.to_owned());
            }
            b"VP8X" if body.len() >= 10 => {
                let flags = body[0];
                let w = (u32::from(body[4]) | (u32::from(body[5]) << 8) | (u32::from(body[6]) << 16)) + 1;
                let h = (u32::from(body[7]) | (u32::from(body[8]) << 8) | (u32::from(body[9]) << 16)) + 1;
                let mut f = Vec::new();
                if flags & 0x20 != 0 {
                    f.push("ICC");
                }
                if flags & 0x10 != 0 {
                    f.push("Alpha");
                }
                if flags & 0x08 != 0 {
                    f.push("EXIF");
                }
                if flags & 0x04 != 0 {
                    f.push("XMP");
                }
                if flags & 0x02 != 0 {
                    f.push("Animation");
                }
                hdr.push(tr!("扩展画布 (VP8X)", "Extended canvas (VP8X)"), format!("{w}×{h}"));
                hdr.push(tr!("特性标志", "Feature flags"), if f.is_empty() { "none".to_owned() } else { f.join(", ") });
            }
            b"ANIM" if body.len() >= 6 => {
                let bg = rd_u32_le(body, 0);
                let loops = rd_u16_le(body, 4);
                hdr.push(tr!("动画循环 (ANIM)", "Animation loop (ANIM)"), format!("loops={loops}, bg=0x{bg:08X}"));
            }
            b"ANIM" => {
                chunks.push_warn("ANIM", format!("{} B (truncated, expected 6 B)", body.len()), None);
            }
            b"ANMF" => anmf += 1,
            b"EXIF" => {
                let tiff = body.strip_prefix(b"Exif\0\0").unwrap_or(body);
                parse_exif_into(tiff, &mut tags, &mut rep);
            }
            b"XMP " => {
                let text = String::from_utf8_lossy(body);
                if !crate::xmp::parse_xmp_into(&text, &mut xmp_sec, &mut rep) {
                    tags.push_detail("XMP", format!("{} B", body.len()), crate::xmp::collapse_line(&text, 400));
                }
            }
            b"ICCP" => {
                tags.push(tr!("ICC 色彩配置", "ICC Profile"), format!("{} B", body.len()));
            }
            _ => {}
        }
        pos = (pos + 8 + len + (len & 1)).min(end);
    }
    if anmf > 0 {
        hdr.push(tr!("动画帧数 (ANMF)", "Animation frames (ANMF)"), anmf.to_string());
        chunks.push("ANMF", format!("{anmf} frames"));
    }
    rep.push_section(hdr);
    rep.push_section(tags);
    rep.push_section(xmp_sec);
    rep.push_section(chunks);
    Some(rep)
}

/// 扫描 BMP 文件头、V1–V5 DIB 头、DPI、压缩模式、掩码与调色板。
#[must_use]
pub fn inspect_bmp(bytes: &[u8]) -> Option<InspectReport> {
    if !bytes.starts_with(b"BM") || bytes.len() < 26 {
        return None;
    }
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("image_header", tr!("BMP 文件头与 DIB 信息", "BMP & DIB Header"));
    let fsize = u32_le(bytes, 2)?;
    let res1 = u16_le(bytes, 6)?;
    let res2 = u16_le(bytes, 8)?;
    let off_bits = u32_le(bytes, 10)?;
    let dib_size = u32_le(bytes, 14)?;
    hdr.push(tr!("声明文件大小 / 像素偏移", "Declared size / Data offset"), format!("{fsize} B / 0x{off_bits:X}"));
    if res1 != 0 || res2 != 0 {
        hdr.push_warn(tr!("保留字段 bfReserved", "bfReserved"), format!("0x{res1:04X}, 0x{res2:04X}"), None);
    }
    let dib_name = match dib_size {
        12 => "BITMAPCOREHEADER (12)",
        40 => "BITMAPINFOHEADER (40)",
        52 => "BITMAPV2INFOHEADER (52)",
        56 => "BITMAPV3INFOHEADER (56)",
        108 => "BITMAPV4HEADER (108)",
        124 => "BITMAPV5HEADER (124)",
        _ => "Custom DIB",
    };
    hdr.push("DIB 头类型", format!("{dib_name} ({dib_size} B)"));
    if dib_size >= 40 && bytes.len() >= 54 {
        let w = i32_le(bytes, 18)?;
        let h = i32_le(bytes, 22)?;
        let planes = u16_le(bytes, 26)?;
        let bpp = u16_le(bytes, 28)?;
        let comp = u32_le(bytes, 30)?;
        let img_sz = u32_le(bytes, 34)?;
        let xppm = i32_le(bytes, 38)?;
        let yppm = i32_le(bytes, 42)?;
        let clr_used = u32_le(bytes, 46)?;
        let clr_imp = u32_le(bytes, 50)?;
        let comp_s = match comp {
            0 => "BI_RGB (0)",
            1 => "BI_RLE8 (1)",
            2 => "BI_RLE4 (2)",
            3 => "BI_BITFIELDS (3)",
            4 => "BI_JPEG (4)",
            5 => "BI_PNG (5)",
            6 => "BI_ALPHABITFIELDS (6)",
            _ => "Unknown",
        };
        let orient = if h < 0 { tr!("自顶向下 (top-down)", "Top-down") } else { tr!("自底向上 (bottom-up)", "Bottom-up") };
        hdr.push(tr!("尺寸与扫描方向", "Dimensions & orientation"), format!("{}×{} · {orient}", w.unsigned_abs(), h.unsigned_abs()));
        hdr.push(tr!("位深 / 平面数", "Bit depth / Planes"), format!("{bpp} bit / {planes}"));
        hdr.push(tr!("压缩方式", "Compression"), format!("{comp_s} · biSizeImage={img_sz} B"));
        if xppm > 0 && yppm > 0 {
            let (dx, dy) = (f64::from(xppm) * 0.0254, f64::from(yppm) * 0.0254);
            rep.dpi = Some((dx, dy));
            hdr.push(tr!("分辨率 (DPI)", "Resolution (DPI)"), format!("{dx:.1} × {dy:.1} DPI ({xppm}×{yppm} px/m)"));
        }
        if clr_used > 0 || clr_imp > 0 {
            hdr.push(tr!("调色板数 / 重要色", "Colors used / important"), format!("{clr_used} / {clr_imp}"));
        }
        if (comp == 3 || dib_size >= 52) && bytes.len() >= 66 {
            let rm = rd_u32_le(bytes, 54);
            let gm = rd_u32_le(bytes, 58);
            let bm = rd_u32_le(bytes, 62);
            let am = if dib_size >= 56 && bytes.len() >= 70 { rd_u32_le(bytes, 66) } else { 0 };
            hdr.push(tr!("通道掩码 (RGBA)", "Channel masks (RGBA)"), format!("R=0x{rm:08X} G=0x{gm:08X} B=0x{bm:08X} A=0x{am:08X}"));
        }
        rep.color_summary = Some(if bpp <= 8 { format!("Indexed {bpp}-bit") } else { format!("BMP {bpp}-bit") });
        if bpp <= 8 {
            let pal_start = 14 + dib_size as usize;
            let n_entries = if clr_used > 0 { clr_used as usize } else { 1usize << bpp };
            if pal_start + n_entries * 4 <= bytes.len() {
                let pal: Vec<[u8; 4]> = bytes[pal_start..pal_start + n_entries * 4].as_chunks::<4>().0.iter().map(|c| [c[2], c[1], c[0], 255]).collect();
                rep.palette = Some(pal);
            }
        }
    }
    rep.push_section(hdr);
    Some(rep)
}

/// 扫描 TGA 文件头、颜色表、原点、Alpha 位数与 TGA 2.0 尾标。
#[must_use]
pub fn inspect_tga(bytes: &[u8]) -> Option<InspectReport> {
    if bytes.len() < 18 {
        return None;
    }
    let id_len = usize::from(bytes[0]);
    let cmap_type = bytes[1];
    let img_type = bytes[2];
    if cmap_type > 1 || !matches!(img_type, 1 | 2 | 3 | 9 | 10 | 11) {
        return None;
    }
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("image_header", tr!("TGA 文件头", "TGA Header"));
    let ox = u16_le(bytes, 8)?;
    let oy = u16_le(bytes, 10)?;
    let w = u16_le(bytes, 12)?;
    let h = u16_le(bytes, 14)?;
    let depth = bytes[16];
    let desc = bytes[17];
    let alpha_bits = desc & 0x0F;
    let top_origin = (desc & 0x20) != 0;
    let right_origin = (desc & 0x10) != 0;
    let tname = match img_type {
        1 => "Indexed (1)",
        2 => "Truecolor (2)",
        3 => "Grayscale (3)",
        9 => "RLE Indexed (9)",
        10 => "RLE Truecolor (10)",
        11 => "RLE Grayscale (11)",
        _ => "Unknown",
    };
    hdr.push(tr!("图像类型", "Image type"), tname);
    hdr.push(tr!("尺寸", "Dimensions"), format!("{w}×{h}"));
    hdr.push(tr!("位深 / Alpha 位", "Depth / Alpha bits"), format!("{depth} bit / {alpha_bits} bit"));
    hdr.push(
        tr!("原点与方向", "Origin & orientation"),
        format!("({ox}, {oy}) · {}{}", if top_origin { "top-" } else { "bottom-" }, if right_origin { "right" } else { "left" }),
    );
    if ox != 0 || oy != 0 {
        rep.guides.push(CanvasGuide {
            label: format!("TGA origin ({ox}, {oy})"),
            left: i64::from(ox),
            top: i64::from(oy),
            width: 0,
            height: 0,
            kind: GuideKind::Origin,
        });
    }
    if id_len > 0 && 18 + id_len <= bytes.len() {
        hdr.push("Image ID", String::from_utf8_lossy(&bytes[18..18 + id_len]).trim().to_owned());
    }
    if bytes.len() >= 26 && &bytes[bytes.len() - 18..] == b"TRUEVISION-XFILE.\0" {
        let ext_off = rd_u32_le(bytes, bytes.len() - 26);
        let dev_off = rd_u32_le(bytes, bytes.len() - 22);
        hdr.push("TGA 2.0 Footer", format!("ext=0x{ext_off:X}, dev=0x{dev_off:X}"));
    }
    rep.color_summary = Some(format!("{tname} · {depth}-bit"));
    rep.push_section(hdr);
    Some(rep)
}

/// 扫描 ICO / CUR 完整目录项与各帧 DIB / 内嵌 PNG 元数据。
#[must_use]
pub fn inspect_ico(bytes: &[u8]) -> Option<InspectReport> {
    let (kind, entries) = vnab_core::pe_icon::parse_icon(bytes).ok()?;
    let is_cursor = kind == vnab_core::pe_icon::IconKind::Cur;
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("image_header", tr!("ICO / CUR 图标目录", "ICO / CUR Directory"));
    let kind_s = if is_cursor { "CUR" } else { "ICO" };
    hdr.push(tr!("类型 / 条目数", "Kind / Entries"), format!("{kind_s} · {}", entries.len()));
    for (idx, e) in entries.iter().enumerate() {
        let dir_off = 6 + idx * 16;
        if dir_off + 16 > bytes.len() {
            hdr.push_warn(format!("#{idx}"), tr!("ICO 目录项截断", "Truncated ICO directory entry"), None);
            break;
        }
        let color_cnt = bytes[dir_off + 2];
        let reserved = bytes[dir_off + 3];
        let p4 = rd_u16_le(bytes, dir_off + 4);
        let p6 = rd_u16_le(bytes, dir_off + 6);
        let extra = if is_cursor { format!("hotspot=({p4}, {p6})") } else { format!("planes={p4}, bpp={p6}, colors={color_cnt}") };
        let (enc, bpp) = match e.payload {
            vnab_core::pe_icon::IconPayload::Png(_) => ("PNG", 32),
            vnab_core::pe_icon::IconPayload::Rgba { bpp, .. } => ("DIB", bpp),
        };
        let row_val = format!("{}×{} · {enc} ({bpp} bpp) · {extra}", e.width, e.height);
        if reserved != 0 {
            hdr.push_warn(format!("#{idx}"), row_val, Some(format!("bReserved = 0x{reserved:02X}")));
        } else {
            hdr.push(format!("#{idx}"), row_val);
        }
    }
    rep.push_section(hdr);
    Some(rep)
}

/// 扫描 PSD（`8BPS`）完整文件头、ColorModeData、ImageResources（1005 DPI / 1006 通道名 / 1032 参考线 / 1039 ICC / 1058 EXIF / 1060 XMP）
/// 与 Layer & Mask 信息（剪贴蒙版、掩码通道、额外 `8BIM` 键统计、全局图层蒙版）。
#[must_use]
pub fn inspect_psd(bytes: &[u8]) -> Option<InspectReport> {
    if !bytes.starts_with(b"8BPS") || bytes.len() < 26 {
        return None;
    }
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("image_header", tr!("PSD 文件头", "PSD Header"));
    let mut res_sec = MetaSection::new("chunks", tr!("PSD 图像资源（Image Resources）", "PSD Image Resources"));
    let mut lay_sec = MetaSection::new("layers_meta", tr!("PSD 图层与扩展块摘要", "PSD Layer & Extension Summary"));
    let mut xmp_sec = MetaSection::new("xmp", tr!("XMP 元数据（Adobe XMP）", "XMP Metadata (Adobe XMP)"));

    let ver = u16_be(bytes, 4)?;
    let ch = u16_be(bytes, 12)?;
    let h = u32_be(bytes, 14)?;
    let w = u32_be(bytes, 18)?;
    let depth = u16_be(bytes, 22)?;
    let mode = u16_be(bytes, 24)?;
    let mode_s = match mode {
        0 => "Bitmap",
        1 => "Grayscale",
        2 => "Indexed",
        3 => "RGB",
        4 => "CMYK",
        7 => "Multichannel",
        8 => "Duotone",
        9 => "Lab",
        _ => "Unknown",
    };
    hdr.push(tr!("格式版本", "Version"), if ver == 2 { "PSB (v2)" } else { "PSD (v1)" });
    hdr.push(tr!("画布尺寸", "Canvas"), format!("{w}×{h}"));
    hdr.push(tr!("色彩模式 / 位深 / 通道", "Color / Depth / Channels"), format!("{mode_s}/{depth} · {ch} ch"));
    rep.color_summary = Some(format!("{mode_s}/{depth} ({ch} ch)"));
    if bytes[6..12].iter().any(|&b| b != 0) {
        hdr.push_warn(tr!("保留字节 6..12", "Reserved bytes 6..12"), hex_preview(&bytes[6..12], 6), None);
    }

    let mut pos = 26usize;
    let color_len = u32_be(bytes, pos)? as usize;
    pos += 4;
    if color_len > 0 {
        hdr.push("ColorModeData", format!("{color_len} B"));
        if mode == 2 && color_len == 768 && pos + 768 <= bytes.len() {
            let pal: Vec<[u8; 4]> = (0..256).map(|i| [bytes[pos + i], bytes[pos + 256 + i], bytes[pos + 512 + i], 255]).collect();
            rep.palette = Some(pal);
        }
    }
    pos = (pos + color_len).min(bytes.len());

    // 图像资源段（Image Resources Section）
    if pos + 4 <= bytes.len() {
        let res_len = u32_be(bytes, pos)? as usize;
        pos += 4;
        let res_end = (pos + res_len).min(bytes.len());
        let mut r = pos;
        while r + 12 <= res_end && &bytes[r..r + 4] == b"8BIM" {
            let id = rd_u16_be(bytes, r + 4);
            let nlen = usize::from(bytes[r + 6]);
            let name_pad = ((nlen + 1) + 1) & !1;
            let sz_at = r + 6 + name_pad;
            let Some(sz) = u32_be(bytes, sz_at).map(|x| x as usize) else {
                res_sec.push_warn(format!("Resource #{id}"), "truncated resource size", None);
                break;
            };
            let data_at = sz_at + 4;
            if data_at + sz > res_end {
                res_sec.push_warn(format!("Resource #{id}"), format!("truncated ({sz} B declared)"), None);
                break;
            }
            let data_end = data_at + sz;
            let data = &bytes[data_at..data_end];
            match id {
                1005 if data.len() >= 16 => {
                    let hres = f64::from(rd_u32_be(data, 0)) / 65536.0;
                    let vres = f64::from(rd_u32_be(data, 8)) / 65536.0;
                    rep.dpi = Some((hres, vres));
                    res_sec.push("1005 ResolutionInfo", format!("{hres:.1} × {vres:.1} ppi"));
                }
                1005 => {
                    res_sec.push_warn("1005 ResolutionInfo", format!("{} B (truncated, expected 16 B)", data.len()), None);
                }
                1006 => {
                    let mut names = Vec::new();
                    let mut p = 0;
                    while p < data.len() {
                        let l = usize::from(data[p]);
                        p += 1;
                        if p + l > data.len() {
                            break;
                        }
                        names.push(String::from_utf8_lossy(&data[p..p + l]).into_owned());
                        p += l;
                    }
                    if !names.is_empty() {
                        res_sec.push("1006 Alpha Channel Names", names.join(", "));
                    }
                }
                1032 if data.len() >= 16 => {
                    let count = rd_u32_be(data, 12) as usize;
                    for gi in 0..count.min(64) {
                        let go = 16 + gi * 5;
                        if go + 5 > data.len() {
                            res_sec.push_warn("1032 Grid & Guides", "truncated guide entry", None);
                            break;
                        }
                        let loc32 = rd_i32_be(data, go);
                        let dir = data[go + 4];
                        let px = i64::from(loc32) / 32;
                        let (l, t, gw, gh, lbl) = if dir == 0 {
                            (px, 0, 0, i64::from(h), format!("Guide V @ {px}px"))
                        } else {
                            (0, px, i64::from(w), 0, format!("Guide H @ {px}px"))
                        };
                        rep.guides.push(CanvasGuide { label: lbl, left: l, top: t, width: gw, height: gh, kind: GuideKind::GuideLine });
                    }
                    res_sec.push("1032 Grid & Guides", format!("{count} guides"));
                }
                1032 => {
                    res_sec.push_warn("1032 Grid & Guides", format!("{} B (truncated, expected >= 16 B)", data.len()), None);
                }
                1039 => {
                    res_sec.push("1039 ICC Profile", format!("{sz} B"));
                }
                1050 => {
                    res_sec.push("1050 Slices", format!("{sz} B"));
                }
                1057 => {
                    res_sec.push("1057 VersionInfo", format!("{sz} B"));
                }
                1058 => {
                    parse_exif_into(data, &mut res_sec, &mut rep);
                }
                1060 => {
                    let text = String::from_utf8_lossy(data);
                    if crate::xmp::parse_xmp_into(&text, &mut xmp_sec, &mut rep) {
                        res_sec.push("1060 XMP", format!("{sz} B"));
                    } else {
                        res_sec.push_detail("1060 XMP", format!("{sz} B"), crate::xmp::collapse_line(&text, 400));
                    }
                }
                4000 => {
                    let sig = String::from_utf8_lossy(data.get(..4).unwrap_or_default());
                    res_sec.push("4000 Plugin Resource", format!("{sig} ({sz} B)"));
                }
                _ => {
                    res_sec.push(format!("Resource #{id}"), format!("{sz} B"));
                }
            }
            r = data_at + sz + (sz & 1);
        }
        pos = res_end;
    }

    // 图层与蒙版段摘要（PSD v1）
    if ver == 1 && pos + 8 <= bytes.len() {
        let lm_len = rd_u32_be(bytes, pos) as usize;
        pos += 4;
        let lm_end = (pos + lm_len).min(bytes.len());
        if lm_len >= 4 && pos + 4 <= lm_end {
            let linfo_len = rd_u32_be(bytes, pos) as usize;
            let linfo_start = pos + 4;
            let linfo_end = (linfo_start + linfo_len).min(lm_end);
            if linfo_len >= 2 && linfo_start + 2 <= linfo_end {
                let raw_cnt = i16::from_be_bytes([bytes[linfo_start], bytes[linfo_start + 1]]);
                let cnt = raw_cnt.unsigned_abs() as usize;
                let alpha_merged = raw_cnt < 0;
                lay_sec.push(tr!("图层记录数", "Layer records"), format!("{cnt}{}", if alpha_merged { " (merged alpha)" } else { "" }));
                let mut cur = linfo_start + 2;
                let mut clip_cnt = 0usize;
                let mut mask_ch_cnt = 0usize;
                let mut extra_keys: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
                for _ in 0..cnt {
                    if cur + 18 > linfo_end {
                        lay_sec.push_warn(tr!("图层记录截断", "Truncated layer record"), format!("@ 0x{cur:X}"), None);
                        break;
                    }
                    let nch = usize::from(rd_u16_be(bytes, cur + 16));
                    cur += 18;
                    for _ in 0..nch {
                        if cur + 6 > linfo_end {
                            break;
                        }
                        let cid = i16::from_be_bytes([bytes[cur], bytes[cur + 1]]);
                        if cid == -2 || cid == -3 {
                            mask_ch_cnt += 1;
                        }
                        cur += 6;
                    }
                    if cur + 16 > linfo_end {
                        lay_sec.push_warn(tr!("图层混合信息截断", "Truncated layer blend info"), format!("@ 0x{cur:X}"), None);
                        break;
                    }
                    let clipping = bytes[cur + 9];
                    if clipping != 0 {
                        clip_cnt += 1;
                    }
                    let extra_len = rd_u32_be(bytes, cur + 12) as usize;
                    cur += 16;
                    let extra_end = (cur + extra_len).min(linfo_end);
                    let mut p = cur;
                    // 蒙版数据 + 混合范围 + Pascal 图层名
                    if p + 4 <= extra_end {
                        let ml = rd_u32_be(bytes, p) as usize;
                        p = (p + 4 + ml).min(extra_end);
                    }
                    if p + 4 <= extra_end {
                        let bl = rd_u32_be(bytes, p) as usize;
                        p = (p + 4 + bl).min(extra_end);
                    }
                    if p < extra_end {
                        let nl = usize::from(bytes[p]);
                        let pad = ((nl + 1) + 3) & !3;
                        p = (p + pad).min(extra_end);
                    }
                    while p + 12 <= extra_end && (&bytes[p..p + 4] == b"8BIM" || &bytes[p..p + 4] == b"8B64") {
                        let key = String::from_utf8_lossy(&bytes[p + 4..p + 8]).into_owned();
                        let blen = rd_u32_be(bytes, p + 8) as usize;
                        *extra_keys.entry(key).or_default() += 1;
                        p = (p + 12 + blen + (blen & 1)).min(extra_end);
                    }
                    cur = extra_end;
                }
                if clip_cnt > 0 {
                    lay_sec.push(tr!("剪贴蒙版层数", "Clipping mask layers"), clip_cnt.to_string());
                }
                if mask_ch_cnt > 0 {
                    lay_sec.push(tr!("图层蒙版通道 (-2/-3)", "Layer mask channels (-2/-3)"), mask_ch_cnt.to_string());
                }
                if !extra_keys.is_empty() {
                    let s = extra_keys.into_iter().map(|(k, n)| format!("{k}×{n}")).collect::<Vec<_>>().join(", ");
                    lay_sec.push(tr!("附加图层块 (8BIM)", "Additional layer blocks (8BIM)"), s);
                }
            }
            let global_mask_at = linfo_end;
            if global_mask_at + 4 <= lm_end {
                let gm_len = rd_u32_be(bytes, global_mask_at) as usize;
                if gm_len > 0 {
                    lay_sec.push("Global Layer Mask", format!("{gm_len} B"));
                }
            }
        }
    }

    rep.push_section(hdr);
    rep.push_section(lay_sec);
    rep.push_section(xmp_sec);
    rep.push_section(res_sec);
    Some(rep)
}

/// 检视 TIFF / BigTIFF 文件头与字节序。
fn inspect_tiff(bytes: &[u8]) -> Option<InspectReport> {
    if bytes.len() < 8 {
        return None;
    }
    let le = bytes.starts_with(b"II");
    let magic = if le { u16_le(bytes, 2)? } else { u16_be(bytes, 2)? };
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("image_header", if magic == 43 { "BigTIFF" } else { "TIFF" });
    hdr.push(tr!("字节序", "Byte order"), if le { "Little-Endian (II)" } else { "Big-Endian (MM)" });
    hdr.push(tr!("版本魔数", "Magic"), magic.to_string());
    if magic == 42 {
        let ifd0 = if le { u32_le(bytes, 4)? } else { u32_be(bytes, 4)? } as usize;
        hdr.push("IFD0", format!("0x{ifd0:X}"));
        if let Some(cnt) = if le { u16_le(bytes, ifd0) } else { u16_be(bytes, ifd0) } {
            hdr.push(tr!("IFD0 标签数", "IFD0 entries"), cnt.to_string());
        }
    }
    rep.push_section(hdr);
    Some(rep)
}

/// 检视 DirectDraw Surface (`.dds`) 文件头、尺寸、Mipmap 与 FourCC / DXGI 格式。
fn inspect_dds(bytes: &[u8]) -> Option<InspectReport> {
    if bytes.len() < 128 || !bytes.starts_with(b"DDS ") {
        return None;
    }
    let h = u32_le(bytes, 12)?;
    let w = u32_le(bytes, 16)?;
    let mips = u32_le(bytes, 28)?;
    let pf_flags = u32_le(bytes, 80)?;
    let fourcc = &bytes[84..88];
    let bpp = u32_le(bytes, 88)?;
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("image_header", tr!("DDS 纹理头", "DDS Texture Header"));
    hdr.push(tr!("尺寸", "Dimensions"), format!("{w}×{h}"));
    if mips > 0 {
        hdr.push("Mipmaps", mips.to_string());
    }
    if pf_flags & 0x4 != 0 {
        let cc = String::from_utf8_lossy(fourcc).into_owned();
        hdr.push("FourCC", cc.clone());
        if fourcc == b"DX10" && bytes.len() >= 148 {
            let dxgi = rd_u32_le(bytes, 128);
            hdr.push("DXGI_FORMAT", dxgi.to_string());
            rep.color_summary = Some(format!("DDS DX10 (DXGI {dxgi})"));
        } else {
            rep.color_summary = Some(format!("DDS {cc}"));
        }
    } else if bpp > 0 {
        hdr.push(tr!("位深", "Bit depth"), format!("{bpp} bit"));
        rep.color_summary = Some(format!("DDS {bpp}-bit"));
    }
    rep.push_section(hdr);
    Some(rep)
}

/// 检视 QOI（Quite OK Image）文件头。
fn inspect_qoi(bytes: &[u8]) -> Option<InspectReport> {
    if bytes.len() < 14 || !bytes.starts_with(b"qoif") {
        return None;
    }
    let w = u32_be(bytes, 4)?;
    let h = u32_be(bytes, 8)?;
    let ch = bytes[12];
    let cs = bytes[13];
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("image_header", tr!("QOI 文件头", "QOI Header"));
    hdr.push(tr!("尺寸", "Dimensions"), format!("{w}×{h}"));
    hdr.push(tr!("通道", "Channels"), if ch == 4 { "RGBA (4)" } else { "RGB (3)" });
    hdr.push(tr!("色彩空间", "Colorspace"), if cs == 0 { "sRGB + Linear Alpha" } else { "All Linear" });
    rep.color_summary = Some(if ch == 4 { "RGBA · 8-bit" } else { "RGB · 8-bit" }.to_owned());
    rep.push_section(hdr);
    Some(rep)
}

/// 检视 OpenEXR（`.exr`）文件头。
fn inspect_exr(bytes: &[u8]) -> Option<InspectReport> {
    if bytes.len() < 8 {
        return None;
    }
    let ver = bytes[4];
    let flags = u32_le(bytes, 4)? >> 8;
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("image_header", "OpenEXR");
    hdr.push(tr!("版本", "Version"), ver.to_string());
    hdr.push(tr!("存储模式", "Layout"), if flags & 0x02 != 0 { "Tiled" } else { "Scanline" });
    if flags & 0x10 != 0 {
        hdr.push(tr!("多部分", "Multipart"), "Yes");
    }
    rep.color_summary = Some("HDR Float (OpenEXR)".to_owned());
    rep.push_section(hdr);
    Some(rep)
}

/// 检视 Radiance HDR / RGBE（`.hdr`）头信息。
fn inspect_hdr(bytes: &[u8]) -> Option<InspectReport> {
    let head = std::str::from_utf8(&bytes[..bytes.len().min(1024)]).ok()?;
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("image_header", "Radiance HDR (RGBE)");
    for line in head.lines().take(24) {
        let l = line.trim();
        if let Some((k, v)) = l.split_once('=') {
            hdr.push(k.trim(), v.trim());
        } else if (l.starts_with("-Y ") || l.starts_with("+Y ")) && l.contains("X ") {
            hdr.push(tr!("分辨率行", "Resolution"), l);
            break;
        }
    }
    rep.color_summary = Some("RGBE HDR".to_owned());
    rep.push_section(hdr);
    Some(rep)
}

/// 检视 Farbfeld（`.ff`）文件头。
fn inspect_farbfeld(bytes: &[u8]) -> Option<InspectReport> {
    if bytes.len() < 16 || !bytes.starts_with(b"farbfeld") {
        return None;
    }
    let w = u32_be(bytes, 8)?;
    let h = u32_be(bytes, 12)?;
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("image_header", "Farbfeld");
    hdr.push(tr!("尺寸", "Dimensions"), format!("{w}×{h}"));
    hdr.push(tr!("格式", "Format"), "RGBA · 16-bit BE");
    rep.color_summary = Some("RGBA · 16-bit".to_owned());
    rep.push_section(hdr);
    Some(rep)
}

/// 检视 Khronos Texture（`.ktx` / `.ktx2`）头信息。
fn inspect_ktx(bytes: &[u8]) -> Option<InspectReport> {
    if bytes.len() < 64 {
        return None;
    }
    let v2 = bytes.get(1..7) == Some(b"KTX 20");
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("image_header", if v2 { "KTX2" } else { "KTX1" });
    if v2 {
        let vk_fmt = u32_le(bytes, 12)?;
        let w = u32_le(bytes, 20)?;
        let h = u32_le(bytes, 24)?;
        let levels = u32_le(bytes, 40)?;
        hdr.push(tr!("尺寸", "Dimensions"), format!("{w}×{h}"));
        hdr.push("VkFormat", vk_fmt.to_string());
        hdr.push("Mipmaps", levels.to_string());
    } else {
        let le = u32_le(bytes, 12) == Some(0x0403_0201);
        let r32 = |o: usize| if le { u32_le(bytes, o) } else { u32_be(bytes, o) };
        let w = r32(36)?;
        let h = r32(40)?;
        let levels = r32(56)?;
        hdr.push(tr!("尺寸", "Dimensions"), format!("{w}×{h}"));
        hdr.push("Mipmaps", levels.to_string());
    }
    rep.push_section(hdr);
    Some(rep)
}

/// 检视 Netpbm（PBM / PGM / PPM / PAM）头信息。
fn inspect_pnm(bytes: &[u8]) -> Option<InspectReport> {
    let magic = std::str::from_utf8(bytes.get(0..2)?).ok()?;
    let label = match magic {
        "P1" => "PBM ASCII (1-bit)",
        "P2" => "PGM ASCII (Grayscale)",
        "P3" => "PPM ASCII (RGB)",
        "P4" => "PBM Binary (1-bit)",
        "P5" => "PGM Binary (Grayscale)",
        "P6" => "PPM Binary (RGB)",
        "P7" => "PAM (Portable Arbitrary Map)",
        _ => return None,
    };
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("image_header", "Netpbm (PNM)");
    hdr.push(tr!("变体", "Variant"), format!("{magic} · {label}"));
    rep.color_summary = Some(label.to_owned());
    rep.push_section(hdr);
    Some(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + body.len());
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out.extend_from_slice(&[0u8; 4]);
        out
    }

    #[test]
    fn inspect_png_parses_itxt_xmp_into_structured_section() {
        let xmp = br#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?><x:xmpmeta xmlns:x="adobe:ns:meta/" x:xmptk="Adobe XMP Core 9.1"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/" xmp:CreatorTool="Adobe Photoshop 25.5" photoshop:ColorMode="3" photoshop:ICCProfile="sRGB IEC61966-2.1"/></rdf:RDF></x:xmpmeta><?xpacket end="w"?>"#;
        let mut itxt = Vec::new();
        itxt.extend_from_slice(b"XML:com.adobe.xmp\0\0\0\0\0");
        itxt.extend_from_slice(xmp);

        let mut png = b"\x89PNG\r\n\x1A\n".to_vec();
        let mut ihdr = [0u8; 13];
        ihdr[3] = 4;
        ihdr[7] = 4;
        ihdr[8] = 8;
        ihdr[9] = 2;
        png.extend(png_chunk(b"IHDR", &ihdr));
        png.extend(png_chunk(b"iTXt", &itxt));
        png.extend(png_chunk(b"IEND", &[]));

        let rep = inspect_png(&png).unwrap();
        let xmp_sec = rep.sections.iter().find(|s| s.id == "xmp").expect("structured xmp section");
        assert!(xmp_sec.rows.iter().any(|r| r.value == "Adobe Photoshop 25.5"));
        assert!(xmp_sec.rows.iter().any(|r| r.value == "RGB (3)"));
        assert!(xmp_sec.rows.iter().any(|r| r.value == "sRGB IEC61966-2.1"));
        // 绝不再出现未解析的原始 XML
        assert!(rep.sections.iter().flat_map(|s| &s.rows).all(|r| !r.value.contains("<?xpacket") && !r.value.contains("xmlns:")));
    }

    #[test]
    fn inspect_png_decodes_raw_profile_exif_hex() {
        // 构造极简小端 TIFF/EXIF，带 Software (0x0131) = "PaintTool"
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 偏移 = 8
        tiff.extend_from_slice(&1u16.to_le_bytes()); // 1 个条目
        tiff.extend_from_slice(&0x0131u16.to_le_bytes()); // Software 标签
        tiff.extend_from_slice(&2u16.to_le_bytes()); // 类型：ASCII
        tiff.extend_from_slice(&10u32.to_le_bytes()); // 长度 count = 10
        tiff.extend_from_slice(&26u32.to_le_bytes()); // 值偏移 = 8 + 2 + 12 + 4 = 26
        tiff.extend_from_slice(&0u32.to_le_bytes()); // 下一个 IFD 偏移（无）
        tiff.extend_from_slice(b"PaintTool\0");

        let mut raw_exif = b"Exif\0\0".to_vec();
        raw_exif.extend_from_slice(&tiff);
        let hex: String = raw_exif.iter().map(|b| format!("{b:02x}")).collect();
        let payload = format!("\nexif\n{:8}\n{hex}\n", raw_exif.len());

        let mut text_chunk = b"Raw profile type exif\0".to_vec();
        text_chunk.extend_from_slice(payload.as_bytes());
        let mut png = b"\x89PNG\r\n\x1A\n".to_vec();
        let mut ihdr = [0u8; 13];
        ihdr[3] = 2;
        ihdr[7] = 2;
        ihdr[8] = 8;
        ihdr[9] = 6;
        png.extend(png_chunk(b"IHDR", &ihdr));
        png.extend(png_chunk(b"tEXt", &text_chunk));
        png.extend(png_chunk(b"IEND", &[]));

        let rep = inspect_png(&png).unwrap();
        let tags = rep.sections.iter().find(|s| s.id == "tags").expect("tags section");
        assert!(tags.rows.iter().any(|r| r.key == "EXIF/Software" && r.value == "PaintTool"), "{:?}", tags.rows);
    }
}
