//! TLG：KiriKiri 自己的图片。读 TLG5、TLG6 和 TLG0 容器，写 TLG5（连同 TLG0 容器）。
//!
//! ```text
//! TLG0  "TLG0.0\0sds\x1a"  u32 原始 TLG 的长  原始 TLG  {4 字节块名  u32 长  内容}…
//!       tags 块："名字长:名字=值长:值," 连写，UTF-8，长度是十进制字节数
//! TLG5  "TLG5.0\0raw\x1a"  u8 通道数  u32 宽  u32 高  u32 块高  u32 块长×块数
//!       每块每通道：u8 方法（0 = slide 压缩、1 = 原样）  u32 长  内容；通道顺序 B G R A
//! TLG6  "TLG6.0\0raw\x1a"  u8 通道数  三个 0  u32 宽  u32 高  u32 最长位数
//!       u32 长  各 8×8 块的色彩滤波（slide 压缩）；每 8 行每通道：u32 位数（高 2 位是方法，只有 0）  Golomb 码
//! ```
//!
//! 算法照引擎源码（krkrz 的 LoadTLG.cpp、SaveTLG5.cpp、tvpgl.c）和 vnlens（MIT）。

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;

use crate::images::Image;
use crate::io::Reader;

const TLG0: &[u8; 11] = b"TLG0.0\0sds\x1a";
const TLG5: &[u8; 11] = b"TLG5.0\0raw\x1a";
const TLG6: &[u8; 11] = b"TLG6.0\0raw\x1a";

/// 部分定制版 KiriKiri exe 替换了 TLG 魔数并在宽高上附加固定异或掩码（其余结构不变）：
/// `sub_55A07C` 匹配这两个魔数，TLG5（`sub_55A188`）与 TLG6（`sub_55A7D8`）读出宽高后分别 `^ 0xAB`、`^ 0xAC`。
/// 其他未核实魔数一律不识别，不会拿此掩码猜测。
const MASKED5: &[u8; 11] = b"XXXYYY\0raw\x1a";
const MASKED6: &[u8; 11] = b"XXXZZZ\0raw\x1a";
const MASK: [u32; 2] = [0xAB, 0xAC];

/// 写 TLG5 时一块几行（同引擎的 SaveTLG5）。
const BLOCK: usize = 4;

/// 一个方向最多多少像素、一共最多多少像素：坏文件不至于把内存吃光。
const MAX_SIDE: usize = 1 << 16;
const MAX_PIXELS: usize = 1 << 28;

/// 滑动窗口的大小、一次匹配的最大长度。
const WINDOW: usize = 4096;
const MAX_MATCH: usize = 18 + 255;

/// 头里的内容。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// 5 或 6。
    pub version: u8,
    /// 通道数：1、3、4。
    pub colors: u8,
    pub width: u32,
    pub height: u32,
    /// 外面套着 TLG0。
    pub container: bool,
    /// 改了记号的（XXXYYY、XXXZZZ）。
    pub masked: bool,
}

/// 解出来的图和 TLG0 里的标签（没有 TLG0 就是空的）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tlg {
    pub image: Image,
    pub tags: BTreeMap<String, String>,
}

/// 是不是 TLG0、TLG5、TLG6（包括改了记号的）。
pub fn is_tlg(b: &[u8]) -> bool {
    [TLG0, TLG5, TLG6, MASKED5, MASKED6].iter().any(|m| b.starts_with(*m))
}

/// TLG0 的里面一层和后面的各块；不是 TLG0 的就是原文和空。
fn open(b: &[u8]) -> Result<(&[u8], &[u8])> {
    if !b.starts_with(TLG0) {
        return Ok((b, &[]));
    }
    let mut r = Reader::new(b);
    r.take(TLG0.len())?;
    let n = r.size()?;
    let raw = r.take(n).context(tr!("TLG0 里的图不完整", "the picture inside the TLG0 is truncated"))?;
    Ok((raw, r.rest()))
}

/// 读头；返回时游标在头的后面（TLG5 在块高之前，TLG6 在最长位数之前）。
fn head(raw: &[u8]) -> Result<(Header, Reader<'_>)> {
    let mut r = Reader::new(raw);
    let magic: [u8; 11] = r.array()?;
    let (version, masked) = match &magic {
        TLG5 => (5, false),
        TLG6 => (6, false),
        MASKED5 => (5, true),
        MASKED6 => (6, true),
        m => bail!("{}", trf!("不是 TLG5、TLG6（头 {}）", "not a TLG5 or TLG6 picture (header {})", crate::io::hex(m))),
    };
    let colors = r.u8()?;
    // TLG5 只有 3、4 通道，TLG6 还有 1 通道（上面那个 exe 的 sub_55A188、sub_55A7D8 读完通道数就这样检查）。
    let allowed: &[u8] = if version == 5 { &[3, 4] } else { &[1, 3, 4] };
    ensure!(allowed.contains(&colors), "{}", trf!("不支持 {colors} 通道的 TLG{version}", "unsupported TLG{version} channel count {colors}"));
    if version == 6 {
        let flags: [u8; 3] = r.array()?;
        ensure!(flags == [0; 3], "{}", trf!("未知的 TLG6 标志 {}", "unknown TLG6 flags {}", crate::io::hex(&flags)));
    }
    let mask = if masked { MASK } else { [0; 2] };
    let (width, height) = (r.u32()? ^ mask[0], r.u32()? ^ mask[1]);
    let (w, h) = (width as usize, height as usize);
    let sane = (1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h) && w.saturating_mul(h) <= MAX_PIXELS;
    ensure!(sane, "{}", trf!("TLG 的尺寸不对：{width}×{height}", "bad TLG size: {width}×{height}"));
    Ok((Header { version, colors, width, height, container: false, masked }, r))
}

/// 读头（不解像素）。
pub fn header(b: &[u8]) -> Result<Header> {
    // 只给了开头一段的也认：里面一层的长度不管。
    let (raw, container) = if b.starts_with(TLG0) { (b.get(TLG0.len() + 4..).unwrap_or_default(), true) } else { (b, false) };
    Ok(Header { container, ..head(raw)?.0 })
}

/// TLG0 的标签（LEFT、TOP、TYPE……）。块表、标签的写法坏了报错；不是 UTF-8 的报错。
pub fn tags(b: &[u8]) -> Result<BTreeMap<String, String>> {
    let (_, rest) = open(b)?;
    tags_from_chunks(rest)
}

/// 仅从 TLG0 内层图像之后的附加块序列解析 `tags` 块（供找名字时跳过整张像素只读尾部）。
pub(crate) fn tags_from_chunks(rest: &[u8]) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    let mut r = Reader::new(rest);
    let bad = || tr!("TLG0 的附加块已损坏", "damaged TLG0 chunk list");
    while !r.rest().is_empty() {
        let name = r.array::<4>().context(bad())?;
        let n = r.size().context(bad())?;
        let body = r.take(n).context(bad())?;
        if &name == b"tags" {
            let mut t = Reader::new(body);
            while !t.rest().is_empty() {
                let (k, v) = tag(&mut t).with_context(|| trf!("TLG0 的标签已损坏（第 {} 个）", "damaged TLG0 tag #{}", out.len() + 1))?;
                out.insert(k, v);
            }
        }
    }
    Ok(out)
}

/// 一个标签：`名字长:名字=值长:值,`。
fn tag(r: &mut Reader<'_>) -> Result<(String, String)> {
    let mut text = |end: u8| -> Result<String> {
        let mut n = 0usize;
        loop {
            match r.u8()? {
                b':' => break,
                c if c.is_ascii_digit() => {
                    n = n.checked_mul(10).and_then(|n| n.checked_add(usize::from(c - b'0'))).context(tr!("标签长度溢出", "tag length overflow"))?
                }
                c => bail!("0x{c:02X}"),
            }
        }
        let s = String::from_utf8(r.take(n)?.to_vec()).context(tr!("不是 UTF-8", "not UTF-8"))?;
        ensure!(r.u8()? == end, "{}", tr!("结尾不对", "bad terminator"));
        Ok(s)
    };
    Ok((text(b'=')?, text(b',')?))
}

/// 解码，连同标签。
pub fn decode(b: &[u8]) -> Result<Tlg> {
    let (raw, _) = open(b)?;
    let (h, r) = head(raw)?;
    let rgba = if h.version == 5 { decode5(h, r) } else { decode6(h, r) };
    let rgba = rgba.with_context(|| trf!("TLG{} 解不开", "cannot decode TLG{}", h.version))?;
    Ok(Tlg { image: Image { width: h.width, height: h.height, rgba }, tags: tags(b)? })
}

/// 生成 TLG / TLG0 结构化检视报告：
/// 包含头字段（版本、通道数、TLG5 `block_height` / TLG6 `max_bit_length`）、全部 TLG0 块名与字节数、
/// 全部 `tags` 键值（`offs_x`/`offs_y`/`offs_unit`/`LEFT`/`TOP`/`TYPE` 等），以及原点参考标记。
#[must_use]
pub fn inspect(b: &[u8]) -> Option<vnab_core::inspect::InspectReport> {
    use vnab_core::inspect::{CanvasGuide, GuideKind, InspectReport, MetaSection, hex_preview};

    let (raw, rest) = open(b).ok()?;
    let (mut h, mut r) = head(raw).ok()?;
    h.container = b.starts_with(TLG0);

    let mut rep = InspectReport::default();
    let ch_name = match h.colors {
        1 => "Grayscale",
        3 => "RGB",
        4 => "RGBA",
        _ => "Unknown",
    };
    rep.color_summary = Some(format!("{ch_name}/8 (TLG{})", h.version));

    let mut hdr = MetaSection::new("image_header", tr!("TLG 图像头", "TLG Image Header"));
    hdr.push(tr!("版本", "Version"), if h.container { format!("TLG{} (TLG0)", h.version) } else { format!("TLG{}", h.version) });
    hdr.push(tr!("尺寸", "Dimensions"), format!("{} × {}", h.width, h.height));
    hdr.push(tr!("通道", "Channels"), format!("{} ({ch_name})", h.colors));
    if h.version == 5 {
        if let Ok(bh) = r.u32() {
            let detail = if bh > 0 {
                let blocks = h.height.div_ceil(bh);
                trf!("共 {blocks} 块", "{blocks} blocks")
            } else {
                String::new()
            };
            if detail.is_empty() {
                hdr.push("block_height", bh.to_string());
            } else {
                hdr.push_detail("block_height", bh.to_string(), detail);
            }
        }
    } else if let Ok(max_bits) = r.u32() {
        hdr.push("max_bit_length", max_bits.to_string());
    }
    if h.masked {
        hdr.push(tr!("魔数混淆", "Signature Mask"), tr!("XXXYYY/XXXZZZ（宽高异或 0xAB / 0xAC）", "XXXYYY/XXXZZZ (width ^ 0xAB, height ^ 0xAC)"));
    }
    if h.container {
        hdr.push(tr!("内层 TLG 大小", "Inner TLG Size"), format!("{} B", raw.len()));
    }
    rep.push_section(hdr);

    if h.container {
        let mut chunks_sec = MetaSection::new("chunks", tr!("TLG0 附加块", "TLG0 Chunks"));
        let mut tags_sec = MetaSection::new("tags", tr!("TLG0 标签", "TLG0 Tags"));
        let mut parsed_tags: BTreeMap<String, String> = BTreeMap::new();
        let mut cr = Reader::new(rest);
        while !cr.rest().is_empty() {
            let Ok(name_bytes) = cr.array::<4>() else {
                let msg = tr!("TLG0 附加块尾截断", "Truncated trailing TLG0 chunk header").to_owned();
                chunks_sec.push_warn("chunk", tr!("截断", "Truncated"), Some(msg.clone()));
                rep.warnings.push(msg);
                break;
            };
            let Ok(n) = cr.size() else {
                let msg = tr!("TLG0 附加块长度字段截断", "Truncated TLG0 chunk length").to_owned();
                chunks_sec.push_warn("chunk", tr!("截断", "Truncated"), Some(msg.clone()));
                rep.warnings.push(msg);
                break;
            };
            let Ok(body) = cr.take(n) else {
                let msg = trf!("TLG0 附加块声明 {n} 字节超出文件末尾", "TLG0 chunk declares {n} bytes beyond EOF");
                chunks_sec.push_warn("chunk", tr!("截断", "Truncated"), Some(msg.clone()));
                rep.warnings.push(msg);
                break;
            };
            let cname = if name_bytes.iter().all(|&c| (0x20..=0x7E).contains(&c)) {
                String::from_utf8_lossy(&name_bytes).into_owned()
            } else {
                hex_preview(&name_bytes, 4)
            };
            if &name_bytes == b"tags" {
                chunks_sec.push(cname, format!("{n} B"));
                let mut tr_reader = Reader::new(body);
                while !tr_reader.rest().is_empty() {
                    match tag(&mut tr_reader) {
                        Ok((k, v)) => {
                            tags_sec.push(k.clone(), v.clone());
                            parsed_tags.insert(k, v);
                        }
                        Err(e) => {
                            let msg = trf!("TLG0 tags 块解析中断：{e}", "TLG0 tags chunk parse stopped: {e}");
                            tags_sec.push_warn("tags", tr!("已损坏", "Damaged"), Some(msg.clone()));
                            rep.warnings.push(msg);
                            break;
                        }
                    }
                }
            } else {
                chunks_sec.push_detail(cname, format!("{n} B"), hex_preview(body, 24));
            }
        }
        rep.push_section(chunks_sec);
        rep.push_section(tags_sec);

        let parse_i64 = |k: &str| parsed_tags.get(k).and_then(|v| v.trim().parse::<i64>().ok());
        if let (Some(ox), Some(oy)) = (
            parse_i64("offs_x").or_else(|| parsed_tags.contains_key("offs_y").then_some(0)),
            parse_i64("offs_y").or_else(|| parsed_tags.contains_key("offs_x").then_some(0)),
        ) {
            let label = match parsed_tags.get("offs_unit") {
                Some(u) if !u.is_empty() => format!("TLG0 offs ({u})"),
                _ => "TLG0 offs".to_owned(),
            };
            rep.guides.push(CanvasGuide { label, left: ox, top: oy, width: i64::from(h.width), height: i64::from(h.height), kind: GuideKind::Origin });
        }
        if let (Some(lx), Some(ty)) = (
            parse_i64("LEFT").or_else(|| parsed_tags.contains_key("TOP").then_some(0)),
            parse_i64("TOP").or_else(|| parsed_tags.contains_key("LEFT").then_some(0)),
        ) {
            rep.guides.push(CanvasGuide {
                label: "TLG0 LEFT/TOP".to_owned(),
                left: lx,
                top: ty,
                width: i64::from(h.width),
                height: i64::from(h.height),
                kind: GuideKind::Origin,
            });
        }
    }

    Some(rep)
}

/// slide 解压：标志按位从低到高（1 = 匹配），匹配是 12 位字典位置、4 位长度 − 3，长度 18 的再加一个字节。
/// 4096 字节的字典在各段之间连着用。
#[derive(Debug)]
struct Slide {
    dict: [u8; WINDOW],
    pos: usize,
}

impl Slide {
    /// 追加正好 `size` 字节到 `out`。
    fn decode(&mut self, b: &[u8], size: usize, out: &mut Vec<u8>) -> Result<()> {
        let short = || tr!("slide 数据不够", "slide data is short");
        let end = out.len() + size;
        let mut it = b.iter().copied();
        let mut flags = 0u32;
        while out.len() < end {
            flags >>= 1;
            if flags & 0x100 == 0 {
                flags = u32::from(it.next().with_context(short)?) | 0xFF00;
            }
            if flags & 1 == 0 {
                let v = it.next().with_context(short)?;
                out.push(v);
                self.dict[self.pos % WINDOW] = v;
                self.pos += 1;
                continue;
            }
            let (Some(lo), Some(hi)) = (it.next(), it.next()) else { bail!(short()) };
            let from = usize::from(lo) | usize::from(hi & 15) << 8;
            let mut len = usize::from(hi >> 4) + 3;
            if len == 18 {
                len += usize::from(it.next().with_context(short)?);
            }
            ensure!(len <= end - out.len(), "{}", tr!("slide 数据超出了应有的长度", "slide data exceeds its expected length"));
            for at in from..from + len {
                let v = self.dict[at % WINDOW];
                out.push(v);
                self.dict[self.pos % WINDOW] = v;
                self.pos += 1;
            }
        }
        Ok(())
    }
}

/// 各像素 BGRA → RGBA。
fn swap(p: &[u8; 4]) -> [u8; 4] {
    [p[2], p[1], p[0], p[3]]
}

fn decode5(h: Header, mut r: Reader<'_>) -> Result<Vec<u8>> {
    let (w, height) = (h.width as usize, h.height as usize);
    let block = r.size()?;
    ensure!(block > 0, "{}", tr!("TLG5 的块高是 0", "TLG5 block height is 0"));
    // 各块的长度引擎也不看。
    r.take(height.div_ceil(block) * 4)?;
    let mut slide = Slide { dict: [0; WINDOW], pos: 0 };
    let mut out = Vec::with_capacity(w.saturating_mul(height).saturating_mul(4));
    // 没有 A 的当作 A 的差全是 0、上一行是 255。
    let mut line = vec![[0u8, 0, 0, if h.colors == 4 { 0 } else { 255 }]; w];
    let mut planes: [Vec<u8>; 4] = Default::default();
    let mut y = 0;
    while y < height {
        let rows = block.min(height - y);
        for (c, plane) in planes.iter_mut().enumerate() {
            plane.clear();
            // 灰度放在 G，B、R 照着 G 加。
            let stored = if h.colors == 1 { c == 1 } else { c < usize::from(h.colors) };
            if !stored {
                plane.resize(w * rows, 0);
                continue;
            }
            let (method, n) = (r.u8()?, r.size()?);
            let b = r.take(n)?;
            match method {
                0 => slide.decode(b, w * rows, plane)?,
                // 引擎把 0 以外的都当作原样。
                _ => {
                    ensure!(n == w * rows, "{}", tr!("TLG5 原样的一段长度不对", "bad TLG5 raw plane length"));
                    plane.extend_from_slice(b);
                }
            }
        }
        let [b, g, r, a] = &planes;
        let rows = b.chunks_exact(w).zip(g.chunks_exact(w)).zip(r.chunks_exact(w).zip(a.chunks_exact(w)));
        for ((b, g), (r, a)) in rows {
            let mut left = [0u8; 4];
            for (px, ((&b, &g), (&r, &a))) in line.iter_mut().zip(b.iter().zip(g).zip(r.iter().zip(a))) {
                for ((p, l), v) in px.iter_mut().zip(&mut left).zip([b.wrapping_add(g), g, r.wrapping_add(g), a]) {
                    *l = l.wrapping_add(v);
                    *p = p.wrapping_add(*l);
                }
            }
            out.extend(line.iter().flat_map(swap));
        }
        y += block.min(height);
    }
    Ok(out)
}

/// Golomb 码的位长表（引擎的 TVP_TLG6_GOLOMB 表，2004/03/25 版）。
const GOLOMB: [[u8; 4]; 1024] = {
    const COUNTS: [[usize; 9]; 4] = [
        [3, 7, 15, 27, 63, 108, 223, 448, 130],
        [3, 5, 13, 24, 51, 95, 192, 384, 257],
        [2, 5, 12, 21, 39, 86, 155, 320, 384],
        [2, 3, 9, 18, 33, 61, 129, 258, 511],
    ];
    let mut t = [[0; 4]; 1024];
    let mut n = 0;
    while n < 4 {
        let (mut a, mut k) = (0, 0);
        while k < 9 {
            let mut i = 0;
            while i < COUNTS[n][k] {
                t[a][n] = k as u8;
                a += 1;
                i += 1;
            }
            k += 1;
        }
        n += 1;
    }
    t
};

/// 从第 `at` 位起的位（低位在前，至少 57 位有效；越过末尾的是 0）。
fn peek(b: &[u8], at: usize) -> u64 {
    let rest = b.get(at >> 3..).unwrap_or_default();
    let v = match rest.first_chunk::<8>() {
        Some(x) => u64::from_le_bytes(*x),
        None => rest.iter().rev().fold(0, |v, &x| v << 8 | u64::from(x)),
    };
    v >> (at & 7)
}

/// 一个通道的 Golomb 码：0 的一串和非 0 的一串交替，长度是 gamma 码。
fn golomb(b: &[u8], out: &mut [[u8; 4]], c: usize) -> Result<()> {
    let mut zero = peek(b, 0) & 1 == 0;
    let mut at = 1;
    let (mut a, mut n) = (0usize, 3usize);
    let mut it = out.iter_mut();
    while it.len() > 0 {
        let t = peek(b, at);
        let z = t.trailing_zeros() as usize;
        // 2^29 比像素数的上限还大。
        ensure!(z < 29, "{}", tr!("TLG6 的数据不对", "bad TLG6 data"));
        let count = (1usize << z) + ((t >> (z + 1)) as usize & ((1 << z) - 1));
        at += z * 2 + 1;
        ensure!(count <= it.len() && at <= b.len() * 8, "{}", tr!("TLG6 的数据不对", "bad TLG6 data"));
        if zero {
            it.nth(count - 1);
        } else {
            for p in it.by_ref().take(count) {
                let k = GOLOMB.get(a).context(tr!("TLG6 的数据不对", "bad TLG6 data"))?[n % 4];
                // 引擎一次取 32 位：剩下的全是 0 时，跳到下一个 4 字节，由一个字节给出商。
                let left = 32 - (at & 7);
                let t = peek(b, at);
                let q = t.trailing_zeros() as usize;
                let (q, low) = if q < left {
                    at += q + 1;
                    (q, t >> (q + 1))
                } else {
                    at += left;
                    let t = peek(b, at);
                    at += 8;
                    ((t & 0xFF) as usize, t >> 8)
                };
                at += usize::from(k);
                let v = (q << k) + (low as usize & ((1 << k) - 1));
                a += v >> 1;
                let m = (v >> 1) as u8;
                p[c % 4] = if v & 1 == 0 { !m } else { m.wrapping_add(1) };
                if n == 0 {
                    a >>= 1;
                    n = 3;
                } else {
                    n -= 1;
                }
            }
            ensure!(at <= b.len() * 8, "{}", tr!("TLG6 的数据不够", "TLG6 data is short"));
        }
        zero = !zero;
    }
    Ok(())
}

/// 色彩滤波的逆。
fn unfilter(kind: u8, [b, g, r, a]: [u8; 4]) -> [u8; 4] {
    let s = |v: &[u8]| v.iter().fold(0u8, |x, &y| x.wrapping_add(y));
    let (b, g, r) = match kind {
        0 => (b, g, r),
        1 => (s(&[b, g]), g, s(&[r, g])),
        2 => (b, s(&[g, b]), s(&[r, b, g])),
        3 => (s(&[b, r, g]), s(&[g, r]), r),
        4 => (s(&[b, r]), s(&[g, b, r]), s(&[r, b, r, g])),
        5 => (s(&[b, r]), s(&[g, b, r]), r),
        6 => (s(&[b, g]), g, r),
        7 => (b, s(&[g, b]), r),
        8 => (b, g, s(&[r, g])),
        9 => (s(&[b, g, r, b]), s(&[g, r, b]), s(&[r, b])),
        10 => (s(&[b, r]), s(&[g, r]), r),
        11 => (b, s(&[g, b]), s(&[r, b])),
        12 => (b, s(&[g, r, b]), s(&[r, b])),
        13 => (s(&[b, g]), s(&[g, r, b, g]), s(&[r, b, g])),
        14 => (s(&[b, g, r]), s(&[g, r]), s(&[r, b, g, r])),
        _ => (b, s(&[g, b, b]), s(&[r, b, b])),
    };
    [b, g, r, a]
}

/// 预测值：平均，或者 MED（左、上、左上）。
fn predict(average: bool, l: u8, u: u8, ul: u8) -> u8 {
    if average {
        return u16::from(l).wrapping_add(u16::from(u)).div_ceil(2) as u8;
    }
    let (lo, hi) = (l.min(u), l.max(u));
    if ul >= hi {
        lo
    } else if ul < lo {
        hi
    } else {
        l.wrapping_add(u).wrapping_sub(ul)
    }
}

fn decode6(h: Header, mut r: Reader<'_>) -> Result<Vec<u8>> {
    let (w, height) = (h.width as usize, h.height as usize);
    r.u32()?;
    let across = w.div_ceil(8);
    let mut dict = [0; WINDOW];
    for (i, p) in dict.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        let (a, b) = ((i / 16) as u8, (i % 16) as u8);
        *p = [a, a, a, a, b, b, b, b];
    }
    let n = r.size()?;
    let mut filters = Vec::new();
    Slide { dict, pos: 0 }.decode(r.take(n)?, across * height.div_ceil(8), &mut filters)?;
    ensure!(filters.iter().all(|&f| f < 32), "{}", tr!("TLG6 的色彩滤波不对", "bad TLG6 color filter"));

    let first = [0u8, 0, 0, if h.colors == 3 { 255 } else { 0 }];
    let mut above = vec![first; w];
    let mut line = above.clone();
    let mut errors: Vec<[u8; 4]> = Vec::new();
    let mut out = Vec::with_capacity(w.saturating_mul(height).saturating_mul(4));
    for (group, filters) in filters.chunks(across).enumerate() {
        let rows = (height - group * 8).min(8);
        errors.clear();
        errors.resize(w * rows, [0; 4]);
        for c in 0..usize::from(h.colors) {
            let bits = r.u32()?;
            ensure!(bits >> 30 == 0, "{}", trf!("不支持的 TLG6 压缩方法 {}", "unsupported TLG6 coding method {}", bits >> 30));
            golomb(r.take(bits.div_ceil(8) as usize)?, &mut errors, c)?;
        }
        for y in 0..rows {
            let (mut left, mut corner) = (first, first);
            // 8×8 的块按块存；单数的块上下颠倒、单数的行左右颠倒。
            let blocks = errors.chunks(8 * rows).zip(filters).zip(line.chunks_mut(8).zip(above.chunks(8)));
            for (i, ((block, filter), (line, above))) in blocks.enumerate() {
                let n = line.len();
                let src = block.chunks_exact(n).nth(if i % 2 == 0 { y } else { rows - 1 - y }).unwrap_or_default();
                let mut step = |p: &mut [u8; 4], up: &[u8; 4], e: &[u8; 4]| {
                    let e = unfilter(filter >> 1, *e);
                    for (((l, &u), ul), e) in left.iter_mut().zip(up).zip(&mut corner).zip(e) {
                        *l = predict(filter & 1 != 0, *l, u, *ul).wrapping_add(e);
                        *ul = u;
                    }
                    *p = left;
                };
                let pixels = line.iter_mut().zip(above);
                if y % 2 == 0 {
                    pixels.zip(src).for_each(|((p, up), e)| step(p, up, e));
                } else {
                    pixels.zip(src.iter().rev()).for_each(|((p, up), e)| step(p, up, e));
                }
            }
            match h.colors {
                1 => out.extend(line.iter().flat_map(|p| [p[0], p[0], p[0], 255])),
                _ => out.extend(line.iter().flat_map(swap)),
            }
            std::mem::swap(&mut above, &mut line);
        }
    }
    Ok(out)
}

/// 编码的一步：`len` 是 1 的是字面量。
#[derive(Debug, Clone, Copy)]
struct Token {
    len: u16,
    distance: u16,
}

/// 相同的开头有多长。
fn common(a: &[u8], b: &[u8]) -> usize {
    let n = a.as_chunks::<8>().0.iter().zip(b.as_chunks::<8>().0).take_while(|(x, y)| x == y).count() * 8;
    let rest = a.get(n..).unwrap_or_default().iter().zip(b.get(n..).unwrap_or_default());
    n + rest.take_while(|(x, y)| x == y).count()
}

/// 把 `buf` 的 4096 字节以后的部分切成最省的一串记号；前 4096 字节是字典。
/// 匹配不和自己重叠（同引擎的 SlideCompressor）：引擎的 SIMD 版解压不一定按字节复制。
fn parse(buf: &[u8]) -> Vec<Token> {
    const NONE: u32 = u32::MAX;
    // 找多少个候选；手上已有一个不短的匹配时少找些。
    const DEPTH: usize = 128;
    const GOOD: u16 = 32;
    let mut heads = vec![NONE; 1 << 13];
    let mut chain = vec![NONE; buf.len()];
    let hash = |at: usize| {
        let b = buf.get(at..)?.first_chunk::<3>()?;
        Some((u32::from_le_bytes([b[0], b[1], b[2], 0]).wrapping_mul(0x9E37_79B1) >> 19) as usize)
    };
    let mut best = Vec::with_capacity(buf.len().saturating_sub(WINDOW));
    let mut last = Token { len: 0, distance: 0 };
    for at in 0..buf.len() {
        let slot = hash(at).and_then(|x| heads.get_mut(x));
        if at >= WINDOW {
            let here = buf.get(at..).unwrap_or_default();
            let max = here.len().min(MAX_MATCH);
            // 上一个位置的匹配在这里还能接着用，少一个字节。
            let mut m = if last.len > 1 { Token { len: last.len - 1, distance: last.distance } } else { Token { len: 0, distance: 0 } };
            let attempt = |distance: usize, m: &mut Token| {
                let limit = max.min(distance);
                let known = usize::from(m.len);
                let from = at - distance;
                // 比已有的还长才有用：先看多出来的那个字节。
                if limit <= known || buf.get(from + known) != here.get(known) {
                    return;
                }
                let n = common(buf.get(from..from + limit).unwrap_or_default(), here);
                if n > known {
                    *m = Token { len: n as u16, distance: distance as u16 };
                }
            };
            // 先试着把它加长；不和自己重叠限制了长度的（平的、有周期的），再往前一倍找。
            if m.len > 0 {
                let d = usize::from(m.distance);
                if buf.get(at - d + usize::from(m.len)) == here.get(usize::from(m.len)) && usize::from(m.len) < max.min(d) {
                    m.len += 1;
                }
                if usize::from(m.len) >= d && d * 2 < WINDOW {
                    attempt(d * 2, &mut m);
                }
            }
            let depth = if m.len >= GOOD { DEPTH / 8 } else { DEPTH };
            let mut next = slot.as_deref().copied().unwrap_or(NONE);
            for _ in 0..depth {
                let from = next as usize;
                if next == NONE || at - from >= WINDOW || usize::from(m.len) >= max {
                    break;
                }
                attempt(at - from, &mut m);
                next = chain.get(from).copied().unwrap_or(NONE);
            }
            last = m;
            best.push(m);
        }
        if let (Some(slot), Some(link)) = (slot, chain.get_mut(at)) {
            *link = std::mem::replace(slot, at as u32);
        }
    }

    // 从后往前算最省的切法：字面量 9 位，匹配 17 位，18 以上的 25 位。
    let n = best.len();
    let mut cost = vec![0u32; n + 1];
    for (at, m) in best.iter_mut().enumerate().rev() {
        let after = |len: usize| cost.get(at + len).copied().unwrap_or(NONE / 2);
        let mut pick = Token { len: 1, distance: 0 };
        let mut least = 9 + after(1);
        let long = usize::from(m.len);
        let lengths = (3..=long.min(17)).chain(long.saturating_sub(3).max(18)..=long);
        for len in lengths {
            let c = after(len) + if len < 18 { 17 } else { 25 };
            if c <= least {
                least = c;
                pick = Token { len: len as u16, distance: m.distance };
            }
        }
        *m = pick;
        if let Some(c) = cost.get_mut(at) {
            *c = least;
        }
    }
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(t) = best.get(at) {
        out.push(*t);
        at += usize::from(t.len);
    }
    out
}

/// 记号写成 slide 的字节；`pos` 是字典的写位置。
fn emit(tokens: &[Token], plane: &[u8], mut pos: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut it = plane.iter();
    for group in tokens.chunks(8) {
        out.push(group.iter().enumerate().fold(0u8, |f, (i, t)| f | u8::from(t.len > 1) << i));
        for t in group {
            let len = usize::from(t.len);
            if len > 1 {
                let from = (pos + WINDOW - usize::from(t.distance)) % WINDOW;
                out.extend([from as u8, (from >> 8) as u8 | (len.min(18) as u8 - 3) << 4]);
                if len >= 18 {
                    out.push((len - 18) as u8);
                }
                it.nth(len - 1);
            } else {
                out.extend(it.next());
            }
            pos += len;
        }
    }
    out
}

/// 编成 TLG5。`colors` 是 3 或 4；3 通道的不存 A。
pub fn encode5(i: &Image, colors: u8) -> Result<Vec<u8>> {
    let (w, h) = (i.width as usize, i.height as usize);
    ensure!(matches!(colors, 3 | 4), "{}", trf!("TLG5 不能写 {colors} 通道", "TLG5 cannot store {colors} channels"));
    let sane = (1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h) && w.saturating_mul(h) <= MAX_PIXELS;
    ensure!(sane && i.rgba.len() == w * h * 4, "{}", tr!("像素数据和尺寸不匹配", "pixel data does not match the size"));

    // 各段（块×通道）的差，连成一串，前面是 4096 个 0（字典的初值）。
    let colors = usize::from(colors);
    let mut stream = vec![0u8; WINDOW];
    let mut sizes = Vec::new();
    let mut above = vec![0u8; w * 4];
    for block in i.rgba.chunks(w * 4 * BLOCK) {
        let mut planes: [Vec<u8>; 4] = Default::default();
        for line in block.chunks_exact(w * 4) {
            let mut left = [0u8; 4];
            for (p, up) in line.as_chunks::<4>().0.iter().zip(above.as_chunks::<4>().0) {
                let mut d = [0u8; 4];
                for (((d, l), &p), &u) in d.iter_mut().zip(&mut left).zip(p).zip(up) {
                    let v = p.wrapping_sub(u);
                    *d = v.wrapping_sub(*l);
                    *l = v;
                }
                let [r, g, b, a] = d;
                for (plane, v) in planes.iter_mut().zip([b.wrapping_sub(g), g, r.wrapping_sub(g), a]) {
                    plane.push(v);
                }
            }
            above.copy_from_slice(line);
        }
        for p in planes.iter().take(colors) {
            sizes.push(p.len());
            stream.extend_from_slice(p);
        }
    }

    // 先当作每段都压得动，各段一起切；压不动的段不进字典，它后面受影响的段重切。
    let mut spans = Vec::new();
    let mut at = 0;
    for &n in &sizes {
        spans.push(stream.get(at..at + WINDOW + n).unwrap_or_default());
        at += n;
    }
    let parsed: Vec<Vec<Token>> = spans.par_iter().map(|s| parse(s)).collect();
    let mut window = vec![0u8; WINDOW];
    let mut pos = 0;
    let mut blocks = Vec::new();
    let mut body = Vec::new();
    for (spans, parsed) in spans.chunks(colors).zip(parsed.chunks(colors)) {
        let start = body.len();
        for (span, tokens) in spans.iter().zip(parsed) {
            let (dict, plane) = span.split_at_checked(WINDOW).unwrap_or_default();
            let mut real = window.clone();
            real.extend_from_slice(plane);
            let packed = if dict == window { emit(tokens, plane, pos) } else { emit(&parse(&real), plane, pos) };
            let (method, data) = if packed.len() < plane.len() {
                pos += plane.len();
                window = real.split_off(plane.len());
                (0, packed.as_slice())
            } else {
                (1, plane)
            };
            body.push(method);
            body.extend(u32::try_from(data.len())?.to_le_bytes());
            body.extend_from_slice(data);
        }
        blocks.push(u32::try_from(body.len() - start)?);
    }

    let mut out = TLG5.to_vec();
    out.push(colors as u8);
    out.extend([i.width, i.height, BLOCK as u32].into_iter().chain(blocks).flat_map(u32::to_le_bytes));
    out.extend(body);
    Ok(out)
}

/// 编回原来的样子：TLG0 的还是 TLG0、后面的块（标签等）原样；里面写成 TLG5（原来是 TLG6 的也是，
/// 引擎按文件头认；改了记号的用改了的记号）。原来没有 A、现在也全不透明的写 3 通道。
pub fn encode_like(i: &Image, old: &[u8]) -> Result<Vec<u8>> {
    let (raw, rest) = open(old)?;
    let (h, _) = head(raw)?;
    let opaque = i.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255);
    let mut new = encode5(i, if h.colors != 4 && opaque { 3 } else { 4 })?;
    if h.masked {
        let head = MASKED5.iter().chain(new.get(11..12).unwrap_or_default()).copied();
        let head: Vec<u8> = head.chain([i.width ^ MASK[0], i.height ^ MASK[1]].into_iter().flat_map(u32::to_le_bytes)).collect();
        new.splice(..head.len(), head);
    }
    if !old.starts_with(TLG0) {
        return Ok(new);
    }
    let mut out = TLG0.to_vec();
    out.extend(u32::try_from(new.len())?.to_le_bytes());
    out.extend(new);
    out.extend_from_slice(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 伪随机数（xorshift）。
    struct Rng(u32);

    impl Rng {
        fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0
        }
    }

    fn make(width: u32, height: u32, f: impl FnMut(u32, u32) -> [u8; 4]) -> Image {
        let mut f = f;
        let rgba = (0..height).flat_map(|y| (0..width).map(move |x| (x, y))).flat_map(|(x, y)| f(x, y)).collect();
        Image { width, height, rgba }
    }

    /// 各种内容：单色、渐变、噪声、噪声里夹着平的（有的段原样、有的段压缩）。
    fn pictures() -> Vec<Image> {
        let mut r = Rng(1);
        let mut out = Vec::new();
        for (w, h) in [(1, 1), (3, 9), (8, 8), (9, 10), (300, 37), (1500, 5)] {
            out.push(make(w, h, |_, _| [7, 8, 9, 255]));
            out.push(make(w, h, |x, y| [(x * 3 + y) as u8, (x ^ y) as u8, (y * 2) as u8, (x + y) as u8]));
            out.push(make(w, h, |_, _| r.next().to_le_bytes()));
            out.push(make(w, h, |x, y| if (x / 100 + y / 4) % 3 == 0 { r.next().to_le_bytes() } else { [x as u8, 0, 0, 255] }));
        }
        out
    }

    fn container(raw: &[u8], rest: &[u8]) -> Vec<u8> {
        let mut b = TLG0.to_vec();
        b.extend((raw.len() as u32).to_le_bytes());
        b.extend_from_slice(raw);
        b.extend_from_slice(rest);
        b
    }

    const TAGS: &[u8] = b"skip\x02\0\0\0..tags\x1e\0\0\x004:LEFT=2:20,3:TOP=3:-12,0:=0:,";

    #[test]
    fn tlg5_round_trip() {
        for p in pictures() {
            let b = encode5(&p, 4).unwrap();
            assert_eq!(decode(&b).unwrap(), Tlg { image: p.clone(), tags: BTreeMap::new() });
            let mut opaque = p.clone();
            opaque.rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|x| x[3] = 255);
            let b = encode5(&opaque, 3).unwrap();
            assert_eq!(decode(&b).unwrap().image, opaque);
            assert_eq!(header(&b).unwrap(), Header { version: 5, colors: 3, width: p.width, height: p.height, container: false, masked: false });
            // 没有 A 的写回：不透明的还是 3 通道，透明的变 4 通道。
            assert_eq!(encode_like(&opaque, &b).unwrap(), b);
            assert_eq!(decode(&encode_like(&p, &b).unwrap()).unwrap().image, p);
        }
        let flat = make(1000, 1000, |_, _| [1, 2, 3, 4]);
        assert!(encode5(&flat, 4).unwrap().len() < 60_000);
        assert!(encode5(&flat, 1).is_err());
        assert!(encode5(&Image { width: 2, ..flat.clone() }, 4).is_err());
        assert!(encode5(&Image { width: 0, height: 0, rgba: Vec::new() }, 4).is_err());
    }

    /// 匹配不和自己重叠，也不指向写位置之后还没写的地方以外。
    #[test]
    fn matches_do_not_overlap() {
        let mut buf = vec![0u8; WINDOW];
        let mut r = Rng(9);
        buf.extend((0..6000).map(|i| if i % 700 < 500 { (r.next() % 3) as u8 } else { 5 }));
        let tokens = parse(&buf);
        assert_eq!(tokens.iter().map(|t| usize::from(t.len)).sum::<usize>(), 6000);
        for t in tokens.iter().filter(|t| t.len > 1) {
            assert!(t.len >= 3 && usize::from(t.len) <= MAX_MATCH && t.distance >= t.len && usize::from(t.distance) < WINDOW);
        }
    }

    #[test]
    fn tlg0_keeps_tags() {
        let p = pictures().remove(5);
        let b = container(&encode5(&p, 4).unwrap(), TAGS);
        let t = decode(&b).unwrap();
        assert_eq!(t.image, p);
        let tag = |k: &str| t.tags.get(k).map(String::as_str);
        assert_eq!((t.tags.len(), tag("LEFT"), tag("TOP"), tag("")), (3, Some("20"), Some("-12"), Some("")));
        assert!(header(&b).unwrap().container && is_tlg(&b));
        // 头只要开头一段。
        assert_eq!(header(&b[..40]).unwrap(), header(&b).unwrap());
        let other = make(5, 4, |x, y| [x as u8, y as u8, 3, 77]);
        let back = encode_like(&other, &b).unwrap();
        assert!(back.ends_with(TAGS));
        assert_eq!(decode(&back).unwrap(), Tlg { image: other, tags: t.tags });
        // 标签写坏了报错。
        let bad = container(&encode5(&p, 4).unwrap(), b"tags\x0f\0\0\x004:LEFT=2:20,x:y");
        assert!(decode(&bad).is_err() && tags(&bad).is_err());
        let huge = container(&encode5(&p, 4).unwrap(), b"tags\x17\0\0\x0099999999999999999999999");
        assert!(decode(&huge).is_err());
        let latin = container(&encode5(&p, 4).unwrap(), b"tags\x0b\0\0\x001:\xFF=1:1,");
        assert!(tags(&latin).is_err());
    }

    /// TLG6 的样图（vnlens 的测试数据，MIT）。
    #[rustfmt::skip]
    const GRAY_3X9: &[u8] = &[
        0x54, 0x4c, 0x47, 0x36, 0x2e, 0x30, 0x00, 0x72, 0x61, 0x77, 0x1a, 0x01, 0x00, 0x00, 0x00, 0x03,
        0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00, 0xe1, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0xe1, 0x00, 0x00, 0x00, 0xc2, 0x03, 0x00, 0x00, 0x00, 0x49, 0x00, 0x66, 0xb8, 0x2c,
        0x16, 0x38, 0x01, 0xc0, 0xe2, 0xb0, 0x58, 0x28, 0xd8, 0x33, 0xf0, 0x2c, 0x2d, 0x1c, 0xc0, 0xb2,
        0x72, 0x58, 0x00, 0x2f, 0x00, 0x00, 0x00, 0x0d, 0x00, 0x00, 0x00, 0x25, 0x15,
    ];
    #[rustfmt::skip]
    const RGB_9X10: &[u8] = &[
        0x54, 0x4c, 0x47, 0x36, 0x2e, 0x30, 0x00, 0x72, 0x61, 0x77, 0x1a, 0x03, 0x00, 0x00, 0x00, 0x09,
        0x00, 0x00, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x6d, 0x02, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x00,
        0x0a, 0x02, 0x1a, 0x13, 0x05, 0x02, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0xe2, 0x9c, 0xb0, 0xfb,
        0xb4, 0x7b, 0xf1, 0xbc, 0x42, 0xd3, 0x51, 0x36, 0xa0, 0xcd, 0xf2, 0x58, 0xea, 0x6b, 0x33, 0xe1,
        0x7d, 0xf3, 0xd7, 0x10, 0x7a, 0xdd, 0xea, 0x17, 0xe9, 0x3e, 0xfe, 0xec, 0xf8, 0x2f, 0xe9, 0x5b,
        0x58, 0x47, 0x85, 0x66, 0xf2, 0x90, 0xe7, 0xdb, 0x75, 0x23, 0x8e, 0x99, 0xc1, 0x64, 0x97, 0x2c,
        0x36, 0x12, 0x20, 0xea, 0xb9, 0xfa, 0xd7, 0x63, 0x11, 0x37, 0x02, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x00, 0x8c, 0x9c, 0xdb, 0x00, 0x80, 0x94, 0x8a, 0x8b, 0x46, 0x21, 0xf4, 0xed, 0x01, 0x92, 0x16,
        0x90, 0x72, 0x38, 0x87, 0x11, 0x55, 0xc5, 0x27, 0x80, 0xd3, 0x81, 0xd0, 0x1f, 0x45, 0x9a, 0x37,
        0x55, 0x34, 0x04, 0x89, 0x53, 0xda, 0xa8, 0x89, 0x63, 0xbe, 0x25, 0xb4, 0x31, 0xda, 0xd2, 0xbe,
        0xa4, 0x14, 0x37, 0xee, 0x70, 0x73, 0x96, 0xe7, 0xd8, 0x0c, 0x44, 0x10, 0xc5, 0x7a, 0x6a, 0x8c,
        0xb5, 0x35, 0xe9, 0x49, 0x6d, 0x02, 0x00, 0x00, 0x02, 0x0d, 0x00, 0x00, 0x00, 0x49, 0x00, 0x06,
        0x26, 0x4c, 0x26, 0x26, 0x26, 0xf0, 0xd1, 0x61, 0xd5, 0xf5, 0x1c, 0xdc, 0x2c, 0x16, 0xce, 0x00,
        0x0f, 0x0b, 0x94, 0x82, 0x7c, 0x4f, 0x38, 0xdf, 0xb0, 0x6c, 0xb1, 0x70, 0x58, 0x2e, 0x15, 0xec,
        0x30, 0x1c, 0xa2, 0xce, 0xc8, 0x8e, 0x4f, 0xaf, 0x96, 0xda, 0x5f, 0x33, 0x78, 0x2e, 0x97, 0x0e,
        0x58, 0x04, 0xc3, 0x5c, 0x31, 0xd1, 0x29, 0xcb, 0x71, 0xdf, 0x0b, 0xae, 0x8e, 0x4b, 0xf4, 0xf4,
        0x28, 0xe2, 0xd8, 0xfb, 0x61, 0x11, 0xc7, 0x00, 0x00, 0x00, 0xa1, 0x00, 0x00, 0x00, 0x00, 0x25,
        0x80, 0x01, 0x0b, 0x54, 0x00, 0x10, 0xe5, 0x83, 0x15, 0x14, 0x72, 0x0c, 0x53, 0x04, 0x26, 0xfd,
        0x25, 0x76, 0x3f, 0xba, 0x00, 0x00, 0x00, 0xa2, 0x01, 0x00, 0x00, 0x00, 0xe0, 0xf8, 0x81, 0x9b,
        0x6a, 0x8d, 0x8a, 0x11, 0x4a, 0xfc, 0x11, 0x55, 0x6c, 0x5e, 0xff, 0x76, 0xe5, 0xff, 0x00, 0xb1,
        0x00, 0x00, 0x00, 0xa2, 0x01, 0x00, 0x00, 0x00, 0xbf, 0xa0, 0x46, 0x5b, 0x66, 0xab, 0xc5, 0xb8,
        0xcd, 0x43, 0xb9, 0xdd, 0xe5, 0x4d, 0xa8, 0xb8, 0x3d, 0x01,
    ];

    #[test]
    fn tlg6_samples() {
        let value = |x: u32, y: u32, c: u32| ((x * 37 + y * 19 + c * 71) ^ (x * y * 11)) as u8;
        let gray = make(3, 9, |x, y| [value(x, y, 0), value(x, y, 0), value(x, y, 0), 255]);
        let rgb = make(9, 10, |x, y| [value(x, y, 0), value(x, y, 1), value(x, y, 2), 255]);
        for (b, p, colors) in [(GRAY_3X9, gray, 1), (RGB_9X10, rgb, 3)] {
            assert_eq!(decode(b).unwrap().image, p);
            assert_eq!(header(b).unwrap().colors, colors);
            let back = encode_like(&p, &container(b, TAGS)).unwrap();
            assert_eq!(decode(&back).unwrap().image, p);
            assert_eq!((header(&back).unwrap().version, header(&back).unwrap().colors), (5, 3));
        }
    }

    /// 改了记号的：解得开，写回还是改了的记号。
    #[test]
    fn masked() {
        let p = pictures().remove(13);
        let mask = |b: &[u8], magic: &[u8], at: usize| {
            let mut b = b.to_vec();
            b[..11].copy_from_slice(magic);
            b[at] ^= 0xAB;
            b[at + 4] ^= 0xAC;
            b
        };
        let b = mask(&encode5(&p, 4).unwrap(), b"XXXYYY\0raw\x1a", 12);
        assert!(is_tlg(&b) && header(&b).unwrap().masked);
        assert_eq!(decode(&b).unwrap().image, p);
        assert_eq!(encode_like(&p, &b).unwrap(), b);
        let six = container(&mask(RGB_9X10, b"XXXZZZ\0raw\x1a", 15), TAGS);
        let t = decode(&six).unwrap();
        assert_eq!(t.image, decode(RGB_9X10).unwrap().image);
        let back = encode_like(&t.image, &six).unwrap();
        assert!(header(&back).unwrap().masked && back[15..].starts_with(b"XXXYYY"));
        assert_eq!(decode(&back).unwrap(), t);
    }

    /// 截断的一定报错，乱改的不 panic。
    #[test]
    fn broken_data() {
        let p = pictures().remove(13);
        let five = encode5(&p, 4).unwrap();
        for b in [five.clone(), GRAY_3X9.to_vec(), RGB_9X10.to_vec(), container(&five, b"")] {
            for n in (0..b.len()).step_by(b.len() / 300 + 1) {
                assert!(decode(&b[..n]).is_err(), "{n}");
            }
            let mut r = Rng(77);
            for _ in 0..3000 {
                let mut c = b.clone();
                for _ in 0..r.next() % 4 + 1 {
                    // 多改头和码流的开头。
                    let span = if r.next().is_multiple_of(2) { c.len().min(64) } else { c.len() };
                    let at = r.next() as usize % span;
                    c[at] = r.next() as u8;
                }
                // 尺寸改大了的不解（只是慢）。
                if header(&c).is_ok_and(|h| u64::from(h.width) * u64::from(h.height) < 1 << 20) {
                    let _ = decode(&c);
                }
                let _ = (tags(&c), encode_like(&Image { width: 1, height: 1, rgba: vec![1; 4] }, &c));
            }
        }
        // 尺寸荒唐的报错，不分配。
        let mut big = five;
        big[12..20].fill(0xFF);
        assert!(decode(&big).is_err());
        let mut flat = RGB_9X10.to_vec();
        flat[15..23].copy_from_slice(&[0, 0, 1, 0, 0, 16, 0, 0]);
        assert!(decode(&flat).is_err());
    }

    #[test]
    fn inspect_tlg5_and_tlg0_tags_and_custom_chunks() {
        let p = make(8, 6, |_, _| [10, 20, 30, 255]);
        let raw5 = encode5(&p, 4).unwrap();
        let mut tlg0 = Vec::new();
        tlg0.extend_from_slice(TLG0);
        tlg0.extend_from_slice(&(raw5.len() as u32).to_le_bytes());
        tlg0.extend_from_slice(&raw5);
        let tag_body = b"6:offs_x=2:12,6:offs_y=2:34,9:offs_unit=5:pixel,4:LEFT=1:5,3:TOP=1:6,4:TYPE=1:2,";
        tlg0.extend_from_slice(b"tags");
        tlg0.extend_from_slice(&(tag_body.len() as u32).to_le_bytes());
        tlg0.extend_from_slice(tag_body);
        tlg0.extend_from_slice(b"cust");
        tlg0.extend_from_slice(&4u32.to_le_bytes());
        tlg0.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);

        let rep = inspect(&tlg0).unwrap();
        let hdr = rep.sections.iter().find(|s| s.id == "image_header").unwrap();
        assert!(hdr.rows.iter().any(|r| r.key == "block_height" && r.value == "4"));
        assert!(hdr.rows.iter().any(|r| r.value.contains("RGBA")));
        let chunks = rep.sections.iter().find(|s| s.id == "chunks").unwrap();
        assert!(chunks.rows.iter().any(|r| r.key == "tags"));
        assert!(chunks.rows.iter().any(|r| r.key == "cust" && r.value == "4 B"));
        let tags_sec = rep.sections.iter().find(|s| s.id == "tags").unwrap();
        assert!(tags_sec.rows.iter().any(|r| r.key == "offs_x" && r.value == "12"));
        assert!(tags_sec.rows.iter().any(|r| r.key == "offs_unit" && r.value == "pixel"));
        assert!(tags_sec.rows.iter().any(|r| r.key == "TYPE" && r.value == "2"));
        assert_eq!(rep.guides.len(), 2);
        assert!(rep.guides.iter().any(|g| g.left == 12 && g.top == 34 && g.kind == vnab_core::inspect::GuideKind::Origin));
        assert!(rep.guides.iter().any(|g| g.left == 5 && g.top == 6 && g.kind == vnab_core::inspect::GuideKind::Origin));
    }
}
