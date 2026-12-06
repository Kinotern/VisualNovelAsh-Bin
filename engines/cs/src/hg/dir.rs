//! HG ↔ PNG 目录：单帧图片导出成 `<目录>/<成员名>.png`；多帧导出成 `<目录>/<成员名>/NNN_idID.png` + `frames.toml`
//! （成员名整个保留，含扩展名：[`vnab_core::workplace::png_name`]）。
//!
//! `frames.toml` 里 `[[frame]]` 的先后就是回封顺序：删一段即删帧、调换即调序、去掉 `source` 并给 PNG 即新增帧。
//! 回封时 PNG 不存在或与原帧像素相同就沿用原帧数据，所以原样导入逐字节相同。子目录里的 PNG 要都在 frames.toml 里，
//! 多帧图要有 frames.toml，单帧图要有那张 PNG；对不上就报错。原帧解不开就不能比较、也不换。

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use serde::Deserialize;

use super::{Frame, Image};
use crate::fsx;

pub fn png_encode(rgba: &[u8], w: u32, h: u32) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(rgba.len() / 3);
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut wr = enc.write_header().context(tr!("写 PNG 头失败", "failed to write PNG header"))?;
    wr.write_image_data(rgba).context(tr!("写 PNG 数据失败", "failed to write PNG data"))?;
    wr.finish().context(tr!("写 PNG 数据失败", "failed to write PNG data"))?;
    Ok(out)
}

/// 解码 PNG 为 RGBA（灰度 / RGB / 调色板 / 16 位都转成 8 位 RGBA）。
pub fn png_decode(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().context(tr!("不是有效的 PNG", "not a valid PNG"))?;
    let size = reader.output_buffer_size().filter(|&n| n <= super::MAX_BYTES).context(tr!("PNG 尺寸过大", "PNG dimensions too large"))?;
    let mut buf = vec![0; size];
    let info = reader.next_frame(&mut buf).context(tr!("PNG 数据损坏", "PNG data corrupted"))?;
    let src = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => {
            buf.truncate(info.buffer_size());
            return Ok((buf, info.width, info.height));
        }
        png::ColorType::Rgb => src.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::Grayscale => src.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => src.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        other => bail!("{}", trf!("不支持的 PNG 颜色类型 {other:?}", "unsupported PNG color type {other:?}")),
    };
    Ok((rgba, info.width, info.height))
}

/// 多帧导出时第 `index` 帧的 PNG 名。
pub fn png_name(index: usize, id: u32) -> String {
    format!("{index:03}_id{id}.png")
}

/// 单帧导出时的可选旁车元数据文件名（`<成员>.meta.toml`）。
pub fn meta_name(member: &str) -> String {
    format!("{member}.meta.toml")
}

/// 成员名去掉目录（扩展名留着）。
fn stem(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or(name)
}

fn quote(s: &str) -> String {
    toml::Value::String(s.to_owned()).to_string()
}

/// 将 HG 的全部帧导出为原始裁剪 PNG + `frames.toml` 到 `dest_dir`（绝不按画布拼合，避免偏移翻倍）。
pub fn export_frames(image: &Image, bytes_name: &str, dest_dir: &Path) -> Result<()> {
    fsx::create_dir(dest_dir)?;
    let png = |i: usize| -> Result<Vec<u8>> {
        let f = &image.frames[i];
        png_encode(&image.decode(i)?, f.width, f.height)
    };
    (0..image.frames.len()).into_par_iter().try_for_each(|i| fsx::write(&dest_dir.join(png_name(i, image.frames[i].id)), &png(i)?))?;
    fsx::write(&dest_dir.join("frames.toml"), manifest(image, bytes_name).as_bytes())
}

pub fn export_dir(image: &Image, bytes_name: &str, dir: &Path) -> Result<()> {
    let stem = stem(bytes_name);
    if image.frames.len() == 1 {
        let f = &image.frames[0];
        let png = png_encode(&image.decode(0)?, f.width, f.height)?;
        fsx::write(&dir.join(vnab_core::workplace::png_name(stem)), &png)?;
        return fsx::write(&dir.join(meta_name(stem)), single_meta(image, bytes_name).as_bytes());
    }
    export_frames(image, bytes_name, &dir.join(stem))
}

fn single_meta(image: &Image, name: &str) -> String {
    let f = &image.frames[0];
    let mut s = String::new();
    let _ = writeln!(
        s,
        "{}",
        trf!(
            "#! {name} —— 单帧 HG 元数据（可选旁车，与 PNG 同放可编辑坐标、画布、原点与透明标志）",
            "#! {name} — single-frame HG metadata (optional sidecar alongside the PNG)"
        )
    );
    let _ = writeln!(s, "format = {}", quote(image.version.magic()));
    let _ = writeln!(s, "version = 0x{:X}", image.version.number());
    let _ = writeln!(s, "id = {}", f.id);
    let _ = writeln!(s, "offset = [{}, {}]", f.offset_x, f.offset_y);
    let _ = writeln!(s, "canvas = [{}, {}]", f.canvas_width, f.canvas_height);
    let _ = writeln!(s, "origin = [{}, {}]", f.origin_x, f.origin_y);
    let _ = writeln!(s, "transparent = {}", f.transparent);
    let tags = f.tag_names().join(" ");
    let _ = writeln!(s, "{}", trf!("#! {}×{} {} 位 · 标签 {tags}", "#! {}×{} {}-bit · tags {tags}", f.width, f.height, f.bpp));
    s
}

fn manifest(image: &Image, name: &str) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "{}", trf!("#! {name} —— HG 帧表（vnab 导出）", "#! {name} — HG frame table (exported by vnab)"));
    for line in [
        tr!(
            "帧的先后就是回封顺序：删掉一段 [[frame]] 即删除该帧，调换段落即调换顺序。",
            "Frame order is the rebuild order: delete a [[frame]] block to drop it, move blocks to reorder."
        ),
        tr!(
            "source = 原文件里的帧序号（从 0 起）；新增帧不写 source，并在同目录放好 png。",
            "source = frame index in the original file (from 0); a new frame omits source and needs its png here."
        ),
        tr!(
            "png 不存在或与原帧像素相同时沿用原帧数据；帧宽高取自 PNG。",
            "A missing png, or one equal to the original pixels, keeps the original frame data; width/height come from the PNG."
        ),
        tr!(
            "offset = 帧在画布上的位置 [x, y]；canvas = 画布 [宽, 高]；origin = 原点 [x, y]；transparent = 透明标志。",
            "offset = frame position on the canvas [x, y]; canvas = [width, height]; origin = [x, y]; transparent = transparency flag."
        ),
    ] {
        let _ = writeln!(s, "#! {line}");
    }
    let _ = writeln!(s, "\nformat = {}  # {}", quote(image.version.magic()), tr!("容器种类，须与原文件相同", "container kind, must match the original"));
    let _ = writeln!(s, "version = 0x{:X}", image.version.number());
    for (i, f) in image.frames.iter().enumerate() {
        let _ = writeln!(s, "\n[[frame]]");
        let _ = writeln!(s, "source = {i}");
        let _ = writeln!(s, "png = {}", quote(&png_name(i, f.id)));
        let _ = writeln!(s, "id = {}", f.id);
        let _ = writeln!(s, "offset = [{}, {}]", f.offset_x, f.offset_y);
        let _ = writeln!(s, "canvas = [{}, {}]", f.canvas_width, f.canvas_height);
        let _ = writeln!(s, "origin = [{}, {}]", f.origin_x, f.origin_y);
        let _ = writeln!(s, "transparent = {}", f.transparent);
        let tags = f.tag_names().join(" ");
        let _ = writeln!(s, "{}", trf!("#! {}×{} {} 位 · 标签 {tags}", "#! {}×{} {}-bit · tags {tags}", f.width, f.height, f.bpp));
    }
    s
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: String,
    version: u32,
    frame: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    source: Option<usize>,
    png: String,
    id: u32,
    offset: [u32; 2],
    canvas: [u32; 2],
    origin: [i32; 2],
    transparent: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SingleMeta {
    format: Option<String>,
    version: Option<u32>,
    id: Option<u32>,
    offset: Option<[u32; 2]>,
    canvas: Option<[u32; 2]>,
    origin: Option<[i32; 2]>,
    transparent: Option<bool>,
}

/// 读 PNG；不存在返回 None，其余读不了报错。
fn read_png(path: &Path) -> Result<Option<(Vec<u8>, u32, u32)>> {
    let Some(b) = crate::game::read_if_exists(path)? else { return Ok(None) };
    png_decode(&b).map(Some).with_context(|| trf!("读取 {} 失败", "failed to read {}", path.display()))
}

/// 校验显式给定的画布不小于 `offset + (w, h)`（画布为 `[0, 0]` 时按帧尺寸自动扩展）。
fn check_explicit_canvas(offset: [u32; 2], canvas: [u32; 2], w: u32, h: u32) -> Result<()> {
    if canvas == [0, 0] {
        return Ok(());
    }
    let far = |o: u32, s: u32| o.checked_add(s).context(tr!("帧的偏移太大", "frame offset too large"));
    let (min_w, min_h) = (far(offset[0], w)?, far(offset[1], h)?);
    ensure!(
        canvas[0] >= min_w && canvas[1] >= min_h,
        "{}",
        trf!("画布 {}×{} 小于偏移加帧尺寸 {}×{}", "canvas {}×{} is smaller than offset + frame size {}×{}", canvas[0], canvas[1], min_w, min_h)
    );
    Ok(())
}

/// 用 PNG 更新帧；与原像素相同则不动（若显式关闭 `transparent` 且原像素含透明通道，则保持 `transparent = true`）。
fn apply_png(frame: &mut Frame, png: Option<(Vec<u8>, u32, u32)>, was_transparent: bool) -> Result<()> {
    let Some((rgba, w, h)) = png else {
        if !frame.transparent && was_transparent {
            let old = frame.decode().context(tr!("无法解码原帧以核对透明通道", "cannot decode the original frame to check alpha"))?;
            if old.as_chunks::<4>().0.iter().any(|p| p[3] < 255) {
                frame.transparent = true;
            }
        }
        return Ok(());
    };
    let old = frame.decode().context(tr!("原来的帧无法解码，不能替换", "the original frame cannot be decoded, so it cannot be replaced"))?;
    if (w, h) == (frame.width, frame.height) && old == rgba {
        if !frame.transparent && was_transparent && rgba.as_chunks::<4>().0.iter().any(|p| p[3] < 255) {
            frame.transparent = true;
        }
        return Ok(());
    }
    frame.replace(&rgba, w, h)
}

/// 应用单帧 PNG 与可选 `<成员>.meta.toml`。
fn import_single(image: &mut Image, png_path: &Path, meta_path: Option<&Path>) -> Result<Vec<u8>> {
    ensure!(image.frames.len() == 1, "{}", tr!("多帧 HG 请使用 frames.toml 目录导入", "multi-frame HG images require a frames.toml folder"));
    let (rgba, w, h) = read_png(png_path)?.with_context(|| trf!("缺少 {}", "{} is missing", png_path.display()))?;
    let f = &mut image.frames[0];
    let orig_offset = [f.offset_x, f.offset_y];
    let orig_canvas = [f.canvas_width, f.canvas_height];
    let was_transparent = f.transparent;
    let mut canvas_or_offset_edited = false;
    if let Some(mp) = meta_path
        && let Some(raw) = crate::game::read_if_exists(mp)?
    {
        let text = String::from_utf8(raw).with_context(|| trf!("{} 不是有效 UTF-8", "{} is not valid UTF-8", mp.display()))?;
        let meta: SingleMeta = toml::from_str(&text).with_context(|| trf!("{} 格式无效", "{} is malformed", mp.display()))?;
        if let Some(fmt) = &meta.format {
            ensure!(
                fmt == image.version.magic(),
                "{}",
                trf!("{} 的格式 {fmt} 与原文件 {} 不一致", "{} format {fmt} does not match original {}", mp.display(), image.version.magic())
            );
        }
        if let Some(ver) = meta.version {
            ensure!(
                ver == image.version.number(),
                "{}",
                trf!("{} 的版本 0x{ver:X} 与原文件 0x{:X} 不一致", "{} version 0x{ver:X} does not match original 0x{:X}", mp.display(), image.version.number())
            );
        }
        if let Some(id) = meta.id {
            f.id = id;
        }
        if let Some(off) = meta.offset {
            [f.offset_x, f.offset_y] = off;
            if off != orig_offset {
                canvas_or_offset_edited = true;
            }
        }
        if let Some(canv) = meta.canvas {
            [f.canvas_width, f.canvas_height] = canv;
            if canv != orig_canvas {
                canvas_or_offset_edited = true;
            }
        }
        if let Some(ori) = meta.origin {
            [f.origin_x, f.origin_y] = ori;
        }
        if let Some(tr_flag) = meta.transparent {
            f.transparent = tr_flag;
        }
        if canvas_or_offset_edited {
            check_explicit_canvas([f.offset_x, f.offset_y], [f.canvas_width, f.canvas_height], w, h)?;
        }
    }
    apply_png(f, Some((rgba, w, h)), was_transparent)?;
    if canvas_or_offset_edited {
        f.validate_canvas()?;
    }
    image.build()
}

/// 从单张 PNG（以及可选同级 `.meta.toml` 旁车）重建单帧 HG。
pub fn import_single_png(original: &[u8], png_path: &Path) -> Result<Vec<u8>> {
    let mut image = Image::parse(original)?;
    let name = crate::game::file_name(png_path);
    let meta = name.strip_suffix(".png").or_else(|| name.strip_suffix(".PNG")).map(|s| png_path.with_file_name(meta_name(s)));
    import_single(&mut image, png_path, meta.as_deref())
}

/// 从包含 `frames.toml` + PNG 的目录重建 HG（支持单帧与多帧，支持增删改帧及编辑元数据）。
pub fn import_frames(original: &[u8], sub: &Path) -> Result<Vec<u8>> {
    import_frames_with(Image::parse(original)?, sub)
}

fn import_frames_with(mut image: Image, sub: &Path) -> Result<Vec<u8>> {
    let toml_path = sub.join("frames.toml");
    let m: Manifest = toml::from_str(&fsx::read_text(&toml_path)?).with_context(|| trf!("{} 格式无效", "{} is malformed", toml_path.display()))?;
    ensure!(
        m.format == image.version.magic() && m.version == image.version.number(),
        "{}",
        trf!("frames.toml 的格式 {} 0x{:X} 与原文件不一致", "frames.toml format {} 0x{:X} does not match the original", m.format, m.version)
    );
    // 子目录里的 PNG 都要在帧表里；原来导出的帧可以从表里删掉（删帧），它的 PNG 留着没关系。
    let exported = image.frames.iter().enumerate().map(|(i, f)| png_name(i, f.id).to_lowercase());
    let listed: std::collections::HashSet<String> = m.frame.iter().map(|e| e.png.to_lowercase()).chain(exported).collect();
    for p in crate::game::walk(sub)? {
        let n = crate::game::file_name(&p);
        ensure!(
            p == toml_path || (p.parent() == Some(sub) && listed.contains(&n.to_lowercase())),
            "{}",
            trf!("{} 不在 frames.toml 里", "{} is not listed in frames.toml", p.display())
        );
    }
    let mut frames = Vec::with_capacity(m.frame.len());
    for (i, e) in m.frame.into_iter().enumerate() {
        ensure!(
            !e.png.contains(['/', '\\', ':']) && e.png != ".." && e.png.to_ascii_lowercase().ends_with(".png"),
            "{}",
            trf!("第 {i} 帧的 png 必须是本目录里的 .png 文件名：{}", "frame {i}: png must be a .png file name in this directory: {}", e.png)
        );
        let png = read_png(&sub.join(&e.png))?;
        let f = match e.source {
            Some(s) => {
                let mut f = image
                    .frames
                    .get(s)
                    .cloned()
                    .with_context(|| trf!("第 {i} 帧的 source {s} 超出原帧数", "frame {i}: source {s} is beyond the original frames"))?;
                let orig_offset = [f.offset_x, f.offset_y];
                let orig_canvas = [f.canvas_width, f.canvas_height];
                let was_transparent = f.transparent;
                let meta_changed = e.offset != orig_offset || e.canvas != orig_canvas;
                let (w, h) = png.as_ref().map_or((f.width, f.height), |(_, w, h)| (*w, *h));
                if meta_changed {
                    check_explicit_canvas(e.offset, e.canvas, w, h).with_context(|| trf!("第 {i} 帧（{}）", "frame {i} ({})", e.png))?;
                }
                (f.id, [f.offset_x, f.offset_y], [f.canvas_width, f.canvas_height], [f.origin_x, f.origin_y], f.transparent) =
                    (e.id, e.offset, e.canvas, e.origin, e.transparent);
                apply_png(&mut f, png, was_transparent).with_context(|| trf!("第 {i} 帧（{}）", "frame {i} ({})", e.png))?;
                if meta_changed {
                    f.validate_canvas().with_context(|| trf!("第 {i} 帧（{}）", "frame {i} ({})", e.png))?;
                }
                f
            }
            None => {
                let (rgba, w, h) = png.with_context(|| trf!("第 {i} 帧是新增帧，缺少 {}", "frame {i} is new but {} is missing", e.png))?;
                check_explicit_canvas(e.offset, e.canvas, w, h).with_context(|| trf!("第 {i} 帧（{}）", "frame {i} ({})", e.png))?;
                let mut f = Frame::blank(image.version)?;
                (f.id, [f.offset_x, f.offset_y], [f.canvas_width, f.canvas_height], [f.origin_x, f.origin_y], f.transparent) =
                    (e.id, e.offset, e.canvas, e.origin, e.transparent);
                f.replace(&rgba, w, h).with_context(|| trf!("第 {i} 帧（{}）", "frame {i} ({})", e.png))?;
                f
            }
        };
        if matches!(image.version, super::Version::Hg2(v) if v & 0xFFFF == 0x10) {
            f.validate_canvas().with_context(|| trf!("第 {i} 帧（{}）", "frame {i} ({})", e.png))?;
        }
        frames.push(f);
    }
    image.frames = frames;
    image.build()
}

pub fn import_dir(original: &[u8], name: &str, dir: &Path) -> Result<Vec<u8>> {
    let mut image = Image::parse(original)?;
    let stem = stem(name);
    let sub = dir.join(stem);
    let toml_path = sub.join("frames.toml");
    if !toml_path.is_file() {
        // 单帧图导出的是 <成员名>.png（加可选 <成员名>.meta.toml）；多帧图（和有子目录的）要有 frames.toml。
        ensure!(
            image.frames.len() == 1 && !sub.is_dir(),
            "{}",
            trf!("缺少 {}（多帧图要它）", "{} is missing (multi-frame images need it)", toml_path.display())
        );
        let png = dir.join(vnab_core::workplace::png_name(stem));
        let meta = dir.join(meta_name(stem));
        return import_single(&mut image, &png, Some(&meta));
    }
    ensure!(
        !dir.join(vnab_core::workplace::png_name(stem)).is_file() || image.frames.len() == 1,
        "{}",
        trf!(
            "{name} 是多帧图，{stem}.png 不会用到；改 {stem}\\ 目录里的 PNG",
            "{name} has several frames, so {stem}.png is not used; edit the PNGs in the {stem}\\ folder"
        )
    );
    import_frames_with(image, &sub)
}
