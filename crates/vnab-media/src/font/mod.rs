//! 字体：OpenType / TrueType（sfnt）、TTC 集合、WOFF、WOFF2。按内容头认，严格读：表目录越界、表读不了、
//! 字段不合规范的报错，不兜底。
//!
//! 解析用 [`ttf_parser`]（0.25）：GPUI 的 SVG 图标（usvg / fontdb）本来就编进了它，不多一个依赖；不分配内存、
//! 没有 unsafe，cmap 的各种格式、fvar、CFF / CFF2、glyf 都能读。它对可选的表很宽松（读不了就当没有），所以
//! 这里另外核对：表目录里有的表它读不了就报错。它不给的字段（name 表的语言标签、OS/2 的 achVendID 和 fsType
//! 原值、head 的日期、各表校验和）直接按规范从表的字节读。WOFF 用 zlib（flate2）、WOFF2 用 Brotli
//! （brotli-decompressor）解成 sfnt，再照同样的办法读。

mod blocks;
pub mod sfnt;
pub mod woff;
pub mod woff2;

use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};

pub use blocks::{BLOCKS, coverage};
use sfnt::{Directory, Rd, tag_text};

/// 单张表解压后允许的最大字节数（128 MiB），防 WOFF / WOFF2 解压炸弹 OOM。
const MAX_TABLE_BYTES: u64 = 128 * 1024 * 1024;
/// 单个字体文件解压后的总大小上限（256 MiB）。
const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
/// 解压缓冲区预分配容量封顶（1 MiB），避免畸形头一次分配过大。
const PREALLOC_CAP: usize = 1 << 20;

/// 字体文件的容器。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    /// 单个 sfnt：sfntVersion 0x00010000 / `true`（TrueType）或 `OTTO`（CFF）。
    Sfnt,
    /// TTC / OTC 集合（`ttcf`）。
    Collection,
    Woff,
    Woff2,
}

/// 按内容头认字体（不看扩展名）：魔数，加上头部本身在文件里放得下、写的长度和文件一致。
#[must_use]
pub fn sniff(b: &[u8]) -> Option<Container> {
    let head = b.get(..4)?;
    let u16_at = |i: usize| b.get(i..i + 2).map(|s| usize::from(u16::from_be_bytes([s[0], s[1]])));
    let u32_at = |i: usize| b.get(i..i + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize);
    match head {
        [0, 1, 0, 0] | b"true" | b"OTTO" => {
            let n = u16_at(4)?;
            (n > 0 && 12 + 16 * n <= b.len()).then_some(Container::Sfnt)
        }
        b"ttcf" => {
            let (major, minor, n) = (u16_at(4)?, u16_at(6)?, u32_at(8)?);
            (matches!(major, 1 | 2) && minor == 0 && n > 0 && 12 + 4 * n <= b.len()).then_some(Container::Collection)
        }
        b"wOFF" => (b.len() >= 44 && u32_at(8)? == b.len()).then_some(Container::Woff),
        b"wOF2" => (b.len() >= 48 && u32_at(8)? == b.len()).then_some(Container::Woff2),
        _ => None,
    }
}

/// 预览时取出 UE .ufont 中按长度存放的字体。尾部的可选记录不属于
/// sfnt，不能交给字体解析器；原始字节仍留给十六进制和原件导出。
#[must_use]
pub fn preview_bytes(name: &str, data: &Arc<Vec<u8>>) -> Option<Arc<Vec<u8>>> {
    if name.rsplit_once('.').is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("ufont")) {
        let (size, rest) = data.split_at_checked(4)?;
        let len = u32::from_le_bytes(size.try_into().ok()?) as usize;
        if len as u64 <= MAX_TOTAL_BYTES
            && let Some((sfnt, tail)) = rest.split_at_checked(len)
            && (tail == [0; 4] || (tail.len() >= 20 && tail.starts_with(&1u32.to_le_bytes())))
            && matches!(sniff(sfnt), Some(Container::Sfnt | Container::Collection))
        {
            return Some(Arc::new(sfnt.to_vec()));
        }
    }
    sniff(data).map(|_| data.clone())
}

/// WOFF / WOFF2 的头。
#[derive(Debug, Clone)]
pub enum Wrapper {
    Woff(woff::Header),
    Woff2(woff2::Header),
}

/// 读好的字体文件。
#[derive(Debug, Clone)]
pub struct FontFile {
    pub container: Container,
    /// 文件本身的大小。
    pub file_size: usize,
    pub wrapper: Option<Wrapper>,
    /// sfnt / TTC 的字节（WOFF、WOFF2 是解出来的）。
    pub data: Arc<Vec<u8>>,
    pub collection: Option<sfnt::Collection>,
    pub faces: Vec<Face>,
    /// 内容的哈希（[`hash`]，界面注册字体时用作名字）。
    pub hash: u64,
}

impl FontFile {
    /// 返回可供直接导出或替换使用的标准 SFNT / TTC 字节（WOFF / WOFF2 自动返回已解压的 SFNT / TTC 数据）。
    pub fn sfnt_bytes(&self) -> Result<Vec<u8>> {
        ensure!(
            matches!(sniff(&self.data), Some(Container::Sfnt | Container::Collection)),
            "{}",
            tr!("字体数据不是有效的 SFNT 或 TTC 格式", "Font data is not a valid SFNT or TTC payload")
        );
        Ok(self.data.as_ref().clone())
    }

    /// 建议导出扩展名（不含前导点：`ttf` / `otf` / `ttc` / `otc`）。
    #[must_use]
    pub fn suggested_ext(&self) -> &'static str {
        if self.collection.is_some() || self.data.starts_with(b"ttcf") {
            if !self.faces.is_empty() && self.faces.iter().all(|f| matches!(f.outline, Outline::Cff | Outline::Cff2)) { "otc" } else { "ttc" }
        } else if self.data.starts_with(b"OTTO") || self.faces.first().is_some_and(|f| matches!(f.outline, Outline::Cff | Outline::Cff2)) {
            "otf"
        } else {
            "ttf"
        }
    }
}

/// name 表的一条。
#[derive(Debug, Clone)]
pub struct NameRecord {
    pub platform: u16,
    pub encoding: u16,
    pub language: u16,
    pub id: u16,
    /// 解码出的文字；编码不认识或解不了时是 None（`raw` 是字节数）。
    pub value: Option<String>,
    pub raw: usize,
    /// 语言的写法（`en-US`、`ja`，或 name 表格式 1 的语言标签）。
    pub lang: String,
}

#[derive(Debug, Clone)]
pub struct Head {
    pub revision: f64,
    pub checksum_adjustment: u32,
    pub flags: u16,
    pub units_per_em: u16,
    /// 秒，从 1904-01-01 起。
    pub created: i64,
    pub modified: i64,
    pub bbox: [i16; 4],
    pub mac_style: u16,
    pub index_to_loc: i16,
}

#[derive(Debug, Clone)]
pub struct Hhea {
    pub ascender: i16,
    pub descender: i16,
    pub line_gap: i16,
    pub advance_max: u16,
    pub metrics: u16,
}

#[derive(Debug, Clone)]
pub struct Os2 {
    pub version: u16,
    pub avg_char_width: i16,
    pub weight: u16,
    pub width: u16,
    pub fs_type: u16,
    pub panose: [u8; 10],
    pub vendor: [u8; 4],
    pub fs_selection: u16,
    pub first_char: u16,
    pub last_char: u16,
    pub typo: (i16, i16, i16),
    pub win: (u16, u16),
    /// OS/2 v1+ 代码页位掩码（`ulCodePageRange1`, `ulCodePageRange2`：声明 CP932/GBK/Big5/Latin 支持）。
    pub code_pages: Option<(u32, u32)>,
    /// OS/2 v2+ 高度字段 `(sxHeight, sCapHeight)`。
    pub heights: Option<(i16, i16)>,
}

#[derive(Debug, Clone)]
pub struct Post {
    pub version: u32,
    pub italic_angle: f64,
    pub underline_position: i16,
    pub underline_thickness: i16,
    pub fixed_pitch: bool,
}

/// 轮廓的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outline {
    TrueType,
    Cff,
    Cff2,
    /// 只有位图 / SVG / 彩色表（CBDT、EBDT、sbix、SVG），写出是哪几张。
    Other,
}

/// cmap 的一个子表。
#[derive(Debug, Clone)]
pub struct Cmap {
    pub platform: u16,
    pub encoding: u16,
    pub format: u16,
    /// 映射的码位数（格式 14 是异体字序列，不算）。
    pub count: usize,
    pub unicode: bool,
}

/// fvar 的一个轴。
#[derive(Debug, Clone)]
pub struct Axis {
    pub tag: String,
    pub min: f32,
    pub default: f32,
    pub max: f32,
    pub name_id: u16,
    pub hidden: bool,
}

/// 一张表：目录项和按内容算的校验和。
#[derive(Debug, Clone)]
pub struct Table {
    pub tag: String,
    pub offset: u32,
    pub length: u32,
    pub checksum: u32,
    pub computed: u32,
}

/// 一个字体（TTC 里的一个）。
#[derive(Debug, Clone)]
pub struct Face {
    pub index: u32,
    pub dir: Directory,
    pub tables: Vec<Table>,
    pub names: Vec<NameRecord>,
    pub head: Head,
    pub hhea: Hhea,
    pub os2: Option<Os2>,
    pub post: Option<Post>,
    pub glyphs: u16,
    pub outline: Outline,
    /// 只有位图 / SVG 时是哪几张表。
    pub other_outlines: Vec<String>,
    pub cmaps: Vec<Cmap>,
    /// 有字形的码位（映射到非 0 字形），从小到大。
    pub chars: Vec<u32>,
    pub axes: Vec<Axis>,
    pub instances: u16,
    /// 整个文件的 checkSumAdjustment 核对（只对单个 sfnt：TTC 里各字体共用表，规范不要求）。
    pub whole_checksum: Option<bool>,
    /// 竖排度量（`vhea` 表存在时的 `(ascender, descender, line_gap)`）。
    pub vhea_metrics: Option<(i16, i16, i16)>,
    /// OpenType 排版特性标签（`GSUB` / `GPOS` FeatureList 去重排序，如 `vert`, `jp90`, `liga`, `kern`）。
    pub opentype_features: Vec<String>,
}

/// 内容的哈希（只在这个进程里用：界面注册字体时当名字）。
#[must_use]
pub fn hash(b: &[u8]) -> u64 {
    use std::hash::Hasher as _;
    let mut h = std::hash::DefaultHasher::new();
    h.write(b);
    h.finish()
}

/// 读字体文件。`b` 是文件的字节；sfnt / TTC 直接用它（不复制）。
pub fn read(b: Arc<Vec<u8>>) -> Result<FontFile> {
    let container = sniff(&b).context(tr!(
        "不是字体：开头不是 OTTO / 0x00010000 / true / ttcf / wOFF / wOF2",
        "Not a font: does not start with OTTO / 0x00010000 / true / ttcf / wOFF / wOF2"
    ))?;
    let file_size = b.len();
    let (wrapper, data) = match container {
        Container::Sfnt | Container::Collection => (None, b),
        Container::Woff => {
            let (h, d) = woff::decode(&b)?;
            (Some(Wrapper::Woff(h)), Arc::new(d))
        }
        Container::Woff2 => {
            let (h, d) = woff2::decode(&b)?;
            (Some(Wrapper::Woff2(h)), Arc::new(d))
        }
    };
    let collection = if data.starts_with(b"ttcf") { Some(sfnt::collection(&data)?) } else { None };
    let offsets = collection.as_ref().map_or_else(|| vec![0], |c| c.offsets.clone());
    let mut faces = Vec::with_capacity(offsets.len());
    for (i, &off) in offsets.iter().enumerate() {
        let i = u32::try_from(i).unwrap_or(u32::MAX);
        let f = face(&data, i, off, collection.is_none())
            .with_context(|| if collection.is_some() { trf!("集合里的第 {} 个字体", "Font {} of the collection", i + 1) } else { String::new() })?;
        faces.push(f);
    }
    let hash = self::hash(&data);
    Ok(FontFile { container, file_size, wrapper, data, collection, faces, hash })
}

/// 表目录里有、ttf-parser 读不了的表算坏。
fn check_tables(face: &ttf_parser::Face, dir: &Directory) -> Result<()> {
    let t = face.tables();
    let checks: [(&[u8; 4], bool); 26] = [
        (b"cmap", t.cmap.is_some()),
        (b"name", t.name.is_some()),
        (b"OS/2", t.os2.is_some()),
        (b"post", t.post.is_some()),
        (b"glyf", t.glyf.is_some()),
        (b"CFF ", t.cff.is_some()),
        (b"CFF2", t.cff2.is_some()),
        (b"hmtx", t.hmtx.is_some()),
        (b"vhea", t.vhea.is_some()),
        (b"vmtx", t.vmtx.is_some()),
        (b"fvar", t.fvar.is_some()),
        (b"avar", t.avar.is_some()),
        (b"gvar", t.gvar.is_some()),
        (b"HVAR", t.hvar.is_some()),
        (b"MVAR", t.mvar.is_some()),
        (b"VVAR", t.vvar.is_some()),
        (b"GDEF", t.gdef.is_some()),
        (b"GPOS", t.gpos.is_some()),
        (b"GSUB", t.gsub.is_some()),
        (b"kern", t.kern.is_some()),
        (b"COLR", t.colr.is_some()),
        (b"SVG ", t.svg.is_some()),
        (b"sbix", t.sbix.is_some()),
        (b"STAT", t.stat.is_some()),
        (b"MATH", t.math.is_some()),
        (b"VORG", t.vorg.is_some()),
    ];
    for (tag, ok) in checks {
        ensure!(dir.find(tag).is_none() || ok, trf!("{} 表无法读取：不合 OpenType 规范", "Cannot read table {}: not valid OpenType", tag_text(*tag)));
    }
    if dir.find(b"glyf").is_some() {
        ensure!(dir.find(b"loca").is_some(), tr!("有 glyf 表却没有 loca 表", "There is a glyf table but no loca table"));
    }
    Ok(())
}

fn face(data: &[u8], index: u32, offset: u32, single: bool) -> Result<Face> {
    let dir = sfnt::directory(data, offset)?;
    let f = ttf_parser::Face::parse(data, index).map_err(|e| anyhow::anyhow!(trf!("无法读取字体：{e}", "Cannot read the font: {e}")))?;
    check_tables(&f, &dir)?;
    let table = |tag: &[u8; 4]| dir.find(tag).map(|r| r.data(data));
    let head = head(table(b"head").context(tr!("没有 head 表", "No head table"))?)?;
    let hhea = hhea(table(b"hhea").context(tr!("没有 hhea 表", "No hhea table"))?)?;
    let os2 = table(b"OS/2").map(os2).transpose()?;
    let post = table(b"post").map(post).transpose()?;
    let names = match table(b"name") {
        Some(n) => names(n)?,
        None => Vec::new(),
    };
    let glyphs = f.number_of_glyphs();
    let t = f.tables();
    let outline = if t.glyf.is_some() {
        Outline::TrueType
    } else if t.cff.is_some() {
        Outline::Cff
    } else if t.cff2.is_some() {
        Outline::Cff2
    } else {
        Outline::Other
    };
    let other_outlines =
        [b"CBDT", b"EBDT", b"sbix", b"SVG ", b"COLR"].iter().filter(|t| dir.find(t).is_some()).map(|t| tag_text(**t).trim_end().to_owned()).collect();
    let (cmaps, chars) = cmap(&f, table(b"cmap"), glyphs)?;
    let axes = f
        .variation_axes()
        .into_iter()
        .map(|a| Axis { tag: tag_text(a.tag.to_bytes()), min: a.min_value, default: a.def_value, max: a.max_value, name_id: a.name_id, hidden: a.hidden })
        .collect();
    let instances = match table(b"fvar") {
        Some(fv) => Rd::at(fv, 12, "fvar").u16()?,
        None => 0,
    };
    let tables = dir
        .records
        .iter()
        .map(|r| Table { tag: tag_text(r.tag), offset: r.offset, length: r.length, checksum: r.checksum, computed: r.computed(data) })
        .collect();
    let whole_checksum = single.then(|| 0xB1B0_AFBAu32.wrapping_sub(sfnt::checksum(data).wrapping_sub(head.checksum_adjustment)) == head.checksum_adjustment);
    let vhea_metrics = table(b"vhea").and_then(|vb| {
        if vb.len() < 10 {
            return None;
        }
        let mut vr = Rd::at(vb, 4, "vhea");
        Some((vr.i16().ok()?, vr.i16().ok()?, vr.i16().ok()?))
    });
    let opentype_features = collect_opentype_features(&f);
    Ok(Face {
        index,
        dir,
        tables,
        names,
        head,
        hhea,
        os2,
        post,
        glyphs,
        outline,
        other_outlines,
        cmaps,
        chars,
        axes,
        instances,
        whole_checksum,
        vhea_metrics,
        opentype_features,
    })
}

fn collect_opentype_features(f: &ttf_parser::Face<'_>) -> Vec<String> {
    let mut tags = std::collections::BTreeSet::new();
    for layout in [f.tables().gsub, f.tables().gpos].into_iter().flatten() {
        for feat in layout.features {
            tags.insert(tag_text(feat.tag.to_bytes()));
        }
    }
    tags.into_iter().collect()
}

fn fixed(v: u32) -> f64 {
    f64::from(v.cast_signed()) / 65536.0
}

fn head(b: &[u8]) -> Result<Head> {
    let mut r = Rd::new(b, "head");
    ensure!(b.len() >= 54, trf!("head 表只有 {} 字节（应为 54）", "The head table has {} bytes (54 expected)", b.len()));
    let (major, minor) = (r.u16()?, r.u16()?);
    ensure!(major == 1 && minor == 0, trf!("未知的 head 表版本 {major}.{minor}", "Unknown head table version {major}.{minor}"));
    let revision = fixed(r.u32()?);
    let checksum_adjustment = r.u32()?;
    let magic = r.u32()?;
    ensure!(magic == 0x5F0F_3CF5, trf!("head 表的 magicNumber 是 0x{magic:08X}，应为 0x5F0F3CF5", "magicNumber of head is 0x{magic:08X}, 0x5F0F3CF5 expected"));
    let flags = r.u16()?;
    let units_per_em = r.u16()?;
    ensure!(
        (16..=16384).contains(&units_per_em),
        trf!("unitsPerEm {units_per_em} 不在 16 到 16384 之间", "unitsPerEm {units_per_em} is not between 16 and 16384")
    );
    let created = r.i64()?;
    let modified = r.i64()?;
    let bbox = [r.i16()?, r.i16()?, r.i16()?, r.i16()?];
    let mac_style = r.u16()?;
    r.u16()?; // 最小建议字号 lowestRecPPEM
    r.i16()?; // 书写方向提示 fontDirectionHint
    let index_to_loc = r.i16()?;
    ensure!(matches!(index_to_loc, 0 | 1), trf!("indexToLocFormat {index_to_loc} 不合规范", "indexToLocFormat {index_to_loc} is not valid"));
    Ok(Head { revision, checksum_adjustment, flags, units_per_em, created, modified, bbox, mac_style, index_to_loc })
}

fn hhea(b: &[u8]) -> Result<Hhea> {
    let mut r = Rd::new(b, "hhea");
    ensure!(b.len() >= 36, trf!("hhea 表只有 {} 字节（应为 36）", "The hhea table has {} bytes (36 expected)", b.len()));
    r.u32()?;
    let (ascender, descender, line_gap) = (r.i16()?, r.i16()?, r.i16()?);
    let advance_max = r.u16()?;
    let metrics = Rd::at(b, 34, "hhea").u16()?;
    Ok(Hhea { ascender, descender, line_gap, advance_max, metrics })
}

fn os2(b: &[u8]) -> Result<Os2> {
    let mut r = Rd::new(b, "OS/2");
    let version = r.u16()?;
    let need = match version {
        0 => 78,
        1 => 86,
        2..=4 => 96,
        5 => 100,
        v => bail!(trf!("未知的 OS/2 表版本 {v}", "Unknown OS/2 table version {v}")),
    };
    ensure!(
        b.len() >= need,
        trf!("OS/2 表版本 {version} 只有 {} 字节（应至少 {need}）", "OS/2 version {version} has {} bytes ({need} expected at least)", b.len())
    );
    let avg_char_width = r.i16()?;
    let weight = r.u16()?;
    let width = r.u16()?;
    let fs_type = r.u16()?;
    let mut panose = [0u8; 10];
    if let Some(p) = b.get(32..42) {
        panose.copy_from_slice(p);
    }
    let vendor = Rd::at(b, 58, "OS/2").tag()?;
    let mut r = Rd::at(b, 62, "OS/2");
    let fs_selection = r.u16()?;
    let first_char = r.u16()?;
    let last_char = r.u16()?;
    let typo = (r.i16()?, r.i16()?, r.i16()?);
    let win = (r.u16()?, r.u16()?);
    let code_pages = if version >= 1 && b.len() >= 86 {
        let mut cr = Rd::at(b, 78, "OS/2");
        Some((cr.u32()?, cr.u32()?))
    } else {
        None
    };
    let heights = if version >= 2 && b.len() >= 90 {
        let mut hr = Rd::at(b, 86, "OS/2");
        Some((hr.i16()?, hr.i16()?))
    } else {
        None
    };
    Ok(Os2 { version, avg_char_width, weight, width, fs_type, panose, vendor, fs_selection, first_char, last_char, typo, win, code_pages, heights })
}

fn post(b: &[u8]) -> Result<Post> {
    let mut r = Rd::new(b, "post");
    ensure!(b.len() >= 32, trf!("post 表只有 {} 字节（应至少 32）", "The post table has {} bytes (32 expected at least)", b.len()));
    let version = r.u32()?;
    ensure!(
        matches!(version, 0x0001_0000 | 0x0002_0000 | 0x0002_5000 | 0x0003_0000),
        trf!("未知的 post 表版本 0x{version:08X}", "Unknown post table version 0x{version:08X}")
    );
    let italic_angle = fixed(r.u32()?);
    let underline_position = r.i16()?;
    let underline_thickness = r.i16()?;
    let fixed_pitch = r.u32()? != 0;
    Ok(Post { version, italic_angle, underline_position, underline_thickness, fixed_pitch })
}

/// 解码 `OS/2` `ulCodePageRange1..2` 中与视觉小说本地化最相关的代码页名称。
#[must_use]
pub fn os2_codepage_names(cp1: u32, cp2: u32) -> Vec<&'static str> {
    const BITS1: [(u32, &str); 14] = [
        (0, "Latin 1 (CP1252)"),
        (1, "Latin 2 (CP1250)"),
        (2, "Cyrillic (CP1251)"),
        (3, "Greek (CP1253)"),
        (4, "Turkish (CP1254)"),
        (7, "Baltic (CP1257)"),
        (8, "Vietnamese (CP1258)"),
        (16, "Thai (CP874)"),
        (17, "JIS/Shift-JIS (CP932)"),
        (18, "Simplified Chinese (GBK/CP936)"),
        (19, "Korean Wansung (CP949)"),
        (20, "Traditional Chinese (Big5/CP950)"),
        (21, "Korean Johab (CP1361)"),
        (31, "Symbol"),
    ];
    let mut out: Vec<&'static str> = BITS1.iter().filter(|&&(bit, _)| (cp1 >> bit) & 1 != 0).map(|&(_, n)| n).collect();
    if cp2 != 0 && out.is_empty() {
        out.push("OEM/DOS");
    }
    out
}

/// 将字体文件的指定字面转换为统一结构化检视报告，补齐原有字体面板未展示的深层表字段。
#[must_use]
pub fn inspect_face(file: &FontFile, face_idx: usize) -> vnab_core::inspect::InspectReport {
    use vnab_core::inspect::{InspectReport, MetaSection};
    let mut rep = InspectReport::default();
    let Some(f) = file.faces.get(face_idx) else { return rep };

    let mut hdr = MetaSection::new("font_header", tr!("字体头与度量（head / hhea / vhea / post）", "Font Headers & Metrics"));
    hdr.push("head.flags", format!("0x{:04X} · macStyle=0x{:04X}", f.head.flags, f.head.mac_style));
    hdr.push("head.bbox", format!("({}, {}) – ({}, {})", f.head.bbox[0], f.head.bbox[1], f.head.bbox[2], f.head.bbox[3]));
    hdr.push("head.indexToLocFormat", if f.head.index_to_loc == 0 { "short (0)" } else { "long (1)" });
    hdr.push("hhea.advanceMax / metrics", format!("{} / {}", f.hhea.advance_max, f.hhea.metrics));
    if let Some((va, vd, vg)) = f.vhea_metrics {
        hdr.push(tr!("竖排度量 (vhea)", "Vertical metrics (vhea)"), format!("asc={va}, desc={vd}, gap={vg}"));
    }
    if let Some(p) = &f.post {
        hdr.push(
            "post",
            format!(
                "v{}.{} · {} · italic={:.2}° · underline pos={} thick={}",
                p.version >> 16,
                p.version & 0xFFFF,
                if p.fixed_pitch { tr!("等宽", "Monospace") } else { tr!("比例", "Proportional") },
                p.italic_angle,
                p.underline_position,
                p.underline_thickness
            ),
        );
    }
    if let Some(c) = &file.collection
        && let Some((tag, len, off)) = c.dsig
    {
        hdr.push("TTC DSIG", format!("{} · len={len} @ 0x{off:X}", sfnt::tag_text(tag.to_be_bytes())));
    }
    rep.push_section(hdr);

    if let Some(o) = &f.os2 {
        let mut osec = MetaSection::new("font_os2", tr!("OS/2 编码页与分类", "OS/2 Codepages & Classification"));
        osec.push("OS/2 版本", format!("v{} · avgWidth={} · range=U+{:04X}..U+{:04X}", o.version, o.avg_char_width, o.first_char, o.last_char));
        osec.push("fsSelection", format!("0x{:04X}", o.fs_selection));
        osec.push("PANOSE", o.panose.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(" "));
        if let Some((xh, ch)) = o.heights {
            osec.push("xHeight / capHeight", format!("{xh} / {ch}"));
        }
        if let Some((cp1, cp2)) = o.code_pages {
            let names = os2_codepage_names(cp1, cp2);
            let s = if names.is_empty() { format!("0x{cp1:08X} / 0x{cp2:08X}") } else { format!("{} (0x{cp1:08X})", names.join(", ")) };
            osec.push(tr!("声明支持代码页", "Declared codepages"), s);
        }
        rep.push_section(osec);
    }

    if !f.opentype_features.is_empty() {
        let mut ot = MetaSection::new("font_ot", tr!("OpenType 排版特性（GSUB / GPOS）", "OpenType Layout Features"));
        ot.push(tr!("特性标签", "Feature tags"), f.opentype_features.join(", "));
        rep.push_section(ot);
    }

    match &file.wrapper {
        Some(Wrapper::Woff(w)) => {
            let mut ws = MetaSection::new("font_wrapper", "WOFF 1.0");
            if let Some(xml) = &w.meta_xml {
                let preview: String = xml.chars().take(400).collect();
                ws.push(tr!("扩展元数据 XML", "Extended Metadata XML"), preview);
            }
            let tbl: Vec<String> = w.tables.iter().map(|(t, c, o)| format!("{} ({c}/{o} B)", sfnt::tag_text(*t))).collect();
            ws.push(tr!("分表压缩尺寸", "Per-table compressed sizes"), tbl.join(", "));
            rep.push_section(ws);
        }
        Some(Wrapper::Woff2(w)) => {
            let mut ws = MetaSection::new("font_wrapper", "WOFF 2.0");
            if let Some(xml) = &w.meta_xml {
                let preview: String = xml.chars().take(400).collect();
                ws.push(tr!("扩展元数据 XML", "Extended Metadata XML"), preview);
            }
            let tbl: Vec<String> =
                w.tables.iter().map(|e| format!("{} (v{}, {} B)", sfnt::tag_text(e.tag), e.transform, e.transform_length.unwrap_or(e.orig_length))).collect();
            ws.push(tr!("分表变换与尺寸", "Per-table transforms & sizes"), tbl.join(", "));
            rep.push_section(ws);
        }
        None => {}
    }
    rep
}

/// name 表：格式 0 / 1（格式 1 带语言标签）。字符串越界报错。
fn names(b: &[u8]) -> Result<Vec<NameRecord>> {
    let mut r = Rd::new(b, "name");
    let format = r.u16()?;
    ensure!(format <= 1, trf!("未知的 name 表格式 {format}", "Unknown name table format {format}"));
    let count = r.u16()?;
    let storage = usize::from(r.u16()?);
    let mut raw = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        raw.push((r.u16()?, r.u16()?, r.u16()?, r.u16()?, usize::from(r.u16()?), usize::from(r.u16()?)));
    }
    let mut tags = Vec::new();
    if format == 1 {
        let n = r.u16()?;
        for _ in 0..n {
            let (len, off) = (usize::from(r.u16()?), usize::from(r.u16()?));
            let s = b.get(storage + off..storage + off + len).context(tr!("name 表的语言标签越界", "A language tag of the name table is out of bounds"))?;
            tags.push(utf16be(s).context(tr!("name 表的语言标签不是 UTF-16BE", "A language tag of the name table is not UTF-16BE"))?);
        }
    }
    let mut out = Vec::with_capacity(raw.len());
    for (platform, encoding, language, id, len, off) in raw {
        let s =
            b.get(storage + off..storage + off + len).with_context(|| trf!("name 表第 {id} 项的字符串越界", "The string of name ID {id} is out of bounds"))?;
        let lang = if format == 1 && language >= 0x8000 {
            tags.get(usize::from(language - 0x8000))
                .cloned()
                .with_context(|| trf!("name 表的语言标签 0x{language:04X} 不存在", "Language tag 0x{language:04X} of the name table does not exist"))?
        } else {
            lang_name(platform, language)
        };
        out.push(NameRecord { platform, encoding, language, id, value: decode_name(platform, encoding, s), raw: s.len(), lang });
    }
    Ok(out)
}

fn utf16be(b: &[u8]) -> Option<String> {
    if !b.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
    String::from_utf16(&units).ok()
}

/// 规范的编码：Unicode 平台、Windows 平台的 Unicode 编码是 UTF-16BE；Mac 平台按脚本；Windows 的旧东亚编码
/// 每个 16 位单元是那种编码的一个字符码。解不了的不猜。
fn decode_name(platform: u16, encoding: u16, b: &[u8]) -> Option<String> {
    use encoding_rs::{BIG5, EUC_KR, GBK, MACINTOSH, SHIFT_JIS};
    let strict = |enc: &'static encoding_rs::Encoding, bytes: &[u8]| {
        let (s, had_errors) = enc.decode_without_bom_handling(bytes);
        (!had_errors).then(|| s.into_owned())
    };
    match (platform, encoding) {
        (0, _) | (3, 0 | 1 | 10) => utf16be(b),
        (1, 0) => strict(MACINTOSH, b),
        (1, 1) => strict(SHIFT_JIS, b),
        (1, 2) => strict(BIG5, b),
        (1, 3) => strict(EUC_KR, b),
        (1, 25) => strict(GBK, b),
        (3, 2..=5) => {
            if !b.len().is_multiple_of(2) {
                return None;
            }
            let bytes: Vec<u8> = b.as_chunks::<2>().0.iter().flat_map(|c| if c[0] == 0 { vec![c[1]] } else { vec![c[0], c[1]] }).collect();
            let enc = match encoding {
                2 => SHIFT_JIS,
                3 => GBK,
                4 => BIG5,
                _ => EUC_KR,
            };
            strict(enc, &bytes)
        }
        _ => None,
    }
}

/// 语言 ID 的写法：Windows 是 LCID，Mac 是语言代码；表里没有的写原值。
fn lang_name(platform: u16, id: u16) -> String {
    let known = match platform {
        3 => match id {
            0x0409 => "en-US",
            0x0809 => "en-GB",
            0x0411 => "ja-JP",
            0x0804 => "zh-CN",
            0x0404 => "zh-TW",
            0x0C04 => "zh-HK",
            0x1004 => "zh-SG",
            0x1404 => "zh-MO",
            0x0412 => "ko-KR",
            0x0407 => "de-DE",
            0x040C => "fr-FR",
            0x0410 => "it-IT",
            0x0C0A => "es-ES",
            0x040A => "es-ES_tradnl",
            0x0416 => "pt-BR",
            0x0816 => "pt-PT",
            0x0419 => "ru-RU",
            0x0415 => "pl-PL",
            0x0405 => "cs-CZ",
            0x040E => "hu-HU",
            0x0413 => "nl-NL",
            0x041D => "sv-SE",
            0x0406 => "da-DK",
            0x0414 => "nb-NO",
            0x040B => "fi-FI",
            0x0408 => "el-GR",
            0x041F => "tr-TR",
            0x0401 => "ar-SA",
            0x040D => "he-IL",
            0x041E => "th-TH",
            0x042A => "vi-VN",
            _ => "",
        },
        1 => match id {
            0 => "en",
            1 => "fr",
            2 => "de",
            3 => "it",
            4 => "nl",
            5 => "sv",
            6 => "es",
            7 => "da",
            8 => "pt",
            9 => "no",
            10 => "he",
            11 => "ja",
            12 => "ar",
            13 => "fi",
            14 => "el",
            17 => "tr",
            19 => "zh-Hant",
            22 => "th",
            23 => "ko",
            25 => "pl",
            26 => "hu",
            32 => "ru",
            33 => "zh-Hans",
            _ => "",
        },
        _ => "",
    };
    match (platform, known) {
        (0, _) => "Unicode".to_owned(),
        (3, "") => format!("LCID 0x{id:04X}"),
        (_, "") => format!("{} {id}", tr!("语言", "language")),
        (_, k) => k.to_owned(),
    }
}

/// cmap：各子表和有字形的码位。映射到超出字形数的字形算坏；格式 8 ttf-parser 不读，报错。
fn cmap(f: &ttf_parser::Face, raw_cmap: Option<&[u8]>, glyphs: u16) -> Result<(Vec<Cmap>, Vec<u32>)> {
    use ttf_parser::cmap::Format;
    let Some(t) = f.tables().cmap else { return Ok((Vec::new(), Vec::new())) };
    let mut subs = Vec::new();
    let mut all: Vec<u32> = Vec::new();
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for (idx, s) in t.subtables.into_iter().enumerate() {
        let format = match s.format {
            Format::ByteEncodingTable(_) => 0,
            Format::HighByteMappingThroughTable(_) => 2,
            Format::SegmentMappingToDeltaValues(_) => 4,
            Format::TrimmedTableMapping(_) => 6,
            Format::MixedCoverage => 8,
            Format::TrimmedArray(_) => 10,
            Format::SegmentedCoverage(_) => 12,
            Format::ManyToOneRangeMappings(_) => 13,
            Format::UnicodeVariationSequences(_) => 14,
        };
        let platform = s.platform_id as u16;
        ensure!(
            format != 8,
            trf!("cmap 子表 ({platform}, {}) 为格式 8，无法解析", "cmap subtable ({platform}, {}) is format 8, which cannot be read", s.encoding_id)
        );
        let unicode = s.is_unicode() && format != 14;
        let count = if matches!(format, 12 | 13) {
            let raw = raw_cmap.context(tr!("缺少 cmap 原始数据", "Missing raw cmap table"))?;
            let sub_off = Rd::at(raw, 4 + 8 * idx + 4, "cmap").u32()? as usize;
            let mut r = Rd::at(raw, sub_off, "cmap");
            let raw_fmt = r.u16()?;
            ensure!(
                raw_fmt == format,
                trf!(
                    "cmap 子表 ({platform}, {}) 格式 {raw_fmt} 与预期 {format} 不一致",
                    "cmap subtable ({platform}, {}) format {raw_fmt} does not match {format}",
                    s.encoding_id
                )
            );
            let _reserved = r.u16()?;
            let _length = r.u32()?;
            let _lang = r.u32()?;
            let num_groups = r.u32()?;
            let mut count = 0usize;
            for _ in 0..num_groups {
                let start = r.u32()?;
                let end = r.u32()?;
                let gid = r.u32()?;
                ensure!(
                    start <= end && end <= 0x10_FFFF,
                    trf!(
                        "cmap 子表 ({platform}, {}) 的分组范围 U+{start:04X}..=U+{end:04X} 不合法",
                        "cmap subtable ({platform}, {}) has an invalid group range U+{start:04X}..=U+{end:04X}",
                        s.encoding_id
                    )
                );
                let span = end - start;
                if format == 12 {
                    let max_gid = u64::from(gid) + u64::from(span);
                    if max_gid >= u64::from(glyphs) {
                        let bad_c = if gid >= u32::from(glyphs) { start } else { start + (u32::from(glyphs) - gid) };
                        let bad_g = u64::from(gid) + u64::from(bad_c - start);
                        bail!(trf!(
                            "cmap 子表 ({platform}, {}) 把 U+{bad_c:04X} 映射到字形 {bad_g}，字形只有 {glyphs} 个",
                            "cmap subtable ({platform}, {}) maps U+{bad_c:04X} to glyph {bad_g}, there are only {glyphs} glyphs",
                            s.encoding_id
                        ));
                    }
                    if gid == 0 {
                        if span == 0 {
                            continue;
                        }
                        count += span as usize;
                        if unicode {
                            ranges.push((start + 1, end));
                        }
                    } else {
                        count += (span + 1) as usize;
                        if unicode {
                            ranges.push((start, end));
                        }
                    }
                } else {
                    ensure!(
                        gid < u32::from(glyphs),
                        trf!(
                            "cmap 子表 ({platform}, {}) 把 U+{start:04X} 映射到字形 {gid}，字形只有 {glyphs} 个",
                            "cmap subtable ({platform}, {}) maps U+{start:04X} to glyph {gid}, there are only {glyphs} glyphs",
                            s.encoding_id
                        )
                    );
                    if gid == 0 {
                        continue;
                    }
                    count += (span + 1) as usize;
                    if unicode {
                        ranges.push((start, end));
                    }
                }
            }
            count
        } else {
            let mut count = 0usize;
            let mut err: Option<anyhow::Error> = None;
            s.codepoints(|c| {
                if err.is_some() {
                    return;
                }
                if let Some(g) = s.glyph_index(c) {
                    if g.0 >= glyphs {
                        err = Some(anyhow::anyhow!(trf!(
                            "cmap 子表 ({platform}, {}) 把 U+{c:04X} 映射到字形 {}，字形只有 {glyphs} 个",
                            "cmap subtable ({platform}, {}) maps U+{c:04X} to glyph {}, there are only {glyphs} glyphs",
                            s.encoding_id,
                            g.0
                        )));
                        return;
                    }
                    if g.0 != 0 {
                        count += 1;
                        if unicode && char::from_u32(c).is_some() {
                            all.push(c);
                        }
                    }
                }
            });
            if let Some(e) = err {
                return Err(e);
            }
            count
        };
        subs.push(Cmap { platform, encoding: s.encoding_id, format, count, unicode });
    }
    if !ranges.is_empty() {
        ranges.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
        for (a, b) in ranges {
            if let Some((_, last_b)) = merged.last_mut().filter(|(_, lb)| a <= lb.saturating_add(1)) {
                *last_b = (*last_b).max(b);
            } else {
                merged.push((a, b));
            }
        }
        for (a, b) in merged {
            for c in a..=b {
                if char::from_u32(c).is_some() {
                    all.push(c);
                }
            }
        }
    }
    all.sort_unstable();
    all.dedup();
    Ok((subs, all))
}

impl Face {
    /// 有没有这个字的字形（cmap 映射到非 0 字形）。
    #[must_use]
    pub fn has(&self, c: char) -> bool {
        self.chars.binary_search(&u32::from(c)).is_ok()
    }

    /// 文字里没有字形的字（去重，按出现次序）；换行、制表这类控制字符不算。
    #[must_use]
    pub fn missing(&self, text: &str) -> Vec<char> {
        let mut out = Vec::new();
        for c in text.chars() {
            if !c.is_control() && !self.has(c) && !out.contains(&c) {
                out.push(c);
            }
        }
        out
    }

    /// name 表里某一项（ID）的各条，按语言去重：(文字, 语言们)。
    #[must_use]
    pub fn name(&self, id: u16) -> Vec<(String, Vec<String>)> {
        let mut out: Vec<(String, Vec<String>)> = Vec::new();
        for n in self.names.iter().filter(|n| n.id == id) {
            let Some(v) = &n.value else { continue };
            match out.iter_mut().find(|(s, _)| s == v) {
                Some((_, langs)) if !langs.contains(&n.lang) => langs.push(n.lang.clone()),
                Some(_) => {}
                None => out.push((v.clone(), vec![n.lang.clone()])),
            }
        }
        out
    }

    /// 显示用的一个名字（优先 Windows 平台的英语，其次第一条能解码的）。
    #[must_use]
    pub fn display_name(&self, id: u16) -> Option<String> {
        let pick = |f: &dyn Fn(&NameRecord) -> bool| self.names.iter().filter(|n| n.id == id && f(n)).find_map(|n| n.value.clone());
        pick(&|n| n.platform == 3 && n.language == 0x0409).or_else(|| pick(&|_| true))
    }

    /// 显示用的独立字体：这个字体自己的表，name 表换成只有家族名 `family` 的（不和系统里同名的字体混，
    /// 也不和集合里的别的字体混），DSIG 去掉（内容改了，签名本来就不再成立）。
    #[must_use]
    pub fn display_font(&self, data: &[u8], family: &str) -> Vec<u8> {
        let name = name_table(family);
        let mut tables: Vec<([u8; 4], &[u8])> =
            self.dir.records.iter().filter(|r| &r.tag != b"name" && &r.tag != b"DSIG").map(|r| (r.tag, r.data(data))).collect();
        tables.push((*b"name", &name));
        sfnt::write(self.dir.version, &tables)
    }
}

/// 只有 ID 1、2、4、6 的 name 表（Windows 平台、Unicode BMP、英语）。
fn name_table(family: &str) -> Vec<u8> {
    let ps: String = family.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let strings = [(1u16, family.to_owned()), (2, "Regular".to_owned()), (4, family.to_owned()), (6, ps)];
    let mut storage = Vec::new();
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&4u16.to_be_bytes());
    out.extend_from_slice(&(6u16 + 12 * 4).to_be_bytes());
    for (id, s) in &strings {
        let bytes: Vec<u8> = s.encode_utf16().flat_map(u16::to_be_bytes).collect();
        for v in [3u16, 1, 0x0409, *id, u16::try_from(bytes.len()).unwrap_or(0), u16::try_from(storage.len()).unwrap_or(0)] {
            out.extend_from_slice(&v.to_be_bytes());
        }
        storage.extend_from_slice(&bytes);
    }
    out.extend_from_slice(&storage);
    out
}

/// head 的日期（1904-01-01 起的秒）写成 `YYYY-MM-DD HH:MM:SS`（UTC）。
#[must_use]
pub fn date(secs: i64) -> String {
    let days = secs.div_euclid(86_400) - 24_107; // 1904-01-01 → 1970-01-01
    let rem = secs.rem_euclid(86_400);
    // Howard Hinnant 的 civil_from_days。
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", rem / 3600, rem / 60 % 60, rem % 60)
}

/// name ID 的规范名。
#[must_use]
pub fn name_id_label(id: u16) -> String {
    let s = match id {
        0 => tr!("版权", "Copyright"),
        1 => tr!("家族名", "Family"),
        2 => tr!("子家族", "Subfamily"),
        3 => tr!("唯一标识", "Unique ID"),
        4 => tr!("全名", "Full name"),
        5 => tr!("版本", "Version"),
        6 => tr!("PostScript 名", "PostScript name"),
        7 => tr!("商标", "Trademark"),
        8 => tr!("厂商名", "Manufacturer"),
        9 => tr!("设计者", "Designer"),
        10 => tr!("描述", "Description"),
        11 => tr!("厂商 URL", "Vendor URL"),
        12 => tr!("设计者 URL", "Designer URL"),
        13 => tr!("许可说明", "License"),
        14 => tr!("许可 URL", "License URL"),
        16 => tr!("印刷家族名", "Typographic family"),
        17 => tr!("印刷子家族", "Typographic subfamily"),
        18 => tr!("Mac 兼容全名", "Compatible full name"),
        19 => tr!("示例文本", "Sample text"),
        20 => tr!("PostScript CID 名", "PostScript CID name"),
        21 => tr!("WWS 家族名", "WWS family"),
        22 => tr!("WWS 子家族", "WWS subfamily"),
        23 => tr!("浅色背景调色板", "Light background palette"),
        24 => tr!("深色背景调色板", "Dark background palette"),
        25 => tr!("可变字体 PostScript 名前缀", "Variations PostScript name prefix"),
        n if n >= 256 => return trf!("字体自定义 {n}", "Font-specific {n}"),
        n => return trf!("保留 {n}", "Reserved {n}"),
    };
    s.to_owned()
}

/// 平台 ID 的名字。
#[must_use]
pub fn platform_name(p: u16) -> String {
    match p {
        0 => "Unicode".to_owned(),
        1 => "Macintosh".to_owned(),
        2 => "ISO".to_owned(),
        3 => "Windows".to_owned(),
        4 => tr!("自定义", "Custom").to_owned(),
        n => n.to_string(),
    }
}

/// usWeightClass 的规范名。
#[must_use]
pub fn weight_name(w: u16) -> &'static str {
    match w {
        100 => "Thin",
        200 => "ExtraLight",
        300 => "Light",
        400 => "Regular",
        500 => "Medium",
        600 => "SemiBold",
        700 => "Bold",
        800 => "ExtraBold",
        900 => "Black",
        _ => "",
    }
}

/// usWidthClass 的规范名和宽度比例。
#[must_use]
pub fn width_name(w: u16) -> Option<(&'static str, &'static str)> {
    Some(match w {
        1 => ("UltraCondensed", "50%"),
        2 => ("ExtraCondensed", "62.5%"),
        3 => ("Condensed", "75%"),
        4 => ("SemiCondensed", "87.5%"),
        5 => ("Medium", "100%"),
        6 => ("SemiExpanded", "112.5%"),
        7 => ("Expanded", "125%"),
        8 => ("ExtraExpanded", "150%"),
        9 => ("UltraExpanded", "200%"),
        _ => return None,
    })
}

/// fsType（嵌入许可）的说法：用途限制（位 0–3 里最多一个）+ 位 8、9。
#[must_use]
pub fn fs_type_text(v: u16) -> String {
    let mut parts = vec![
        match v & 0x000F {
            0 => tr!("可安装嵌入", "Installable embedding"),
            0x0002 => tr!("受限许可嵌入", "Restricted license embedding"),
            0x0004 => tr!("预览与打印嵌入", "Preview & print embedding"),
            0x0008 => tr!("可编辑嵌入", "Editable embedding"),
            _ => tr!("用途位不合规范（只能设一个）", "Usage bits are not valid (only one may be set)"),
        }
        .to_owned(),
    ];
    if v & 0x0100 != 0 {
        parts.push(tr!("不允许子集化", "No subsetting").to_owned());
    }
    if v & 0x0200 != 0 {
        parts.push(tr!("只允许位图嵌入", "Bitmap embedding only").to_owned());
    }
    format!("0x{v:04X} — {}", parts.join(tr!("，", ", ")))
}

#[cfg(test)]
mod tests;
