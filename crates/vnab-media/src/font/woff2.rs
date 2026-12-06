//! WOFF 2.0（W3C WOFF File Format 2.0）：整体 Brotli 压缩，glyf / loca 和 hmtx 可以是变换过的。
//! 照规范第 5 节重建出 sfnt（集合重建成 TTC）；字段不合规范、长度不一致一律报错。

use std::io::Read;

use anyhow::{Context, Result, bail, ensure};

use super::sfnt::{self, Rd, tag_text};
use super::{MAX_TABLE_BYTES, MAX_TOTAL_BYTES, PREALLOC_CAP};

/// 规范 5.1 的已知表（标签的下标 0..62，63 表示后面跟着 4 字节标签）。
const KNOWN: [&[u8; 4]; 63] = [
    b"cmap", b"head", b"hhea", b"hmtx", b"maxp", b"name", b"OS/2", b"post", b"cvt ", b"fpgm", b"glyf", b"loca", b"prep", b"CFF ", b"VORG", b"EBDT", b"EBLC",
    b"gasp", b"hdmx", b"kern", b"LTSH", b"PCLT", b"VDMX", b"vhea", b"vmtx", b"BASE", b"GDEF", b"GPOS", b"GSUB", b"EBSC", b"JSTF", b"MATH", b"CBDT", b"CBLC",
    b"COLR", b"CPAL", b"SVG ", b"sbix", b"acnt", b"avar", b"bdat", b"bloc", b"bsln", b"cvar", b"fdsc", b"feat", b"fmtx", b"fvar", b"gvar", b"hsty", b"just",
    b"lcar", b"mort", b"morx", b"opbd", b"prop", b"trak", b"Zapf", b"Silf", b"Glat", b"Gloc", b"Feat", b"Sill",
];

/// WOFF2 头里值得显示的东西。
#[derive(Debug, Clone)]
pub struct Header {
    pub flavor: [u8; 4],
    pub length: u32,
    pub total_sfnt_size: u32,
    pub total_compressed_size: u32,
    pub major: u16,
    pub minor: u16,
    pub meta: Option<(u32, u32)>,
    /// 解压后的扩展元数据 XML 正文（最多 16 KiB）。
    pub meta_xml: Option<String>,
    pub private: Option<u32>,
    /// 各表：标签、变换版本、原长度、变换后长度（没变换的是 None）。
    pub tables: Vec<Entry>,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub tag: [u8; 4],
    pub transform: u8,
    pub orig_length: u32,
    pub transform_length: Option<u32>,
}

impl Entry {
    /// 这张表是不是变换过的（glyf / loca 的版本 0、其余表的非 0 版本）。
    #[must_use]
    pub fn transformed(&self) -> bool {
        self.transform_length.is_some()
    }

    fn stored_len(&self) -> u32 {
        self.transform_length.unwrap_or(self.orig_length)
    }
}

fn base128(r: &mut Rd) -> Result<u32> {
    let mut v: u32 = 0;
    for i in 0..5 {
        let b = r.u8()?;
        ensure!(!(i == 0 && b == 0x80), tr!("UIntBase128 有前导 0", "UIntBase128 has a leading zero"));
        ensure!(v & 0xFE00_0000 == 0, tr!("UIntBase128 溢出", "UIntBase128 overflows"));
        v = (v << 7) | u32::from(b & 0x7F);
        if b & 0x80 == 0 {
            return Ok(v);
        }
    }
    bail!(tr!("UIntBase128 超过 5 字节", "UIntBase128 is longer than 5 bytes"))
}

fn u255(r: &mut Rd) -> Result<u16> {
    Ok(match r.u8()? {
        253 => r.u16()?,
        255 => u16::from(r.u8()?) + 253,
        254 => u16::from(r.u8()?) + 506,
        c => u16::from(c),
    })
}

/// 一个字体（集合里的一个）用哪些表（下标指向 [`Header::tables`]）。
struct FontEntry {
    flavor: [u8; 4],
    tables: Vec<usize>,
}

/// 解成 sfnt（集合解成 TTC）。
pub fn decode(b: &[u8]) -> Result<(Header, Vec<u8>)> {
    let mut r = Rd::new(b, tr!("WOFF2 头", "WOFF2 header"));
    ensure!(r.tag()? == *b"wOF2", tr!("开头不是 wOF2", "Does not start with wOF2"));
    let flavor = r.tag()?;
    let length = r.u32()?;
    ensure!(
        length as usize == b.len(),
        trf!("WOFF2 头写的长度 {length} 和文件的 {} 字节不一致", "The WOFF2 header says {length} bytes, the file has {}", b.len())
    );
    let n = r.u16()?;
    ensure!(n > 0, tr!("WOFF2 里没有表", "The WOFF2 holds no tables"));
    ensure!(r.u16()? == 0, tr!("WOFF2 头的保留字段不是 0", "The reserved field of the WOFF2 header is not 0"));
    let total_sfnt_size = r.u32()?;
    let total_compressed_size = r.u32()?;
    let major = r.u16()?;
    let minor = r.u16()?;
    let (meta_off, meta_len, meta_orig) = (r.u32()?, r.u32()?, r.u32()?);
    let (priv_off, priv_len) = (r.u32()?, r.u32()?);
    ensure!(
        sfnt::is_sfnt_version(flavor) || &flavor == b"ttcf",
        trf!("WOFF2 中的字体类型 {} 无法识别", "Unknown font flavor {} in the WOFF2", tag_text(flavor))
    );
    ensure!(
        u64::from(total_sfnt_size) <= MAX_TOTAL_BYTES,
        trf!(
            "WOFF2 解压后总大小 {total_sfnt_size} 字节超出上限（{MAX_TOTAL_BYTES} 字节）",
            "WOFF2 total sfnt size {total_sfnt_size} exceeds limit ({MAX_TOTAL_BYTES} bytes)"
        )
    );

    let mut r = Rd::at(b, r.at, tr!("WOFF2 表目录", "WOFF2 table directory"));
    let mut entries = Vec::with_capacity(usize::from(n));
    for _ in 0..n {
        let flags = r.u8()?;
        let tag = match flags & 0x3F {
            63 => r.tag()?,
            i => *KNOWN[usize::from(i)],
        };
        let transform = flags >> 6;
        let orig_length = base128(&mut r)?;
        ensure!(
            u64::from(orig_length) <= MAX_TABLE_BYTES,
            trf!(
                "{} 表声明的原长度 {orig_length} 字节超出上限（{MAX_TABLE_BYTES} 字节）",
                "Table {}: original length {orig_length} exceeds limit ({MAX_TABLE_BYTES} bytes)",
                tag_text(tag)
            )
        );
        let is_glyf_loca = &tag == b"glyf" || &tag == b"loca";
        let transformed = if is_glyf_loca { transform == 0 } else { transform != 0 };
        if is_glyf_loca {
            ensure!(matches!(transform, 0 | 3), trf!("{} 表的变换版本 {transform} 无法识别", "Table {}: unknown transform version {transform}", tag_text(tag)));
        } else if &tag == b"hmtx" {
            ensure!(matches!(transform, 0 | 1), trf!("hmtx 表的变换版本 {transform} 无法识别", "Table hmtx: unknown transform version {transform}"));
        } else {
            ensure!(transform == 0, trf!("{} 表的变换版本 {transform} 无法识别", "Table {}: unknown transform version {transform}", tag_text(tag)));
        }
        let transform_length = if transformed { Some(base128(&mut r)?) } else { None };
        if let Some(tl) = transform_length {
            ensure!(
                u64::from(tl) <= MAX_TABLE_BYTES,
                trf!(
                    "{} 表变换后长度 {tl} 字节超出上限（{MAX_TABLE_BYTES} 字节）",
                    "Table {}: transformed length {tl} exceeds limit ({MAX_TABLE_BYTES} bytes)",
                    tag_text(tag)
                )
            );
        }
        if &tag == b"loca" && transformed {
            ensure!(transform_length == Some(0), tr!("变换过的 loca 表长度必须是 0", "A transformed loca table must have length 0"));
        }
        ensure!(!entries.iter().any(|e: &Entry| e.tag == tag) || &flavor == b"ttcf", trf!("表 {} 出现了两次", "Table {} is listed twice", tag_text(tag)));
        entries.push(Entry { tag, transform, orig_length, transform_length });
    }

    let fonts = if &flavor == b"ttcf" {
        let mut c = Rd::at(b, r.at, tr!("WOFF2 集合目录", "WOFF2 collection directory"));
        let version = c.u32()?;
        ensure!(
            matches!(version, 0x0001_0000 | 0x0002_0000),
            trf!("未知的 WOFF2 集合版本 0x{version:08X}", "Unknown WOFF2 collection version 0x{version:08X}")
        );
        let count = u255(&mut c)?;
        ensure!(count > 0, tr!("WOFF2 集合里没有字体", "The WOFF2 collection holds no fonts"));
        let mut fonts = Vec::with_capacity(usize::from(count));
        for _ in 0..count {
            let nt = u255(&mut c)?;
            let fl = c.tag()?;
            ensure!(sfnt::is_sfnt_version(fl), trf!("集合中字体的类型 {} 无法识别", "Unknown font flavor {} in the collection", tag_text(fl)));
            let mut idx = Vec::with_capacity(usize::from(nt));
            for _ in 0..nt {
                let i = usize::from(u255(&mut c)?);
                ensure!(i < entries.len(), trf!("集合里的表下标 {i} 超出表目录", "Table index {i} in the collection is out of the directory"));
                idx.push(i);
            }
            fonts.push(FontEntry { flavor: fl, tables: idx });
        }
        r.at = c.at;
        fonts
    } else {
        vec![FontEntry { flavor, tables: (0..entries.len()).collect() }]
    };

    for f in &fonts {
        let find_entry = |tag: &[u8; 4]| f.tables.iter().copied().find(|&i| &entries[i].tag == tag);
        let glyf_t = find_entry(b"glyf").map(|i| entries[i].transformed());
        let loca_t = find_entry(b"loca").map(|i| entries[i].transformed());
        ensure!(glyf_t == loca_t, tr!("glyf 和 loca 必须一起变换或一起不变换", "glyf and loca must both be transformed or both not"));
    }

    let comp = Rd::at(b, r.at, tr!("WOFF2 压缩数据", "WOFF2 compressed data")).bytes(total_compressed_size as usize)?;
    let total: u64 = entries.iter().try_fold(0u64, |acc, e| {
        let next = acc.checked_add(u64::from(e.stored_len())).filter(|&v| v <= MAX_TOTAL_BYTES);
        next.with_context(|| {
            trf!("WOFF2 解压总长度超出上限（{MAX_TOTAL_BYTES} 字节）", "WOFF2 total decompressed length exceeds limit ({MAX_TOTAL_BYTES} bytes)")
        })
    })?;
    let mut raw = Vec::with_capacity(usize::try_from(total).unwrap_or(0).min(PREALLOC_CAP));
    brotli_decompressor::Decompressor::new(comp, 1 << 16)
        .take(total + 1)
        .read_to_end(&mut raw)
        .context(tr!("Brotli 解压失败", "Brotli decompression failed"))?;
    ensure!(
        raw.len() as u64 <= total,
        trf!("Brotli 解压结果超出表目录合计的 {total} 字节", "Brotli decompressed data exceeds the directory total {total} bytes")
    );
    ensure!(
        raw.len() as u64 == total,
        trf!("Brotli 解出 {} 字节，表目录合计 {total} 字节", "Brotli gives {} bytes, the directory adds up to {total}", raw.len())
    );

    // 每张表在解压数据里的那一段。
    let mut at = 0usize;
    let mut stored = Vec::with_capacity(entries.len());
    for e in &entries {
        let len = e.stored_len() as usize;
        stored.push(&raw[at..at + len]);
        at += len;
    }

    // 重建：同一张表在集合里只重建一次。
    let mut built: Vec<Option<Vec<u8>>> = vec![None; entries.len()];
    for f in &fonts {
        let find = |tag: &[u8; 4]| f.tables.iter().copied().find(|&i| &entries[i].tag == tag);
        let glyf = find(b"glyf");
        let loca = find(b"loca");
        if let (Some(g), Some(l)) = (glyf, loca)
            && entries[g].transformed()
            && (built[g].is_none() || built[l].is_none())
        {
            let head = find(b"head").map(|i| stored[i]).context(tr!("变换过的 glyf 需要 head 表", "A transformed glyf needs the head table"))?;
            let (gd, ld) = glyf_loca(stored[g], head)?;
            ensure!(
                ld.len() == entries[l].orig_length as usize,
                trf!("重建的 loca {} 字节，表目录写的是 {} 字节", "The rebuilt loca has {} bytes, the directory says {}", ld.len(), entries[l].orig_length)
            );
            if built[g].is_none() {
                built[g] = Some(gd);
            }
            if built[l].is_none() {
                built[l] = Some(ld);
            }
        }
        if let Some(h) = find(b"hmtx")
            && entries[h].transformed()
            && built[h].is_none()
        {
            let g = glyf.context(tr!("变换过的 hmtx 需要 glyf 表", "A transformed hmtx needs the glyf table"))?;
            let l = loca.context(tr!("变换过的 hmtx 需要 loca 表", "A transformed hmtx needs the loca table"))?;
            let gd = built[g].as_deref().unwrap_or(stored[g]);
            let ld = built[l].as_deref().unwrap_or(stored[l]);
            let hhea = find(b"hhea").map(|i| stored[i]).context(tr!("变换过的 hmtx 需要 hhea 表", "A transformed hmtx needs the hhea table"))?;
            let maxp = find(b"maxp").map(|i| stored[i]).context(tr!("变换过的 hmtx 需要 maxp 表", "A transformed hmtx needs the maxp table"))?;
            let head = find(b"head").map(|i| stored[i]).context(tr!("变换过的 hmtx 需要 head 表", "A transformed hmtx needs the head table"))?;
            let hd = hmtx(stored[h], gd, ld, hhea, maxp, head)?;
            ensure!(
                hd.len() == entries[h].orig_length as usize,
                trf!("重建的 hmtx {} 字节，表目录写的是 {} 字节", "The rebuilt hmtx has {} bytes, the directory says {}", hd.len(), entries[h].orig_length)
            );
            built[h] = Some(hd);
        }
    }
    for (i, e) in entries.iter().enumerate() {
        ensure!(
            built[i].is_some() || !e.transformed() || !fonts.iter().any(|f| f.tables.contains(&i)),
            trf!("{} 表经过变换，无法重建", "Table {} is transformed and cannot be rebuilt", tag_text(e.tag))
        );
        if !e.transformed() {
            ensure!(stored[i].len() == e.orig_length as usize, trf!("{} 表长度不一致", "Table {}: length mismatch", tag_text(e.tag)));
        }
    }
    let data = |i: usize| -> &[u8] { built[i].as_deref().unwrap_or(stored[i]) };

    let font = if fonts.len() == 1 && &flavor != b"ttcf" {
        let tables: Vec<([u8; 4], &[u8])> = fonts[0].tables.iter().map(|&i| (entries[i].tag, data(i))).collect();
        sfnt::write(fonts[0].flavor, &tables)
    } else {
        ttc(&fonts, &entries, &data)
    };
    let mut meta_xml = None;
    if meta_len > 0 {
        ensure!(u64::from(meta_off) + u64::from(meta_len) <= b.len() as u64, tr!("扩展元数据越界", "The extended metadata is out of bounds"));
        if let Some(src) = b.get(meta_off as usize..(meta_off + meta_len) as usize) {
            let mut xml = Vec::new();
            if brotli_decompressor::Decompressor::new(src, 4096).take(16 << 10).read_to_end(&mut xml).is_ok() && !xml.is_empty() {
                meta_xml = Some(String::from_utf8_lossy(&xml).into_owned());
            }
        }
    }
    if priv_len > 0 {
        ensure!(u64::from(priv_off) + u64::from(priv_len) <= b.len() as u64, tr!("私有数据越界", "The private data is out of bounds"));
    }
    let header = Header {
        flavor,
        length,
        total_sfnt_size,
        total_compressed_size,
        major,
        minor,
        meta: (meta_len > 0).then_some((meta_len, meta_orig)),
        meta_xml,
        private: (priv_len > 0).then_some(priv_len),
        tables: entries,
    };
    Ok((header, font))
}

/// 集合写成 TTC 1.0：共用的表只写一份。
fn ttc<'a>(fonts: &[FontEntry], entries: &[Entry], data: &dyn Fn(usize) -> &'a [u8]) -> Vec<u8> {
    let head = 12 + 4 * fonts.len();
    let dirs: usize = fonts.iter().map(|f| 12 + 16 * f.tables.len()).sum();
    let mut out = vec![0u8; head + dirs];
    out[0..4].copy_from_slice(b"ttcf");
    out[4..8].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    out[8..12].copy_from_slice(&u32::try_from(fonts.len()).unwrap_or(0).to_be_bytes());
    // 表数据：每张表一次，4 字节对齐。
    let mut place = vec![None; entries.len()];
    for f in fonts {
        for &i in &f.tables {
            if place[i].is_none() {
                out.resize(out.len().next_multiple_of(4), 0);
                place[i] = Some(out.len());
                out.extend_from_slice(data(i));
            }
        }
    }
    out.resize(out.len().next_multiple_of(4), 0);
    let mut at = head;
    for (k, f) in fonts.iter().enumerate() {
        let put = |out: &mut Vec<u8>, pos: usize, v: &[u8]| out[pos..pos + v.len()].copy_from_slice(v);
        put(&mut out, 12 + 4 * k, &u32::try_from(at).unwrap_or(0).to_be_bytes());
        let mut order = f.tables.clone();
        order.sort_by_key(|&i| entries[i].tag);
        let (range, sel, shift) = sfnt::search_fields(order.len());
        put(&mut out, at, &f.flavor);
        put(&mut out, at + 4, &u16::try_from(order.len()).unwrap_or(0).to_be_bytes());
        put(&mut out, at + 6, &range.to_be_bytes());
        put(&mut out, at + 8, &sel.to_be_bytes());
        put(&mut out, at + 10, &shift.to_be_bytes());
        for (j, &i) in order.iter().enumerate() {
            let d = data(i);
            let sum = if &entries[i].tag == b"head" { sfnt::head_checksum(d) } else { sfnt::checksum(d) };
            let rec = at + 12 + 16 * j;
            put(&mut out, rec, &entries[i].tag);
            put(&mut out, rec + 4, &sum.to_be_bytes());
            put(&mut out, rec + 8, &u32::try_from(place[i].unwrap_or(0)).unwrap_or(0).to_be_bytes());
            put(&mut out, rec + 12, &u32::try_from(d.len()).unwrap_or(0).to_be_bytes());
        }
        at += 12 + 16 * order.len();
    }
    out
}

/// 规范 5.2：变换过的 glyf 重建成 glyf + loca。
fn glyf_loca(t: &[u8], head: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut r = Rd::new(t, tr!("变换过的 glyf 表", "transformed glyf table"));
    ensure!(r.u16()? == 0, tr!("变换过的 glyf 的保留字段不是 0", "The reserved field of the transformed glyf is not 0"));
    let options = r.u16()?;
    let num_glyphs = usize::from(r.u16()?);
    let index_format = r.u16()?;
    ensure!(index_format <= 1, trf!("未知的 indexFormat {index_format}", "Unknown indexFormat {index_format}"));
    let loc_format = Rd::at(head, 50, "head").i16()?;
    ensure!(
        i32::from(loc_format) == i32::from(index_format),
        trf!(
            "变换过的 glyf 的 indexFormat {index_format} 和 head 的 indexToLocFormat {loc_format} 不一致",
            "indexFormat {index_format} of the transformed glyf does not match indexToLocFormat {loc_format} of head"
        )
    );
    let sizes: Vec<usize> = (0..7).map(|_| r.u32().map(|v| v as usize)).collect::<Result<_>>()?;
    let mut n_contour = Rd::new(r.bytes(sizes[0])?, "nContourStream");
    let mut n_points = Rd::new(r.bytes(sizes[1])?, "nPointsStream");
    let mut flags = Rd::new(r.bytes(sizes[2])?, "flagStream");
    let mut glyphs = Rd::new(r.bytes(sizes[3])?, "glyphStream");
    let mut composite = Rd::new(r.bytes(sizes[4])?, "compositeStream");
    let bbox_all = Rd::new(r.bytes(sizes[5])?, "bboxStream");
    let mut instr = Rd::new(r.bytes(sizes[6])?, "instructionStream");
    let overlap = if options & 1 != 0 { Some(r.bytes(num_glyphs.div_ceil(8))?) } else { None };
    let bitmap_len = 4 * num_glyphs.div_ceil(32);
    let bbox_bitmap = bbox_all.b.get(..bitmap_len).context(tr!("bboxStream 比位图还短", "bboxStream is shorter than its bitmap"))?;
    let mut bbox = Rd::at(bbox_all.b, bitmap_len, "bboxStream");
    let has_bbox = |i: usize| bbox_bitmap[i >> 3] & (0x80 >> (i & 7)) != 0;

    let mut glyf = Vec::new();
    let mut loca = Vec::with_capacity(num_glyphs + 1);
    for i in 0..num_glyphs {
        loca.push(glyf.len());
        let nc = n_contour.i16()?;
        if nc == 0 {
            ensure!(!has_bbox(i), trf!("空字形 {i} 有包围盒", "Empty glyph {i} has a bounding box"));
            continue;
        }
        if nc == -1 {
            // 组合字形：包围盒必须写明。
            ensure!(has_bbox(i), trf!("组合字形 {i} 没有包围盒", "Composite glyph {i} has no bounding box"));
            let start = composite.at;
            let mut have_instr = false;
            loop {
                let fl = composite.u16()?;
                composite.u16()?; // 组件字形编号 glyphIndex
                let args = if fl & 0x0001 != 0 { 4 } else { 2 };
                let scale = if fl & 0x0008 != 0 {
                    2
                } else if fl & 0x0040 != 0 {
                    4
                } else if fl & 0x0080 != 0 {
                    8
                } else {
                    0
                };
                composite.bytes(args + scale)?;
                have_instr |= fl & 0x0100 != 0;
                if fl & 0x0020 == 0 {
                    break;
                }
            }
            let comp = &composite.b[start..composite.at];
            glyf.extend_from_slice(&(-1i16).to_be_bytes());
            glyf.extend_from_slice(bbox.bytes(8)?);
            glyf.extend_from_slice(comp);
            if have_instr {
                let n = u255(&mut glyphs)?;
                glyf.extend_from_slice(&n.to_be_bytes());
                glyf.extend_from_slice(instr.bytes(usize::from(n))?);
            }
        } else {
            ensure!(nc > 0, trf!("字形 {i} 的轮廓数 {nc} 不合规范", "Glyph {i}: contour count {nc} is not valid"));
            let mut ends = Vec::with_capacity(nc as usize);
            let mut total = 0usize;
            for _ in 0..nc {
                let np = usize::from(u255(&mut n_points)?);
                ensure!(np > 0, trf!("字形 {i} 存在空轮廓（点数为 0）", "Glyph {i}: empty contour (0 points)"));
                total = total.checked_add(np).filter(|&t| t <= 0x1_0000).with_context(|| trf!("字形 {i} 的点数不合规范", "Glyph {i}: invalid point count"))?;
                ends.push(total - 1);
            }
            let mut pts: Vec<(i64, i64, bool)> = Vec::with_capacity(total);
            let (mut x, mut y) = (0i64, 0i64);
            for _ in 0..total {
                let f = flags.u8()?;
                let on = f & 0x80 == 0;
                let f = f & 0x7F;
                let sign = |flag: u8, v: i32| if flag & 1 != 0 { v } else { -v };
                let (dx, dy) = if f < 10 {
                    (0, sign(f, (i32::from(f & 14) << 7) + i32::from(glyphs.u8()?)))
                } else if f < 20 {
                    (sign(f, (i32::from((f - 10) & 14) << 7) + i32::from(glyphs.u8()?)), 0)
                } else if f < 84 {
                    let b0 = i32::from(f - 20);
                    let b1 = i32::from(glyphs.u8()?);
                    (sign(f, 1 + (b0 & 0x30) + (b1 >> 4)), sign(f >> 1, 1 + ((b0 & 0x0C) << 2) + (b1 & 0x0F)))
                } else if f < 120 {
                    let b0 = i32::from(f - 84);
                    let (b1, b2) = (i32::from(glyphs.u8()?), i32::from(glyphs.u8()?));
                    (sign(f, 1 + ((b0 / 12) << 8) + b1), sign(f >> 1, 1 + (((b0 % 12) >> 2) << 8) + b2))
                } else if f < 124 {
                    let (b1, b2, b3) = (i32::from(glyphs.u8()?), i32::from(glyphs.u8()?), i32::from(glyphs.u8()?));
                    (sign(f, (b1 << 4) + (b2 >> 4)), sign(f >> 1, ((b2 & 0x0F) << 8) + b3))
                } else {
                    let (b1, b2, b3, b4) = (i32::from(glyphs.u8()?), i32::from(glyphs.u8()?), i32::from(glyphs.u8()?), i32::from(glyphs.u8()?));
                    (sign(f, (b1 << 8) + b2), sign(f >> 1, (b3 << 8) + b4))
                };
                x += i64::from(dx);
                y += i64::from(dy);
                pts.push((x, y, on));
            }
            let n_instr = u255(&mut glyphs)?;
            let instructions = instr.bytes(usize::from(n_instr))?;
            let bb = if has_bbox(i) {
                bbox.bytes(8)?.to_vec()
            } else {
                let xs = pts.iter().map(|p| p.0);
                let ys = pts.iter().map(|p| p.1);
                let (x0, x1) = (xs.clone().min().unwrap_or(0), xs.max().unwrap_or(0));
                let (y0, y1) = (ys.clone().min().unwrap_or(0), ys.max().unwrap_or(0));
                [x0, y0, x1, y1].iter().flat_map(|v| i16_of(*v).to_be_bytes()).collect()
            };
            let overlap_first = overlap.is_some_and(|o| o[i >> 3] & (0x80 >> (i & 7)) != 0);
            glyf.extend_from_slice(&nc.to_be_bytes());
            glyf.extend_from_slice(&bb);
            for e in &ends {
                glyf.extend_from_slice(&u16::try_from(*e).unwrap_or(u16::MAX).to_be_bytes());
            }
            glyf.extend_from_slice(&n_instr.to_be_bytes());
            glyf.extend_from_slice(instructions);
            simple_points(&mut glyf, &pts, overlap_first)?;
        }
        // 每个字形按 loca 的格式对齐（短格式 2 字节，长格式 4 字节）。
        glyf.resize(glyf.len().next_multiple_of(if index_format == 0 { 2 } else { 4 }), 0);
    }
    loca.push(glyf.len());
    let mut l = Vec::with_capacity(loca.len() * 4);
    for off in loca {
        if index_format == 0 {
            ensure!(off / 2 <= usize::from(u16::MAX), tr!("glyf 太大，短格式的 loca 放不下", "glyf is too large for the short loca format"));
            l.extend_from_slice(&u16::try_from(off / 2).unwrap_or(u16::MAX).to_be_bytes());
        } else {
            l.extend_from_slice(&u32::try_from(off).unwrap_or(u32::MAX).to_be_bytes());
        }
    }
    Ok((glyf, l))
}

fn i16_of(v: i64) -> i16 {
    i16::try_from(v.clamp(i64::from(i16::MIN), i64::from(i16::MAX))).unwrap_or(0)
}

/// 简单字形的标志和坐标（标准 glyf 的写法：短坐标用 1 字节，和前一点相同的不写）。
fn simple_points(out: &mut Vec<u8>, pts: &[(i64, i64, bool)], overlap_first: bool) -> Result<()> {
    let mut fl = Vec::with_capacity(pts.len());
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    let (mut px, mut py) = (0i64, 0i64);
    for (k, &(x, y, on)) in pts.iter().enumerate() {
        let (dx, dy) = (x - px, y - py);
        (px, py) = (x, y);
        let mut f = u8::from(on);
        if k == 0 && overlap_first {
            f |= 0x40;
        }
        if dx == 0 {
            f |= 0x10;
        } else if dx.abs() < 256 {
            f |= 0x02 | if dx > 0 { 0x10 } else { 0 };
            xs.push(u8::try_from(dx.abs()).unwrap_or(0));
        } else {
            ensure!(i16::try_from(dx).is_ok(), tr!("坐标超出 16 位", "A coordinate exceeds 16 bits"));
            xs.extend_from_slice(&i16_of(dx).to_be_bytes());
        }
        if dy == 0 {
            f |= 0x20;
        } else if dy.abs() < 256 {
            f |= 0x04 | if dy > 0 { 0x20 } else { 0 };
            ys.push(u8::try_from(dy.abs()).unwrap_or(0));
        } else {
            ensure!(i16::try_from(dy).is_ok(), tr!("坐标超出 16 位", "A coordinate exceeds 16 bits"));
            ys.extend_from_slice(&i16_of(dy).to_be_bytes());
        }
        fl.push(f);
    }
    out.extend_from_slice(&fl);
    out.extend_from_slice(&xs);
    out.extend_from_slice(&ys);
    Ok(())
}

/// 规范 5.4：变换过的 hmtx。省掉的左侧距取字形的 xMin。
fn hmtx(t: &[u8], glyf: &[u8], loca: &[u8], hhea: &[u8], maxp: &[u8], head: &[u8]) -> Result<Vec<u8>> {
    let num_h = usize::from(Rd::at(hhea, 34, "hhea").u16()?);
    let num_glyphs = usize::from(Rd::at(maxp, 4, "maxp").u16()?);
    ensure!(num_h >= 1 && num_h <= num_glyphs, tr!("hhea 的 numberOfHMetrics 不合规范", "numberOfHMetrics in hhea is not valid"));
    let loc_format = Rd::at(head, 50, "head").i16()?;
    ensure!(matches!(loc_format, 0 | 1), trf!("head 的 indexToLocFormat {loc_format} 不合规范", "indexToLocFormat {loc_format} in head is not valid"));
    let long = loc_format == 1;
    let mut r = Rd::new(t, tr!("变换过的 hmtx 表", "transformed hmtx table"));
    let flags = r.u8()?;
    ensure!(flags & 0xFC == 0, tr!("变换过的 hmtx 的保留标志位不是 0", "Reserved flag bits of the transformed hmtx are not 0"));
    ensure!(flags & 3 != 0, tr!("变换过的 hmtx 至少要省掉一种左侧距", "A transformed hmtx must omit at least one side-bearing array"));
    let adv: Vec<u16> = (0..num_h).map(|_| r.u16()).collect::<Result<_>>()?;
    let x_min = |g: usize| -> Result<i16> {
        let mut l = Rd::new(loca, "loca");
        let (a, b) = if long {
            l.at = 4 * g;
            (l.u32()? as usize, l.u32()? as usize)
        } else {
            l.at = 2 * g;
            (usize::from(l.u16()?) * 2, usize::from(l.u16()?) * 2)
        };
        ensure!(
            a <= b && b <= glyf.len(),
            trf!("loca 第 {g} 项区间 [{a}, {b}) 超出 glyf 长度 {}", "loca entry {g} range [{a}, {b}) exceeds glyf length {}", glyf.len())
        );
        if a == b {
            Ok(0)
        } else {
            ensure!(
                b - a >= 10,
                trf!("字形 {g} 的 glyf 记录只有 {} 字节（至少需要 10 字节头）", "Glyph {g} glyf record has {} bytes (at least 10 expected)", b - a)
            );
            Rd::at(&glyf[a..b], 2, "glyf").i16()
        }
    };
    let lsb: Vec<i16> = if flags & 1 == 0 { (0..num_h).map(|_| r.i16()).collect::<Result<_>>()? } else { (0..num_h).map(x_min).collect::<Result<_>>()? };
    let mono: Vec<i16> =
        if flags & 2 == 0 { (num_h..num_glyphs).map(|_| r.i16()).collect::<Result<_>>()? } else { (num_h..num_glyphs).map(x_min).collect::<Result<_>>()? };
    ensure!(r.at == t.len(), tr!("变换过的 hmtx 后面多出数据", "The transformed hmtx has trailing data"));
    let mut out = Vec::with_capacity(4 * num_h + 2 * mono.len());
    for (a, l) in adv.iter().zip(&lsb) {
        out.extend_from_slice(&a.to_be_bytes());
        out.extend_from_slice(&l.to_be_bytes());
    }
    for l in mono {
        out.extend_from_slice(&l.to_be_bytes());
    }
    Ok(out)
}

/// 测试用：已知表的下标（不在表里的是 63）。
#[cfg(test)]
pub(super) fn tests_known(tag: &[u8; 4]) -> u8 {
    KNOWN.iter().position(|k| *k == tag).and_then(|i| u8::try_from(i).ok()).unwrap_or(63)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base128_and_255uint16() -> Result<()> {
        assert_eq!(base128(&mut Rd::new(&[0x3F], "t"))?, 63);
        assert_eq!(base128(&mut Rd::new(&[0x81, 0x00], "t"))?, 128);
        assert!(base128(&mut Rd::new(&[0x80, 0x01], "t")).is_err());
        assert!(base128(&mut Rd::new(&[0xFF, 0xFF, 0xFF, 0xFF, 0x7F], "t")).is_err());
        assert_eq!(u255(&mut Rd::new(&[252], "t"))?, 252);
        assert_eq!(u255(&mut Rd::new(&[255, 1], "t"))?, 254);
        assert_eq!(u255(&mut Rd::new(&[254, 0], "t"))?, 506);
        assert_eq!(u255(&mut Rd::new(&[253, 0x12, 0x34], "t"))?, 0x1234);
        Ok(())
    }
}
