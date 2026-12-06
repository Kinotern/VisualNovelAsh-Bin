//! 图片格式：BMP、AP / AP-0 / AP-2 / AP-3、ANM（AN00/AN10/AN20/AN21）、PLT（PL00/01/10/11/20/30）。
//!
//! 每个文件解成若干帧（自上而下的行，通道顺序与文件相同：灰度 / BGR / BGRA）。回封以原文件为
//! 底：只改写像素区，文件头、行尾填充、控制表和尾随字节都保留；帧没改时直接返回原文件，
//! 所以没改过的图片一定逐字节相同。单张图片（BMP、AP 家族）允许改尺寸，动画要求帧数和尺寸不变。

pub mod anm;
pub mod png;
pub mod program;
mod rle;
pub mod work;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use vnab_core::inspect::{CanvasGuide, GuideKind, InspectReport, MetaSection, hex_preview};

/// 图片种类，同时是 `pic\<封包>\<种类>` 目录名。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Bmp,
    Png,
    Jpg,
    Ap,
    Ap0,
    Ap2,
    Ap3,
    Anm,
    Plt,
}

impl Kind {
    pub fn tag(self) -> &'static str {
        match self {
            Kind::Bmp => "bmp",
            Kind::Png => "png",
            Kind::Jpg => "jpg",
            Kind::Ap => "ap",
            Kind::Ap0 => "ap0",
            Kind::Ap2 => "ap2",
            Kind::Ap3 => "ap3",
            Kind::Anm => "anm",
            Kind::Plt => "plt",
        }
    }

    /// 多帧格式导出为一个目录（每帧一个 PNG）。
    pub fn animated(self) -> bool {
        matches!(self, Kind::Anm | Kind::Plt)
    }

    /// 是否带有可编辑的头偏移 `(x, y)`。
    pub fn has_offset(self) -> bool {
        matches!(self, Kind::Ap2 | Kind::Ap3)
    }

    pub fn detect(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
            return Some(Kind::Png);
        }
        Some(match bytes.get(..4)? {
            [b'B', b'M', ..] => Kind::Bmp,
            [0xFF, 0xD8, 0xFF, ..] => Kind::Jpg,
            b"AP-0" => Kind::Ap0,
            b"AP-2" => Kind::Ap2,
            b"AP-3" => Kind::Ap3,
            [b'A', b'P', ..] if bytes.len() >= 12 => Kind::Ap,
            [b'A', b'N', ..] => Kind::Anm,
            [b'P', b'L', ..] => Kind::Plt,
            _ => return None,
        })
    }
}

/// 单张静态图的可选旁车元数据（`<成员>.meta.toml`），用于自由编辑 AP-2 / AP-3 的 `(x, y)` 偏移。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaticMeta {
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
}

/// 静态图旁车元数据文件名：`<成员>.meta.toml`。
pub fn meta_name(rel: &str) -> String {
    format!("{rel}.meta.toml")
}

/// `<路径>/<成员>.png` 对应的旁车 `<路径>/<成员>.meta.toml`。
pub fn sidecar_meta_path(png_path: &Path) -> Option<PathBuf> {
    let name = png_path.file_name()?.to_string_lossy();
    let stem = name.len().checked_sub(4).filter(|&i| name[i..].eq_ignore_ascii_case(".png")).map(|i| &name[..i])?;
    Some(png_path.with_file_name(meta_name(stem)))
}

/// 序列化静态图旁车元数据。
pub fn format_static_meta(info: &Info) -> Result<String> {
    let m = StaticMeta { format: info.format.clone(), x: info.x, y: info.y };
    crate::tomlfmt::to_string(
        &m,
        tr!(
            "静态图偏移元数据（AP-2 / AP-3 可改 x、y 后与 PNG 一同放回 pic\\fix_finish）",
            "Static image offset metadata (edit x, y for AP-2 / AP-3 and place next to the PNG in pic\\fix_finish)"
        ),
    )
}

/// 读取可选旁车 `<成员>.meta.toml`。
pub fn read_static_meta(path: &Path) -> Result<Option<StaticMeta>> {
    if !path.try_exists().with_context(|| trf!("无法读取 {}", "cannot read {}", path.display()))? {
        return Ok(None);
    }
    let text = crate::fsx::read_text(path)?;
    let meta: StaticMeta = toml::from_str(&text).with_context(|| trf!("{} 格式错误", "{} is malformed", path.display()))?;
    Ok(Some(meta))
}

/// 一帧像素：自上而下，`channels` 为 1（灰度）、3（BGR）或 4（BGRA）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub channels: u8,
    pub pixels: Vec<u8>,
}

impl Frame {
    pub fn new(width: u32, height: u32, channels: u8) -> Self {
        Self { width, height, channels, pixels: vec![0; width as usize * height as usize * usize::from(channels)] }
    }

    fn row_len(&self) -> usize {
        self.width as usize * usize::from(self.channels)
    }
}

/// 写进 metadata 的说明（只给人看；回封只依据 orig 里的原文件）。
#[derive(Debug, Clone, Default, Serialize)]
pub struct Info {
    pub format: String,
    pub width: u32,
    pub height: u32,
    #[serde(skip_serializing_if = "is_zero")]
    pub x: i32,
    #[serde(skip_serializing_if = "is_zero")]
    pub y: i32,
    pub channels: u8,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<FrameInfo>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct FrameInfo {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub channels: u8,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub storage: String,
}

fn is_zero(v: &i32) -> bool {
    *v == 0
}

pub struct Decoded {
    pub kind: Kind,
    pub frames: Vec<Frame>,
    pub info: Info,
}

fn u16_at(b: &[u8], at: usize) -> Result<u16> {
    b.get(at..at + 2)
        .map(|x| u16::from_le_bytes([x[0], x[1]]))
        .ok_or_else(|| anyhow::anyhow!("{}", trf!("0x{at:X} 处数据被截断", "data truncated at 0x{at:X}")))
}

fn u32_at(b: &[u8], at: usize) -> Result<u32> {
    b.get(at..at + 4)
        .map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
        .ok_or_else(|| anyhow::anyhow!("{}", trf!("0x{at:X} 处数据被截断", "data truncated at 0x{at:X}")))
}

fn i32_at(b: &[u8], at: usize) -> Result<i32> {
    u32_at(b, at).map(|v| v as i32)
}

fn put_u32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// 单张图片的像素上限（远高于 4K），防止损坏文件导致巨量分配。
pub const MAX_PIXELS: u64 = 1 << 26;

fn check_size(w: u32, h: u32) -> Result<()> {
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        bail!("{}", trf!("图片尺寸 {w}×{h} 无效", "invalid image size {w}×{h}"));
    }
    Ok(())
}

/// 读一块像素区：`stride` 是每行字节数（含填充），`bottom_up` 为文件里自下而上存放。
fn read_region(b: &[u8], at: usize, w: u32, h: u32, channels: u8, stride: usize, bottom_up: bool) -> Result<Frame> {
    check_size(w, h)?;
    let mut f = Frame::new(w, h, channels);
    let row = f.row_len();
    let need = stride * (h as usize - 1) + row;
    if b.len() < at + need {
        let have = b.len().saturating_sub(at);
        bail!(
            "{}",
            tr!(
                format!("像素数据被截断（需要 {need} 字节，只有 {have}）"),
                format!("pixel data truncated (need {need} {}, have {have})", vnab_core::log::noun(need, "bytes"))
            )
        );
    }
    for y in 0..h as usize {
        let src = at + stride * if bottom_up { h as usize - 1 - y } else { y };
        f.pixels[y * row..][..row].copy_from_slice(&b[src..src + row]);
    }
    Ok(f)
}

/// 把帧写回像素区（不动行尾填充）。
fn write_region(b: &mut [u8], at: usize, f: &Frame, stride: usize, bottom_up: bool) {
    let row = f.row_len();
    let h = f.height as usize;
    for y in 0..h {
        let dst = at + stride * if bottom_up { h - 1 - y } else { y };
        b[dst..dst + row].copy_from_slice(&f.pixels[y * row..][..row]);
    }
}

pub fn decode(bytes: &[u8]) -> Result<Decoded> {
    let Some(kind) = Kind::detect(bytes) else { bail!("{}", tr!("未知图片格式", "unknown image format")) };
    let (frames, info) = match kind {
        Kind::Bmp => bmp_decode(bytes)?,
        Kind::Png => {
            let f = png::decode(bytes)?;
            let info = Info { format: "PNG".into(), width: f.width, height: f.height, channels: f.channels, ..Default::default() };
            (vec![f], info)
        }
        Kind::Jpg => jpg_decode(bytes)?,
        Kind::Ap | Kind::Ap0 | Kind::Ap2 | Kind::Ap3 => {
            let l = ap_layout(bytes, kind)?;
            let f = read_region(bytes, l.at, l.w, l.h, l.channels, l.stride, true)?;
            let info = Info { format: l.name.into(), width: l.w, height: l.h, x: l.x, y: l.y, channels: l.channels, ..Default::default() };
            (vec![f], info)
        }
        Kind::Anm | Kind::Plt => anm::decode(bytes)?,
    };
    Ok(Decoded { kind, frames, info })
}

/// 生成 params 系各类图片（BMP / PNG / JPEG / AP / AP-0 / AP-2 / AP-3 / ANM / PLT）的完整结构化检视报告。
#[must_use]
pub fn inspect(name: &str, bytes: &[u8], decoded: &Decoded) -> InspectReport {
    match decoded.kind {
        Kind::Anm | Kind::Plt => match anm::inspect(bytes) {
            Ok(rep) => rep,
            Err(e) => {
                let mut rep = InspectReport::default();
                let msg = format!("{e:#}");
                let mut sec = MetaSection::new("engine", tr!("动画检视错误", "Animation Inspection Error"));
                sec.push_warn(tr!("错误", "Error"), &msg, None);
                rep.warnings.push(msg);
                rep.sections.push(sec);
                rep
            }
        },
        Kind::Png | Kind::Jpg => {
            let mut rep = vnab_core::media::inspect_media(name, bytes).unwrap_or_default();
            if rep.color_summary.is_none() {
                rep.color_summary = Some(match decoded.info.channels {
                    1 => "Gray/8".to_owned(),
                    3 => "RGB/8".to_owned(),
                    _ => "RGBA/8".to_owned(),
                });
            }
            rep
        }
        Kind::Bmp => {
            let mut rep = InspectReport::default();
            let mut sec = MetaSection::new("engine", tr!("params BMP 特性", "params BMP Notes"));
            sec.push(tr!("格式", "Format"), &decoded.info.format);
            sec.push(tr!("尺寸", "Dimensions"), format!("{}×{}", decoded.info.width, decoded.info.height));
            sec.push(tr!("输出通道数", "Output channels"), decoded.info.channels.to_string());
            if !decoded.info.note.is_empty() {
                if decoded.info.format.contains("32") {
                    sec.push_warn(tr!("引擎说明", "Engine note"), &decoded.info.note, None);
                    rep.warnings.push(decoded.info.note.clone());
                } else {
                    sec.push(tr!("引擎说明", "Engine note"), &decoded.info.note);
                }
            }
            if let Ok(l) = bmp_layout(bytes)
                && l.bpp == 8
                && !l.palette.is_empty()
            {
                rep.palette = Some(l.palette.iter().map(|c| [c[2], c[1], c[0], 255]).collect());
            }
            rep.push_section(sec);
            if let Some(std_rep) = vnab_core::media::inspect_media(name, bytes) {
                rep.merge(std_rep);
            }
            rep
        }
        Kind::Ap | Kind::Ap0 | Kind::Ap2 | Kind::Ap3 => {
            let mut rep = InspectReport::default();
            let mut sec = MetaSection::new("engine", tr!("AP 图像头", "AP Image Header"));
            sec.push(tr!("格式", "Format"), &decoded.info.format);
            sec.push(tr!("尺寸", "Dimensions"), format!("{}×{}", decoded.info.width, decoded.info.height));
            sec.push(tr!("通道数", "Channels"), decoded.info.channels.to_string());
            if decoded.kind.has_offset() || decoded.info.x != 0 || decoded.info.y != 0 {
                sec.push(tr!("原点偏移", "Origin offset"), format!("({}, {})", decoded.info.x, decoded.info.y));
                if decoded.info.x != 0 || decoded.info.y != 0 {
                    rep.guides.push(CanvasGuide {
                        label: tr!("原点", "Origin").to_owned(),
                        left: i64::from(decoded.info.x),
                        top: i64::from(decoded.info.y),
                        width: 0,
                        height: 0,
                        kind: GuideKind::Origin,
                    });
                }
            }
            match decoded.kind {
                Kind::Ap => {
                    if let Ok(bpp) = u16_at(bytes, 10) {
                        sec.push_detail(
                            tr!("头部 bpp", "Header bpp"),
                            format!("{bpp} bit"),
                            tr!(
                                "引擎忽略头部 bpp 字段，固定按 32 位 BGRA（4 字节/像素）读取",
                                "Engine ignores header bpp and always reads 32-bit BGRA (4 bytes/pixel)"
                            ),
                        );
                    }
                }
                Kind::Ap2 => {
                    if let Ok(bpp) = u32_at(bytes, 20) {
                        sec.push_detail(
                            tr!("头部 bpp", "Header bpp"),
                            format!("{bpp} bit"),
                            tr!(
                                "引擎忽略头部 bpp 字段，固定按 32 位 BGRA（4 字节/像素）读取",
                                "Engine ignores header bpp and always reads 32-bit BGRA (4 bytes/pixel)"
                            ),
                        );
                    }
                }
                Kind::Ap3 => {
                    if let Ok(bpp) = u32_at(bytes, 20) {
                        sec.push(tr!("头部 bpp", "Header bpp"), format!("{bpp} bit"));
                    }
                }
                _ => {}
            }
            rep.color_summary = Some(match decoded.info.channels {
                1 => "Gray/8".to_owned(),
                3 => "BGR/8".to_owned(),
                _ => "BGRA/8".to_owned(),
            });
            if let Ok(l) = ap_layout(bytes, decoded.kind) {
                sec.push(tr!("行步幅", "Row stride"), format!("{} B", l.stride));
                let pixel_end = l.at.saturating_add(l.stride.saturating_mul(l.h as usize));
                if pixel_end < bytes.len() {
                    let tail = &bytes[pixel_end..];
                    let hex = hex_preview(tail, 32);
                    let mut unk = MetaSection::new("unknown", tr!("未解析 / 保留字节", "Unparsed / Reserved Bytes"));
                    if tail.iter().any(|&b| b != 0) {
                        let msg = trf!("像素区后存在 {} B 非零尾部字节", "{} B non-zero trailing bytes after pixels", tail.len());
                        unk.push_warn(tr!("尾部字节", "Trailing bytes"), hex, Some(msg.clone()));
                        rep.warnings.push(msg);
                    } else {
                        unk.push(tr!("尾部字节", "Trailing bytes"), trf!("{} B 全零", "{} B all zeros", tail.len()));
                    }
                    rep.push_section(unk);
                }
            }
            rep.push_section(sec);
            rep
        }
    }
}

/// 以原文件为底回封新的帧；帧没改时直接返回原文件。
pub fn rebuild(orig: &[u8], frames: &[Frame]) -> Result<Vec<u8>> {
    let d = decode(orig)?;
    if d.frames == frames {
        return Ok(orig.to_vec());
    }
    encode_frames(orig, d.kind, &d.frames, frames)
}

/// 以原文件为底回封单张静态图，并应用可选 `<成员>.meta.toml` 里的 `(x, y)` 偏移。
pub fn rebuild_static(orig: &[u8], frame: &Frame, meta: Option<&StaticMeta>) -> Result<Vec<u8>> {
    let d = decode(orig)?;
    let offset = meta.map(|m| (m.x, m.y));
    let same_meta = offset.is_none_or(|(x, y)| x == d.info.x && y == d.info.y);
    if d.frames.len() == 1 && d.frames[0] == *frame && same_meta {
        return Ok(orig.to_vec());
    }
    if let Some((x, y)) = offset
        && !d.kind.has_offset()
        && (x != 0 || y != 0)
    {
        bail!(
            "{}",
            trf!(
                "{} 格式没有 (x, y) 偏移字段（只有 AP-2 / AP-3 支持修改偏移）",
                "{} format has no (x, y) offset header (only AP-2 / AP-3 support offsets)",
                d.info.format
            )
        );
    }
    match d.kind {
        Kind::Bmp => bmp_rebuild(orig, frame),
        Kind::Png => png::encode(frame, png::Level::Best),
        Kind::Jpg => jpg_encode(frame),
        Kind::Ap | Kind::Ap0 | Kind::Ap2 | Kind::Ap3 => ap_rebuild_with(orig, d.kind, frame, offset),
        Kind::Anm | Kind::Plt => anm::rebuild(orig, &d.frames, std::slice::from_ref(frame)),
    }
}

fn encode_frames(orig: &[u8], kind: Kind, old: &[Frame], frames: &[Frame]) -> Result<Vec<u8>> {
    match kind {
        Kind::Bmp => bmp_rebuild(orig, single(frames)?),
        Kind::Png => png::encode(single(frames)?, png::Level::Best),
        Kind::Jpg => jpg_encode(single(frames)?),
        Kind::Ap | Kind::Ap0 | Kind::Ap2 | Kind::Ap3 => ap_rebuild_with(orig, kind, single(frames)?, None),
        Kind::Anm | Kind::Plt => anm::rebuild(orig, old, frames),
    }
}

fn jpg_decode(bytes: &[u8]) -> Result<(Vec<Frame>, Info)> {
    let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg).context(tr!("解码 JPEG 失败", "failed to decode JPEG"))?;
    let rgb = img.to_rgb8();
    let (w, h) = (rgb.width(), rgb.height());
    check_size(w, h)?;
    let pixels: Vec<u8> = rgb.as_raw().as_chunks::<3>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
    let frame = Frame { width: w, height: h, channels: 3, pixels };
    let info = Info { format: "JPEG".into(), width: w, height: h, channels: 3, ..Default::default() };
    Ok((vec![frame], info))
}

fn jpg_encode(frame: &Frame) -> Result<Vec<u8>> {
    let f = convert_channels(frame, 3)?;
    let rgb: Vec<u8> = f.pixels.as_chunks::<3>().0.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 92);
    enc.encode(&rgb, f.width, f.height, image::ExtendedColorType::Rgb8).context(tr!("编码 JPEG 失败", "failed to encode JPEG"))?;
    Ok(out)
}

fn single(frames: &[Frame]) -> Result<&Frame> {
    match frames {
        [f] => Ok(f),
        _ => bail!("{}", trf!("单张图片只能有 1 帧，给了 {} 帧", "a single image must have exactly 1 frame, got {}", frames.len())),
    }
}

/// 换算通道数（PNG 读进来的帧可能与原文件通道不同）。目标没有透明度而图里有透明像素、目标是灰度而图里有彩色时报错，不丢信息。
pub fn convert_channels(f: &Frame, channels: u8) -> Result<Frame> {
    if f.channels == channels {
        return Ok(f.clone());
    }
    let mut out = Frame::new(f.width, f.height, channels);
    let (from, to) = (usize::from(f.channels), usize::from(channels));
    for (src, dst) in f.pixels.chunks_exact(from).zip(out.pixels.chunks_exact_mut(to)) {
        let bgra = match from {
            1 => [src[0], src[0], src[0], 255],
            3 => [src[0], src[1], src[2], 255],
            _ => [src[0], src[1], src[2], src[3]],
        };
        if to < 4 && bgra[3] != 255 {
            bail!("{}", tr!("PNG 里有透明像素，但这种图没有透明度", "the PNG has transparent pixels, but this format has no transparency"));
        }
        match to {
            1 => {
                if bgra[0] != bgra[1] || bgra[1] != bgra[2] {
                    bail!("{}", tr!("这张图应该是灰度图，但 PNG 里有彩色像素", "this image should be grayscale, but the PNG has colored pixels"));
                }
                dst[0] = bgra[0];
            }
            3 => dst.copy_from_slice(&bgra[..3]),
            _ => dst.copy_from_slice(&bgra),
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- BMP
//
// 引擎把 BMP 当没有透明度的表面（BB16 Start.exe 的 411D50：只有 AP / AP-0 / AP-2 的表面带 alpha），32 位 BMP 的第 4 个字节不用。
// 压缩（含 BITFIELDS）的引擎不收（Graphics.dll 的 SurfaceLoadBMP 查 biCompression），这里同样报错。

struct BmpLayout {
    header_end: usize,
    pixels_at: usize,
    w: u32,
    h: u32,
    bpp: u16,
    top_down: bool,
    stride: usize,
    palette: Vec<[u8; 4]>,
}

fn bmp_layout(b: &[u8]) -> Result<BmpLayout> {
    let pixels_at = u32_at(b, 10)? as usize;
    let header = u32_at(b, 14)? as usize;
    if header < 40 {
        bail!("{}", tr!(format!("不支持的 BMP 头（{header} 字节）"), format!("unsupported BMP header ({header} {})", vnab_core::log::noun(header, "bytes"))));
    }
    let w = i32_at(b, 18)?;
    let h = i32_at(b, 22)?;
    let bpp = u16_at(b, 28)?;
    let compression = u32_at(b, 30)?;
    if w <= 0 || h == 0 || compression != 0 {
        bail!("{}", trf!("不支持的 BMP（宽 {w}，高 {h}，压缩 {compression}）", "unsupported BMP (width {w}, height {h}, compression {compression})"));
    }
    if !matches!(bpp, 8 | 24 | 32) {
        bail!("{}", trf!("不支持 {bpp} 位 BMP（支持 8 / 24 / 32 位）", "{bpp}-bit BMP is not supported (8 / 24 / 32-bit are)"));
    }
    let (w, top_down) = (w as u32, h < 0);
    let h = h.unsigned_abs();
    check_size(w, h)?;
    let stride = (w as usize * usize::from(bpp) / 8).div_ceil(4) * 4;
    let header_end = 14 + header;
    let palette = if bpp == 8 {
        let n = match u32_at(b, 46)? {
            0 => 256,
            n @ 1..=256 => n as usize,
            n => bail!(
                "{}",
                tr!(
                    format!("8 位 BMP 的调色板有 {n} 色（最多 256）"),
                    format!("8-bit BMP palette has {n} {} (at most 256)", vnab_core::log::noun(n, "colors"))
                )
            ),
        };
        let at = header_end;
        (0..n)
            .map(|i| b.get(at + i * 4..at + i * 4 + 4).map(|p| [p[0], p[1], p[2], p[3]]))
            .collect::<Option<_>>()
            .ok_or_else(|| anyhow::anyhow!("{}", tr!("BMP 调色板被截断", "BMP palette truncated")))?
    } else {
        Vec::new()
    };
    Ok(BmpLayout { header_end, pixels_at, w, h, bpp, top_down, stride, palette })
}

/// 调色板里没有的索引报错。
fn palette_color(l: &BmpLayout, index: u8) -> Result<[u8; 3]> {
    match l.palette.get(usize::from(index)) {
        Some(p) => Ok([p[0], p[1], p[2]]),
        None => bail!(
            "{}",
            tr!(
                format!("8 位 BMP 的索引 {index} 超出调色板（{} 色）", l.palette.len()),
                format!("8-bit BMP index {index} is outside the palette ({} {})", l.palette.len(), vnab_core::log::noun(l.palette.len(), "colors"))
            )
        ),
    }
}

fn bmp_decode(b: &[u8]) -> Result<(Vec<Frame>, Info)> {
    let l = bmp_layout(b)?;
    let frame = match l.bpp {
        8 => {
            let idx = read_region(b, l.pixels_at, l.w, l.h, 1, l.stride, !l.top_down)?;
            let mut f = Frame::new(l.w, l.h, 3);
            for (i, d) in idx.pixels.iter().zip(f.pixels.as_chunks_mut::<3>().0) {
                d.copy_from_slice(&palette_color(&l, *i)?);
            }
            f
        }
        24 => read_region(b, l.pixels_at, l.w, l.h, 3, l.stride, !l.top_down)?,
        _ => {
            let raw = read_region(b, l.pixels_at, l.w, l.h, 4, l.stride, !l.top_down)?;
            let mut f = Frame::new(l.w, l.h, 3);
            for (s, d) in raw.pixels.as_chunks::<4>().0.iter().zip(f.pixels.as_chunks_mut::<3>().0) {
                d.copy_from_slice(&s[..3]);
            }
            f
        }
    };
    let note = match l.bpp {
        8 => tr!("8 位调色板图：出现新颜色时自动重建调色板", "8-bit palette image: palette is rebuilt automatically when new colors are used").to_owned(),
        32 => tr!("32 位：引擎不用第 4 个字节，按不透明图导出", "32-bit: the engine ignores the fourth byte; exported as opaque").to_owned(),
        _ => String::new(),
    };
    let info = Info { format: trf!("BMP {} 位", "BMP {}-bit", l.bpp), width: l.w, height: l.h, channels: frame.channels, note, ..Default::default() };
    Ok((vec![frame], info))
}

fn bmp_rebuild(orig: &[u8], f: &Frame) -> Result<Vec<u8>> {
    let l = bmp_layout(orig)?;
    let f = convert_channels(f, 3)?;
    let same_size = f.width == l.w && f.height == l.h;
    // 写进文件的像素（8 位先尝试沿用原调色板与索引，出现新颜色时用 vnab_kit::palette 重建调色板；32 位第 4 个字节照原图）。
    let stored = match l.bpp {
        8 => {
            let mut lookup = std::collections::HashMap::new();
            for (i, p) in l.palette.iter().enumerate().rev() {
                lookup.insert([p[0], p[1], p[2]], i as u8);
            }
            let old = read_region(orig, l.pixels_at, l.w, l.h, 1, l.stride, !l.top_down)?;
            let mut idx = Frame::new(f.width, f.height, 1);
            let mut fits_original = true;
            for (n, (s, d)) in f.pixels.as_chunks::<3>().0.iter().zip(idx.pixels.iter_mut()).enumerate() {
                // 颜色没变的像素沿用原索引（调色板里可能有重复的颜色）。
                if same_size && palette_color(&l, old.pixels[n])? == *s {
                    *d = old.pixels[n];
                    continue;
                }
                if let Some(&i) = lookup.get(&[s[0], s[1], s[2]]) {
                    *d = i;
                } else {
                    fits_original = false;
                    break;
                }
            }
            if !fits_original {
                let rgba: Vec<u8> = f.pixels.as_chunks::<3>().0.iter().flat_map(|p| [p[2], p[1], p[0], 255]).collect();
                let pal = vnab_kit::palette::build_palette(&rgba, 256);
                let mapped = vnab_kit::palette::map_to_palette(&rgba, &pal);
                let rebuilt = Frame { width: f.width, height: f.height, channels: 1, pixels: mapped };
                let stride = (rebuilt.width as usize).div_ceil(4) * 4;
                let image = stride * rebuilt.height as usize;
                let mut out = orig[..l.header_end].to_vec();
                for c in &pal {
                    out.extend([c[2], c[1], c[0], 0]);
                }
                let pixels_at = out.len();
                out.resize(pixels_at + image, 0);
                write_region(&mut out, pixels_at, &rebuilt, stride, !l.top_down);
                let total = out.len() as u32;
                put_u32(&mut out, 2, total);
                put_u32(&mut out, 10, pixels_at as u32);
                put_u32(&mut out, 18, rebuilt.width);
                put_u32(&mut out, 22, if l.top_down { (rebuilt.height as i32).wrapping_neg() as u32 } else { rebuilt.height });
                put_u32(&mut out, 34, image as u32);
                put_u32(&mut out, 46, pal.len() as u32);
                return Ok(out);
            }
            idx
        }
        32 => {
            let old = read_region(orig, l.pixels_at, l.w, l.h, 4, l.stride, !l.top_down)?;
            let fourth: Vec<u8> = old.pixels.as_chunks::<4>().0.iter().map(|p| p[3]).collect();
            if !same_size && fourth.iter().any(|&b| b != fourth[0]) {
                bail!(
                    "{}",
                    tr!(
                        "32 位 BMP 的第 4 个字节各像素不同，改了尺寸就不匹配了",
                        "the fourth byte of this 32-bit BMP varies per pixel, so the image cannot be resized"
                    )
                );
            }
            let mut g = convert_channels(&f, 4)?;
            for (n, p) in g.pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                p[3] = if same_size { fourth[n] } else { fourth[0] };
            }
            g
        }
        _ => f,
    };
    if same_size {
        let mut out = orig.to_vec();
        write_region(&mut out, l.pixels_at, &stored, l.stride, !l.top_down);
        return Ok(out);
    }
    // 尺寸变了：沿用文件头与 DIB 头，重算尺寸字段，行尾填充写 0，不带尾随字节。
    let stride = (stored.width as usize * usize::from(l.bpp) / 8).div_ceil(4) * 4;
    let image = stride * stored.height as usize;
    let mut out = orig[..l.pixels_at].to_vec();
    out.resize(l.pixels_at + image, 0);
    write_region(&mut out, l.pixels_at, &stored, stride, !l.top_down);
    let total = out.len() as u32;
    put_u32(&mut out, 2, total);
    put_u32(&mut out, 18, stored.width);
    put_u32(&mut out, 22, if l.top_down { (stored.height as i32).wrapping_neg() as u32 } else { stored.height });
    put_u32(&mut out, 34, image as u32);
    Ok(out)
}

// ---------------------------------------------------------------- AP 家族
//
// 布局照引擎的读取（BB16 Start.exe 的 40CB50 认种类，Graphics.dll 的 SurfaceLoadALP 取像素）：AP、AP-2 一律每像素 4 字节，
// AP-0 一字节，AP-3 三字节、行按 4 字节补齐。头里的位深字段引擎不看（AP、AP-2 写的是 24）。

struct ApLayout {
    name: &'static str,
    at: usize,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    channels: u8,
    stride: usize,
}

fn ap_layout(b: &[u8], kind: Kind) -> Result<ApLayout> {
    Ok(match kind {
        Kind::Ap0 => {
            let (w, h) = (u32_at(b, 4)?, u32_at(b, 8)?);
            ApLayout { name: tr!("AP-0（灰度）", "AP-0 (grayscale)"), at: 12, x: 0, y: 0, w, h, channels: 1, stride: w as usize }
        }
        Kind::Ap2 => {
            let (x, y, w, h) = (i32_at(b, 4)?, i32_at(b, 8)?, u32_at(b, 12)?, u32_at(b, 16)?);
            ApLayout { name: "AP-2", at: 24, x, y, w, h, channels: 4, stride: w as usize * 4 }
        }
        Kind::Ap3 => {
            let (x, y, w, h, bpp) = (i32_at(b, 4)?, i32_at(b, 8)?, u32_at(b, 12)?, u32_at(b, 16)?, u32_at(b, 20)?);
            if bpp != 24 {
                bail!("{}", trf!("AP-3 的位深是 {bpp}，引擎只按 24 位读", "AP-3 bit depth is {bpp}; the engine only reads 24-bit"));
            }
            ApLayout { name: "AP-3", at: 24, x, y, w, h, channels: 3, stride: (w as usize * 3).div_ceil(4) * 4 }
        }
        _ => {
            let (w, h) = (u32_at(b, 2)?, u32_at(b, 6)?);
            check_size(w, h)?;
            let want = w as usize * h as usize * 4;
            if b.len() - 12 != want {
                let got = b.len() - 12;
                bail!(
                    "{}",
                    tr!(
                        format!("AP 的像素数据有 {got} 字节，尺寸 {w}×{h} 应是 {want} 字节（每像素 4 字节）"),
                        format!("AP has {got} {} of pixel data, size {w}×{h} needs {want} (4 bytes per pixel)", vnab_core::log::noun(got, "bytes"))
                    )
                );
            }
            ApLayout { name: "AP", at: 12, x: 0, y: 0, w, h, channels: 4, stride: w as usize * 4 }
        }
    })
}

fn ap_rebuild_with(orig: &[u8], kind: Kind, f: &Frame, offset: Option<(i32, i32)>) -> Result<Vec<u8>> {
    let l = ap_layout(orig, kind)?;
    let f = convert_channels(f, l.channels)?;
    let mut out = if f.width == l.w && f.height == l.h {
        let mut out = orig.to_vec();
        write_region(&mut out, l.at, &f, l.stride, true);
        out
    } else {
        let stride = if kind == Kind::Ap3 { f.row_len().div_ceil(4) * 4 } else { f.row_len() };
        let mut out = orig[..l.at].to_vec();
        out.resize(l.at + stride * f.height as usize, 0);
        write_region(&mut out, l.at, &f, stride, true);
        match kind {
            Kind::Ap0 => {
                put_u32(&mut out, 4, f.width);
                put_u32(&mut out, 8, f.height);
            }
            Kind::Ap2 | Kind::Ap3 => {
                put_u32(&mut out, 12, f.width);
                put_u32(&mut out, 16, f.height);
            }
            _ => {
                put_u32(&mut out, 2, f.width);
                put_u32(&mut out, 6, f.height);
            }
        }
        out
    };
    if let Some((x, y)) = offset
        && matches!(kind, Kind::Ap2 | Kind::Ap3)
    {
        put_u32(&mut out, 4, x as u32);
        put_u32(&mut out, 8, y as u32);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bmp_round_trip() {
        // 3×2、24 位、自下而上，行尾填充非零。
        let mut b = vec![0u8; 54];
        b[..2].copy_from_slice(b"BM");
        put_u32(&mut b, 10, 54);
        put_u32(&mut b, 14, 40);
        put_u32(&mut b, 18, 3);
        put_u32(&mut b, 22, 2);
        b[28] = 24;
        b.extend((0..24).map(|i| i as u8 + 1));
        let d = decode(&b).unwrap();
        assert_eq!(rebuild(&b, &d.frames).unwrap(), b);
        let mut f = d.frames[0].clone();
        f.pixels[0] = 200;
        let out = rebuild(&b, &[f.clone()]).unwrap();
        assert_eq!(decode(&out).unwrap().frames[0], f);
        assert_eq!(out[54 + 9], b[54 + 9], "行尾填充保持不变");
    }

    /// 2×1 的 BMP：头 + 调色板 + 像素。
    fn bmp(bpp: u16, compression: u32, colors: u32, palette: &[u8], pixels: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; 54];
        b[..2].copy_from_slice(b"BM");
        put_u32(&mut b, 10, 54 + palette.len() as u32);
        put_u32(&mut b, 14, 40);
        put_u32(&mut b, 18, 2);
        put_u32(&mut b, 22, 1);
        b[28..30].copy_from_slice(&bpp.to_le_bytes());
        put_u32(&mut b, 30, compression);
        put_u32(&mut b, 46, colors);
        b.extend(palette);
        b.extend(pixels);
        b
    }

    /// 32 位 BMP：引擎不用第 4 个字节，按不透明图导出（不管它是不是全 0），回封照原图；PNG 里画了透明度报错。
    #[test]
    fn bmp32_has_no_alpha() {
        for fourth in [[0u8, 0], [7, 9]] {
            let b = bmp(32, 0, 0, &[], &[1, 2, 3, fourth[0], 4, 5, 6, fourth[1]]);
            let d = decode(&b).unwrap();
            assert_eq!((d.frames[0].channels, d.frames[0].pixels.as_slice()), (3, &[1, 2, 3, 4, 5, 6][..]));
            let mut f = d.frames[0].clone();
            f.pixels[0] = 99;
            let out = rebuild(&b, &[f]).unwrap();
            assert_eq!(out[54..], [99, 2, 3, fourth[0], 4, 5, 6, fourth[1]]);
            let clear = Frame { width: 2, height: 1, channels: 4, pixels: vec![1, 2, 3, 128, 4, 5, 6, 255] };
            assert!(rebuild(&b, &[clear]).is_err());
            // 改尺寸：第 4 个字节都一样才行。
            let big = Frame::new(3, 1, 3);
            assert_eq!(rebuild(&b, &[big]).is_ok(), fourth[0] == fourth[1]);
        }
        assert!(decode(&bmp(32, 3, 0, &[], &[0; 8])).is_err(), "BITFIELDS");
    }

    /// 8 位 BMP：没改的像素沿用原索引（调色板里有重复颜色）；引入新颜色时自动重建调色板；索引、调色板越界报错。
    #[test]
    fn bmp8_keeps_indices() {
        let palette = [1, 1, 1, 0, 9, 9, 9, 0, 1, 1, 1, 0];
        let b = bmp(8, 0, 3, &palette, &[2, 0, 0, 0]);
        let mut f = decode(&b).unwrap().frames[0].clone();
        f.pixels[3..].copy_from_slice(&[9, 9, 9]);
        let out = rebuild(&b, &[f.clone()]).unwrap();
        assert_eq!(out[66..68], [2, 1]);
        // 引入新颜色时通过 vnab_kit::palette 重建 8 位调色板。
        f.pixels[0] = 77;
        let rebuilt = rebuild(&b, &[f.clone()]).unwrap();
        assert_eq!(decode(&rebuilt).unwrap().frames[0], f);
        assert!(decode(&bmp(8, 0, 3, &palette, &[3, 0, 0, 0])).is_err());
        assert!(decode(&bmp(8, 0, 300, &palette, &[0; 4])).is_err());
    }

    #[test]
    fn static_meta_png_and_jpg_roundtrip() {
        let mut ap2 = b"AP-2".to_vec();
        for v in [10i32, -5, 2, 1, 24] {
            ap2.extend(v.to_le_bytes());
        }
        ap2.extend([10u8, 20, 30, 255, 40, 50, 60, 128]);
        let d = decode(&ap2).unwrap();
        assert_eq!((d.info.x, d.info.y), (10, -5));
        let meta = StaticMeta { format: "AP-2".into(), x: -12, y: 34 };
        let moved = rebuild_static(&ap2, &d.frames[0], Some(&meta)).unwrap();
        let d2 = decode(&moved).unwrap();
        assert_eq!((d2.info.x, d2.info.y), (-12, 34));
        assert_eq!(d2.frames, d.frames);
        // PNG & JPEG 支持检测、解码与回封。
        let f = Frame { width: 2, height: 2, channels: 3, pixels: vec![10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120] };
        let p = png::encode(&f, png::Level::Fast).unwrap();
        assert_eq!(Kind::detect(&p), Some(Kind::Png));
        assert_eq!(decode(&p).unwrap().frames[0], f);
        let j = jpg_encode(&f).unwrap();
        assert_eq!(Kind::detect(&j), Some(Kind::Jpg));
        let jd = decode(&j).unwrap();
        assert_eq!((jd.kind, jd.info.width, jd.info.height), (Kind::Jpg, 2, 2));
        assert_eq!(rebuild(&j, &jd.frames).unwrap(), j);
    }

    /// AP 一律每像素 4 字节，长度要正好；AP-3 只有 24 位。
    #[test]
    fn ap_layouts() {
        let ap = |n: usize| {
            let mut b = b"AP".to_vec();
            b.extend(2u32.to_le_bytes());
            b.extend(1u32.to_le_bytes());
            b.extend(24u16.to_le_bytes());
            b.extend(vec![5; n]);
            b
        };
        assert_eq!(decode(&ap(8)).unwrap().frames[0].channels, 4);
        for n in [2, 6, 7, 9, 12] {
            assert!(decode(&ap(n)).is_err(), "{n}");
        }
        let ap3 = |bpp: u32| {
            let mut b = b"AP-3".to_vec();
            for v in [0, 0, 2u32, 1, bpp] {
                b.extend(v.to_le_bytes());
            }
            b.extend([1; 8]);
            b
        };
        assert_eq!(decode(&ap3(24)).unwrap().frames[0].channels, 3);
        assert!(decode(&ap3(32)).is_err());
    }
}
