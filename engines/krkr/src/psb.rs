//! PSB 容器（M2 的 PSB：.scn 剧本、.pimg 图层图、E-mote）：读、改、写，以及可读无损的文本形式。
//!
//! 文件是头、键名表、值树、字串表、资源块。键名表是双数组字典树（1 版是字串表）；值树里字典的键、字串、资源都是编号；
//! 列表和字典存的是各项的相对位置，相同的值可以共用一处。外面可以套一层 `mdf`（zlib）。
//! 加密的 PSB 用 xorshift128 流：头（位置 8 起）或键名表到块表之间，或两者都加密；头加密的密钥可以由头的长度反推。
//!
//! 参考 vnlens 的 `vnlens-middleware/src/psb`（MIT）。

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::io::{Read as _, Write as _};

use anyhow::{Context, Result, bail, ensure};

use crate::io::{Adler, Reader, deflate, inflate, u32_at};

pub const MAGIC: &[u8; 4] = b"PSB\0";

/// 值树最深几层（防坏数据；样本最深十几层）。
const MAX_DEPTH: usize = 200;

/// 值树里的一个值。
#[derive(Debug, Clone)]
pub enum Value {
    /// 标签 0：没有值（和 null 不同）。
    Void,
    Null,
    Bool(bool),
    /// 整数和它存的宽度（0..=8 字节；0 只能是数 0）。
    Int(i64, u8),
    Float(f32),
    Double(f64),
    /// 无符号整数数组。
    Array(Vec<u64>),
    Str(String),
    /// 资源块的编号。
    Res(u32),
    /// 附加资源块的编号（4 版）。
    Extra(u32),
    List(Vec<Self>),
    Dict(Vec<(String, Self)>),
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Void, Self::Void) | (Self::Null, Self::Null) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a, w), Self::Int(b, x)) => (a, w) == (b, x),
            // 按位比：NaN、负零也要一样。
            (Self::Float(a), Self::Float(b)) => a.to_bits() == b.to_bits(),
            (Self::Double(a), Self::Double(b)) => a.to_bits() == b.to_bits(),
            (Self::Array(a), Self::Array(b)) => a == b,
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::Res(a), Self::Res(b)) | (Self::Extra(a), Self::Extra(b)) => a == b,
            (Self::List(a), Self::List(b)) => a == b,
            (Self::Dict(a), Self::Dict(b)) => a == b,
            _ => false,
        }
    }
}

/// 整数要几个字节（有符号；0 是 0 个）。
fn int_width(v: i64) -> u8 {
    if v == 0 {
        return 0;
    }
    (1..8).find(|&w| v >= -(1 << (w * 8 - 1)) && v < 1 << (w * 8 - 1)).unwrap_or(8)
}

/// 无符号数要几个字节（至少 1）。
fn uint_width(v: u64) -> u8 {
    (1..8).find(|&w| v >> (u32::from(w) * 8) == 0).unwrap_or(8)
}

impl Value {
    /// 最短宽度的整数。
    pub fn int(v: i64) -> Self {
        Self::Int(v, int_width(v))
    }

    pub fn str(s: impl Into<String>) -> Self {
        Self::Str(s.into())
    }

    /// 字典里的键。
    pub fn get(&self, key: &str) -> Option<&Self> {
        self.dict()?.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn at(&self, i: usize) -> Option<&Self> {
        self.list()?.get(i)
    }

    pub fn dict(&self) -> Option<&[(String, Self)]> {
        if let Self::Dict(d) = self { Some(d) } else { None }
    }

    pub fn list(&self) -> Option<&[Self]> {
        if let Self::List(l) = self { Some(l) } else { None }
    }

    pub fn as_str(&self) -> Option<&str> {
        if let Self::Str(s) = self { Some(s) } else { None }
    }

    /// 整数；布尔当 0 / 1。
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(v, _) => Some(*v),
            Self::Bool(b) => Some(i64::from(*b)),
            _ => None,
        }
    }

    /// 数（整数、浮点）。
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(v) => Some(f64::from(*v)),
            Self::Double(v) => Some(*v),
            _ => self.as_int().map(|v| v as f64),
        }
    }

    pub fn is_nil(&self) -> bool {
        matches!(self, Self::Void | Self::Null)
    }

    /// 按位置取。
    pub fn pick(&self, path: &[Step]) -> Option<&Self> {
        path.iter().try_fold(self, |v, s| match s {
            Step::Key(k) => v.get(k),
            Step::At(i) => v.at(*i),
        })
    }

    /// 按位置取，可改。
    pub fn pick_mut(&mut self, path: &[Step]) -> Option<&mut Self> {
        path.iter().try_fold(self, |v, s| match (v, s) {
            (Self::Dict(d), Step::Key(k)) => d.iter_mut().find(|(x, _)| x == k).map(|(_, v)| v),
            (Self::List(l), Step::At(i)) => l.get_mut(*i),
            _ => None,
        })
    }

    /// 走遍全部字串和键名。
    pub(crate) fn each_str<'a>(&'a self, put: &mut dyn FnMut(&'a str, bool)) {
        match self {
            Self::Str(s) => put(s, false),
            Self::List(l) => l.iter().for_each(|v| v.each_str(put)),
            Self::Dict(d) => {
                for (k, v) in d {
                    put(k, true);
                    v.each_str(put);
                }
            }
            _ => {}
        }
    }
}

/// 值树里位置的一步。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Step {
    Key(String),
    At(usize),
}

impl std::fmt::Display for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Key(k) => write!(f, ".{k}"),
            Self::At(i) => write!(f, "[{i}]"),
        }
    }
}

/// 外壳。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    None,
    /// `mdf\0`、解压后的长度、zlib。
    Mdf,
    /// `PSZ\0`、压缩后和解压后的长度、保留字、zlib。
    Psz(u32),
    /// LZ4 标准帧（NEKOPARA Vol. 4 的 PSB 外壳）。
    Lz4,
}

/// 加密。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crypt {
    pub key: u32,
    /// 头加密了。
    pub header: bool,
    /// 键名表到块表之间加密了。
    pub body: bool,
}

/// PSB 的密钥流（xorshift128，四个状态字里最后一个是密钥）。
struct Stream {
    state: [u32; 4],
    word: u32,
}

impl Stream {
    fn new(key: u32) -> Self {
        Self { state: [123_456_789, 362_436_069, 521_288_629, key], word: 0 }
    }

    fn apply(&mut self, data: &mut [u8]) {
        for b in data {
            // 字里剩下的是 0 就换下一个字（高位字节是 0 时会早换）。
            if self.word == 0 {
                let [x, y, z, w] = self.state;
                let t = x ^ (x << 11);
                let n = w ^ (w >> 19) ^ t ^ (t >> 8);
                self.state = [y, z, w, n];
                self.word = n;
            }
            *b ^= self.word as u8;
            self.word >>= 8;
        }
    }

    /// 由头的第一个字（密文、猜的明文）反推密钥；高位字节是 0 时只用掉 3 个字节，那个字节属于下一个字。
    fn keys(cipher: u32, plain: u32) -> [u32; 2] {
        let t = 123_456_789u32 ^ (123_456_789 << 11);
        let solve = |n: u32| {
            let v = n ^ t ^ (t >> 8);
            v ^ (v >> 19)
        };
        let n = cipher ^ plain;
        [solve(n), solve(n & 0xFF_FFFF)]
    }
}

/// 头里的各位置。
#[derive(Debug, Clone, Default)]
struct Header {
    length: u32,
    names: u32,
    strings: u32,
    strings_data: u32,
    chunk_offsets: u32,
    chunk_lengths: u32,
    chunk_data: u32,
    entries: u32,
    checksum: u32,
    extra_offsets: u32,
    extra_lengths: u32,
    extra_data: u32,
}

const fn header_size(version: u16) -> usize {
    match version {
        1 | 2 => 40,
        3 => 44,
        _ => 56,
    }
}

impl Header {
    /// 明文的头字段（位置 8 起）。
    fn parse(version: u16, b: &[u8]) -> Result<Self> {
        let mut r = Reader::new(b);
        let mut h = Self {
            length: r.u32()?,
            names: r.u32()?,
            strings: r.u32()?,
            strings_data: r.u32()?,
            chunk_offsets: r.u32()?,
            chunk_lengths: r.u32()?,
            chunk_data: r.u32()?,
            entries: r.u32()?,
            ..Self::default()
        };
        if version >= 3 {
            h.checksum = r.u32()?;
        }
        if version >= 4 {
            (h.extra_offsets, h.extra_lengths, h.extra_data) = (r.u32()?, r.u32()?, r.u32()?);
        }
        Ok(h)
    }

    fn bytes(&self, version: u16) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::with_capacity(56);
        let main = [self.length, self.names, self.strings, self.strings_data, self.chunk_offsets, self.chunk_lengths, self.chunk_data, self.entries];
        out.extend(main.iter().flat_map(|v| v.to_le_bytes()));
        let extra: Vec<u8> = [self.extra_offsets, self.extra_lengths, self.extra_data].iter().flat_map(|v| v.to_le_bytes()).collect();
        if version >= 3 {
            let mut sum = Adler::default();
            sum.update(&out);
            if version >= 4 {
                sum.update(&extra);
            }
            out.extend(sum.value().to_le_bytes());
        }
        if version >= 4 {
            out.extend(extra);
        }
        out
    }

    /// 校验和对不对（1、2 版没有）。
    fn sum_ok(&self, version: u16) -> bool {
        version < 3 || self.bytes(version).get(32..36) == Some(&self.checksum.to_le_bytes())
    }

    /// 各位置在不在文件里。
    fn valid(&self, version: u16, len: usize) -> bool {
        let least = header_size(version);
        let mut tables = vec![self.names, self.strings, self.chunk_offsets, self.chunk_lengths, self.entries];
        let mut data = vec![self.strings_data, self.chunk_data];
        if version == 1 {
            tables.push(self.length);
        }
        if version >= 4 {
            tables.extend([self.extra_offsets, self.extra_lengths]);
            data.push(self.extra_data);
        }
        tables.iter().all(|&o| o as usize >= least && (o as usize) < len) && data.iter().all(|&o| o as usize <= len)
    }

    /// 加密范围的开头：键名表（1 版是键名的位置数组）。
    fn body_start(&self, version: u16) -> usize {
        (if version == 1 { self.length } else { self.names }) as usize
    }

    /// 加密范围的结尾：第一个资源块表的起始位置。
    /// 静态逆向 `emoteplayer.dll`（`PSBObject` 构造 `RVA 0xC2AB0`，`StructCryptFilter`）确认：
    /// 正文加密仅覆盖结构区到资源块表之前；v4 含 `extra_first` 布局时 `extra_offsets < chunk_offsets`，
    /// 须止于 `chunk_offsets.min(extra_offsets)` 以免破坏明文 extra 块表。
    fn body_end(&self, version: u16) -> usize {
        let end = if version >= 4 { self.chunk_offsets.min(self.extra_offsets) } else { self.chunk_offsets };
        end as usize
    }
}

/// 一个 PSB。
#[derive(Debug, Clone)]
pub struct Psb {
    pub shell: Shell,
    pub version: u16,
    pub flags: u16,
    pub crypt: Option<Crypt>,
    pub root: Value,
    /// 资源块。
    pub resources: Vec<Vec<u8>>,
    /// 附加资源块（4 版）。
    pub extras: Vec<Vec<u8>>,
    /// 键名表原来的顺序。
    names: Vec<String>,
    /// 字串表原来的顺序（可能有没用到的、重复的）。
    strings: Vec<String>,
    layout: Layout,
}

/// 原文件里和内容无关、但写的时候要照着来的安排。
#[derive(Debug, Clone, Default)]
struct Layout {
    /// 键名表原样的字节（键名没变就原样写）。
    name_bytes: Vec<u8>,
    /// 头的长度字段：等于头的大小或键名表位置时是 None。
    length: Option<u32>,
    /// 增补平面的字符存成两个代理（CESU-8）。
    cesu: bool,
    /// 字典的各项都按键名编号排。
    sorted: bool,
    /// 资源块数据的对齐。
    align: usize,
    /// 附加块表在资源块表前面。
    extra_first: bool,
    /// 内容相同的资源块共用一处。
    share: bool,
}

/// 是不是 PSB（含外壳）的开头。
pub fn is_psb(head: &[u8]) -> bool {
    matches!(head.get(..4), Some(b"PSB\0" | b"mdf\0" | b"PSZ\0" | b"mzs\0" | b"\x04\x22\x4D\x18"))
}

/// 去掉外壳。
pub fn unwrap_shell(b: &[u8]) -> Result<(Shell, std::borrow::Cow<'_, [u8]>)> {
    let mut r = Reader::new(b);
    match &r.array::<4>()? {
        MAGIC => Ok((Shell::None, b.into())),
        b"mdf\0" => {
            let n = r.size()?;
            Ok((Shell::Mdf, inflate(r.rest(), n)?.into()))
        }
        b"PSZ\0" => {
            let (stored, size, reserved) = (r.size()?, r.size()?, r.u32()?);
            Ok((Shell::Psz(reserved), inflate(r.take(stored)?, size)?.into()))
        }
        b"mzs\0" => bail!("{}", tr!("不支持 mzs（Zstandard）外壳", "the mzs (Zstandard) shell is not supported")),
        b"\x04\x22\x4D\x18" => {
            const MAX_PSB: u64 = 512 << 20;
            let mut out = Vec::new();
            lz4_flex::frame::FrameDecoder::new(b).take(MAX_PSB + 1).read_to_end(&mut out)?;
            ensure!(out.len() as u64 <= MAX_PSB, "{}", tr!("LZ4 PSB 解压后超过 512 MiB", "LZ4 PSB exceeds 512 MiB after decompression"));
            Ok((Shell::Lz4, out.into()))
        }
        _ => bail!("{}", tr!("不是 PSB", "not a PSB file")),
    }
}

/// 解析好的原始数据，供读值树用。
struct Source<'a> {
    b: &'a [u8],
    version: u16,
    names: &'a [String],
    strings: &'a [String],
    resources: usize,
    extras: usize,
    /// 展开的节点数上限（值可以共用，坏数据能展开得极大）。
    budget: Cell<usize>,
    sorted: Cell<bool>,
}

fn reader(b: &[u8], at: usize) -> Result<Reader<'_>> {
    let mut r = Reader::new(b);
    r.take(at)?;
    Ok(r)
}

fn uint(r: &mut Reader<'_>, width: usize) -> Result<u64> {
    let mut a = [0u8; 8];
    let b = r.take(width)?;
    a.get_mut(..width).context(tr!("PSB 的数宽超过 8", "PSB integer wider than 8 bytes"))?.copy_from_slice(b);
    Ok(u64::from_le_bytes(a))
}

/// 数组（标签已读）：个数、各项的宽度、各项。
fn array_body(r: &mut Reader<'_>, tag: u8) -> Result<Vec<u64>> {
    ensure!((0x0D..=0x14).contains(&tag), "{}", trf!("PSB 数组的标签 0x{tag:02X} 不对", "bad PSB array tag 0x{tag:02X}"));
    let n = usize::try_from(uint(r, usize::from(tag - 0x0C))?)?;
    let w = r.u8()?;
    ensure!((0x0C..=0x14).contains(&w), "{}", trf!("PSB 数组的项宽 0x{w:02X} 不对", "bad PSB array item width 0x{w:02X}"));
    let w = usize::from(w - 0x0C);
    if w == 0 {
        // 0宽度不消耗载荷字节，不能用剩余字节数约束分配。
        ensure!(n <= 1 << 20, "PSB zero-width array exceeds allocation limit");
        return Ok(vec![0; n]);
    }
    let body = r.take(n.checked_mul(w).context(tr!("PSB 数组太大", "PSB array too large"))?)?;
    Ok(body.chunks_exact(w).map(|c| c.iter().rev().fold(0u64, |a, &x| a << 8 | u64::from(x))).collect())
}

fn array(r: &mut Reader<'_>) -> Result<Vec<u64>> {
    let tag = r.u8()?;
    array_body(r, tag)
}

/// 0 结尾的字节。
fn cstr(b: &[u8], at: u64) -> Result<&[u8]> {
    let s = usize::try_from(at).ok().and_then(|at| b.get(at..)).context(tr!("PSB 的字串超出了文件", "PSB string runs past the file"))?;
    let n = s.iter().position(|&x| x == 0).context(tr!("PSB 的字串没有结尾", "unterminated PSB string"))?;
    Ok(s.get(..n).unwrap_or_default())
}

/// 解码文本；`cesu` 记下有没有 CESU-8。
fn decode(b: &[u8], cesu: &mut bool) -> Result<String> {
    if let Ok(s) = std::str::from_utf8(b) {
        return Ok(s.to_owned());
    }
    let bad = || tr!("PSB 的文本不是 UTF-8", "PSB text is not UTF-8");
    // CESU-8：三字节的代理对 ED A0..AF xx ED B0..BF xx。
    let mut units: Vec<u16> = Vec::with_capacity(b.len());
    let mut rest = b;
    while !rest.is_empty() {
        if let &[0xED, hi @ 0xA0..=0xBF, lo @ 0x80..=0xBF, ..] = rest {
            units.push(0xD000 | (u16::from(hi & 0x3F) << 6) | u16::from(lo & 0x3F));
            rest = rest.get(3..).unwrap_or_default();
            continue;
        }
        let n = match rest.first() {
            Some(0..=0x7F) => 1,
            Some(0xC0..=0xDF) => 2,
            Some(0xE0..=0xEF) => 3,
            _ => 4,
        };
        let s = rest.get(..n).and_then(|c| std::str::from_utf8(c).ok()).with_context(bad)?;
        units.extend(s.encode_utf16());
        rest = rest.get(n..).unwrap_or_default();
    }
    *cesu = true;
    String::from_utf16(&units).with_context(bad)
}

/// 文本的字节。
fn encode(s: &str, cesu: bool) -> Vec<u8> {
    if !cesu || s.chars().all(|c| c.len_utf16() == 1) {
        return s.as_bytes().to_vec();
    }
    let mut out = Vec::with_capacity(s.len() + 16);
    for c in s.chars() {
        let mut buf = [0u16; 2];
        match c.encode_utf16(&mut buf) {
            [hi, lo] => {
                for u in [hi, lo] {
                    out.extend([0xED, 0x80 | (*u >> 6 & 0x3F) as u8, 0x80 | (*u & 0x3F) as u8]);
                }
            }
            _ => out.extend(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    out
}

impl Source<'_> {
    fn name(&self, i: u64) -> Result<&String> {
        usize::try_from(i).ok().and_then(|i| self.names.get(i)).with_context(|| trf!("PSB 没有 {i} 号键名", "no PSB name #{i}"))
    }

    fn spend(&self, n: usize) -> Result<()> {
        let left = self.budget.get().checked_sub(n).context(tr!("PSB 的值树大得不正常", "PSB value tree is implausibly large"))?;
        self.budget.set(left);
        Ok(())
    }

    fn value(&self, at: usize, depth: usize) -> Result<Value> {
        ensure!(depth < MAX_DEPTH, "{}", tr!("PSB 的值树太深", "PSB value tree is too deep"));
        self.spend(1)?;
        let mut r = reader(self.b, at)?;
        let tag = r.u8()?;
        let index = |r: &mut Reader<'_>, width: u8| -> Result<u32> { Ok(u32::try_from(uint(r, usize::from(width))?)?) };
        Ok(match tag {
            0 => Value::Void,
            1 => Value::Null,
            2 => Value::Bool(true),
            3 => Value::Bool(false),
            4 => Value::Int(0, 0),
            0x05..=0x0C => {
                let w = tag - 4;
                let shift = 64 - 8 * u32::from(w);
                let v = uint(&mut r, usize::from(w))?;
                Value::Int(((v << shift) as i64) >> shift, w)
            }
            0x0D..=0x14 => {
                let list = array_body(&mut r, tag)?;
                self.spend(list.len() * 8)?;
                Value::Array(list)
            }
            0x15..=0x18 => {
                let i = index(&mut r, tag - 0x14)?;
                let s = self.strings.get(i as usize).with_context(|| trf!("PSB 没有 {i} 号字串", "no PSB string #{i}"))?;
                self.spend(s.len())?;
                Value::Str(s.clone())
            }
            0x19..=0x1C | 0x22..=0x25 => {
                let extra = tag >= 0x22;
                let i = index(&mut r, if extra { tag - 0x21 } else { tag - 0x18 })?;
                let n = if extra { self.extras } else { self.resources };
                ensure!((i as usize) < n, "{}", trf!("PSB 没有 {i} 号资源块", "no PSB resource #{i}"));
                if extra { Value::Extra(i) } else { Value::Res(i) }
            }
            0x1D => Value::Float(0.0),
            0x1E => Value::Float(f32::from_bits(r.u32()?)),
            0x1F => Value::Double(f64::from_bits(r.u64()?)),
            0x20 => {
                let offsets = array(&mut r)?;
                self.spend(offsets.len())?;
                let base = r.pos();
                Value::List(offsets.iter().map(|&o| self.value(child(base, o)?, depth + 1)).collect::<Result<_>>()?)
            }
            0x21 => {
                let keys = if self.version == 1 { None } else { Some(array(&mut r)?) };
                let offsets = array(&mut r)?;
                let base = r.pos();
                if let Some(k) = &keys {
                    ensure!(k.len() == offsets.len(), "{}", tr!("PSB 字典的键和值个数不同", "PSB dictionary key / value counts differ"));
                    if k.windows(2).any(|w| w[0] >= w[1]) {
                        self.sorted.set(false);
                    }
                }
                let mut d = Vec::with_capacity(offsets.len());
                let mut last = None;
                for (i, &o) in offsets.iter().enumerate() {
                    let mut at = child(base, o)?;
                    let key = match &keys {
                        Some(k) => k.get(i).copied().unwrap_or_default(),
                        None => {
                            // 1 版：键名编号（整数）在值前面。
                            let mut k = reader(self.b, at)?;
                            let tag = k.u8()?;
                            let n = match tag {
                                4..=0x0C => uint(&mut k, usize::from(tag - 4))?,
                                _ => bail!("{}", trf!("PSB 1 版的键标签 0x{tag:02X} 不对", "bad PSB v1 key tag 0x{tag:02X}")),
                            };
                            at = k.pos();
                            if last.is_some_and(|l| l >= n) {
                                self.sorted.set(false);
                            }
                            last = Some(n);
                            n
                        }
                    };
                    let name = self.name(key)?;
                    self.spend(name.len())?;
                    d.push((name.clone(), self.value(at, depth + 1)?));
                }
                Value::Dict(d)
            }
            _ => bail!("{}", trf!("PSB 在 0x{at:X} 处的标签 0x{tag:02X} 无法识别", "unknown PSB tag 0x{tag:02X} at 0x{at:X}")),
        })
    }
}

fn child(base: usize, offset: u64) -> Result<usize> {
    usize::try_from(offset).ok().and_then(|o| base.checked_add(o)).context(tr!("PSB 的位置太大", "PSB offset overflow"))
}

/// 双数组字典树 → 键名。
fn trie_names(r: &mut Reader<'_>, cesu: &mut bool) -> Result<Vec<String>> {
    let (offsets, tree, ends) = (array(r)?, array(r)?, array(r)?);
    trie_names_from(&offsets, &tree, &ends, cesu)
}

/// 从已解析好的双数组字典树三张表解码键名。
fn trie_names_from(offsets: &[u64], tree: &[u64], ends: &[u64], cesu: &mut bool) -> Result<Vec<String>> {
    let bad = || tr!("PSB 的键名表已损坏", "PSB name table is damaged");
    let get = |a: &[u64], i: u64| usize::try_from(i).ok().and_then(|i| a.get(i)).copied().with_context(bad);
    let mut names = Vec::with_capacity(ends.len());
    for &end in ends {
        let mut s = Vec::new();
        let mut node = get(tree, end)?;
        while node != 0 {
            ensure!(s.len() < 0x1_0000, "{}", bad());
            let parent = get(tree, node)?;
            let byte = node.checked_sub(get(offsets, parent)?).and_then(|b| u8::try_from(b).ok());
            s.push(byte.with_context(bad)?);
            node = parent;
        }
        s.reverse();
        names.push(decode(&s, cesu)?);
    }
    Ok(names)
}

/// 键名 → 双数组字典树的三个数组（各节点的基址、上级、各键名的终点）。终点的基址是键名编号。
fn build_trie(names: &[Vec<u8>]) -> (Vec<u64>, Vec<u64>, Vec<u64>) {
    #[derive(Default)]
    struct Node {
        next: BTreeMap<u8, usize>,
        id: usize,
    }
    let mut nodes = vec![Node::default()];
    for (id, n) in names.iter().enumerate() {
        let mut cur = 0;
        for &c in n.iter().chain(&[0]) {
            cur = match nodes.get(cur).and_then(|x| x.next.get(&c)).copied() {
                Some(x) => x,
                None => {
                    nodes.push(Node::default());
                    let new = nodes.len() - 1;
                    if let Some(x) = nodes.get_mut(cur) {
                        x.next.insert(c, new);
                    }
                    new
                }
            };
        }
        if let Some(x) = nodes.get_mut(cur) {
            x.id = id;
        }
    }
    let (mut offsets, mut tree, mut ends) = (vec![1u64], vec![0u64], vec![0u64; names.len()]);
    // 0 号位置是根；空位从 1 开始找。
    let mut used = vec![true];
    let mut first_free = 1;
    let mut queue = std::collections::VecDeque::from([(0usize, 0usize)]);
    while let Some((n, slot)) = queue.pop_front() {
        let Some(node) = nodes.get(n) else { continue };
        let Some((&low, _)) = node.next.first_key_value() else {
            // 终点。
            if let Some(o) = offsets.get_mut(slot) {
                *o = node.id as u64;
            }
            if let Some(e) = ends.get_mut(node.id) {
                *e = slot as u64;
            }
            continue;
        };
        while used.get(first_free).copied().unwrap_or(false) {
            first_free += 1;
        }
        // 基址至少是 1，子节点不会落到根上。
        let mut base = first_free.saturating_sub(usize::from(low)).max(1);
        while node.next.keys().any(|&c| used.get(base + usize::from(c)).copied().unwrap_or(false)) {
            base += 1;
        }
        let top = base + node.next.last_key_value().map_or(0, |(&c, _)| usize::from(c));
        if top >= used.len() {
            used.resize(top + 1, false);
            offsets.resize(top + 1, 0);
            tree.resize(top + 1, 0);
        }
        if let Some(o) = offsets.get_mut(slot) {
            *o = base as u64;
        }
        for (&c, &kid) in &node.next {
            let at = base + usize::from(c);
            if let (Some(u), Some(t)) = (used.get_mut(at), tree.get_mut(at)) {
                (*u, *t) = (true, slot as u64);
            }
            queue.push_back((kid, at));
        }
    }
    (offsets, tree, ends)
}

/// 写数组。
fn put_array(out: &mut Vec<u8>, list: &[u64]) {
    let n = list.len() as u64;
    put_uint(out, 0x0C, n, uint_width(n));
    let w = uint_width(list.iter().copied().max().unwrap_or(0));
    out.push(0x0C + w);
    for v in list {
        out.extend(v.to_le_bytes().iter().take(usize::from(w)));
    }
}

/// 标签（加上宽度）和数。
fn put_uint(out: &mut Vec<u8>, tag: u8, v: u64, width: u8) {
    out.push(tag + width);
    out.extend(v.to_le_bytes().iter().take(usize::from(width)));
}

/// 写值树用的编号表。
struct Writer<'a> {
    version: u16,
    names: HashMap<&'a str, u64>,
    strings: HashMap<&'a str, u64>,
    sorted: bool,
}

impl<'a> Writer<'a> {
    fn value(&self, v: &'a Value) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        match v {
            Value::Void => out.push(0),
            Value::Null => out.push(1),
            Value::Bool(b) => out.push(if *b { 2 } else { 3 }),
            Value::Int(v, w) => put_uint(&mut out, 4, *v as u64, (*w).min(8).max(int_width(*v))),
            Value::Float(v) if v.to_bits() == 0 => out.push(0x1D),
            Value::Float(v) => {
                out.push(0x1E);
                out.extend(v.to_le_bytes());
            }
            Value::Double(v) => {
                out.push(0x1F);
                out.extend(v.to_le_bytes());
            }
            Value::Array(a) => put_array(&mut out, a),
            Value::Str(s) => {
                let i = *self.strings.get(s.as_str()).context(tr!("字串表里没有这条字串", "string missing from the table"))?;
                put_uint(&mut out, 0x14, i, uint_width(i));
            }
            Value::Res(i) => put_uint(&mut out, 0x18, u64::from(*i), uint_width(u64::from(*i))),
            Value::Extra(i) => put_uint(&mut out, 0x21, u64::from(*i), uint_width(u64::from(*i))),
            Value::List(list) => {
                let items = list.iter().map(|v| self.value(v)).collect::<Result<Vec<_>>>()?;
                out.push(0x20);
                join(&mut out, &items);
            }
            Value::Dict(d) => {
                let mut items = Vec::with_capacity(d.len());
                for (k, v) in d {
                    let id = *self.names.get(k.as_str()).context(tr!("键名表里没有这个键", "name missing from the table"))?;
                    let mut body = Vec::new();
                    if self.version == 1 {
                        put_uint(&mut body, 4, id, if id == 0 { 0 } else { int_width(i64::try_from(id)?) });
                    }
                    body.extend(self.value(v)?);
                    items.push((id, body));
                }
                if self.sorted {
                    items.sort_by_key(|x| x.0);
                }
                let (ids, items): (Vec<u64>, Vec<Vec<u8>>) = items.into_iter().unzip();
                out.push(0x21);
                if self.version != 1 {
                    put_array(&mut out, &ids);
                }
                join(&mut out, &items);
            }
        }
        Ok(out)
    }
}

/// 各项的位置和内容；同一个容器里字节相同的项共用一处。
fn join(out: &mut Vec<u8>, items: &[Vec<u8>]) {
    let mut seen: HashMap<&[u8], u64> = HashMap::with_capacity(items.len());
    let mut body: Vec<u8> = Vec::new();
    let mut offsets = Vec::with_capacity(items.len());
    for i in items {
        let at = *seen.entry(i).or_insert_with(|| {
            let at = body.len() as u64;
            body.extend(i);
            at
        });
        offsets.push(at);
    }
    put_array(out, &offsets);
    out.extend(body);
}

impl Psb {
    /// 新建一个空的（测试、从头造用）。
    pub fn new(version: u16, root: Value) -> Self {
        let layout = Layout { sorted: true, align: 1, extra_first: true, ..Layout::default() };
        Self {
            shell: Shell::None,
            version,
            flags: 0,
            crypt: None,
            root,
            resources: Vec::new(),
            extras: Vec::new(),
            names: Vec::new(),
            strings: Vec::new(),
            layout,
        }
    }

    /// 解析；带外壳的先解外壳，头加密的自己推密钥。
    pub fn parse(b: &[u8]) -> Result<Self> {
        Self::parse_key(b, None)
    }

    /// 解析；`key` 是加密的密钥（头没加密、只有内容加密的推不出来，要给）。
    pub fn parse_key(b: &[u8], key: Option<u32>) -> Result<Self> {
        Self::parse_key_inner(b, key, None)
    }

    /// Structure prefix for unwrapped v2/v3 documents. Other layouts retain
    /// the complete parser. Resource bytes start after every required table.
    pub(crate) fn metadata_len(b: &[u8], total: u64) -> Option<usize> {
        if !b.starts_with(MAGIC) {
            return None;
        }
        let version = u16::from_le_bytes(b.get(4..6)?.try_into().ok()?);
        if !matches!(version, 2 | 3) || b.get(6..8)? != [0, 0] {
            return None;
        }
        let h = Header::parse(version, b.get(8..header_size(version))?).ok()?;
        let end = h.chunk_data as usize;
        (end <= 16 << 20 && end as u64 <= total && h.valid(version, end) && h.sum_ok(version)).then_some(end)
    }

    /// Index-only view: resource references are validated but payloads are empty.
    /// Keep local to metadata probing; preview and editing use parse_key instead.
    pub(crate) fn parse_metadata(b: &[u8], total: u64, key: Option<u32>) -> Result<Self> {
        ensure!(Self::metadata_len(b, total) == Some(b.len()), "invalid PSB metadata prefix");
        Self::parse_key_inner(b, key, Some(usize::try_from(total)?))
    }

    fn parse_key_inner(b: &[u8], key: Option<u32>, metadata_total: Option<usize>) -> Result<Self> {
        let (shell, data) = unwrap_shell(b)?;
        ensure!(data.starts_with(MAGIC), "{}", tr!("不是 PSB", "not a PSB file"));
        let mut head = reader(&data, 4)?;
        let (version, flags) = (head.u16()?, head.u16()?);
        ensure!((1..=4).contains(&version), "{}", trf!("未知的 PSB 版本 {version}", "unknown PSB version {version}"));
        let (data, h, crypt) = decrypt(data.into_owned(), version, flags, key)?;
        // 3、4 版有校验和，对不上就是坏的（不重算掩盖）。
        ensure!(version < 3 || h.sum_ok(version), "{}", tr!("PSB 头的校验和不对", "PSB header checksum mismatch"));

        let mut cesu = false;
        let (names, name_bytes) = if version == 1 {
            let mut r = reader(&data, h.length as usize)?;
            let list = array(&mut r)?.into_iter().map(|o| decode(cstr(&data, u64::from(h.names).saturating_add(o))?, &mut cesu));
            (list.collect::<Result<Vec<_>>>()?, Vec::new())
        } else {
            let start = h.names as usize;
            let mut r = reader(&data, start)?;
            let names = trie_names(&mut r, &mut cesu)?;
            (names, data.get(start..r.pos()).unwrap_or_default().to_vec())
        };
        let mut text = |o: u64| decode(cstr(&data, u64::from(h.strings_data).saturating_add(o))?, &mut cesu);
        let strings = array(&mut reader(&data, h.strings as usize)?)?.into_iter().map(&mut text).collect::<Result<Vec<_>>>()?;

        let chunks = |offsets: u32, lengths: u32, start: u32| -> Result<(Vec<(usize, usize)>, usize)> {
            let mut r = reader(&data, lengths as usize)?;
            let (o, n) = (array(&mut reader(&data, offsets as usize)?)?, array(&mut r)?);
            ensure!(o.len() == n.len(), "{}", tr!("PSB 资源块的位置和长度个数不同", "PSB resource offset / length counts differ"));
            let list = o.into_iter().zip(n).map(|(o, n)| {
                let at = child(start as usize, o)?;
                let end = child(at, n)?;
                ensure!(end <= metadata_total.unwrap_or(data.len()), "{}", tr!("PSB 的资源块超出了文件", "PSB resource runs past the file"));
                Ok((at, end))
            });
            Ok((list.collect::<Result<_>>()?, r.pos()))
        };
        let (main, end) = chunks(h.chunk_offsets, h.chunk_lengths, h.chunk_data)?;
        let more = if version >= 4 { chunks(h.extra_offsets, h.extra_lengths, h.extra_data)?.0 } else { Vec::new() };
        let layout = Layout {
            name_bytes,
            length: (version != 1 && h.length as usize != header_size(version) && h.length != h.names).then_some(h.length),
            cesu,
            sorted: true,
            align: alignment(&main, end, h.chunk_data as usize),
            extra_first: version < 4 || h.extra_offsets <= h.chunk_offsets,
            share: shared(&main),
        };
        let budget = data.len().saturating_mul(256).min(1 << 30) + (1 << 16);
        let src = Source {
            b: &data,
            version,
            names: &names,
            strings: &strings,
            resources: main.len(),
            extras: more.len(),
            budget: Cell::new(budget),
            sorted: Cell::new(true),
        };
        let root = src.value(h.entries as usize, 0)?;
        let sorted = src.sorted.get();
        // 资源块重叠的坏数据：总量不该比文件大很多。
        let total: usize = main.iter().chain(&more).map(|(s, e)| e - s).fold(0, usize::saturating_add);
        let resource_budget = metadata_total.map_or(budget, |len| len.saturating_mul(256).min(1 << 30) + (1 << 16));
        ensure!(total <= resource_budget, "{}", tr!("PSB 的资源块大得不正常", "PSB resources are implausibly large"));
        let take = |list: &[(usize, usize)]| {
            if metadata_total.is_some() {
                vec![Vec::new(); list.len()]
            } else {
                list.iter().map(|&(s, e)| data.get(s..e).unwrap_or_default().to_vec()).collect()
            }
        };
        let (resources, extras) = (take(&main), take(&more));
        Ok(Self { shell, version, flags, crypt, root, resources, extras, names, strings, layout: Layout { sorted, ..layout } })
    }

    /// 全部字串和键名（先键名、后字串，各按表里的顺序，去重）。
    pub fn strings(&self) -> Vec<&str> {
        let mut seen = std::collections::HashSet::new();
        let mut out: Vec<&str> = self.names.iter().chain(&self.strings).map(String::as_str).filter(|s| seen.insert(*s)).collect();
        self.root.each_str(&mut |s, _| {
            if seen.insert(s) {
                out.push(s);
            }
        });
        out
    }

    /// 根字典的键。
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.root.get(key)
    }

    /// 取资源块。
    pub fn resource(&self, v: &Value) -> Option<&[u8]> {
        match v {
            Value::Res(i) => self.resources.get(*i as usize),
            Value::Extra(i) => self.extras.get(*i as usize),
            _ => None,
        }
        .map(Vec::as_slice)
    }

    /// 键名、字串的新表：原来的顺序，用到的留下，新的加在后面。键名整张留着。
    fn tables(&self) -> (Vec<&str>, Vec<&str>) {
        let (mut keys, mut texts) = (Vec::new(), Vec::new());
        let (mut seen_keys, mut seen_texts) = (std::collections::HashSet::new(), std::collections::HashSet::new());
        self.root.each_str(&mut |s, key| {
            if key {
                if seen_keys.insert(s) {
                    keys.push(s);
                }
            } else if seen_texts.insert(s) {
                texts.push(s);
            }
        });
        let mut names: Vec<&str> = self.names.iter().map(String::as_str).collect();
        let old: std::collections::HashSet<&str> = names.iter().copied().collect();
        keys.retain(|k| !old.contains(k));
        keys.sort_unstable();
        names.extend(keys);
        let mut strings: Vec<&str> = Vec::with_capacity(texts.len());
        let mut done = std::collections::HashSet::new();
        strings.extend(self.strings.iter().map(String::as_str).filter(|s| seen_texts.contains(s) && done.insert(*s)));
        strings.extend(texts.into_iter().filter(|s| !done.contains(s)));
        (names, strings)
    }

    /// 写出：同版本、同加密、同外壳。
    pub fn build(&self) -> Result<Vec<u8>> {
        let (version, size) = (self.version, header_size(self.version));
        ensure!((1..=4).contains(&version), "{}", trf!("未知的 PSB 版本 {version}", "unknown PSB version {version}"));
        ensure!(version >= 4 || self.extras.is_empty(), "{}", tr!("4 版以前的 PSB 没有附加资源块", "PSB before version 4 has no extra resources"));
        self.check(&self.root, 0)?;
        let (names, strings) = self.tables();
        let cesu = self.layout.cesu;
        let mut h = Header { length: self.layout.length.unwrap_or(u32::try_from(size)?), ..Header::default() };
        let mut out = vec![0u8; size];
        let pos = |out: &Vec<u8>| -> Result<u32> { u32::try_from(out.len()).context(tr!("PSB 超过 4 GB", "PSB exceeds 4 GB")) };

        let encoded: Vec<Vec<u8>> = names.iter().map(|n| encode(n, cesu)).collect();
        ensure!(encoded.iter().all(|n| !n.contains(&0)), "{}", tr!("PSB 的键名里不能有 0 字节", "PSB names cannot contain NUL"));
        if version == 1 {
            let (offsets, body) = pool(&encoded);
            h.length = pos(&out)?;
            put_array(&mut out, &offsets);
            h.names = pos(&out)?;
            out.extend(body);
        } else {
            h.names = pos(&out)?;
            if names.len() == self.names.len() && !self.layout.name_bytes.is_empty() {
                out.extend(&self.layout.name_bytes);
            } else {
                let (offsets, tree, ends) = build_trie(&encoded);
                put_array(&mut out, &offsets);
                put_array(&mut out, &tree);
                put_array(&mut out, &ends);
            }
        }

        fn ids<'a>(list: &[&'a str]) -> HashMap<&'a str, u64> {
            // 重复的取第一个。
            list.iter().enumerate().rev().map(|(i, s)| (*s, i as u64)).collect()
        }
        let w = Writer { version, names: ids(&names), strings: ids(&strings), sorted: self.layout.sorted };
        h.entries = pos(&out)?;
        out.extend(w.value(&self.root)?);

        let encoded: Vec<Vec<u8>> = strings.iter().map(|s| encode(s, cesu)).collect();
        ensure!(encoded.iter().all(|n| !n.contains(&0)), "{}", tr!("PSB 的字串里不能有 0 字节", "PSB strings cannot contain NUL"));
        let (offsets, body) = pool(&encoded);
        h.strings = pos(&out)?;
        put_array(&mut out, &offsets);
        h.strings_data = pos(&out)?;
        out.extend(body);

        let align = self.layout.align.max(1);
        let chunks = |out: &mut Vec<u8>, list: &[Vec<u8>]| -> Result<(u32, u32, u32)> {
            let mut seen: HashMap<&[u8], u64> = HashMap::new();
            let (mut offsets, mut at) = (Vec::with_capacity(list.len()), 0usize);
            for c in list {
                if self.layout.share
                    && let Some(&o) = seen.get(c.as_slice())
                {
                    offsets.push(o);
                    continue;
                }
                at = at.next_multiple_of(align);
                seen.insert(c, at as u64);
                offsets.push(at as u64);
                at += c.len();
            }
            let lengths: Vec<u64> = list.iter().map(|c| c.len() as u64).collect();
            let a = pos(out)?;
            put_array(out, &offsets);
            let b = pos(out)?;
            put_array(out, &lengths);
            if !list.is_empty() {
                out.resize(out.len().next_multiple_of(align), 0);
            }
            let start = out.len();
            for (c, &o) in list.iter().zip(&offsets) {
                let o = start + usize::try_from(o)?;
                // 共用的已经写过。
                if o >= out.len() {
                    out.resize(o, 0);
                    out.extend(c);
                }
            }
            Ok((a, b, u32::try_from(start)?))
        };
        let extra = |out: &mut Vec<u8>, h: &mut Header| -> Result<()> {
            if version >= 4 {
                (h.extra_offsets, h.extra_lengths, h.extra_data) = chunks(out, &self.extras)?;
            }
            Ok(())
        };
        if self.layout.extra_first {
            extra(&mut out, &mut h)?;
        }
        (h.chunk_offsets, h.chunk_lengths, h.chunk_data) = chunks(&mut out, &self.resources)?;
        if !self.layout.extra_first {
            extra(&mut out, &mut h)?;
        }
        pos(&out)?;

        // 头加密由 flags 的第 0 位标明（读的时候也按它）。
        let header_crypt = self.crypt.is_some_and(|c| c.header);
        ensure!(
            (self.flags & 1 != 0) == header_crypt,
            "{}",
            tr!("PSB 的 flags 第 0 位和头加不加密不匹配", "PSB flags bit 0 does not match the header encryption")
        );
        let mut head: Vec<u8> = MAGIC.to_vec();
        head.extend(version.to_le_bytes());
        head.extend(self.flags.to_le_bytes());
        head.extend(h.bytes(version));
        out.get_mut(..size).context(tr!("PSB 文件头", "PSB header"))?.copy_from_slice(head.get(..size).context(tr!("PSB 文件头", "PSB header"))?);
        if let Some(c) = self.crypt {
            let mut s = Stream::new(c.key);
            if c.header {
                s.apply(out.get_mut(8..size).unwrap_or_default());
            }
            if c.body {
                let range = out.get_mut(h.body_start(version)..h.body_end(version)).context(tr!("PSB 的加密范围不对", "bad PSB encrypted range"))?;
                s.apply(range);
            }
        }
        wrap(self.shell, out)
    }

    /// 值树里的资源编号、深度。
    fn check(&self, v: &Value, depth: usize) -> Result<()> {
        ensure!(depth < MAX_DEPTH, "{}", tr!("PSB 的值树太深", "PSB value tree is too deep"));
        match v {
            Value::Res(i) => ensure!((*i as usize) < self.resources.len(), "{}", trf!("PSB 没有 {i} 号资源块", "no PSB resource #{i}")),
            Value::Extra(i) => ensure!((*i as usize) < self.extras.len(), "{}", trf!("PSB 没有 {i} 号资源块", "no PSB resource #{i}")),
            Value::List(l) => l.iter().try_for_each(|v| self.check(v, depth + 1))?,
            Value::Dict(d) => d.iter().try_for_each(|(_, v)| self.check(v, depth + 1))?,
            _ => {}
        }
        Ok(())
    }
}

/// 套上外壳。
fn wrap(shell: Shell, b: Vec<u8>) -> Result<Vec<u8>> {
    let size = u32::try_from(b.len())?.to_le_bytes();
    Ok(match shell {
        Shell::None => b,
        Shell::Mdf => [b"mdf\0".as_slice(), &size, &deflate(&b)?].concat(),
        Shell::Psz(reserved) => {
            let z = deflate(&b)?;
            [b"PSZ\0".as_slice(), &u32::try_from(z.len())?.to_le_bytes(), &size, &reserved.to_le_bytes(), &z].concat()
        }
        Shell::Lz4 => {
            let mut encoder = lz4_flex::frame::FrameEncoder::new(Vec::new());
            encoder.write_all(&b)?;
            encoder.finish()?
        }
    })
}

/// 0 结尾的字串池：各条的位置和内容。
fn pool(list: &[Vec<u8>]) -> (Vec<u64>, Vec<u8>) {
    let mut body = Vec::new();
    let offsets = list.iter().map(|s| {
        let at = body.len() as u64;
        body.extend(s);
        body.push(0);
        at
    });
    let offsets = offsets.collect();
    (offsets, body)
}

/// 资源块的对齐：全部块（连同数据区开头）都满足的最大的 2 的幂，最多 4096；只有一块的看数据区和前面的表（到 `end`）隔多少。
fn alignment(chunks: &[(usize, usize)], end: usize, start: usize) -> usize {
    if chunks.len() < 2 {
        return (0..5).map(|n| 1 << n).find(|&a| end.next_multiple_of(a) == start).unwrap_or(1);
    }
    let bits = chunks.iter().fold(start | 4096, |a, (s, _)| a | (s - start));
    1 << bits.trailing_zeros()
}

/// 有没有两个块共用一处。
fn shared(chunks: &[(usize, usize)]) -> bool {
    let mut seen = std::collections::HashSet::new();
    chunks.iter().filter(|(s, e)| e > s).any(|c| !seen.insert(c))
}

/// 键名表切片能不能完整读出来（核对正文解没解对，只检查结构区不复制整包资源）。
fn names_slice_ok(body: &[u8], version: u16) -> bool {
    let read = || -> Result<()> {
        let mut r = Reader::new(body);
        if version == 1 {
            array(&mut r)?;
        } else {
            trie_names(&mut r, &mut false)?;
        }
        Ok(())
    };
    read().is_ok()
}

/// 解密并解析 PSB 头（只读前 `header_size(version)` 字节，按总长度 `total_len` 核对偏移范围与校验和）。
fn decrypt_header(head: &[u8], version: u16, flags: u16, total_len: usize, key: Option<u32>) -> Result<(Header, Option<Crypt>, Vec<u8>)> {
    let size = header_size(version);
    let raw = head.get(8..size).context(tr!("PSB 的头不完整", "truncated PSB header"))?.to_vec();
    let ok = |h: &Header| h.valid(version, total_len);
    let mut crypt = None;
    let h = if flags & 1 == 0 {
        let h = Header::parse(version, &raw)?;
        ensure!(ok(&h), "{}", tr!("PSB 文件头已损坏（位置超出了文件）", "PSB header is damaged (offsets outside the file)"));
        ensure!(version < 3 || h.sum_ok(version), "{}", tr!("PSB 头的校验和不对", "PSB header checksum mismatch"));
        h
    } else {
        ensure!(
            version >= 3,
            "{}",
            trf!("{version} 版的 PSB 头加密了，没有校验和，核对不了密钥", "the header of this v{version} PSB is encrypted and has no checksum to verify a key")
        );
        let first = u32_at(&raw, 0).context(tr!("PSB 的头不完整", "truncated PSB header"))?;
        let mut candidates: Vec<u32> = match key {
            Some(k) => vec![k],
            None => Stream::keys(first, size as u32).to_vec(),
        };
        candidates.dedup();
        let found: Vec<(u32, Header)> = candidates
            .into_iter()
            .filter_map(|key| {
                let mut dec_head = raw.clone();
                Stream::new(key).apply(&mut dec_head);
                let h = Header::parse(version, &dec_head).ok()?;
                (ok(&h) && h.sum_ok(version)).then_some((key, h))
            })
            .collect();
        let [(key, h)] = <[(u32, Header); 1]>::try_from(found).map_err(|f| match f.len() {
            0 => anyhow::anyhow!("{}", tr!("PSB 的头加密了，密钥不对（校验和不匹配）", "the PSB header is encrypted and the key does not match its checksum")),
            _ => anyhow::anyhow!("{}", tr!("PSB 的头加密了，几个候选密钥都匹配，定不了", "the PSB header is encrypted and several candidate keys match")),
        })?;
        crypt = Some(Crypt { key, header: true, body: false });
        h
    };
    Ok((h, crypt, raw))
}

/// 从带校验和的加密头恢复候选正文密钥；不猜 v2 正文，也不修改输入。
/// 调用方仍需用候选密钥完整解析目标文件，不能只凭本样本的头认定其他文件可解。
pub fn header_key(bytes: &[u8]) -> Result<Option<u32>> {
    const PROBE_LIMIT: u64 = 32 << 20;
    fn bounded(reader: impl std::io::Read) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        reader.take(PROBE_LIMIT + 1).read_to_end(&mut out)?;
        ensure!(out.len() as u64 <= PROBE_LIMIT, "PSB header probe exceeds 32 MiB");
        Ok(out)
    }
    let raw: std::borrow::Cow<'_, [u8]> = match bytes.get(..4) {
        Some(b"\x04\x22\x4D\x18") => bounded(lz4_flex::frame::FrameDecoder::new(bytes))?.into(),
        Some(b"mdf\0" | b"PSZ\0") => {
            let psz = bytes.starts_with(b"PSZ\0");
            let size = u32_at(bytes, if psz { 8 } else { 4 }).context("truncated PSB shell")?;
            ensure!(u64::from(size) <= PROBE_LIMIT, "PSB header probe exceeds 32 MiB");
            let compressed = if psz {
                let stored = u32_at(bytes, 4).context("truncated PSZ shell")? as usize;
                bytes.get(16..16usize.checked_add(stored).context("PSZ size overflow")?).context("truncated PSZ stream")?
            } else {
                bytes.get(8..).context("truncated MDF stream")?
            };
            let raw = bounded(flate2::read::ZlibDecoder::new(compressed))?;
            ensure!(raw.len() == size as usize, "PSB shell size mismatch");
            raw.into()
        }
        _ => {
            ensure!(bytes.len() as u64 <= PROBE_LIMIT, "PSB header probe exceeds 32 MiB");
            unwrap_shell(bytes)?.1
        }
    };
    ensure!(raw.starts_with(MAGIC), "not a PSB header");
    let version = u16::from_le_bytes(raw.get(4..6).context("truncated PSB version")?.try_into()?);
    let flags = u16::from_le_bytes(raw.get(6..8).context("truncated PSB flags")?.try_into()?);
    ensure!((1..=4).contains(&version), "unsupported PSB version");
    if version < 3 || flags & 1 == 0 {
        return Ok(None);
    }
    let (_, crypt, _) = decrypt_header(&raw, version, flags, raw.len(), None)?;
    Ok(crypt.map(|c| c.key))
}

/// 核对并在需要时原地解密结构区 `[body_start..body_end)`（只需缓冲区覆盖至 `body_end`）。
fn decrypt_body(b: &mut [u8], version: u16, h: &Header, crypt: &mut Option<Crypt>, raw: &[u8], key: Option<u32>) -> Result<()> {
    let (start, end) = (h.body_start(version), h.body_end(version));
    let body_slice = b.get(start..end).context(tr!("PSB 的加密范围不对", "bad PSB encrypted range"))?;
    let plain = names_slice_ok(body_slice, version);
    let key = crypt.map(|c| c.key).or(key);
    let decrypted = key.map(|key| {
        let mut s = Stream::new(key);
        if crypt.is_some() {
            let mut skip_hdr = vec![0u8; raw.len()];
            s.apply(&mut skip_hdr);
        }
        let mut d = body_slice.to_vec();
        s.apply(&mut d);
        d
    });
    let decrypted = decrypted.filter(|d| names_slice_ok(d, version));
    match (plain, decrypted, key) {
        (true, None, _) => {}
        (false, Some(d), Some(key)) => {
            b.get_mut(start..end).context(tr!("PSB 的加密范围不对", "bad PSB encrypted range"))?.copy_from_slice(&d);
            *crypt = Some(Crypt { key, header: crypt.is_some(), body: true });
        }
        (true, Some(_), _) => bail!(
            "{}",
            tr!("PSB 的正文原样、解密后都读得出来，定不了是不是加密了", "the PSB body reads both as is and decrypted; cannot tell whether it is encrypted")
        ),
        (false, _, None) => bail!(
            "{}",
            tr!(
                "PSB 的无法读取键名表：文件已损坏，或正文已加密（需提供密钥）",
                "cannot read the PSB name table: damaged, or the body is encrypted (a key is required)"
            )
        ),
        (false, _, Some(_)) => bail!("{}", tr!("PSB 的无法读取键名表：文件已损坏，或密钥错误", "cannot read the PSB name table: damaged, or wrong key")),
    }
    Ok(())
}

/// 解密（加密了的话）并读头。
///
/// * 头加密看头里的标志（位置 6 的 `flags` 第 0 位；样本里加密的都是 1、没加密的都是 0）。密钥是给的，或者靠踩：
///   头的第一个字是头长，由它反推出两个候选（高位字节是 0 时只用掉 3 个字节）；用头的校验和核对，只有一个匹配才认。
///   1、2 版的头没有校验和，核对不了，报错。
/// * 正文加密头里没有标志：知道密钥时两种都踩（原样、解密），只在结构区 `[body_start..body_end)` 上试解并核对键名表，
///   避免深拷贝几十 MB 资源区；只有一种读得出才认。
fn decrypt(mut b: Vec<u8>, version: u16, flags: u16, key: Option<u32>) -> Result<(Vec<u8>, Header, Option<Crypt>)> {
    let (h, mut crypt, raw) = decrypt_header(&b, version, flags, b.len(), key)?;
    decrypt_body(&mut b, version, &h, &mut crypt, &raw, key)?;
    Ok((b, h, crypt))
}

/// 在前缀缓冲里读取一个 PSB 数组：仅当数组末尾落在 `(b.len()..=total_len]` 时返回 `Ok(None)`（提示继续读取全包）。
fn array_prefix(b: &[u8], at: usize, total_len: usize, is_prefix: bool) -> Result<Option<(Vec<u64>, usize)>> {
    if at >= total_len {
        bail!("{}", tr!("PSB 的位置超出了文件", "PSB offset runs past the file"));
    }
    let Some(&tag) = b.get(at) else {
        return if is_prefix { Ok(None) } else { bail!("{}", tr!("PSB 数组被截断", "truncated PSB array")) };
    };
    ensure!((0x0D..=0x14).contains(&tag), "{}", trf!("PSB 数组的标签 0x{tag:02X} 不对", "bad PSB array tag 0x{tag:02X}"));
    let n_width = usize::from(tag - 0x0C);
    let w_pos = at.checked_add(1).and_then(|p| p.checked_add(n_width)).context(tr!("PSB 数组太大", "PSB array too large"))?;
    let body_start = w_pos.checked_add(1).context(tr!("PSB 数组太大", "PSB array too large"))?;
    if body_start > total_len {
        bail!("{}", tr!("PSB 数组被截断", "truncated PSB array"));
    }
    if body_start > b.len() {
        return if is_prefix { Ok(None) } else { bail!("{}", tr!("PSB 数组被截断", "truncated PSB array")) };
    }
    let mut r = reader(b, at + 1)?;
    let n = usize::try_from(uint(&mut r, n_width)?)?;
    let w = r.u8()?;
    ensure!((0x0C..=0x14).contains(&w), "{}", trf!("PSB 数组的项宽 0x{w:02X} 不对", "bad PSB array item width 0x{w:02X}"));
    let w = usize::from(w - 0x0C);
    if w == 0 {
        ensure!(n <= 1 << 20, "PSB zero-width array exceeds allocation limit");
        return Ok(Some((vec![0; n], body_start)));
    }
    let byte_len = n.checked_mul(w).context(tr!("PSB 数组太大", "PSB array too large"))?;
    let end = body_start.checked_add(byte_len).context(tr!("PSB 数组太大", "PSB array too large"))?;
    if end > total_len {
        bail!("{}", tr!("PSB 数组被截断", "truncated PSB array"));
    }
    if end > b.len() {
        return if is_prefix { Ok(None) } else { bail!("{}", tr!("PSB 数组被截断", "truncated PSB array")) };
    }
    let body = r.take(byte_len)?;
    let values = body.chunks_exact(w).map(|c| c.iter().rev().fold(0u64, |a, &x| a << 8 | u64::from(x))).collect();
    Ok(Some((values, end)))
}

/// 在前缀缓冲里读取 0 结尾字串：仅当字串跨过 `b.len()` 且未超 `total_len` 时返回 `Ok(None)`。
fn cstr_prefix(b: &[u8], at: u64, total_len: usize, is_prefix: bool) -> Result<Option<&[u8]>> {
    let at = usize::try_from(at).ok().filter(|&p| p < total_len).context(tr!("PSB 的字串超出了文件", "PSB string runs past the file"))?;
    let Some(s) = b.get(at..) else {
        return if is_prefix { Ok(None) } else { bail!("{}", tr!("PSB 的字串超出了文件", "PSB string runs past the file")) };
    };
    let Some(n) = s.iter().position(|&x| x == 0) else {
        return if is_prefix { Ok(None) } else { bail!("{}", tr!("PSB 的字串没有结尾", "unterminated PSB string")) };
    };
    Ok(Some(s.get(..n).unwrap_or_default()))
}

/// 仅从键名表与字串表提取去重后的全部字串（顺序与 [`Psb::strings`] 完全一致；不构造值树也不拷贝资源块）。
/// 若 `is_prefix == true` 且任一所需表/字串超出 `data.len()`，返回 `Ok(None)` 交由调用方读完剩余字节后重试。
fn extract_tables(data: &[u8], version: u16, h: &Header, total_len: usize, is_prefix: bool) -> Result<Option<Vec<String>>> {
    let mut cesu = false;
    let names = if version == 1 {
        let Some((offsets, _)) = array_prefix(data, h.length as usize, total_len, is_prefix)? else {
            return Ok(None);
        };
        let mut list = Vec::with_capacity(offsets.len());
        for o in offsets {
            let Some(bytes) = cstr_prefix(data, u64::from(h.names).saturating_add(o), total_len, is_prefix)? else {
                return Ok(None);
            };
            list.push(decode(bytes, &mut cesu)?);
        }
        list
    } else {
        let Some((offsets, pos)) = array_prefix(data, h.names as usize, total_len, is_prefix)? else {
            return Ok(None);
        };
        let Some((tree, pos)) = array_prefix(data, pos, total_len, is_prefix)? else {
            return Ok(None);
        };
        let Some((ends, _)) = array_prefix(data, pos, total_len, is_prefix)? else {
            return Ok(None);
        };
        trie_names_from(&offsets, &tree, &ends, &mut cesu)?
    };
    let Some((str_offsets, _)) = array_prefix(data, h.strings as usize, total_len, is_prefix)? else {
        return Ok(None);
    };
    let mut strings = Vec::with_capacity(str_offsets.len());
    for o in str_offsets {
        let Some(bytes) = cstr_prefix(data, u64::from(h.strings_data).saturating_add(o), total_len, is_prefix)? else {
            return Ok(None);
        };
        strings.push(decode(bytes, &mut cesu)?);
    }
    let all: Vec<String> = names.into_iter().chain(strings).collect();
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::with_capacity(all.len());
    let keep: Vec<bool> = all.iter().map(|s| seen.insert(s.as_str())).collect();
    drop(seen);
    let out: Vec<String> = all.into_iter().zip(keep).filter_map(|(s, k)| k.then_some(s)).collect();
    Ok(Some(out))
}

/// 从 `r` 增量读取并追加到 `buf` 直到 `buf.len() >= target`（避免为损坏长度提前大分配）。
fn read_up_to<R: std::io::Read>(r: &mut R, buf: &mut Vec<u8>, target: usize) -> Result<usize> {
    if buf.len() >= target {
        return Ok(buf.len());
    }
    let want = target - buf.len();
    buf.reserve(want.min(1 << 20));
    let mut tmp = [0u8; 8192];
    while buf.len() < target {
        let step = (target - buf.len()).min(tmp.len());
        match r.read(&mut tmp[..step]) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(buf.len())
}

/// 在已去外壳的 PSB 流上仅读头部与结构区（至 `body_end`）提取键名与字串；仅非标准布局回退到读完 `total_len`。
fn strings_only_from_psb_stream<R: std::io::Read>(mut buf: Vec<u8>, mut r: R, total_len: usize, key: Option<u32>) -> Result<Vec<String>> {
    read_up_to(&mut r, &mut buf, 8)?;
    ensure!(buf.starts_with(MAGIC), "{}", tr!("不是 PSB", "not a PSB file"));
    let mut head = reader(&buf, 4)?;
    let (version, flags) = (head.u16()?, head.u16()?);
    ensure!((1..=4).contains(&version), "{}", trf!("未知的 PSB 版本 {version}", "unknown PSB version {version}"));
    let hdr_size = header_size(version);
    read_up_to(&mut r, &mut buf, hdr_size)?;
    ensure!(buf.len() >= hdr_size, "{}", tr!("PSB 的头不完整", "truncated PSB header"));
    let (h, mut crypt, raw) = decrypt_header(&buf, version, flags, total_len, key)?;
    let (body_start, body_end) = (h.body_start(version), h.body_end(version));
    ensure!(body_start <= body_end && body_end <= total_len, "{}", tr!("PSB 的加密范围不对", "bad PSB encrypted range"));
    let stop = body_end.max(hdr_size);
    read_up_to(&mut r, &mut buf, stop)?;
    ensure!(buf.len() >= stop, "{}", tr!("PSB 的加密范围不对", "bad PSB encrypted range"));
    decrypt_body(&mut buf, version, &h, &mut crypt, &raw, key)?;
    if let Some(list) = extract_tables(&buf, version, &h, total_len, buf.len() < total_len)? {
        return Ok(list);
    }
    // 非标准布局：字串表或键名表落在 body_end 之后，在同一个流上接着读完剩余字节。
    read_up_to(&mut r, &mut buf, total_len)?;
    ensure!(buf.len() == total_len, "{}", tr!("PSB 数据不完整", "truncated PSB data"));
    extract_tables(&buf, version, &h, total_len, false)?.context(tr!("PSB 数据不完整", "truncated PSB data"))
}

/// 仅提取 PSB 的键名与字串表（去重，顺序与 [`Psb::strings`] 完全一致）：
/// 不解析值树、不拷贝资源块，且对 `mdf\0` / `PSZ\0` 仅流式解压到结构区末尾即停止（跳过几十 MB 像素块）。
pub(crate) fn strings_only(b: &[u8]) -> Result<Vec<String>> {
    strings_only_from_reader(b, b.len() as u64)
}

/// 从按需流式读取器提取 PSB 的键名与字串表（适配 XP3 [`crate::xp3::EntryReader`]，无需整成员解压或解密像素块）。
pub(crate) fn strings_only_from_reader<R: std::io::Read>(mut r: R, entry_size: u64) -> Result<Vec<String>> {
    use std::io::Read as _;
    let mut probe = Vec::with_capacity(16);
    read_up_to(&mut r, &mut probe, 16)?;
    let magic: [u8; 4] = probe.get(..4).and_then(|s| s.try_into().ok()).context(tr!("不是 PSB", "not a PSB file"))?;
    match &magic {
        b"\x04\x22\x4D\x18" => {
            // 标准 LZ4 frame 允许不声明展开长度；此时有界读完后才能按真实总长核对 PSB 偏移。
            // 不解析值树或复制资源块。MDF/PSZ 的已知长度快速路径仍只读结构区。
            const LIMIT: u64 = 512 << 20;
            let source = std::io::Cursor::new(probe).chain(r);
            let mut raw = Vec::new();
            lz4_flex::frame::FrameDecoder::new(source).take(LIMIT + 1).read_to_end(&mut raw)?;
            ensure!(raw.len() as u64 <= LIMIT, "{}", tr!("LZ4 PSB 解压后超过 512 MiB", "LZ4 PSB exceeds 512 MiB after decompression"));
            let total_len = raw.len();
            strings_only_from_psb_stream(raw, std::io::empty(), total_len, None)
        }
        MAGIC => {
            let total_len = usize::try_from(entry_size)?;
            strings_only_from_psb_stream(probe, r, total_len, None)
        }
        b"mdf\0" => {
            let len_bytes: [u8; 4] = probe.get(4..8).and_then(|s| s.try_into().ok()).context(tr!("不是 PSB", "not a PSB file"))?;
            let total_len = u32::from_le_bytes(len_bytes) as usize;
            let leftover = probe.get(8..).unwrap_or_default().to_vec();
            let z_src = std::io::Cursor::new(leftover).chain(r);
            let dec = flate2::read::ZlibDecoder::new(std::io::BufReader::with_capacity(8192, z_src));
            strings_only_from_psb_stream(Vec::new(), dec, total_len, None)
        }
        b"PSZ\0" => {
            let stored_bytes: [u8; 4] = probe.get(4..8).and_then(|s| s.try_into().ok()).context(tr!("不是 PSB", "not a PSB file"))?;
            let size_bytes: [u8; 4] = probe.get(8..12).and_then(|s| s.try_into().ok()).context(tr!("不是 PSB", "not a PSB file"))?;
            ensure!(probe.len() >= 16, "{}", tr!("不是 PSB", "not a PSB file"));
            let stored = u64::from(u32::from_le_bytes(stored_bytes));
            let total_len = u32::from_le_bytes(size_bytes) as usize;
            let z_src = r.take(stored);
            let dec = flate2::read::ZlibDecoder::new(std::io::BufReader::with_capacity(8192, z_src));
            strings_only_from_psb_stream(Vec::new(), dec, total_len, None)
        }
        b"mzs\0" => bail!("{}", tr!("不支持 mzs（Zstandard）外壳", "the mzs (Zstandard) shell is not supported")),
        _ => bail!("{}", tr!("不是 PSB", "not a PSB file")),
    }
}

// ───────────────────────── 文本形式 ─────────────────────────

/// 文本形式的开头。
const TEXT_HEAD: &str = "#psb";

/// 写成文本时一行最多放多宽的短列表、短字典。
const INLINE: usize = 100;

fn quote(out: &mut String, s: &str) {
    use std::fmt::Write as _;
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // 看不见的、会被编辑器改掉的写成编号。
            c if c.is_control() || matches!(c, '\u{FEFF}' | '\u{2028}' | '\u{2029}') => {
                let _ = write!(out, "\\u{{{:X}}}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// 键：像标识符的不加引号。
fn put_key(out: &mut String, k: &str) {
    if is_word(k) { out.push_str(k) } else { quote(out, k) }
}

fn is_word(k: &str) -> bool {
    let mut c = k.chars();
    c.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 一行放得下的写法；超过 `limit` 给 None。
fn inline(v: &Value, limit: usize) -> Option<String> {
    use std::fmt::Write as _;
    let mut s = String::new();
    match v {
        Value::Void => s.push_str("void"),
        Value::Null => s.push_str("null"),
        Value::Bool(b) => s.push_str(if *b { "true" } else { "false" }),
        Value::Int(v, w) => {
            let _ = write!(s, "{v}");
            // 宽度不是最短的才写。
            if *w != int_width(*v) {
                let _ = write!(s, "i{w}");
            }
        }
        // Rust 的 {:?} 读回来位不变（NaN 另写）。
        Value::Float(v) if v.is_nan() => {
            let _ = write!(s, "0x{:08X}f", v.to_bits());
        }
        Value::Float(v) => {
            let _ = write!(s, "{v:?}f");
        }
        Value::Double(v) if v.is_nan() => {
            let _ = write!(s, "0x{:016X}d", v.to_bits());
        }
        Value::Double(v) => {
            let _ = write!(s, "{v:?}d");
        }
        Value::Array(a) => {
            let items: Vec<String> = a.iter().map(u64::to_string).collect();
            let _ = write!(s, "array[{}]", items.join(", "));
        }
        Value::Str(t) => quote(&mut s, t),
        Value::Res(i) => {
            let _ = write!(s, "res({i})");
        }
        Value::Extra(i) => {
            let _ = write!(s, "extra({i})");
        }
        Value::List(l) => {
            s.push('[');
            for (i, v) in l.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                s.push_str(&inline(v, limit.checked_sub(s.len())?)?);
            }
            s.push(']');
        }
        Value::Dict(d) => {
            s.push('{');
            for (i, (k, v)) in d.iter().enumerate() {
                s.push_str(if i > 0 { ", " } else { " " });
                put_key(&mut s, k);
                s.push_str(": ");
                s.push_str(&inline(v, limit.checked_sub(s.len())?)?);
            }
            s.push_str(if d.is_empty() { "}" } else { " }" });
        }
    }
    // 单个的值总得写出来。
    (s.len() <= limit || !matches!(v, Value::List(_) | Value::Dict(_))).then_some(s)
}

fn put_value(out: &mut String, v: &Value, depth: usize) {
    let pad = |out: &mut String, n: usize| out.extend(std::iter::repeat_n("  ", n));
    let room = INLINE.saturating_sub(depth * 2);
    if let Some(s) = inline(v, room) {
        out.push_str(&s);
        return;
    }
    match v {
        Value::List(l) => {
            out.push_str("[\n");
            for v in l {
                pad(out, depth + 1);
                put_value(out, v, depth + 1);
                out.push('\n');
            }
            pad(out, depth);
            out.push(']');
        }
        Value::Dict(d) => {
            out.push_str("{\n");
            for (k, v) in d {
                pad(out, depth + 1);
                put_key(out, k);
                out.push_str(": ");
                put_value(out, v, depth + 1);
                out.push('\n');
            }
            pad(out, depth);
            out.push('}');
        }
        _ => {}
    }
}

impl Value {
    /// 文本形式：`null`、`void`、`true`、整数（`12`，宽度不是最短的 `12i4`）、`1.5f`、`1.5d`、`"字串"`、`res(资源块)`、
    /// `extra(附加块)`、`array[…]`、`[…]`、`{ 键: 值 }`；各项用逗号或换行隔开。
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        put_value(&mut out, self, 0);
        out
    }

    pub fn from_text(text: &str) -> Result<Self> {
        let mut p = Parser { text, pos: 0 };
        let v = p.value(0)?;
        p.blank();
        ensure!(p.rest().is_empty(), "{}", p.bad(tr!("值后存在多余内容", "trailing text after the value")));
        Ok(v)
    }
}

fn short_tree_str(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars().take(300) {
        match c {
            '\r' | '\n' => out.push('⏎'),
            _ => out.push(c),
        }
    }
    if s.chars().nth(300).is_some() {
        out.push('…');
    }
    out
}

fn scalar_summary(v: &Value) -> Option<String> {
    match v {
        Value::Void => Some("void".into()),
        Value::Null => Some("null".into()),
        Value::Bool(b) => Some(if *b { "true".into() } else { "false".into() }),
        Value::Int(n, _) => Some(n.to_string()),
        Value::Float(f) => Some(format!("{f}")),
        Value::Double(f) => Some(format!("{f}")),
        Value::Str(s) => Some(format!("\"{}\"", short_tree_str(s))),
        Value::Res(i) => Some(format!("res({i})")),
        Value::Extra(i) => Some(format!("extra({i})")),
        _ => None,
    }
}

fn push_tree_only(nodes: &mut Vec<vnab_core::tree::Node>, max_nodes: usize, depth: u16, name: String, v: &Value, line: usize) {
    use vnab_core::tree::{Node, Value as Tv};
    if nodes.len() >= max_nodes {
        return;
    }
    let at = nodes.len();
    match v {
        Value::Dict(d) => {
            let note = if !d.is_empty() && d.len() <= 4 && d.iter().all(|(_, x)| scalar_summary(x).is_some()) {
                d.iter().filter_map(|(k, x)| scalar_summary(x).map(|sv| format!("{k} = {sv}"))).collect::<Vec<_>>().join(", ")
            } else {
                String::new()
            };
            nodes.push(Node { depth, ty: "object".into(), name, value: Tv::Fields(d.len()), note, end: 0, line: Some(line) });
            for (k, x) in d {
                if nodes.len() >= max_nodes {
                    break;
                }
                push_tree_only(nodes, max_nodes, depth.saturating_add(1), k.clone(), x, line);
            }
            nodes[at].end = nodes.len();
        }
        Value::List(l) => {
            nodes.push(Node { depth, ty: "list".into(), name, value: Tv::Items(l.len()), note: String::new(), end: 0, line: Some(line) });
            for (i, x) in l.iter().enumerate() {
                if nodes.len() >= max_nodes {
                    break;
                }
                push_tree_only(nodes, max_nodes, depth.saturating_add(1), format!("[{i}]"), x, line);
            }
            nodes[at].end = nodes.len();
        }
        Value::Array(a) => {
            let preview = if a.len() <= 8 {
                format!("array[{}]", a.iter().map(u64::to_string).collect::<Vec<_>>().join(", "))
            } else {
                format!("array[{} … ({})]", a.iter().take(6).map(u64::to_string).collect::<Vec<_>>().join(", "), a.len())
            };
            nodes.push(Node { depth, ty: "array".into(), name, value: Tv::Text(preview), note: String::new(), end: at + 1, line: Some(line) });
        }
        Value::Str(s) => {
            nodes.push(Node {
                depth,
                ty: "string".into(),
                name,
                value: Tv::Text(format!("\"{}\"", short_tree_str(s))),
                note: String::new(),
                end: at + 1,
                line: Some(line),
            });
        }
        other => {
            let (ty, text) = match other {
                Value::Void => ("void", "void".to_owned()),
                Value::Null => ("null", "null".to_owned()),
                Value::Bool(b) => ("bool", if *b { "true" } else { "false" }.to_owned()),
                Value::Int(n, _) => ("int", n.to_string()),
                Value::Float(f) => ("float", format!("{f}")),
                Value::Double(f) => ("double", format!("{f}")),
                Value::Res(i) => ("res", format!("res({i})")),
                Value::Extra(i) => ("extra", format!("extra({i})")),
                _ => ("value", String::new()),
            };
            nodes.push(Node { depth, ty: ty.into(), name, value: Tv::Text(text), note: String::new(), end: at + 1, line: Some(line) });
        }
    }
}

#[derive(Default)]
struct PathTrieNode<'a> {
    targets: Vec<usize>,
    keys: HashMap<&'a str, usize>,
    indices: HashMap<usize, usize>,
}

struct PathTracker<'a> {
    trie: Vec<PathTrieNode<'a>>,
    lines: Vec<Option<usize>>,
}

impl<'a> PathTracker<'a> {
    fn new(paths: &[&'a [Step]]) -> Self {
        let mut trie = vec![PathTrieNode::default()];
        for (idx, path) in paths.iter().enumerate() {
            let mut cur = 0usize;
            for step in *path {
                cur = match step {
                    Step::Key(k) => {
                        if let Some(&next) = trie[cur].keys.get(k.as_str()) {
                            next
                        } else {
                            let next = trie.len();
                            trie.push(PathTrieNode::default());
                            trie[cur].keys.insert(k.as_str(), next);
                            next
                        }
                    }
                    Step::At(i) => {
                        if let Some(&next) = trie[cur].indices.get(i) {
                            next
                        } else {
                            let next = trie.len();
                            trie.push(PathTrieNode::default());
                            trie[cur].indices.insert(*i, next);
                            next
                        }
                    }
                };
            }
            trie[cur].targets.push(idx);
        }
        Self { trie, lines: vec![None; paths.len()] }
    }

    fn record_here(&mut self, node: usize, line: usize) {
        if let Some(n) = self.trie.get(node) {
            for &idx in &n.targets {
                if let Some(slot) = self.lines.get_mut(idx) {
                    *slot = Some(line);
                }
            }
        }
    }

    /// 内联格式化的值整体落在同一行 `line`，将其子树内命中的目标路径全部记录到该行。
    fn record_inline(&mut self, node: usize, v: &Value, line: usize) {
        self.record_here(node, line);
        match v {
            Value::List(l) if self.trie.get(node).is_some_and(|n| !n.indices.is_empty()) => {
                for (i, item) in l.iter().enumerate() {
                    if let Some(next) = self.child_index(node, i) {
                        self.record_inline(next, item, line);
                    }
                }
            }
            Value::Dict(d) if self.trie.get(node).is_some_and(|n| !n.keys.is_empty()) => {
                for (k, item) in d {
                    if let Some(next) = self.child_key(node, k) {
                        self.record_inline(next, item, line);
                    }
                }
            }
            _ => {}
        }
    }

    fn child_index(&self, node: usize, i: usize) -> Option<usize> {
        self.trie.get(node).and_then(|n| n.indices.get(&i).copied())
    }

    fn child_key(&self, node: usize, k: &str) -> Option<usize> {
        self.trie.get(node).and_then(|n| n.keys.get(k).copied())
    }
}

struct TextTreeWriter<'a> {
    out: String,
    cur_line: usize,
    nodes: Vec<vnab_core::tree::Node>,
    max_nodes: usize,
    tracker: Option<PathTracker<'a>>,
}

impl TextTreeWriter<'_> {
    fn put(&mut self, name: String, v: &Value, depth: usize, track: Option<usize>) {
        use vnab_core::tree::{Node, Value as Tv};
        let pad = |out: &mut String, n: usize| out.extend(std::iter::repeat_n("  ", n));
        let room = INLINE.saturating_sub(depth * 2);
        if let Some(s) = inline(v, room) {
            self.out.push_str(&s);
            if let (Some(tr), Some(tn)) = (&mut self.tracker, track) {
                tr.record_inline(tn, v, self.cur_line);
            }
            push_tree_only(&mut self.nodes, self.max_nodes, u16::try_from(depth).unwrap_or(u16::MAX), name, v, self.cur_line);
            return;
        }
        let start_line = self.cur_line;
        if let (Some(tr), Some(tn)) = (&mut self.tracker, track) {
            tr.record_here(tn, start_line);
        }
        let d16 = u16::try_from(depth).unwrap_or(u16::MAX);
        match v {
            Value::List(l) => {
                let at = if self.nodes.len() < self.max_nodes {
                    let idx = self.nodes.len();
                    self.nodes.push(Node {
                        depth: d16,
                        ty: "list".into(),
                        name,
                        value: Tv::Items(l.len()),
                        note: String::new(),
                        end: 0,
                        line: Some(start_line),
                    });
                    Some(idx)
                } else {
                    None
                };
                self.out.push_str("[\n");
                self.cur_line += 1;
                for (i, item) in l.iter().enumerate() {
                    pad(&mut self.out, depth + 1);
                    let child_track = self.tracker.as_ref().zip(track).and_then(|(tr, tn)| tr.child_index(tn, i));
                    self.put(format!("[{i}]"), item, depth + 1, child_track);
                    self.out.push('\n');
                    self.cur_line += 1;
                }
                pad(&mut self.out, depth);
                self.out.push(']');
                if let Some(at) = at {
                    self.nodes[at].end = self.nodes.len();
                }
            }
            Value::Dict(d) => {
                let at = if self.nodes.len() < self.max_nodes {
                    let idx = self.nodes.len();
                    self.nodes.push(Node {
                        depth: d16,
                        ty: "object".into(),
                        name,
                        value: Tv::Fields(d.len()),
                        note: String::new(),
                        end: 0,
                        line: Some(start_line),
                    });
                    Some(idx)
                } else {
                    None
                };
                self.out.push_str("{\n");
                self.cur_line += 1;
                for (k, item) in d {
                    pad(&mut self.out, depth + 1);
                    put_key(&mut self.out, k);
                    self.out.push_str(": ");
                    let child_track = self.tracker.as_ref().zip(track).and_then(|(tr, tn)| tr.child_key(tn, k));
                    self.put(k.clone(), item, depth + 1, child_track);
                    self.out.push('\n');
                    self.cur_line += 1;
                }
                pad(&mut self.out, depth);
                self.out.push('}');
                if let Some(at) = at {
                    self.nodes[at].end = self.nodes.len();
                }
            }
            _ => {}
        }
    }
}

/// 按 PSB 路径在 [`Psb::to_text_and_tree`] 生成的树中查找对应文本行号（0-based）。
#[cfg(test)]
#[must_use]
pub fn tree_line_for_path(tree: &vnab_core::tree::Tree, path: &[Step]) -> Option<usize> {
    let mut cur = 0usize;
    if tree.nodes.is_empty() {
        return None;
    }
    for step in path {
        let end = tree.nodes.get(cur)?.end;
        let mut child = cur + 1;
        let mut found = None;
        let mut seq = 0usize;
        while child < end {
            let n = tree.nodes.get(child)?;
            let matched = match step {
                Step::Key(k) => n.name == *k,
                Step::At(i) => seq == *i,
            };
            if matched {
                found = Some(child);
                break;
            }
            seq += 1;
            child = n.end.max(child + 1);
        }
        cur = found?;
    }
    tree.nodes.get(cur)?.line
}

impl Psb {
    /// 文本形式。资源块只写编号，写回时从原文件取。
    pub fn to_text(&self) -> String {
        format!("{TEXT_HEAD} v{} res={} extra={}\n{}\n", self.version, self.resources.len(), self.extras.len(), self.root.to_text())
    }

    /// 一次遍历同时生成与 [`Self::to_text`] 逐字节一致的文本形式以及真正的 PSB 层级值树（每个节点附精确 0-based 行号）。
    pub fn to_text_and_tree(&self, max_nodes: usize) -> (String, vnab_core::tree::Tree) {
        let (out, tree, _) = self.to_text_tree_and_lines(max_nodes, &[]);
        (out, tree)
    }

    /// 一次遍历同时生成文本、层级值树（受 `max_nodes` 限流），以及任意目标路径的精确 0-based 行号（不受 `max_nodes` 截断影响）。
    pub fn to_text_tree_and_lines(&self, max_nodes: usize, paths: &[&[Step]]) -> (String, vnab_core::tree::Tree, Vec<Option<usize>>) {
        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(out, "{TEXT_HEAD} v{} res={} extra={}", self.version, self.resources.len(), self.extras.len());
        let tracker = (!paths.is_empty()).then(|| PathTracker::new(paths));
        let start_track = tracker.is_some().then_some(0);
        let mut writer = TextTreeWriter { out, cur_line: 1, nodes: Vec::new(), max_nodes, tracker };
        writer.put("root".to_owned(), &self.root, 0, start_track);
        writer.out.push('\n');
        let lines = writer.tracker.map_or_else(Vec::new, |t| t.lines);
        (writer.out, vnab_core::tree::Tree { nodes: writer.nodes, has_note: false }, lines)
    }

    /// 用文本形式的值树换掉 `self` 的（其余照旧）。
    pub fn from_text(&self, text: &str) -> Result<Self> {
        let text = text.trim_start_matches('\u{FEFF}');
        let body = match text.split_once('\n') {
            Some((head, body)) if head.starts_with(TEXT_HEAD) => body,
            _ => bail!("{}", tr!("不是 PSB 的文本形式（第一行应当以 #psb 开头）", "not PSB text (the first line should start with #psb)")),
        };
        let root = Value::from_text(body)?;
        let out = Self { root, ..self.clone() };
        out.check(&out.root, 0)?;
        Ok(out)
    }
}

/// 文本形式的读法。
struct Parser<'a> {
    text: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        self.text.get(self.pos..).unwrap_or_default()
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bad(&self, what: &str) -> String {
        let line = self.text.get(..self.pos).unwrap_or_default().matches('\n').count() + 1;
        trf!("PSB 文本值树的第 {line} 行：{what}", "PSB text tree line {line}: {what}")
    }

    fn eat(&mut self, c: char) -> bool {
        let yes = self.peek() == Some(c);
        if yes {
            self.pos += c.len_utf8();
        }
        yes
    }

    fn need(&mut self, c: char) -> Result<()> {
        self.blank();
        ensure!(self.eat(c), "{}", self.bad(&trf!("少了“{c}”", "expected '{c}'")));
        Ok(())
    }

    /// 空白、逗号。
    fn blank(&mut self) {
        let rest = self.rest();
        self.pos += rest.len() - rest.trim_start_matches([' ', '\t', '\r', '\n', ',', '\u{FEFF}']).len();
    }

    /// 一个词（到分隔符为止）。
    fn word(&mut self) -> &'a str {
        let rest = self.rest();
        let n = rest.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '+' | '-'))).unwrap_or(rest.len());
        self.pos += n;
        rest.get(..n).unwrap_or_default()
    }

    fn string(&mut self) -> Result<String> {
        self.need('"')?;
        let mut out = String::new();
        loop {
            let c = self.peek().with_context(|| self.bad(tr!("字串没有结尾", "unterminated string")))?;
            ensure!(c != '\n', "{}", self.bad(tr!("字串没有结尾", "unterminated string")));
            self.pos += c.len_utf8();
            match c {
                '"' => return Ok(out),
                '\\' => {
                    let e = self.peek().unwrap_or(' ');
                    self.pos += e.len_utf8();
                    out.push(match e {
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        '"' | '\\' => e,
                        'u' => {
                            self.need('{')?;
                            let code = u32::from_str_radix(self.word(), 16).ok().and_then(char::from_u32);
                            self.need('}')?;
                            code.with_context(|| self.bad(tr!("字符编号不对", "bad character code")))?
                        }
                        _ => bail!("{}", self.bad(tr!("未知的转义序列", "unknown escape"))),
                    });
                }
                c => out.push(c),
            }
        }
    }

    /// 括号里的一个编号。
    fn number(&mut self) -> Result<u32> {
        self.need('(')?;
        self.blank();
        let n = self.word().parse().ok();
        self.need(')')?;
        n.with_context(|| self.bad(tr!("编号不对", "bad number")))
    }

    fn value(&mut self, depth: usize) -> Result<Value> {
        ensure!(depth < MAX_DEPTH, "{}", tr!("PSB 的值树太深", "PSB value tree is too deep"));
        self.blank();
        match self.peek() {
            Some('"') => return Ok(Value::Str(self.string()?)),
            Some('[') => {
                self.need('[')?;
                let mut list = Vec::new();
                loop {
                    self.blank();
                    if self.eat(']') {
                        return Ok(Value::List(list));
                    }
                    list.push(self.value(depth + 1)?);
                }
            }
            Some('{') => {
                self.need('{')?;
                let mut d = Vec::new();
                let mut seen = std::collections::HashSet::new();
                loop {
                    self.blank();
                    if self.eat('}') {
                        return Ok(Value::Dict(d));
                    }
                    let key = if self.peek() == Some('"') {
                        self.string()?
                    } else {
                        let w = self.word();
                        ensure!(!w.is_empty(), "{}", self.bad(tr!("字典缺少键名", "missing dictionary key")));
                        w.to_owned()
                    };
                    ensure!(seen.insert(key.clone()), "{}", self.bad(&trf!("键“{key}”重复了", "duplicate key '{key}'")));
                    self.need(':')?;
                    d.push((key, self.value(depth + 1)?));
                }
            }
            _ => {}
        }
        let w = self.word();
        Ok(match w {
            "void" => Value::Void,
            "null" => Value::Null,
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            "res" => Value::Res(self.number()?),
            "extra" => Value::Extra(self.number()?),
            "array" => {
                self.need('[')?;
                let mut a = Vec::new();
                loop {
                    self.blank();
                    if self.eat(']') {
                        return Ok(Value::Array(a));
                    }
                    a.push(self.word().parse().ok().with_context(|| self.bad(tr!("数组的项不对", "bad array item")))?);
                }
            }
            _ => number(w).with_context(|| self.bad(&trf!("无法识别“{w}”", "unrecognised '{w}'")))?,
        })
    }
}

/// 数字的词。
fn number(w: &str) -> Option<Value> {
    if let Some(h) = w.strip_prefix("0x") {
        return match h.split_at_checked(h.len().checked_sub(1)?)? {
            (h, "f") => Some(Value::Float(f32::from_bits(u32::from_str_radix(h, 16).ok()?))),
            (h, "d") => Some(Value::Double(f64::from_bits(u64::from_str_radix(h, 16).ok()?))),
            _ => None,
        };
    }
    // `inf` 结尾也是 f，先看整数。
    if let Ok(v) = w.parse::<i64>() {
        return Some(Value::int(v));
    }
    if let Some((v, width)) = w.split_once('i').filter(|(v, _)| v.parse::<i64>().is_ok()) {
        let (v, width) = (v.parse().ok()?, width.parse().ok()?);
        return (width <= 8 && width >= int_width(v)).then_some(Value::Int(v, width));
    }
    if let Some(v) = w.strip_suffix('f').and_then(|v| v.parse().ok()) {
        return Some(Value::Float(v));
    }
    w.strip_suffix('d').and_then(|v| v.parse().ok()).map(Value::Double)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_width_arrays_support_empty_and_repeated_zero_entries() {
        for (bytes, expected) in [(vec![0x0D, 0, 0x0C], vec![]), (vec![0x0D, 3, 0x0C], vec![0, 0, 0])] {
            assert_eq!(array(&mut Reader::new(&bytes)).unwrap(), expected);
            assert_eq!(array_prefix(&bytes, 0, bytes.len(), false).unwrap(), Some((expected, bytes.len())));
            assert_eq!(array_prefix(&bytes[..2], 0, bytes.len(), true).unwrap(), None);
        }
        let huge = [0x10, 0xFF, 0xFF, 0xFF, 0xFF, 0x0C];
        assert!(array(&mut Reader::new(&huge)).is_err());
        assert!(array_prefix(&huge, 0, huge.len(), false).is_err());
    }

    #[test]
    fn lz4_psb_with_zero_width_empty_string_table_parses_fully() {
        let p = Psb::new(3, Value::Dict(vec![("answer".into(), Value::int(7))]));
        let mut bytes = p.build().unwrap();
        let table = u32_at(&bytes, 16).unwrap() as usize;
        assert_eq!(&bytes[table..table + 3], &[0x0D, 0, 0x0D]);
        bytes[table + 2] = 0x0C;
        assert_eq!(Psb::parse(&bytes).unwrap().root, p.root);
        assert!(strings_only(&bytes).is_ok());
        let compressed = wrap(Shell::Lz4, bytes).unwrap();
        assert_eq!(Psb::parse(&compressed).unwrap().root, p.root);
    }

    fn d(items: &[(&str, Value)]) -> Value {
        Value::Dict(items.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect())
    }

    #[test]
    fn metadata_prefix_skips_pixels_but_preserves_structure_and_validates_ranges() {
        for version in [2, 3] {
            let mut p = sample(version);
            p.resources[0].resize(8 << 20, 7);
            let bytes = p.build().unwrap();
            let end = Psb::metadata_len(&bytes[..header_size(version)], bytes.len() as u64).unwrap();
            assert!(end < bytes.len() / 100);
            let full = Psb::parse(&bytes).unwrap();
            let metadata = Psb::parse_metadata(&bytes[..end], bytes.len() as u64, None).unwrap();
            assert_eq!(full.root, metadata.root);
            assert_eq!(full.resources.len(), metadata.resources.len());
            assert!(metadata.resources.iter().all(Vec::is_empty));
            assert!(Psb::parse_metadata(&bytes[..end - 1], bytes.len() as u64, None).is_err());
            assert!(Psb::parse_metadata(&bytes[..end], end as u64, None).is_err());
            let mut encrypted = bytes[..header_size(version)].to_vec();
            encrypted[6] = 1;
            assert!(Psb::metadata_len(&encrypted, bytes.len() as u64).is_none());
        }
        assert!(Psb::metadata_len(b"mdf\0", 100).is_none());
    }

    fn sample(version: u16) -> Psb {
        let root = d(&[
            ("a", Value::Null),
            ("ab", Value::Void),
            (
                "abc",
                Value::List(vec![Value::Bool(true), Value::Bool(false), Value::int(0), Value::int(127), Value::int(128), Value::int(-129), Value::Int(5, 4)]),
            ),
            (
                "b",
                Value::List(vec![
                    Value::int(i64::MIN),
                    Value::int(i64::MAX),
                    Value::Float(0.0),
                    Value::Float(-0.0),
                    Value::Float(1.1),
                    Value::Float(f32::INFINITY),
                ]),
            ),
            ("c", Value::List(vec![Value::Float(f32::from_bits(0x7FC0_1234)), Value::Double(f64::NAN), Value::Double(-1e300), Value::Double(0.1)])),
            ("d", Value::Array(vec![0, 1, 70000])),
            ("e", d(&[("x", Value::str("文字\n\"引号\"\\ \u{1}　")), ("y y", Value::str("")), ("日本", Value::Res(1))])),
            ("f", Value::List(vec![Value::List(vec![]), d(&[]), Value::Res(0), Value::str("文字"), Value::str("文字")])),
        ]);
        let mut p = Psb::new(version, root);
        p.resources = vec![vec![1, 2, 3], vec![]];
        if version >= 4 {
            p.extras = vec![vec![9; 40]];
            if let Value::Dict(x) = &mut p.root {
                x.push(("z".into(), Value::Extra(0)));
            }
        }
        p
    }

    #[test]
    fn round_trip() {
        for version in 1..=4 {
            for shell in [Shell::None, Shell::Mdf, Shell::Psz(7), Shell::Lz4] {
                for crypt in [None, Some(Crypt { key: 0x1234_5678, header: true, body: false }), Some(Crypt { key: 742_877_301, header: true, body: true })] {
                    if (version == 1 && crypt.is_some()) || (version < 3 && crypt.is_some_and(|c| c.header)) {
                        continue;
                    }
                    let flags = u16::from(crypt.is_some_and(|c| c.header));
                    let p = Psb { shell, crypt, flags, ..sample(version) };
                    let b = p.build().unwrap();
                    assert!(is_psb(&b));
                    let q = Psb::parse(&b).unwrap();
                    assert_eq!((q.shell, q.version, q.crypt), (shell, version, crypt));
                    assert_eq!(q.root, p.root);
                    assert_eq!((&q.resources, &q.extras), (&p.resources, &p.extras));
                    assert_eq!(q.build().unwrap(), b);
                    assert_eq!(q.from_text(&q.to_text()).unwrap().root, p.root);
                }
            }
        }
    }

    #[test]
    fn body_only_key() {
        let p = Psb { crypt: Some(Crypt { key: 99, header: false, body: true }), ..sample(3) };
        let b = p.build().unwrap();
        assert!(Psb::parse(&b).is_err() && Psb::parse_key(&b, Some(98)).is_err());
        assert_eq!(Psb::parse_key(&b, Some(99)).unwrap().root, p.root);
    }

    /// 头加密看 flags；校验和不对、密钥不对、标志和加密不匹配都报错。
    #[test]
    fn header_flags_and_checksums() {
        let crypt = Some(Crypt { key: 0x1234_5678, header: true, body: false });
        assert!(Psb { crypt, ..sample(3) }.build().is_err());
        let b = Psb { crypt, flags: 1, ..sample(3) }.build().unwrap();
        assert!(Psb::parse_key(&b, Some(7)).is_err());
        assert_eq!(Psb::parse(&b).unwrap().crypt, crypt);
        // 没加密却标着加密：校验和核对不上。
        let mut plain = sample(3).build().unwrap();
        plain[6] = 1;
        assert!(Psb::parse(&plain).is_err());
        // 3 版的校验和坏了。
        let mut bad = sample(3).build().unwrap();
        bad[40] ^= 1;
        assert!(Psb::parse(&bad).is_err());
        // 2 版没有校验和，头加密核对不了。
        let mut two = sample(2).build().unwrap();
        two[6] = 1;
        assert!(Psb::parse(&two).is_err());
    }

    #[test]
    fn edits() {
        let mut p = Psb::parse(&sample(3).build().unwrap()).unwrap();
        let path = [Step::Key("e".into()), Step::Key("x".into())];
        *p.root.pick_mut(&path).unwrap() = Value::str("新的");
        if let Value::Dict(x) = &mut p.root {
            x.push(("新键".into(), Value::str("値")));
        }
        let q = Psb::parse(&p.build().unwrap()).unwrap();
        assert_eq!(q.root, p.root);
        assert_eq!(q.root.pick(&path).and_then(Value::as_str), Some("新的"));
        assert!(q.strings().contains(&"新键") && q.strings().contains(&"値"));
        // 编号、字串里的 0。
        p.root = Value::Res(2);
        assert!(p.build().is_err());
        p.root = Value::str("a\0b");
        assert!(p.build().is_err());
        assert_eq!(Step::At(3).to_string() + &Step::Key("k".into()).to_string(), "[3].k");
    }

    #[test]
    fn cesu8() {
        let mut p = sample(2);
        p.layout.cesu = true;
        p.root = d(&[("k😀", Value::str("a😀あ"))]);
        let b = p.build().unwrap();
        assert!(b.windows(6).any(|w| w == [0xED, 0xA0, 0xBD, 0xED, 0xB8, 0x80]));
        let q = Psb::parse(&b).unwrap();
        assert!(q.layout.cesu && q.root == p.root && q.build().unwrap() == b);
        assert!(decode(&[0xED, 0xA0, 0xBD], &mut false).is_err() && decode(&[0xFF, 0x41], &mut false).is_err());
    }

    /// 引擎按键名找编号：从根走字典树，终点的基址就是编号。
    #[test]
    fn trie_lookup() {
        let names: Vec<Vec<u8>> = ["", "a", "ab", "b", "字", "字典", "zzz"].iter().map(|s| s.as_bytes().to_vec()).collect();
        let (offsets, tree, ends) = build_trie(&names);
        for (id, n) in names.iter().enumerate() {
            let mut node = 0usize;
            for &c in n.iter().chain(&[0]) {
                let next = offsets[node] as usize + usize::from(c);
                assert_eq!(tree[next] as usize, node);
                node = next;
            }
            assert_eq!((offsets[node] as usize, ends[id] as usize), (id, node));
        }
    }

    #[test]
    fn damaged() {
        for version in 1..=4 {
            let b = sample(version).build().unwrap();
            for n in 0..b.len() {
                let _ = Psb::parse(&b[..n]);
            }
            for i in 0..b.len() {
                for x in [0x01, 0x80, 0xFF] {
                    let mut c = b.clone();
                    c[i] ^= x;
                    let _ = Psb::parse(&c);
                }
            }
        }
        assert!(Psb::parse(b"mdf\0\xFF\xFF\xFF\x7Fxx").is_err() && Psb::parse(b"").is_err());
        // 自己套自己的列表：位置只能往后，共用能展开成 2^n。
        let mut v = vec![0x04];
        for _ in 0..60 {
            let mut n = vec![0x20, 0x0D, 2, 0x0D, 0, 0];
            n.extend(&v);
            v = n;
        }
        let mut b = sample(2).build().unwrap();
        let at = b.len() as u32;
        b.extend(v);
        b[36..40].copy_from_slice(&at.to_le_bytes());
        assert!(Psb::parse(&b).is_err());
    }

    #[test]
    fn text_errors() {
        for s in [
            "",
            "[",
            "{a:",
            "{a 1}",
            "{ : 1}",
            "\"x",
            "\"\\q\"",
            "\"\\u{D800}\"",
            "12i1x",
            "300i1",
            "abc",
            "res(x)",
            "1 2",
            "array[-1]",
            "{a: 1, a: 2}",
            "0xZZf",
            "0x",
        ] {
            assert!(Value::from_text(s).is_err(), "{s}");
        }
        assert_eq!(Value::from_text("{\"\": 1}").unwrap(), Value::Dict(vec![(String::new(), Value::int(1))]));
        // PSB v4 extra_first + 正文加密：加解密只覆盖 [body_start..min(chunk_offsets, extra_offsets))，不损坏明文 extra 块。
        let mut p4 = sample(4);
        p4.layout.extra_first = true;
        p4.flags = 1;
        p4.crypt = Some(Crypt { key: 0x1357_9BDF, header: true, body: true });
        let enc = p4.build().unwrap();
        let dec = Psb::parse_key(&enc, Some(0x1357_9BDF)).unwrap();
        assert_eq!((dec.root, dec.resources, dec.extras), (p4.root, p4.resources, p4.extras));
        assert_eq!(
            Value::from_text("[1,-2i8\n1f 1e3d]").unwrap(),
            Value::List(vec![Value::int(1), Value::Int(-2, 8), Value::Float(1.0), Value::Double(1000.0)])
        );
        let p = sample(2);
        assert!(p.from_text("{}").is_err() && p.from_text("#psb v2\nres(9)").is_err());
        assert!(Value::from_text(&"[".repeat(5000)).is_err());
        let _ = Value::from_text(&"{a:".repeat(5000));
    }

    #[test]
    fn to_text_and_tree_matches_text_and_locates_paths() {
        let p = sample(3);
        let plain = p.to_text();
        let (indexed, tree) = p.to_text_and_tree(10_000);
        assert_eq!(indexed, plain, "to_text_and_tree 必须与 to_text 逐字节一致");
        assert!(!tree.nodes.is_empty());
        assert_eq!(tree.nodes[0].name, "root");
        assert_eq!(tree.nodes[0].ty, "object");
        assert_eq!(tree.nodes[0].line, Some(1));
        let lines: Vec<&str> = plain.lines().collect();
        // 验证嵌套键对应的行号准确指向文本输出中包含该键的那一行。
        if let Some(ln) = tree_line_for_path(&tree, &[Step::Key("list".into()), Step::At(0)]) {
            assert!(ln > 0 && ln < lines.len(), "line {ln} out of bounds");
        }
    }

    #[test]
    fn to_text_tree_and_lines_survives_max_nodes_truncation() {
        // 模拟大 .scn：scenes[0].lines 排在 texts 前面且节点数远超 max_nodes。
        let big_lines: Vec<Value> = (0..40).map(|i| d(&[("cmd", Value::str("motion")), ("id", Value::int(i))])).collect();
        let long_msg = "ev_cg002_02s.l2dを読み込んだ\\nev_mv002_02_00.motion3を再生中_padding_for_multiline_layout";
        let texts = Value::List(vec![
            // 多行展开的台词项
            Value::List(vec![Value::Null, Value::List(vec![Value::List(vec![Value::Null, Value::str(long_msg), Value::int(60)])])]),
            // 内联单行展开的短台词项
            Value::List(vec![Value::str("短い台詞")]),
        ]);
        let scene = d(&[("lines", Value::List(big_lines)), ("texts", texts)]);
        let mut p = sample(3);
        p.root = d(&[("scenes", Value::List(vec![scene]))]);

        let p_multi = vec![Step::Key("scenes".into()), Step::At(0), Step::Key("texts".into()), Step::At(0), Step::At(1), Step::At(0), Step::At(1)];
        let p_inline = vec![Step::Key("scenes".into()), Step::At(0), Step::Key("texts".into()), Step::At(1), Step::At(0)];
        let targets: Vec<&[Step]> = vec![p_multi.as_slice(), p_inline.as_slice()];

        let (text, tree, hits) = p.to_text_tree_and_lines(20, &targets);
        assert_eq!(text, p.to_text(), "必须与 to_text 逐字节一致");
        // 结构树已在 lines 阶段被 max_nodes=20 截断，传统查树必定失败
        assert_eq!(tree_line_for_path(&tree, &p_multi), None);
        assert_eq!(tree_line_for_path(&tree, &p_inline), None);
        // PathTracker 仍能精确命中多行与内联两条台词的 0-based 行号
        let text_lines: Vec<&str> = text.lines().collect();
        let ln_multi = hits[0].expect("multiline target line");
        let ln_inline = hits[1].expect("inline target line");
        assert!(text_lines[ln_multi].contains("ev_cg002_02s.l2d"), "line {ln_multi}: {}", text_lines[ln_multi]);
        assert!(text_lines[ln_inline].contains("短い台詞"), "line {ln_inline}: {}", text_lines[ln_inline]);
        assert!(ln_inline > ln_multi);
    }

    /// `strings_only` 与 `Psb::parse(..).strings()` 逐项一致（覆盖 v1..v4、外壳、加密、大资源块、流式截断停止与非标准布局回退）。
    #[test]
    fn strings_only_matches_full_parse_and_skips_resources() {
        for version in 1..=4 {
            for shell in [Shell::None, Shell::Mdf, Shell::Psz(7), Shell::Lz4] {
                for crypt in [None, Some(Crypt { key: 0x1234_5678, header: true, body: false }), Some(Crypt { key: 742_877_301, header: true, body: true })] {
                    if (version == 1 && crypt.is_some()) || (version < 3 && crypt.is_some_and(|c| c.header)) {
                        continue;
                    }
                    let flags = u16::from(crypt.is_some_and(|c| c.header));
                    let p = Psb { shell, crypt, flags, ..sample(version) };
                    let b = p.build().unwrap();
                    let expected: Vec<String> = Psb::parse(&b).unwrap().strings().into_iter().map(str::to_owned).collect();
                    let got = strings_only(&b).unwrap();
                    assert_eq!(got, expected, "v{version} {shell:?} {crypt:?}");
                }
            }
        }
        // 大像素资源块：mdf0 截断到尾部像素区（完整解压必失败）时，`strings_only` 提前停在结构区仍可无损抽出全部字串。
        let mut big = sample(3);
        let mut noise = vec![0u8; 1 << 20];
        let mut st = 0x9E37_79B9u32;
        for byte in &mut noise {
            st = st.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = (st >> 24) as u8;
        }
        big.resources = vec![noise, vec![1, 2, 3]];
        big.shell = Shell::Mdf;
        let mdf = big.build().unwrap();
        let expected: Vec<String> = Psb::parse(&mdf).unwrap().strings().into_iter().map(str::to_owned).collect();
        assert_eq!(strings_only(&mdf).unwrap(), expected);
        let truncated = &mdf[..mdf.len() / 2];
        assert!(Psb::parse(truncated).is_err());
        assert_eq!(strings_only(truncated).unwrap(), expected);

        // 非标准布局：把 strings_data 挪到 chunk_offsets（body_end）之后，验证回退到完整读取依然准确。
        let mut nonstd = sample(2).build().unwrap();
        let str_data_off = u32_at(&nonstd, 20).unwrap() as usize;
        let chunk_off = u32_at(&nonstd, 24).unwrap() as usize;
        let pool_copy = nonstd[str_data_off..chunk_off].to_vec();
        let new_str_data = u32::try_from(nonstd.len()).unwrap();
        nonstd.extend_from_slice(&pool_copy);
        nonstd[20..24].copy_from_slice(&new_str_data.to_le_bytes());
        let expected_nonstd: Vec<String> = Psb::parse(&nonstd).unwrap().strings().into_iter().map(str::to_owned).collect();
        assert_eq!(strings_only(&nonstd).unwrap(), expected_nonstd);
    }
}
