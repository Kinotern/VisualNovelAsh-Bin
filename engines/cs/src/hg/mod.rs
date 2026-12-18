//! HG-2 / HG-3 图片（CatSystem2 的 `.hg2` / `.hg3`）。
//!
//! ```text
//! 文件头  char[4] "HG-2"/"HG-3" · u32 头长(=12) · u32 版本（HG-3 0x300；HG-2 0x10/0x20/0x25）
//! 之后是帧链，每帧的“下一帧偏移”相对本帧开头，0 = 最后一帧（最后一帧一直延伸到文件尾）。
//!
//! HG-3 帧  u32 下一帧偏移 · u32 帧 ID · 标签链
//!   标签   char[8] 名字（第一个 NUL 处截断，其后字节照存）· u32 下一标签偏移（相对标签头，0 = 最后）
//!          · u32 载荷长 · 载荷 · [到下一标签之前的多余字节]
//!   stdinfo  40 字节：u32 宽 高 位深(24/32) · u32 偏移 x y · u32 画布 宽 高 · u32 透明 · i32 原点 x y
//!   img####  u32 起始行 · u32 行数 · u32 数据流压缩长 解压长 · u32 命令流压缩长 解压长 · 两个 zlib 流
//!   img_jpg  JPEG 文件；配 img_al：u32 压缩长 · u32 解压长(=宽×高) · zlib 的 alpha 平面
//!   ats####  20 字节：i32 x y · u32 宽 高 · u32 颜色；cptype / imgmode 4 字节
//!
//! HG-2 帧（版本 0x10 只有一帧，帧头 0x24 字节）
//!   0x00 u32 宽 高 位深 · 0x0C 2×u32 保留 · 0x14 u32 数据流压缩长 解压长 命令流压缩长 解压长
//!   0x24 u32 像素数据相对 0x24 的偏移 · u32 ID · u32 画布 宽 高 · i32 偏移 x y · u32 透明 · 0x40 u32 下一帧偏移
//!   0x44 i32 原点 x y（只有 0x25）
//! ```
//! 像素编码见 [`codec`]，行自下而上、BGR(A)。JPEG 帧自上而下。
//!
//! 每帧的标签（HG-2 是帧头和数据）原样保存，生成时只把公开的元数据字段写回、重算链接偏移，
//! 所以没改过的图片逐字节相同。替换像素时整帧改用一个 `img0000`（HG-2 是帧内两个流）。

mod codec;
mod dir;

pub use dir::{export_dir, export_frames, import_dir, import_frames, import_single_png, meta_name, png_decode, png_encode, png_name};

use anyhow::{Context, Result, bail, ensure};
use vnab_core::inspect::{CanvasGuide, GuideKind, InspectReport, MetaSection, hex_preview};

use crate::io::{Reader, Writer};

/// 单帧 RGBA 字节上限（256 MiB），防止损坏文件导致巨量分配。
const MAX_BYTES: usize = 256 << 20;

pub fn is_hg(bytes: &[u8]) -> bool {
    matches!(bytes.get(..4), Some(b"HG-2" | b"HG-3"))
}

/// 首帧几何与画布元信息（只解析文件头 / `stdinfo`，不读取或克隆像素数据）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StdInfo {
    pub width: u32,
    pub height: u32,
    pub bpp: u32,
    pub offset_x: u32,
    pub offset_y: u32,
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub origin_x: i32,
    pub origin_y: i32,
    pub transparent: bool,
}

/// 仅解析 HG-2 / HG-3 首帧的 `stdinfo`（通常前 128 字节即足够）。
/// 若传入前缀字节尚不足以覆盖首帧的 `stdinfo`（例如某张 HG-3 的 `stdinfo` 不在第一个标签），返回 `Ok(None)`，由调用方回退到完整读取。
pub fn read_stdinfo(bytes: &[u8]) -> Result<Option<StdInfo>> {
    if bytes.len() < 12 {
        return Ok(None);
    }
    let mut r = Reader::new(bytes);
    let magic = r.take(4).context(tr!("不是 HG 图片", "not an HG image"))?;
    let head = r.u32()?;
    ensure!(head == 12, "{}", trf!("文件头长度 {head} 不是 12", "header size {head} is not 12"));
    let v = r.u32()?;
    match magic {
        b"HG-3" => {
            // 文件头(12) + 帧头(next_frame: u32, frame_id: u32) = 20
            if bytes.len() < 20 {
                return Ok(None);
            }
            let next_frame = r.u32()? as usize;
            let _frame_id = r.u32()?;
            let frame_limit = if next_frame == 0 { bytes.len() } else { (12usize.saturating_add(next_frame)).min(bytes.len()) };
            let mut at = 20usize;
            loop {
                if at + 16 > frame_limit {
                    return Ok(None);
                }
                let raw_name: [u8; 8] = bytes[at..at + 8].try_into()?;
                let n = raw_name.iter().position(|&b| b == 0).unwrap_or(8);
                ensure!(
                    raw_name[..n].is_ascii(),
                    "{}",
                    trf!("0x{at:X} 处的标签名 {} 不是 ASCII", "the tag name {} at 0x{at:X} is not ASCII", crate::io::hex(&raw_name))
                );
                let mut hr = Reader::new(&bytes[at + 8..at + 16]);
                let advance = hr.u32()? as usize;
                let size = hr.u32()? as usize;
                if &raw_name[..n] == b"stdinfo" {
                    ensure!(size >= 40, "{}", tr!("stdinfo 不足 40 字节", "stdinfo is shorter than 40 bytes"));
                    if at + 16 + 40 > frame_limit {
                        return Ok(None);
                    }
                    let mut s = Reader::new(&bytes[at + 16..at + 56]);
                    let (width, height, bpp, offset_x, offset_y) = (s.u32()?, s.u32()?, s.u32()?, s.u32()?, s.u32()?);
                    let (canvas_width, canvas_height, transparent_raw, origin_x, origin_y) = (s.u32()?, s.u32()?, s.u32()?, s.i32()?, s.i32()?);
                    return Ok(Some(StdInfo {
                        width,
                        height,
                        bpp,
                        offset_x,
                        offset_y,
                        canvas_width,
                        canvas_height,
                        origin_x,
                        origin_y,
                        transparent: transparent_raw != 0,
                    }));
                }
                if advance == 0 {
                    bail!("{}", tr!("帧没有 stdinfo 标签", "frame has no stdinfo tag"));
                }
                if advance < 16 {
                    bail!("{}", trf!("0x{at:X} 处标签的下一标签偏移 {advance} 无效", "tag at 0x{at:X} has an invalid next-tag offset {advance}"));
                }
                let Some(next_at) = at.checked_add(advance) else {
                    return Ok(None);
                };
                if next_at > frame_limit {
                    return Ok(None);
                }
                at = next_at;
            }
        }
        b"HG-2" => {
            let min = Version::hg2_head(v)?;
            if bytes.len() < 12 + min {
                return Ok(None);
            }
            let b = &bytes[12..12 + min];
            let mut fr = Reader::new(b);
            let (width, height, bpp) = (fr.u32()?, fr.u32()?, fr.u32()?);
            let mut info = StdInfo {
                width,
                height,
                bpp,
                offset_x: 0,
                offset_y: 0,
                canvas_width: width,
                canvas_height: height,
                origin_x: 0,
                origin_y: 0,
                transparent: bpp == 32,
            };
            if min > 0x24 {
                fr.seek(0x28)?;
                let _id = fr.u32()?;
                (info.canvas_width, info.canvas_height, info.offset_x, info.offset_y) = (fr.u32()?, fr.u32()?, fr.u32()?, fr.u32()?);
                info.transparent = fr.u32()? != 0;
                if min == 0x4C {
                    fr.seek(0x44)?;
                    (info.origin_x, info.origin_y) = (fr.i32()?, fr.i32()?);
                }
            }
            Ok(Some(info))
        }
        _ => bail!("{}", tr!("不是 HG 图片", "not an HG image")),
    }
}

/// 容器种类和文件头里的原始版本字。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    Hg2(u32),
    Hg3(u32),
}

impl Version {
    pub fn magic(self) -> &'static str {
        match self {
            Version::Hg2(_) => "HG-2",
            Version::Hg3(_) => "HG-3",
        }
    }

    pub fn number(self) -> u32 {
        match self {
            Version::Hg2(v) | Version::Hg3(v) => v,
        }
    }

    /// HG-2 帧头长度（HG-2 版本字按 u16 读）。
    fn hg2_head(v: u32) -> Result<usize> {
        Ok(match v & 0xFFFF {
            0x10 => 0x24,
            0x20 => 0x44,
            0x25 => 0x4C,
            _ => bail!("{}", trf!("不支持的 HG-2 版本 0x{v:X}", "unsupported HG-2 version 0x{v:X}")),
        })
    }
}

/// HG-3 标签。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    /// 完整 8 字节名字（NUL 之后可能还有非零字节）。
    pub raw_name: [u8; 8],
    pub data: Vec<u8>,
    /// 载荷之后、下一标签之前的字节（最后一个标签则到帧尾）。
    pub extra: Vec<u8>,
}

impl Tag {
    fn new(name: &str, data: Vec<u8>) -> Self {
        let mut raw_name = [0; 8];
        raw_name[..name.len()].copy_from_slice(name.as_bytes());
        Self { raw_name, data, extra: Vec::new() }
    }

    /// 名字（第一个 NUL 处截断）；读标签时核对过是 ASCII。
    pub fn name(&self) -> &str {
        let n = self.raw_name.iter().position(|&b| b == 0).unwrap_or(8);
        std::str::from_utf8(&self.raw_name[..n]).unwrap_or_default()
    }

    /// 像素标签：`img####`、`img_jpg`、`img_al`（`imgmode` 是元数据）。
    fn is_image(&self) -> bool {
        matches!(self.name(), "img_jpg" | "img_al") || self.is_slice()
    }

    /// 以 `img` 开头、不是已知的标签：不知道是像素还是元数据。
    fn is_unknown_image(&self) -> bool {
        self.name().starts_with("img") && self.name() != "imgmode" && !self.is_image()
    }

    /// `img####`。
    fn is_slice(&self) -> bool {
        self.name().strip_prefix("img").is_some_and(|n| n.len() == 4 && n.bytes().all(|b| b.is_ascii_digit()))
    }

    /// `img####` 的切片。
    fn slice(&self) -> Option<Result<Slice<'_>>> {
        self.is_slice().then(|| {
            let mut r = Reader::new(&self.data);
            let (start, rows) = (r.u32()?, r.u32()?);
            Ok(Slice { start, rows, streams: streams(&mut r)? })
        })
    }
}

/// 读 4 个长度和其后的两个流。
fn streams<'a>(r: &mut Reader<'a>) -> Result<codec::Streams<'a>> {
    let (dp, ds, cp, cs) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
    Ok(codec::Streams { data: r.take(dp as usize)?, data_size: ds, cmd: r.take(cp as usize)?, cmd_size: cs })
}

struct Slice<'a> {
    start: u32,
    rows: u32,
    streams: codec::Streams<'a>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Body {
    Hg3(Vec<Tag>),
    /// 帧头（到像素数据为止）和其后的全部字节（两个流 + 尾随）。
    Hg2 {
        head: Vec<u8>,
        data: Vec<u8>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    /// 24 或 32。
    pub bpp: u32,
    pub offset_x: u32,
    pub offset_y: u32,
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub origin_x: i32,
    pub origin_y: i32,
    pub transparent: bool,
    /// 文件里透明字段的原值（可能不是 0/1）；`transparent` 没改时照写它。
    transparent_raw: u32,
    /// Original terminal link explicitly points to EOF rather than zero.
    eof_link: bool,
    body: Body,
}

impl Frame {
    /// 标签名（HG-2 没有标签，返回空）。
    pub fn tag_names(&self) -> Vec<&str> {
        match &self.body {
            Body::Hg3(tags) => tags.iter().map(Tag::name).collect(),
            Body::Hg2 { .. } => Vec::new(),
        }
    }

    /// 原始标签（HG-3）。
    pub fn tags(&self) -> &[Tag] {
        match &self.body {
            Body::Hg3(tags) => tags,
            Body::Hg2 { .. } => &[],
        }
    }

    /// 原始透明字段值（可能不是 0/1）。
    #[must_use]
    pub fn transparent_raw(&self) -> u32 {
        self.transparent_raw
    }

    fn transparent_word(&self) -> u32 {
        if (self.transparent_raw != 0) == self.transparent { self.transparent_raw } else { u32::from(self.transparent) }
    }

    fn parse_hg3(b: &[u8]) -> Result<Self> {
        let mut r = Reader::new(b);
        r.u32()?;
        let id = r.u32()?;
        let mut tags = Vec::new();
        loop {
            let at = r.pos();
            let raw_name: [u8; 8] = r.take(8)?.try_into()?;
            let n = raw_name.iter().position(|&b| b == 0).unwrap_or(8);
            ensure!(
                raw_name[..n].is_ascii(),
                "{}",
                trf!("0x{at:X} 处的标签名 {} 不是 ASCII", "the tag name {} at 0x{at:X} is not ASCII", crate::io::hex(&raw_name))
            );
            let (advance, size) = (r.u32()? as usize, r.u32()? as usize);
            let data = r.take(size)?.to_vec();
            let end = if advance == 0 { b.len() } else { at + advance };
            ensure!(
                end >= r.pos() && end <= b.len(),
                "{}",
                trf!("0x{at:X} 处标签的下一标签偏移 {advance} 无效", "tag at 0x{at:X} has an invalid next-tag offset {advance}")
            );
            let extra = r.take(end - r.pos())?.to_vec();
            tags.push(Tag { raw_name, data, extra });
            if advance == 0 {
                break;
            }
        }
        let info = tags.iter().find(|t| t.name() == "stdinfo").context(tr!("帧没有 stdinfo 标签", "frame has no stdinfo tag"))?;
        ensure!(info.data.len() >= 40, "{}", tr!("stdinfo 不足 40 字节", "stdinfo is shorter than 40 bytes"));
        let mut s = Reader::new(&info.data);
        let (width, height, bpp, offset_x, offset_y) = (s.u32()?, s.u32()?, s.u32()?, s.u32()?, s.u32()?);
        let (canvas_width, canvas_height, transparent_raw, origin_x, origin_y) = (s.u32()?, s.u32()?, s.u32()?, s.i32()?, s.i32()?);
        Ok(Self {
            id,
            width,
            height,
            bpp,
            offset_x,
            offset_y,
            canvas_width,
            canvas_height,
            origin_x,
            origin_y,
            transparent: transparent_raw != 0,
            transparent_raw,
            eof_link: false,
            body: Body::Hg3(tags),
        })
    }

    fn parse_hg2(b: &[u8], version: u32) -> Result<Self> {
        let min = Version::hg2_head(version)?;
        let mut r = Reader::new(b);
        let (width, height, bpp) = (r.u32()?, r.u32()?, r.u32()?);
        let mut f = Self {
            id: 0,
            width,
            height,
            bpp,
            offset_x: 0,
            offset_y: 0,
            canvas_width: width,
            canvas_height: height,
            origin_x: 0,
            origin_y: 0,
            transparent: bpp == 32,
            transparent_raw: u32::from(bpp == 32),
            eof_link: false,
            body: Body::Hg2 { head: Vec::new(), data: Vec::new() },
        };
        let mut data_at = 0x24;
        if min > 0x24 {
            r.seek(0x24)?;
            data_at += r.u32()? as usize;
            ensure!(data_at >= min && data_at <= b.len(), "{}", tr!("HG-2 像素数据偏移无效", "invalid HG-2 pixel data offset"));
            f.id = r.u32()?;
            (f.canvas_width, f.canvas_height, f.offset_x, f.offset_y) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
            f.transparent_raw = r.u32()?;
            f.transparent = f.transparent_raw != 0;
            if min == 0x4C {
                r.seek(0x44)?;
                (f.origin_x, f.origin_y) = (r.i32()?, r.i32()?);
            }
        }
        ensure!(b.len() >= data_at, "{}", tr!("HG-2 帧头不完整", "truncated HG-2 frame header"));
        f.body = Body::Hg2 { head: b[..data_at].to_vec(), data: b[data_at..].to_vec() };
        Ok(f)
    }

    /// 帧字节（下一帧偏移先写 0，由 [`Image::build`] 填）。
    fn bytes(&self, version: Version) -> Result<Vec<u8>> {
        let mut w = Writer::new();
        match &self.body {
            Body::Hg3(tags) => {
                w.u32(0);
                w.u32(self.id);
                for (i, t) in tags.iter().enumerate() {
                    w.bytes(&t.raw_name);
                    let len = 16 + t.data.len() + t.extra.len();
                    w.len_u32(if i + 1 == tags.len() { 0 } else { len }, tr!("标签长度", "tag length"))?;
                    w.len_u32(t.data.len(), tr!("标签载荷长度", "tag payload length"))?;
                    if t.name() == "stdinfo" {
                        let mut s = Writer::new();
                        for v in
                            [self.width, self.height, self.bpp, self.offset_x, self.offset_y, self.canvas_width, self.canvas_height, self.transparent_word()]
                        {
                            s.u32(v);
                        }
                        s.i32(self.origin_x);
                        s.i32(self.origin_y);
                        s.bytes(&t.data[40..]);
                        w.bytes(&s.buf);
                    } else {
                        w.bytes(&t.data);
                    }
                    w.bytes(&t.extra);
                }
            }
            Body::Hg2 { head, data } => {
                let v = version.number() & 0xFFFF;
                let mut h = head.clone();
                let mut put = |at: usize, v: u32| h[at..at + 4].copy_from_slice(&v.to_le_bytes());
                put(0, self.width);
                put(4, self.height);
                put(8, self.bpp);
                if v == 0x10 {
                    let derived = (0, 0, 0, self.width, self.height, 0, 0, self.bpp == 32);
                    let actual = (self.id, self.offset_x, self.offset_y, self.canvas_width, self.canvas_height, self.origin_x, self.origin_y, self.transparent);
                    ensure!(
                        actual == derived,
                        "{}",
                        tr!(
                            "HG-2 0x10 没有 ID / 偏移 / 画布 / 原点 / 透明字段，不能修改",
                            "HG-2 0x10 has no ID / offset / canvas / origin / transparent fields to change"
                        )
                    );
                } else {
                    for (i, v) in
                        [self.id, self.canvas_width, self.canvas_height, self.offset_x, self.offset_y, self.transparent_word()].into_iter().enumerate()
                    {
                        put(0x28 + i * 4, v);
                    }
                    if v == 0x25 {
                        put(0x44, self.origin_x as u32);
                        put(0x48, self.origin_y as u32);
                    } else {
                        ensure!(self.origin_x == 0 && self.origin_y == 0, "{}", tr!("HG-2 0x20 没有原点字段", "HG-2 0x20 has no origin fields"));
                    }
                }
                w.bytes(&h);
                w.bytes(data);
            }
        }
        Ok(w.finish())
    }

    /// 解码成自上而下的 RGBA。
    pub fn decode(&self) -> Result<Vec<u8>> {
        let (w, h) = (self.width as usize, self.height as usize);
        let len = w.checked_mul(h).and_then(|n| n.checked_mul(4)).filter(|&n| n <= MAX_BYTES);
        let len = len.with_context(|| trf!("帧尺寸 {w}×{h} 超限", "frame size {w}×{h} exceeds the limit"))?;
        let mut out = vec![0u8; len];
        match &self.body {
            Body::Hg3(tags) => {
                if let Some(t) = tags.iter().find(|t| t.is_unknown_image()) {
                    bail!("{}", trf!("不支持的像素标签 {}", "unsupported pixel tag {}", t.name()));
                }
                if let Some(jpg) = tags.iter().find(|t| t.name() == "img_jpg") {
                    ensure!(
                        !tags.iter().any(Tag::is_slice),
                        "{}",
                        tr!("同一帧里既有 img_jpg 又有 img####，不知道用哪个", "the frame has both img_jpg and img####; which one is used is unknown")
                    );
                    return self.decode_jpeg(&jpg.data, tags.iter().find(|t| t.name() == "img_al"), out);
                }
                let mut slices = Vec::new();
                for t in tags.iter().filter(|t| t.is_image()) {
                    match t.slice() {
                        Some(s) => slices.push(s?),
                        None => bail!("{}", trf!("不支持的像素标签 {}", "unsupported pixel tag {}", t.name())),
                    }
                }
                slices.sort_by_key(|s| s.start);
                let mut next = 0;
                for s in &slices {
                    ensure!(
                        s.start as usize == next && s.rows as usize <= h - next,
                        "{}",
                        tr!("像素切片的行号不连续或越界", "pixel slices are not contiguous or out of range")
                    );
                    self.decode_rows(&s.streams, next, s.rows as usize, &mut out)?;
                    next += s.rows as usize;
                }
                ensure!(
                    next == h,
                    "{}",
                    tr!(
                        format!("像素切片只有 {next} 行，帧高 {h}"),
                        format!("pixel slices cover {next} {}, frame height is {h}", vnab_core::log::noun(next, "rows"))
                    )
                );
            }
            Body::Hg2 { head, data } => {
                let mut r = Reader::new(head);
                r.seek(0x14)?;
                let (dp, ds, cp, cs) = (r.u32()? as usize, r.u32()?, r.u32()? as usize, r.u32()?);
                let all = data.get(..dp + cp).context(tr!("HG-2 像素流不完整", "truncated HG-2 pixel streams"))?;
                let s = codec::Streams { data: &all[..dp], data_size: ds, cmd: &all[dp..], cmd_size: cs };
                self.decode_rows(&s, 0, h, &mut out)?;
            }
        }
        Ok(out)
    }

    fn channels(&self) -> Result<usize> {
        match self.bpp {
            24 => Ok(3),
            32 => Ok(4),
            b => bail!("{}", trf!("不支持的位深 {b}", "unsupported bit depth {b}")),
        }
    }

    /// 解一个切片（文件行 `start..start+rows`，自下而上）写进自上而下的 RGBA。
    fn decode_rows(&self, s: &codec::Streams, start: usize, rows: usize, out: &mut [u8]) -> Result<()> {
        let (w, h) = (self.width as usize, self.height as usize);
        let ch = self.channels()?;
        let px = codec::decode(s, w, ch, rows)?;
        let stride = codec::stride(w, ch);
        for (r, src) in px.chunks_exact(stride).enumerate() {
            let dst = &mut out[(h - 1 - start - r) * w * 4..][..w * 4];
            let dst = dst.as_chunks_mut::<4>().0;
            if ch == 4 {
                for (d, s) in dst.iter_mut().zip(src.as_chunks::<4>().0) {
                    *d = [s[2], s[1], s[0], s[3]];
                }
            } else {
                for (d, s) in dst.iter_mut().zip(src.as_chunks::<3>().0) {
                    *d = [s[2], s[1], s[0], 255];
                }
            }
        }
        Ok(())
    }

    fn decode_jpeg(&self, jpg: &[u8], alpha: Option<&Tag>, mut out: Vec<u8>) -> Result<Vec<u8>> {
        let n = out.len() / 4;
        let mut d = jpeg_decoder::Decoder::new(jpg);
        let px = d.decode().context(tr!("JPEG 解码失败", "JPEG decoding failed"))?;
        let info = d.info().context(tr!("JPEG 缺少图像信息", "JPEG has no image info"))?;
        ensure!(
            (u32::from(info.width), u32::from(info.height)) == (self.width, self.height),
            "{}",
            tr!("JPEG 尺寸与 stdinfo 不一致", "JPEG size does not match stdinfo")
        );
        let alpha = match alpha {
            Some(t) => {
                let mut r = Reader::new(&t.data);
                let (packed, size) = (r.u32()? as usize, r.u32()?);
                ensure!(size as usize == n, "{}", tr!("img_al 的长度与帧尺寸不符", "img_al length does not match the frame size"));
                Some(codec::inflate(r.take(packed)?, size)?)
            }
            None => None,
        };
        let dst = out.as_chunks_mut::<4>().0;
        match info.pixel_format {
            jpeg_decoder::PixelFormat::RGB24 if px.len() == n * 3 => {
                for (d, s) in dst.iter_mut().zip(px.as_chunks::<3>().0) {
                    *d = [s[0], s[1], s[2], 255];
                }
            }
            jpeg_decoder::PixelFormat::L8 if px.len() == n => {
                for (d, &g) in dst.iter_mut().zip(&px) {
                    *d = [g, g, g, 255];
                }
            }
            f => bail!("{}", trf!("不支持的 JPEG 像素格式 {f:?}", "unsupported JPEG pixel format {f:?}")),
        }
        if let Some(a) = alpha {
            for (d, a) in dst.iter_mut().zip(a) {
                d[3] = a;
            }
        }
        Ok(out)
    }

    /// 新建一个空帧（还没有像素，需要接着 [`Frame::replace`]）。
    pub(super) fn blank(version: Version) -> Result<Self> {
        let body = match version {
            Version::Hg3(_) => Body::Hg3(vec![Tag::new("stdinfo", vec![0; 40]), Tag::new("cptype", vec![0; 4])]),
            Version::Hg2(v) => {
                let n = Version::hg2_head(v)?;
                let mut head = vec![0; n];
                if n > 0x24 {
                    head[0x24..0x28].copy_from_slice(&((n - 0x24) as u32).to_le_bytes());
                }
                Body::Hg2 { head, data: Vec::new() }
            }
        };
        Ok(Self {
            id: 0,
            width: 0,
            height: 0,
            bpp: 32,
            offset_x: 0,
            offset_y: 0,
            canvas_width: 0,
            canvas_height: 0,
            origin_x: 0,
            origin_y: 0,
            transparent: false,
            transparent_raw: 0,
            eof_link: false,
            body,
        })
    }

    /// 校验画布不小于 `offset + size`（HG-2 0x10 固定等于帧尺寸，不允许偏移）。
    pub(super) fn validate_canvas(&self) -> Result<()> {
        if matches!(&self.body, Body::Hg2 { head, .. } if head.len() == 0x24) {
            ensure!(
                self.offset_x == 0 && self.offset_y == 0 && self.canvas_width == self.width && self.canvas_height == self.height,
                "{}",
                tr!("HG-2 0x10 的画布固定为帧尺寸且不支持偏移", "HG-2 0x10 canvas must equal frame size with zero offset")
            );
            return Ok(());
        }
        let far = |offset: u32, size: u32| offset.checked_add(size).context(tr!("帧的偏移太大", "frame offset too large"));
        let min_w = far(self.offset_x, self.width)?;
        let min_h = far(self.offset_y, self.height)?;
        ensure!(
            self.canvas_width >= min_w && self.canvas_height >= min_h,
            "{}",
            trf!(
                "画布 {}×{} 小于偏移加帧尺寸 {}×{}",
                "canvas {}×{} is smaller than offset + frame size {}×{}",
                self.canvas_width,
                self.canvas_height,
                min_w,
                min_h
            )
        );
        Ok(())
    }

    /// 用自上而下的 RGBA 替换像素（无损重编码）。宽高随之改变；原图 24 位且新像素全不透明时仍存 24 位。
    /// 保留调用方显式设置的 `transparent`（除非像素实际含半透明 / 透明通道，此时强制为 `true`）。
    /// 画布不够放下 `offset + 尺寸` 时向右 / 向下扩展。
    pub fn replace(&mut self, rgba: &[u8], width: u32, height: u32) -> Result<()> {
        let (w, h) = (width as usize, height as usize);
        ensure!(w > 0 && h > 0, "{}", tr!("帧尺寸不能为 0", "frame size cannot be zero"));
        ensure!(
            w.checked_mul(h).and_then(|n| n.checked_mul(4)) == Some(rgba.len()) && rgba.len() <= MAX_BYTES,
            "{}",
            trf!("RGBA 长度 {} 与 {w}×{h} 不符", "RGBA length {} does not match {w}×{h}", rgba.len())
        );
        let opaque = rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255);
        let bpp = if self.bpp == 24 && opaque { 24 } else { 32 };
        let ch = bpp as usize / 8;
        let stride = codec::stride(w, ch);
        let mut px = vec![0u8; stride * h];
        for (r, dst) in px.chunks_exact_mut(stride).enumerate() {
            let src = rgba[(h - 1 - r) * w * 4..][..w * 4].as_chunks::<4>().0;
            if ch == 4 {
                for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src) {
                    *d = [s[2], s[1], s[0], s[3]];
                }
            } else {
                for (d, s) in dst.as_chunks_mut::<3>().0.iter_mut().zip(src) {
                    *d = [s[2], s[1], s[0]];
                }
            }
        }
        let e = codec::encode(px, w, ch, h)?;
        match &mut self.body {
            Body::Hg3(tags) => {
                if let Some(t) = tags.iter().find(|t| t.is_unknown_image()) {
                    bail!("{}", trf!("包含未知标签 {}，无法替换像素", "the frame has an unknown tag {}; its pixels cannot be replaced", t.name()));
                }
                let info = tags.iter().position(|t| t.name() == "stdinfo").context(tr!("帧没有 stdinfo 标签", "frame has no stdinfo tag"))?;
                let mut payload = Writer::new();
                payload.u32(0);
                payload.u32(height);
                for v in e.sizes() {
                    payload.u32(v);
                }
                payload.bytes(&e.data);
                payload.bytes(&e.cmd);
                let at = tags.iter().position(Tag::is_image).unwrap_or(info + 1);
                tags.retain(|t| !t.is_image());
                tags.insert(at, Tag::new("img0000", payload.finish()));
            }
            Body::Hg2 { head, data } => {
                let mut r = Reader::new(head);
                r.seek(0x14)?;
                let packed = r.u32()? as usize;
                r.u32()?;
                let packed = packed + r.u32()? as usize;
                // 新帧的数据还是空的；原来的帧两个流要在。
                let tail = data.get(packed..).context(tr!("HG-2 像素流不完整", "truncated HG-2 pixel streams"))?.to_vec();
                for (i, v) in e.sizes().into_iter().enumerate() {
                    head[0x14 + i * 4..0x18 + i * 4].copy_from_slice(&v.to_le_bytes());
                }
                *data = [e.data, e.cmd, tail].concat();
            }
        }
        (self.width, self.height, self.bpp) = (width, height, bpp);
        if !opaque {
            self.transparent = true;
        }
        if matches!(&self.body, Body::Hg2 { head, .. } if head.len() == 0x24) {
            // HG-2 0x10 没有这些字段：画布就是帧尺寸，透明看位深。
            (self.canvas_width, self.canvas_height, self.transparent) = (width, height, bpp == 32);
        } else {
            let far = |offset: u32, size: u32| offset.checked_add(size).context(tr!("帧的偏移太大", "frame offset too large"));
            self.canvas_width = self.canvas_width.max(far(self.offset_x, width)?);
            self.canvas_height = self.canvas_height.max(far(self.offset_y, height)?);
        }
        self.validate_canvas()
    }
}

/// 一张 HG 图片：文件头和全部帧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub version: Version,
    /// 帧的先后就是生成顺序。
    pub frames: Vec<Frame>,
}

impl Image {
    /// 只读结构，不解压像素。
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut r = Reader::new(bytes);
        let magic = r.take(4).context(tr!("不是 HG 图片", "not an HG image"))?;
        let head = r.u32()?;
        ensure!(head == 12, "{}", trf!("文件头长度 {head} 不是 12", "header size {head} is not 12"));
        let v = r.u32()?;
        let version = match magic {
            b"HG-3" => Version::Hg3(v),
            b"HG-2" => Version::Hg2(v),
            _ => bail!("{}", tr!("不是 HG 图片", "not an HG image")),
        };
        let mut frames = Vec::new();
        let mut at = 12;
        loop {
            let rest = &bytes[at..];
            let next = match version {
                Version::Hg3(_) => Reader::new(rest).u32()?,
                Version::Hg2(v) if v & 0xFFFF == 0x10 => 0,
                Version::Hg2(_) => {
                    let mut r = Reader::new(rest);
                    r.seek(0x40)?;
                    r.u32()?
                }
            } as usize;
            let end = if next == 0 { bytes.len() } else { at.saturating_add(next) };
            ensure!(
                end <= bytes.len() && (next == 0 || next >= 8),
                "{}",
                trf!("0x{at:X} 处帧的下一帧偏移 {next} 越界", "frame at 0x{at:X} has an out-of-range next offset {next}")
            );
            let b = &bytes[at..end];
            let frame = match version {
                Version::Hg3(_) => Frame::parse_hg3(b),
                Version::Hg2(v) => Frame::parse_hg2(b, v),
            };
            let mut frame = frame.with_context(|| trf!("第 {} 帧（0x{at:X}）", "frame {} (0x{at:X})", frames.len()))?;
            frame.eof_link = next != 0 && end == bytes.len();
            frames.push(frame);
            if next == 0 || end == bytes.len() {
                break;
            }
            at = end;
        }
        Ok(Self { version, frames })
    }

    pub fn decode(&self, frame: usize) -> Result<Vec<u8>> {
        self.frame(frame)?.decode().with_context(|| trf!("解码第 {frame} 帧", "decoding frame {frame}"))
    }

    pub fn replace(&mut self, frame: usize, rgba: &[u8], width: u32, height: u32) -> Result<()> {
        self.frame(frame)?;
        self.frames[frame].replace(rgba, width, height)
    }

    fn frame(&self, i: usize) -> Result<&Frame> {
        self.frames.get(i).with_context(|| trf!("没有第 {i} 帧（共 {} 帧）", "no frame {i} (there are {})", self.frames.len()))
    }

    /// 新建一帧（HG-3 带 stdinfo + img0000 + cptype）。
    #[cfg(test)]
    pub fn new_frame(&self, id: u32, rgba: &[u8], width: u32, height: u32) -> Result<Frame> {
        let mut f = Frame::blank(self.version)?;
        f.id = id;
        f.transparent = true;
        f.transparent_raw = 1;
        f.replace(rgba, width, height)?;
        Ok(f)
    }

    pub fn build(&self) -> Result<Vec<u8>> {
        ensure!(!self.frames.is_empty(), "{}", tr!("图片至少要有一帧", "an image needs at least one frame"));
        let link = match self.version {
            Version::Hg3(_) => Some(0),
            Version::Hg2(v) if v & 0xFFFF == 0x10 => {
                ensure!(self.frames.len() == 1, "{}", tr!("HG-2 0x10 只能有一帧", "HG-2 0x10 holds a single frame"));
                None
            }
            Version::Hg2(_) => Some(0x40),
        };
        let mut w = Writer::new();
        w.bytes(self.version.magic().as_bytes());
        w.u32(12);
        w.u32(self.version.number());
        for (i, f) in self.frames.iter().enumerate() {
            let mut b = f.bytes(self.version).with_context(|| trf!("生成第 {i} 帧", "building frame {i}"))?;
            if let Some(at) = link
                && (i + 1 < self.frames.len() || f.eof_link)
            {
                let n = u32::try_from(b.len()).context(tr!("帧超过 4 GiB", "frame exceeds 4 GiB"))?;
                b[at..at + 4].copy_from_slice(&n.to_le_bytes());
            }
            w.bytes(&b);
        }
        Ok(w.finish())
    }

    /// 生成 HG-2 / HG-3 完整结构化检视报告（版本、位深、透明标志、`ats####` 热区、`cptype`/`imgmode`、全帧元数据与未解析/保留字节）。
    #[must_use]
    pub fn inspect(&self) -> InspectReport {
        let mut rep = InspectReport::default();
        let mut hdr = MetaSection::new("engine", tr!("HG 图像头", "HG Image Header"));
        let ver_num = self.version.number();
        hdr.push(tr!("格式", "Format"), self.version.magic());
        hdr.push(tr!("版本号", "Version"), format!("0x{ver_num:X}"));
        hdr.push(tr!("帧数", "Frame count"), self.frames.len().to_string());
        if let Some(f0) = self.frames.first() {
            hdr.push(tr!("首帧位深", "First frame bpp"), format!("{} bpp", f0.bpp));
            hdr.push(
                tr!("首帧透明标志", "First frame transparent"),
                format!("{} (raw=0x{:X})", if f0.transparent { tr!("是", "yes") } else { tr!("否", "no") }, f0.transparent_raw),
            );
            hdr.push(tr!("首帧画布", "First frame canvas"), format!("{}×{}", f0.canvas_width, f0.canvas_height));
            hdr.push(tr!("首帧偏移", "First frame offset"), format!("({}, {})", f0.offset_x, f0.offset_y));
            hdr.push(tr!("首帧原点", "First frame origin"), format!("({}, {})", f0.origin_x, f0.origin_y));
            rep.color_summary = Some(if f0.bpp == 32 { "BGRA/8" } else { "BGR/8" }.to_owned());
        }
        rep.push_section(hdr);

        let mut frames_sec = MetaSection::new("frames", tr!("帧元数据", "Frame Metadata"));
        let mut tags_sec = MetaSection::new("tags", tr!("HG-3 标签", "HG-3 Tags"));
        let mut hitboxes_sec = MetaSection::new("hitboxes", tr!("热区 (ats)", "Hitboxes (ats)"));
        let mut unk_sec = MetaSection::new("unknown", tr!("未解析 / 保留字节", "Unparsed / Reserved Bytes"));

        let single = self.frames.len() == 1;
        for (fi, f) in self.frames.iter().enumerate() {
            if f.origin_x != 0 || f.origin_y != 0 {
                rep.guides.push(CanvasGuide {
                    label: if single { tr!("原点", "Origin").to_owned() } else { trf!("帧 #{fi} 原点", "Frame #{fi} Origin") },
                    left: i64::from(f.origin_x),
                    top: i64::from(f.origin_y),
                    width: 0,
                    height: 0,
                    kind: GuideKind::Origin,
                });
            }
            let frame_prefix = if single { String::new() } else { format!("#{fi} ") };
            if fi < 128 {
                let mut val = format!(
                    "id={}, {}×{}, {}bpp, offset=({}, {}), canvas={}×{}, origin=({}, {}), transparent={} (0x{:X})",
                    f.id,
                    f.width,
                    f.height,
                    f.bpp,
                    f.offset_x,
                    f.offset_y,
                    f.canvas_width,
                    f.canvas_height,
                    f.origin_x,
                    f.origin_y,
                    f.transparent,
                    f.transparent_raw
                );
                let tag_list = f.tag_names();
                if !tag_list.is_empty() {
                    val.push_str(&format!(" [{}]", tag_list.join(", ")));
                }
                frames_sec.push(trf!("帧 #{fi}", "Frame #{fi}"), val);
            }
            match &f.body {
                Body::Hg3(tags) => {
                    let names: Vec<&str> = tags.iter().map(Tag::name).collect();
                    tags_sec.push(format!("{frame_prefix}{}", tr!("标签列表", "Tags")), names.join(", "));
                    for t in tags {
                        let tname = t.name();
                        if let Some(nul) = t.raw_name.iter().position(|&b| b == 0)
                            && t.raw_name[nul + 1..].iter().any(|&b| b != 0)
                        {
                            let msg = trf!("{frame_prefix}标签 {tname} 名称 NUL 后含非零字节", "{frame_prefix}Tag {tname} has non-zero bytes after NUL");
                            unk_sec.push_warn(format!("{frame_prefix}{tname} raw_name"), hex_preview(&t.raw_name, 8), Some(msg.clone()));
                            rep.warnings.push(msg);
                        }
                        if !t.extra.is_empty() {
                            let hex = hex_preview(&t.extra, 32);
                            let msg = trf!(
                                "{frame_prefix}标签 {tname} 载荷后含 {} B 附带字节",
                                "{frame_prefix}Tag {tname} has {} B trailing extra bytes",
                                t.extra.len()
                            );
                            if t.extra.iter().any(|&b| b != 0) {
                                unk_sec.push_warn(format!("{frame_prefix}{tname} extra"), hex, Some(msg.clone()));
                                rep.warnings.push(msg);
                            } else {
                                unk_sec.push(format!("{frame_prefix}{tname} extra"), trf!("{} B 全零", "{} B all zeros", t.extra.len()));
                            }
                        }
                        match tname {
                            "stdinfo" => {
                                if t.data.len() > 40 {
                                    let tail = &t.data[40..];
                                    let hex = hex_preview(tail, 32);
                                    if tail.iter().any(|&b| b != 0) {
                                        let msg = trf!(
                                            "{frame_prefix}stdinfo[40..] 存在 {} B 非零扩展字节",
                                            "{frame_prefix}stdinfo[40..] contains {} B non-zero extra bytes",
                                            tail.len()
                                        );
                                        unk_sec.push_warn(format!("{frame_prefix}stdinfo[40..]"), hex, Some(msg.clone()));
                                        rep.warnings.push(msg);
                                    } else {
                                        unk_sec.push(format!("{frame_prefix}stdinfo[40..]"), trf!("{} B 全零", "{} B all zeros", tail.len()));
                                    }
                                }
                            }
                            "cptype" => {
                                if let Some(b) = t.data.get(..4) {
                                    let v = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                                    tags_sec.push(format!("{frame_prefix}cptype"), format!("{v} (0x{v:08X})"));
                                    if t.data.len() > 4 {
                                        unk_sec.push_warn(format!("{frame_prefix}cptype[4..]"), hex_preview(&t.data[4..], 24), None);
                                    }
                                } else {
                                    unk_sec.push_warn(format!("{frame_prefix}cptype"), hex_preview(&t.data, 16), None);
                                }
                            }
                            "imgmode" => {
                                if let Some(b) = t.data.get(..4) {
                                    let v = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                                    tags_sec.push(format!("{frame_prefix}imgmode"), format!("{v} (0x{v:08X})"));
                                    if t.data.len() > 4 {
                                        unk_sec.push_warn(format!("{frame_prefix}imgmode[4..]"), hex_preview(&t.data[4..], 24), None);
                                    }
                                } else {
                                    unk_sec.push_warn(format!("{frame_prefix}imgmode"), hex_preview(&t.data, 16), None);
                                }
                            }
                            name if name.starts_with("ats") => {
                                if t.data.len() >= 20 {
                                    let x = i32::from_le_bytes([t.data[0], t.data[1], t.data[2], t.data[3]]);
                                    let y = i32::from_le_bytes([t.data[4], t.data[5], t.data[6], t.data[7]]);
                                    let w = u32::from_le_bytes([t.data[8], t.data[9], t.data[10], t.data[11]]);
                                    let h = u32::from_le_bytes([t.data[12], t.data[13], t.data[14], t.data[15]]);
                                    let color = u32::from_le_bytes([t.data[16], t.data[17], t.data[18], t.data[19]]);
                                    hitboxes_sec.push(format!("{frame_prefix}{name}"), format!("({x}, {y}) {w}×{h}, color=0x{color:08X}"));
                                    rep.guides.push(CanvasGuide {
                                        label: format!("{frame_prefix}{name} (0x{color:08X})"),
                                        left: i64::from(x),
                                        top: i64::from(y),
                                        width: i64::from(w),
                                        height: i64::from(h),
                                        kind: GuideKind::Hitbox,
                                    });
                                    if t.data.len() > 20 {
                                        unk_sec.push_warn(format!("{frame_prefix}{name}[20..]"), hex_preview(&t.data[20..], 24), None);
                                    }
                                } else {
                                    unk_sec.push_warn(format!("{frame_prefix}{name}"), format!("{} B: {}", t.data.len(), hex_preview(&t.data, 24)), None);
                                }
                            }
                            _ if t.is_image() => {}
                            other => {
                                let preview = if t.data.is_empty() { "0 B".to_owned() } else { format!("{} B: {}", t.data.len(), hex_preview(&t.data, 32)) };
                                if t.is_unknown_image() {
                                    let msg = trf!("{frame_prefix}未知像素标签 {other}", "{frame_prefix}Unknown image tag {other}");
                                    unk_sec.push_warn(format!("{frame_prefix}{other}"), preview, Some(msg.clone()));
                                    rep.warnings.push(msg);
                                } else {
                                    tags_sec.push(format!("{frame_prefix}{other}"), preview);
                                }
                            }
                        }
                    }
                }
                Body::Hg2 { head, data } => {
                    if let Some(res) = head.get(0x0C..0x14)
                        && res.iter().any(|&b| b != 0)
                    {
                        let hex = hex_preview(res, 16);
                        let msg =
                            trf!("{frame_prefix}HG-2 帧头 0x0C..0x14 存在非零保留字节", "{frame_prefix}Non-zero reserved bytes at HG-2 header 0x0C..0x14");
                        unk_sec.push_warn(format!("{frame_prefix}0x0C..0x14"), hex, Some(msg.clone()));
                        rep.warnings.push(msg);
                    }
                    if let Ok(min) = Version::hg2_head(ver_num)
                        && head.len() > min
                        && head[min..].iter().any(|&b| b != 0)
                    {
                        let hex = hex_preview(&head[min..], 32);
                        let msg = trf!(
                            "{frame_prefix}HG-2 帧头扩展区 0x{min:X}..0x{:X} 含非零字节",
                            "{frame_prefix}Non-zero HG-2 header extension 0x{min:X}..0x{:X}",
                            head.len()
                        );
                        unk_sec.push_warn(format!("{frame_prefix}head[0x{min:X}..]"), hex, Some(msg.clone()));
                        rep.warnings.push(msg);
                    }
                    if head.len() >= 0x20 {
                        let dp = u32::from_le_bytes([head[0x14], head[0x15], head[0x16], head[0x17]]) as usize;
                        let cp = u32::from_le_bytes([head[0x1C], head[0x1D], head[0x1E], head[0x1F]]) as usize;
                        let used = dp.saturating_add(cp);
                        if used < data.len() {
                            let tail = &data[used..];
                            let hex = hex_preview(tail, 32);
                            if tail.iter().any(|&b| b != 0) {
                                let msg = trf!(
                                    "{frame_prefix}HG-2 像素流后存在 {} B 非零尾部字节",
                                    "{frame_prefix}{} B non-zero trailing bytes after HG-2 streams",
                                    tail.len()
                                );
                                unk_sec.push_warn(format!("{frame_prefix}{}", tr!("尾部字节", "Trailing bytes")), hex, Some(msg.clone()));
                                rep.warnings.push(msg);
                            } else {
                                unk_sec.push(format!("{frame_prefix}{}", tr!("尾部字节", "Trailing bytes")), trf!("{} B 全零", "{} B all zeros", tail.len()));
                            }
                        }
                    }
                }
            }
        }
        if self.frames.len() > 128 {
            frames_sec.push(tr!("其余帧", "Remaining frames"), trf!("共 {} 帧（仅展开前 128 帧）", "{} frames total (showing first 128)", self.frames.len()));
        }

        rep.push_section(frames_sec);
        rep.push_section(hitboxes_sec);
        rep.push_section(tags_sec);
        rep.push_section(unk_sec);
        rep
    }
}

#[cfg(test)]
pub(crate) mod tests;
