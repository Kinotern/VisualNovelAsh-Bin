//! 存档（`save\*.sd`，YSSD）。
//!
//! ```text
//! 'YSSD'  u32 版本(480)  u32 块数  u32 1024  u32[1024] 各编号(DNO)的块的位置（0 = 没有）
//! 块：u32 编号  u8 种类  u8  u16 变量编号  u32 存长  u32 原长  压缩数据
//! 种类 0 变量：i32 类型  u32 维数  u32[维数]  u32 字节数  数据（整数、浮点各 8 字节；字符串 u32 长度 + 字节）
//! 种类 1 图片：u32 头长  u32 像素字节数  头（引擎的图像对象）  BGRA 像素
//! 种类 2 一组变量：一个接一个 { u8 u8 u16 变量编号  u32 存长  u32 原长  压缩数据 }，各是一个种类 0
//! 编号 1024（内存存档）：500 个 { u32 原长  u32 存长  压缩数据 }，每个解开又是一个 YSSD
//! ```
//!
//! 依据：555 版 exe 0x44B5EC（SAVE）、0x44CA99 / 0x44CFE9（写变量、图片）、0x44D5F4（内存存档）、
//! 0x444788（LOAD）、0x445789、0x445588、0x4453B0。变量、图片、内存存档各用 zlib 还是 Snappy 是编译选项，
//! 存档里没写：zlib 的数据自带 Adler-32，解得开、长度对就是 zlib，别的只有 Snappy。图片头 482 / 494 版 1600 字节、554 / 555 版 1680 字节，原样保留。
//!
//! 导出成 `save.toml`（变量，只写不是 0 / 空串的）、`<编号>.png`、`mem\<槽>\`（内存存档）；写回时只重新压缩改过的块，
//! 其余原样搬，没改时逐字节相同。

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use vnab_core::encoding::{self, Codepage};

use crate::images::{self, Image};
use crate::io::{Reader, u32_at};
use crate::ypf::Codec;

pub const MAGIC: &[u8; 4] = b"YSSD";
/// 引擎只认这个版本（0x444788）。
const VERSION: u32 = 480;
// EUPHORIA HD's native save files use the same block layout with version 312.
const EARLY_VERSION: u32 = 312;
const SLOTS: usize = 1024;
const HEADER: usize = 16 + SLOTS * 4;
/// 内存存档的编号。
const MEMORY: u32 = 1024;

/// 一段压缩数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packed {
    pub data: Vec<u8>,
    pub raw: u32,
}

impl Packed {
    /// 解开，连同用的压缩算法。
    pub fn open(&self) -> Result<(Vec<u8>, Codec)> {
        let n = self.raw as usize;
        if let Ok(out) = crate::ypf::inflate(&self.data, n, Codec::Zlib) {
            return Ok((out, Codec::Zlib));
        }
        crate::ypf::inflate(&self.data, n, Codec::Snappy).map(|out| (out, Codec::Snappy)).context(tr!("存档的压缩数据无法解压", "cannot decompress save data"))
    }

    /// 仅解开头 `limit` 字节（zlib / Snappy 流式前缀解码，失败时回退全量解压）。
    fn head(&self, limit: usize) -> Result<Vec<u8>> {
        let want = limit.min(self.raw as usize);
        if want == 0 {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(want);
        if flate2::read::ZlibDecoder::new(self.data.as_slice()).take(want as u64).read_to_end(&mut out).is_ok() && out.len() == want {
            return Ok(out);
        }
        if let Some(out) = crate::ypf::snappy_head(&self.data, self.raw as usize, want) {
            return Ok(out);
        }
        let mut full = self.open()?.0;
        full.truncate(want);
        Ok(full)
    }

    fn pack(raw: &[u8], codec: Codec) -> Result<Self> {
        let data = crate::ypf::deflate_with(raw, codec, flate2::Compression::best())?;
        Ok(Self { data, raw: u32::try_from(raw.len())? })
    }

    /// 换内容；和原来一样就不动（不重新压缩）。
    fn replace(&mut self, new: &[u8]) -> Result<bool> {
        let (old, codec) = self.open()?;
        if old == new {
            return Ok(false);
        }
        *self = Self::pack(new, codec)?;
        Ok(true)
    }
}

/// 一个变量的值。
#[derive(Debug, Clone, PartialEq)]
pub enum Values {
    Int(Vec<i64>),
    /// 浮点的位。
    Float(Vec<u64>),
    Text(Vec<Vec<u8>>),
}

/// 一个变量。
#[derive(Debug, Clone, PartialEq)]
pub struct Variable {
    pub dims: Vec<u32>,
    pub values: Values,
}

impl Variable {
    /// 解析；写回来不一样的（不该有）当看不懂处理。
    pub fn parse(b: &[u8]) -> Result<Self> {
        let mut r = Reader::new(b);
        let (ty, n) = (r.u32()?, r.size()?);
        // 引擎的上限（0x445789）。
        ensure!(n <= 8, "{}", tr!("变量的维数不对", "bad dimension count"));
        let dims = (0..n).map(|_| r.u32()).collect::<Result<Vec<_>>>()?;
        r.u32()?;
        let count = dims.iter().try_fold(1usize, |a, d| a.checked_mul(*d as usize)).context(tr!("变量太大", "the variable is too large"))?;
        let values = match ty {
            1 => Values::Int((0..count).map(|_| Ok(r.u64()? as i64)).collect::<Result<_>>()?),
            2 => Values::Float((0..count).map(|_| r.u64()).collect::<Result<_>>()?),
            3 => Values::Text(
                (0..count)
                    .map(|_| {
                        let n = r.size()?;
                        Ok(r.take(n)?.to_vec())
                    })
                    .collect::<Result<_>>()?,
            ),
            t => bail!("{}", trf!("未知的变量类型 {t}", "unknown variable type {t}")),
        };
        let v = Self { dims, values };
        ensure!(v.build()? == b, "{}", tr!("变量的布局无法识别", "unknown variable layout"));
        Ok(v)
    }

    pub fn build(&self) -> Result<Vec<u8>> {
        let (ty, data) = match &self.values {
            Values::Int(v) => (1u32, v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>()),
            Values::Float(v) => (2, v.iter().flat_map(|x| x.to_le_bytes()).collect()),
            Values::Text(v) => {
                let mut o = Vec::new();
                for s in v {
                    o.extend(u32::try_from(s.len())?.to_le_bytes());
                    o.extend(s);
                }
                (3, o)
            }
        };
        let mut o = ty.to_le_bytes().to_vec();
        o.extend(u32::try_from(self.dims.len())?.to_le_bytes());
        self.dims.iter().for_each(|d| o.extend(d.to_le_bytes()));
        o.extend(u32::try_from(data.len())?.to_le_bytes());
        o.extend(data);
        Ok(o)
    }

    /// 名字的符号（脚本里的写法：`$` 字符串、`@` 数值）。
    fn sigil(&self) -> char {
        if matches!(self.values, Values::Text(_)) { '$' } else { '@' }
    }

    fn kind(&self) -> &'static str {
        match self.values {
            Values::Int(_) => "int",
            Values::Float(_) => "float",
            Values::Text(_) => "str",
        }
    }

    /// 文本里的说明（写回时核对）。
    fn describe(&self, id: u16) -> String {
        let dims: Vec<String> = self.dims.iter().map(u32::to_string).collect();
        format!("id = \"{}{id}\"\ntype = \"{}\"\ndims = [{}]", self.sigil(), self.kind(), dims.join(", "))
    }

    /// 第 `i` 个元素的下标写法；没有维数的是 `value`。
    fn key(&self, mut i: usize) -> String {
        if self.dims.is_empty() {
            return "value".to_owned();
        }
        let mut idx: Vec<String> = Vec::new();
        for d in self.dims.iter().rev() {
            let d = (*d as usize).max(1);
            idx.push((i % d).to_string());
            i /= d;
        }
        idx.reverse();
        idx.join(",")
    }

    /// 下标写法 → 第几个元素。
    fn index(&self, key: &str) -> Option<usize> {
        if self.dims.is_empty() {
            return (key == "value").then_some(0);
        }
        let parts: Vec<usize> = key.split(',').map(|p| p.trim().parse().ok()).collect::<Option<_>>()?;
        if parts.len() != self.dims.len() {
            return None;
        }
        let mut at = 0usize;
        for (p, d) in parts.iter().zip(&self.dims) {
            if *p >= *d as usize {
                return None;
            }
            at = at.checked_mul(*d as usize)?.checked_add(*p)?;
        }
        Some(at)
    }

    /// 写成 `[var.values]` 的内容：只写不是 0 / 空串的。
    fn write(&self, o: &mut String, cp: Codepage) {
        match &self.values {
            Values::Int(v) => {
                for (i, x) in v.iter().enumerate().filter(|(_, x)| **x != 0) {
                    let _ = writeln!(o, "\"{}\" = {x}", self.key(i));
                }
            }
            Values::Float(v) => {
                for (i, x) in v.iter().enumerate().filter(|(_, x)| **x != 0) {
                    let f = f64::from_bits(*x);
                    let _ = match f.is_finite() {
                        true => writeln!(o, "\"{}\" = {f:?}", self.key(i)),
                        false => writeln!(o, "\"{}\" = \"0x{x:016X}\"", self.key(i)),
                    };
                }
            }
            Values::Text(v) => {
                for (i, x) in v.iter().enumerate().filter(|(_, x)| !x.is_empty()) {
                    let _ = writeln!(o, "\"{}\" = {}", self.key(i), toml::Value::String(encoding::decode(x, cp)));
                }
            }
        }
    }

    /// 按 `[var.values]` 的内容填值（没写的是 0 / 空串）。
    fn read(&mut self, t: &toml::Table, cp: Codepage) -> Result<()> {
        let blank = match &self.values {
            Values::Int(v) => Values::Int(vec![0; v.len()]),
            Values::Float(v) => Values::Float(vec![0; v.len()]),
            Values::Text(v) => Values::Text(vec![Vec::new(); v.len()]),
        };
        self.values = blank;
        let dims = self.dims.iter().map(u32::to_string).collect::<Vec<_>>().join("×");
        for (k, v) in t {
            let i = self.index(k).with_context(|| trf!("下标 {k} 超出范围 — 维数是 {dims}", "index {k} is out of range — the dimensions are {dims}"))?;
            let bad = || trf!("{k} 的值 {v} 类型不对", "value {v} of {k} has the wrong type");
            match &mut self.values {
                Values::Int(d) => *d.get_mut(i).with_context(bad)? = v.as_integer().with_context(bad)?,
                Values::Float(d) => {
                    let bits = match v {
                        toml::Value::Float(f) => f.to_bits(),
                        toml::Value::Integer(n) => (*n as f64).to_bits(),
                        toml::Value::String(s) => u64::from_str_radix(s.trim_start_matches("0x"), 16).with_context(bad)?,
                        _ => bail!("{}", bad()),
                    };
                    *d.get_mut(i).with_context(bad)? = bits;
                }
                Values::Text(d) => {
                    let s = encoding::encode(v.as_str().with_context(bad)?, cp)?;
                    // 引擎的上限（0x445789）。
                    ensure!(s.len() <= 4096, "{}", trf!("{k}：字符串超过 4096 字节", "{k}: the string exceeds 4096 bytes"));
                    ensure!(!s.contains(&0), "{}", bad());
                    *d.get_mut(i).with_context(bad)? = s;
                }
            }
        }
        Ok(())
    }
}

/// 一组变量里的一个。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    head: [u8; 2],
    pub id: u16,
    pub packed: Packed,
}

/// 内存存档的一个槽。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    raw: u32,
    /// 原长是 0 时这里的长度没有意义，但要原样留着。
    stored: u32,
    data: Vec<u8>,
}

/// 块的内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    Variable(Packed),
    Image(Packed),
    Group { raw: u32, members: Vec<Member> },
    Memory { raw: u32, slots: Vec<Slot> },
}

/// 一个块。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub dno: u32,
    kind: u8,
    flag: u8,
    pub id: u16,
    pub body: Body,
}

/// 一个存档。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Save {
    version: u32,
    count: u32,
    limit: u32,
    /// 各编号指着第几个块。
    table: Vec<Option<usize>>,
    pub blocks: Vec<Block>,
}

pub fn is_save(b: &[u8]) -> bool {
    b.starts_with(MAGIC)
}

fn group(data: &[u8]) -> Result<Vec<Member>> {
    let mut r = Reader::new(data);
    let mut out = Vec::new();
    while r.remaining() > 0 {
        let head = [r.u8()?, r.u8()?];
        let (id, n, raw) = (r.u16()?, r.size()?, r.u32()?);
        out.push(Member { head, id, packed: Packed { data: r.take(n)?.to_vec(), raw } });
    }
    Ok(out)
}

fn memory(data: &[u8]) -> Result<Vec<Slot>> {
    let mut r = Reader::new(data);
    let mut out = Vec::new();
    while r.remaining() > 0 {
        let (raw, stored) = (r.u32()?, r.u32()?);
        let data = if raw > 0 { r.take(stored as usize)?.to_vec() } else { Vec::new() };
        out.push(Slot { raw, stored, data });
    }
    Ok(out)
}

impl Save {
    /// 变量、图片块用的压缩（编译选项，存档里没写：zlib 自带 Adler-32，解得开就是 zlib），去掉重复；解不开的不算。
    /// 变量与图片各自是全局编译选项，找到所需块即可早退，避免全量解压。
    pub fn codecs(&self) -> Vec<Codec> {
        let mut out = Vec::new();
        let (mut var_done, mut img_done) = (false, false);
        for b in &self.blocks {
            let (p, done) = match &b.body {
                Body::Variable(p) if !var_done => (p, &mut var_done),
                Body::Group { members, .. } if !var_done => match members.first() {
                    Some(m) => (&m.packed, &mut var_done),
                    None => continue,
                },
                Body::Image(p) if !img_done => (p, &mut img_done),
                _ => continue,
            };
            if let Ok((_, c)) = p.open() {
                *done = true;
                if !out.contains(&c) {
                    out.push(c);
                    if out.len() == 2 {
                        break;
                    }
                }
            }
            if var_done && img_done {
                break;
            }
        }
        out
    }
}

impl Save {
    pub fn parse(b: &[u8]) -> Result<Self> {
        ensure!(is_save(b), "{}", tr!("不是 YSSD 存档", "not a YSSD save"));
        let version = u32_at(b, 4).unwrap_or(0);
        ensure!(matches!(version, VERSION | EARLY_VERSION), "{}", trf!("不支持的存档版本 {version}", "unsupported save version {version}"));
        let mut r = Reader::new(b);
        r.take(8)?;
        let (count, limit) = (r.u32()?, r.u32()?);
        let offsets = (0..SLOTS).map(|_| r.u32()).collect::<Result<Vec<_>>>()?;
        let mut at: Vec<usize> = Vec::new();
        let mut blocks = Vec::new();
        while r.remaining() > 0 {
            at.push(r.pos());
            let dno = r.u32()?;
            let (kind, flag, id) = (r.u8()?, r.u8()?, r.u16()?);
            let (n, raw) = (r.size()?, r.u32()?);
            let data = r.take(n).with_context(|| trf!("编号 {dno} 的块", "block {dno}"))?;
            let body = match kind {
                _ if dno == MEMORY => Body::Memory { raw, slots: memory(data)? },
                0 => Body::Variable(Packed { data: data.to_vec(), raw }),
                1 => Body::Image(Packed { data: data.to_vec(), raw }),
                2 => Body::Group { raw, members: group(data)? },
                k => bail!("{}", trf!("未知的存档块种类 {k}", "unknown save block kind {k}")),
            };
            blocks.push(Block { dno, kind, flag, id, body });
        }
        let table = offsets
            .iter()
            .map(|&o| match o as usize {
                0 => Ok(None),
                o => at
                    .iter()
                    .position(|a| *a == o)
                    .map(Some)
                    .with_context(|| trf!("存档的块表指到了块外（0x{o:X}）", "the block table points outside a block (0x{o:X})")),
            })
            .collect::<Result<Vec<_>>>()?;
        let s = Self { version, count, limit, table, blocks };
        ensure!(s.build()? == b, "{}", tr!("存档的布局无法识别（无法按原样写回）", "unknown save layout (does not rebuild identically)"));
        Ok(s)
    }

    pub fn build(&self) -> Result<Vec<u8>> {
        let mut body = Vec::new();
        let mut at = Vec::with_capacity(self.blocks.len());
        for b in &self.blocks {
            at.push(HEADER + body.len());
            let (raw, data) = match &b.body {
                Body::Variable(p) | Body::Image(p) => (p.raw, p.data.clone()),
                Body::Group { raw, members } => {
                    let mut o = Vec::new();
                    for m in members {
                        o.extend(m.head);
                        o.extend(m.id.to_le_bytes());
                        o.extend(u32::try_from(m.packed.data.len())?.to_le_bytes());
                        o.extend(m.packed.raw.to_le_bytes());
                        o.extend(&m.packed.data);
                    }
                    (*raw, o)
                }
                Body::Memory { raw, slots } => {
                    let mut o = Vec::new();
                    for s in slots {
                        o.extend(s.raw.to_le_bytes());
                        o.extend(s.stored.to_le_bytes());
                        o.extend(&s.data);
                    }
                    (*raw, o)
                }
            };
            body.extend(b.dno.to_le_bytes());
            body.extend([b.kind, b.flag]);
            body.extend(b.id.to_le_bytes());
            body.extend(u32::try_from(data.len())?.to_le_bytes());
            body.extend(raw.to_le_bytes());
            body.extend(data);
        }
        let mut o = MAGIC.to_vec();
        for v in [self.version, self.count, self.limit] {
            o.extend(v.to_le_bytes());
        }
        for t in &self.table {
            let pos = match t {
                Some(i) => *at.get(*i).context(tr!("块序号越界", "block index out of range"))?,
                None => 0,
            };
            o.extend(u32::try_from(pos)?.to_le_bytes());
        }
        o.extend(body);
        Ok(o)
    }

    /// 快速扫描磁盘 YSSD 存档头与块头（只 seek 跳过载荷、不读取压缩数据与重编校验），返回内嵌图片块个数；非有效 YSSD 返回 `None`。
    pub(crate) fn quick_picture_count(path: &Path) -> Option<usize> {
        let mut f = std::fs::File::open(path).ok()?;
        let file_len = f.metadata().ok()?.len();
        if file_len < HEADER as u64 {
            return None;
        }
        let mut head = [0u8; 8];
        f.read_exact(&mut head).ok()?;
        if !is_save(&head) || !matches!(u32_at(&head, 4), Some(VERSION | EARLY_VERSION)) {
            return None;
        }
        let mut pos = HEADER as u64;
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut pics = 0usize;
        let mut blk = [0u8; 16];
        while pos + 16 <= file_len {
            f.read_exact(&mut blk).ok()?;
            let dno = u32_at(&blk, 0)?;
            let kind = blk[4];
            let stored = u32_at(&blk, 8)?;
            if dno != MEMORY && kind == 1 {
                pics += 1;
            }
            pos = pos.checked_add(16)?.checked_add(u64::from(stored))?;
            if pos > file_len {
                return None;
            }
            if stored > 0 {
                f.seek(SeekFrom::Start(pos)).ok()?;
            }
        }
        (pos == file_len).then_some(pics)
    }

    /// 一次性 O(B) 计算全部块的名字：编号；同一编号有几个块时（表只指着一个）后面加序号。
    fn block_names(&self) -> Vec<String> {
        let mut seen: HashMap<u32, usize> = HashMap::with_capacity(self.blocks.len());
        self.blocks
            .iter()
            .map(|b| {
                let count = seen.entry(b.dno).or_insert(0);
                let name = if *count == 0 { b.dno.to_string() } else { format!("{}.{}", b.dno, *count) };
                *count += 1;
                name
            })
            .collect()
    }

    /// 统计全部变量个数（含一组里的），不解压任何变量。
    pub(crate) fn variable_count(&self) -> usize {
        self.blocks
            .iter()
            .map(|b| match &b.body {
                Body::Variable(_) => 1,
                Body::Group { members, .. } => members.len(),
                _ => 0,
            })
            .sum()
    }

    /// 全部变量（含一组里的）：(路径, 变量编号, 变量)。路径是 `编号` 或 `编号/第几个`。
    pub fn variables(&self) -> Vec<(String, u16, Result<Variable>)> {
        let open = |p: &Packed| p.open().and_then(|(b, _)| Variable::parse(&b));
        let names = self.block_names();
        let mut out = Vec::new();
        for (b, base) in self.blocks.iter().zip(names) {
            match &b.body {
                Body::Variable(p) => out.push((base, b.id, open(p))),
                Body::Group { members, .. } => out.extend(members.iter().enumerate().map(|(i, m)| (format!("{base}/{i}"), m.id, open(&m.packed)))),
                _ => {}
            }
        }
        out
    }

    /// 变量的 TOML 文本；有解不开的变量就报错。
    pub fn to_text(&self, cp: Codepage) -> Result<String> {
        let mut o = format!(
            "#! {}\nencoding = \"{}\"\n",
            tr!(
                "存档里的变量：只写不是 0 / 空串的元素，没写的就是 0 / 空串；path、id、type、dims 不能改，变量不能增删",
                "variables of the save: only elements that are not 0 / empty are listed, the rest are 0 / empty; path, id, type and dims must stay, and so must every variable"
            ),
            cp.name()
        );
        for (path, id, v) in self.variables() {
            let v = v.with_context(|| trf!("变量 {path}", "variable {path}"))?;
            let _ = write!(o, "\n[[var]]\npath = \"{path}\"\n{}\n[var.values]\n", v.describe(id));
            v.write(&mut o, cp);
        }
        Ok(o)
    }

    /// 按文本改变量；返回改了几个。文本里要有全部变量，且拒绝未知键。
    pub fn read_text(&mut self, text: &str) -> Result<usize> {
        self.check_totals()?;
        let t: toml::Table = toml::from_str(text).context(tr!("save.toml 格式不对", "bad save.toml"))?;
        for k in t.keys() {
            ensure!(matches!(k.as_str(), "encoding" | "var"), "{}", trf!("save.toml 包含未知键 {k}", "unknown key {k} in save.toml"));
        }
        let cp = t.get("encoding").and_then(toml::Value::as_str).context(tr!("save.toml 没写 encoding", "save.toml has no encoding"))?;
        let cp = Codepage::parse(cp)?;
        let empty = Vec::new();
        let list = match t.get("var") {
            Some(v) => v.as_array().context(tr!("save.toml 的 var 不是表", "var in save.toml is not an array of tables"))?,
            None => &empty,
        };
        let names = self.block_names();
        let name_to_block: HashMap<&str, usize> = names.iter().enumerate().map(|(i, s)| (s.as_str(), i)).collect();
        let mut missing: BTreeSet<String> = BTreeSet::new();
        for (b, base) in self.blocks.iter().zip(&names) {
            match &b.body {
                Body::Variable(_) => {
                    missing.insert(base.clone());
                }
                Body::Group { members, .. } => {
                    for i in 0..members.len() {
                        missing.insert(format!("{base}/{i}"));
                    }
                }
                _ => {}
            }
        }
        let mut changed = 0;
        for v in list {
            let row = v.as_table().context(tr!("save.toml 的 var 项不是表", "a var entry in save.toml is not a table"))?;
            for k in row.keys() {
                ensure!(
                    matches!(k.as_str(), "path" | "id" | "type" | "dims" | "values"),
                    "{}",
                    trf!("save.toml 的变量包含未知键 {k}", "unknown key {k} in a variable of save.toml")
                );
            }
            let path = row.get("path").and_then(toml::Value::as_str).context(tr!("变量缺少 path", "a variable has no path"))?;
            let none = || trf!("存档里没有变量 {path}（或者写了两遍）", "the save has no variable {path} (or it is listed twice)");
            ensure!(missing.remove(path), "{}", none());
            let (base, member) = match path.split_once('/') {
                Some((b, m)) => (b, Some(m.parse::<usize>().with_context(|| path.to_owned())?)),
                None => (path, None),
            };
            let n = *name_to_block.get(base).with_context(none)?;
            let block = self.blocks.get_mut(n).with_context(none)?;
            let (id, packed) = match (&mut block.body, member) {
                (Body::Variable(p), None) => (block.id, p),
                (Body::Group { members, .. }, Some(i)) => {
                    let m = members.get_mut(i).with_context(none)?;
                    (m.id, &mut m.packed)
                }
                _ => bail!("{}", none()),
            };
            let mut var = Variable::parse(&packed.open()?.0).with_context(|| trf!("变量 {path}", "variable {path}"))?;
            let want: toml::Table = toml::from_str(&var.describe(id))?;
            for (k, x) in &want {
                ensure!(row.get(k) == Some(x), "{}", trf!("变量 {path} 的 {k} 应当是 {x}", "{k} of variable {path} must be {x}"));
            }
            let values = row.get("values").and_then(toml::Value::as_table);
            let values = values.with_context(|| trf!("变量 {path} 没有 [var.values]", "variable {path} has no [var.values]"))?;
            var.read(values, cp).with_context(|| trf!("变量 {path}", "variable {path}"))?;
            changed += usize::from(packed.replace(&var.build()?)?);
        }
        ensure!(
            missing.is_empty(),
            "{}",
            if vnab_core::i18n::zh() {
                format!("save.toml 里少了变量 {}", missing.into_iter().collect::<Vec<_>>().join(", "))
            } else {
                let what = vnab_core::log::noun(missing.len(), "variables");
                format!("save.toml lacks the {what} {}", missing.into_iter().collect::<Vec<_>>().join(", "))
            }
        );
        // 一组变量的原长是各个原长 + 12 的和（0x44B5EC）；改之前核对过。
        for b in &mut self.blocks {
            if let Body::Group { raw, members } = &mut b.body {
                *raw = members.iter().map(|m| m.packed.raw.saturating_add(12)).sum();
            }
        }
        Ok(changed)
    }

    /// 图片块：(块序号, 名字)。
    pub fn pictures(&self) -> Vec<(usize, String)> {
        let names = self.block_names();
        self.blocks.iter().zip(names).enumerate().filter(|(_, (b, _))| matches!(b.body, Body::Image(_))).map(|(n, (_, name))| (n, name)).collect()
    }

    /// 仅读取图片块尺寸（只解前 152 字节头，不解压像素也不做通道交换）。
    pub(crate) fn picture_size(&self, n: usize) -> Result<(u32, u32)> {
        let Some(Body::Image(p)) = self.blocks.get(n).map(|b| &b.body) else { bail!("{}", tr!("这个块不是图片", "this block is not an image")) };
        let head = p.head(152)?;
        let (_, w, h) = picture_head_with_len(&head, u64::from(p.raw))?;
        Ok((w, h))
    }

    /// 图片块的像素。
    pub fn picture(&self, n: usize) -> Result<Image> {
        let Some(Body::Image(p)) = self.blocks.get(n).map(|b| &b.body) else { bail!("{}", tr!("这个块不是图片", "this block is not an image")) };
        let raw = p.open()?.0;
        let (at, width, height) = picture_head(&raw)?;
        let mut rgba = raw.get(at..).context(tr!("存档图片的头不完整", "truncated save picture"))?.to_vec();
        rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
        Ok(Image { width, height, rgba })
    }

    /// 换图片（大小不能变）；返回改了没有。
    pub fn set_picture(&mut self, n: usize, i: &Image) -> Result<bool> {
        let Some(Body::Image(p)) = self.blocks.get_mut(n).map(|b| &mut b.body) else { bail!("{}", tr!("这个块不是图片", "this block is not an image")) };
        let mut raw = p.open()?.0;
        let (at, w, h) = picture_head(&raw)?;
        ensure!((w, h) == (i.width, i.height), "{}", trf!("图片大小要是 {w}×{h}", "the picture must be {w}×{h}"));
        let mut px = i.rgba.clone();
        px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
        raw.truncate(at);
        raw.extend(px);
        p.replace(&raw)
    }

    /// 内存存档里有内容的槽：(块序号, 槽)。
    pub fn slots(&self) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for (n, b) in self.blocks.iter().enumerate() {
            if let Body::Memory { slots, .. } = &b.body {
                out.extend(slots.iter().enumerate().filter(|(_, s)| s.raw > 0).map(|(i, _)| (n, i)));
            }
        }
        out
    }

    /// 一个槽里的存档。
    pub fn slot(&self, n: usize, i: usize) -> Result<Self> {
        let Some(Body::Memory { slots, .. }) = self.blocks.get(n).map(|b| &b.body) else {
            bail!("{}", tr!("这个块不是内存存档", "this block is not a memory save"))
        };
        let s = slots.get(i).context(tr!("槽序号越界", "slot index out of range"))?;
        Self::parse(&Packed { data: s.data.clone(), raw: s.raw }.open()?.0)
    }

    fn set_slot(&mut self, n: usize, i: usize, new: &Save) -> Result<bool> {
        let bytes = new.build()?;
        let Some(Body::Memory { raw, slots }) = self.blocks.get_mut(n).map(|b| &mut b.body) else {
            bail!("{}", tr!("这个块不是内存存档", "this block is not a memory save"))
        };
        let s = slots.get_mut(i).context(tr!("槽序号越界", "slot index out of range"))?;
        let mut p = Packed { data: s.data.clone(), raw: s.raw };
        let changed = p.replace(&bytes)?;
        let stored = u32::try_from(p.data.len())?;
        s.raw = p.raw;
        s.stored = stored;
        s.data = p.data;
        if changed {
            // 内存存档的原长是各槽原长 + 8 的和（0x44D5F4）。
            *raw = slots.iter().map(|s| s.raw.saturating_add(8)).sum();
        }
        Ok(changed)
    }

    /// 内存存档块的导出目录名：首个块用 `mem`，多个内存存档块按块名区分避免互相覆盖。
    fn memory_dir(&self, n: usize) -> String {
        let same = self.blocks.iter().take(n).filter(|b| matches!(b.body, Body::Memory { .. })).count();
        if same == 0 { "mem".to_owned() } else { format!("mem.{same}") }
    }

    /// 一组变量、内存存档的总长是不是按规则算的（写回时要重新算）。
    pub fn check_totals(&self) -> Result<()> {
        for b in &self.blocks {
            let (raw, want): (u32, u32) = match &b.body {
                Body::Group { raw, members } => (*raw, members.iter().map(|m| m.packed.raw.saturating_add(12)).sum()),
                Body::Memory { raw, slots } => (*raw, slots.iter().map(|s| s.raw.saturating_add(8)).sum()),
                _ => continue,
            };
            ensure!(raw == want, "{}", trf!("块 {} 的总长是 {raw}，按规则应当是 {want}", "block {} totals {raw}, expected {want}", b.dno));
        }
        Ok(())
    }

    /// 导出到目录。
    pub fn export(&self, dir: &Path, cp: Codepage) -> Result<()> {
        self.export_at(dir, cp, true)
    }

    /// 内存存档只有一层（引擎存进去的是普通存档）：里面还有就报错。
    fn export_at(&self, dir: &Path, cp: Codepage, top: bool) -> Result<()> {
        crate::fsx::write(&dir.join("save.toml"), self.to_text(cp)?.as_bytes())?;
        for (n, name) in self.pictures() {
            crate::fsx::write(&dir.join(format!("{name}.png")), &images::to_png(&self.picture(n)?)?)?;
        }
        let slots = self.slots();
        ensure!(top || slots.is_empty(), "{}", tr!("内存存档里还有内存存档，不支持", "a memory save inside a memory save is not supported"));
        for (n, i) in slots {
            let mem = self.memory_dir(n);
            self.slot(n, i)?.export_at(&dir.join(&mem).join(format!("{i:03}")), cp, false).with_context(|| trf!("内存存档 {i}", "memory save {i}"))?;
        }
        Ok(())
    }

    /// 按导出目录里改过的东西改；返回改了几处。目录里有不匹配的文件就报错。
    pub fn import(&mut self, dir: &Path) -> Result<usize> {
        self.import_with(dir, None)
    }

    /// 同 [`Self::import`]，可传入内存中的 `save.toml` 文本（供界面保存前校验，不提前落盘）。
    pub(crate) fn import_with(&mut self, dir: &Path, override_toml: Option<&str>) -> Result<usize> {
        self.import_at(dir, true, override_toml)
    }

    fn import_at(&mut self, dir: &Path, top: bool, override_toml: Option<&str>) -> Result<usize> {
        self.check_totals()?;
        let mut changed = 0;
        let mut known = std::collections::HashSet::from(["save.toml".to_owned()]);
        let toml = dir.join("save.toml");
        let text = match override_toml {
            Some(t) => t.to_owned(),
            None => crate::fsx::read_text(&toml)?,
        };
        changed += self.read_text(&text).with_context(|| toml.display().to_string())?;
        for (n, name) in self.pictures() {
            let file = format!("{name}.png");
            let p = dir.join(&file);
            known.insert(file.to_lowercase());
            if p.try_exists().with_context(|| p.display().to_string())? {
                let i = images::decode(&crate::fsx::read(&p)?).with_context(|| p.display().to_string())?;
                changed += usize::from(self.set_picture(n, &i).with_context(|| p.display().to_string())?);
            }
        }
        let slots = self.slots();
        ensure!(top || slots.is_empty(), "{}", tr!("内存存档里还有内存存档，不支持", "a memory save inside a memory save is not supported"));
        let mut mem_dirs: std::collections::BTreeMap<String, std::collections::HashSet<String>> = std::collections::BTreeMap::new();
        for (n, i) in slots {
            let mem_name = self.memory_dir(n);
            let slot_name = format!("{i:03}");
            let sub = dir.join(&mem_name).join(&slot_name);
            mem_dirs.entry(mem_name).or_default().insert(slot_name);
            match std::fs::metadata(&sub) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => bail!("{}", trf!("{} 未匹配任何存档项，请先移出", "{} matches nothing in the save; move it away", sub.display())),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(anyhow::Error::from(e).context(trf!("无法读取 {}", "cannot read {}", sub.display()))),
            }
            let mut inner = self.slot(n, i)?;
            let k = inner.import_at(&sub, false, None)?;
            if k > 0 {
                self.set_slot(n, i, &inner)?;
                changed += k;
            }
        }
        let mut checks: Vec<(std::path::PathBuf, std::collections::HashSet<String>)> = Vec::new();
        for (mem_name, subs) in mem_dirs {
            known.insert(mem_name.to_lowercase());
            let mem_path = dir.join(&mem_name);
            match std::fs::metadata(&mem_path) {
                Ok(m) if m.is_dir() => checks.push((mem_path, subs)),
                Ok(_) => bail!("{}", trf!("{} 未匹配任何存档项，请先移出", "{} matches nothing in the save; move it away", mem_path.display())),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(anyhow::Error::from(e).context(trf!("无法读取 {}", "cannot read {}", mem_path.display()))),
            }
        }
        if dir.is_dir() {
            checks.push((dir.to_path_buf(), known));
        }
        for (d, list) in checks {
            for e in std::fs::read_dir(&d).with_context(|| trf!("无法读取 {}", "cannot read {}", d.display()))? {
                let name = e.with_context(|| d.display().to_string())?.file_name().to_string_lossy().to_lowercase();
                ensure!(
                    list.contains(&name),
                    "{}",
                    trf!("{} 未匹配任何存档项，请先移出", "{} matches nothing in the save; move it away", d.join(&name).display())
                );
            }
        }
        Ok(changed)
    }
}

/// 图片块的头：像素从哪开始、宽、高。宽高在引擎的图像对象里：头长 1600（482 版 0x44CC58、494 版）在 +120，
/// 1680（554、555 版，0x44CA99）在 +136；别的头长没有核实过。
fn picture_head(raw: &[u8]) -> Result<(usize, u32, u32)> {
    picture_head_with_len(raw, raw.len() as u64)
}

fn picture_head_with_len(raw: &[u8], total_len: u64) -> Result<(usize, u32, u32)> {
    let at = |n: usize| u32_at(raw, n).context(tr!("存档图片的头不完整", "truncated save picture"));
    let (head, bytes) = (at(0)? as usize, at(4)?);
    ensure!(total_len == 8 + head as u64 + u64::from(bytes), "{}", tr!("存档图片的长度不对", "bad save picture length"));
    let place = match head {
        1600 => 120,
        1680 => 136,
        n => bail!("{}", trf!("存档图片的头长 {n} 没有核实过，不支持", "save picture header size {n} has not been verified and is not supported")),
    };
    let (w, h) = (at(8 + place)?, at(8 + place + 4)?);
    ensure!(
        u64::from(w) * u64::from(h) * 4 == u64::from(bytes),
        "{}",
        trf!("存档图片的大小 {w}×{h} 和像素不匹配", "save picture size {w}×{h} does not match its pixels")
    );
    Ok((8 + head, w, h))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    const CP: Codepage = Codepage::Cp932;

    /// 造一个存档：各种变量、图片、一组变量、内存存档。`codec` 是变量用的压缩。
    pub fn sample(codec: Codec, nested: bool) -> Save {
        let pack = |v: &Variable| Packed::pack(&v.build().unwrap(), codec).unwrap();
        let int = Variable { dims: vec![2, 3], values: Values::Int(vec![0, 5, -7, 0, 0, i64::MAX]) };
        let float = Variable { dims: vec![], values: Values::Float(vec![1.5f64.to_bits()]) };
        let text = Variable { dims: vec![3], values: Values::Text(vec![b"\x82\xa0".to_vec(), Vec::new(), b"a\"b".to_vec()]) };
        let mut head = vec![0u8; 1680];
        head[136..140].copy_from_slice(&3u32.to_le_bytes());
        head[140..144].copy_from_slice(&2u32.to_le_bytes());
        let mut pic = 1680u32.to_le_bytes().to_vec();
        pic.extend(24u32.to_le_bytes());
        pic.extend(head);
        pic.extend(0..24u8);
        let block = |dno, kind, id, body| Block { dno, kind, flag: 1, id, body };
        let members: Vec<Member> = [(&int, 1182), (&float, 1184)].iter().map(|(v, id)| Member { head: [0, 1], id: *id, packed: pack(v) }).collect();
        let raw = members.iter().map(|m| m.packed.raw + 12).sum();
        let mut blocks = vec![
            block(1, 0, 1129, Body::Variable(pack(&int))),
            block(2, 0, 1128, Body::Variable(pack(&text))),
            block(3, 1, 0, Body::Image(Packed::pack(&pic, Codec::Zlib).unwrap())),
            block(5, 2, 0, Body::Group { raw, members }),
        ];
        if nested {
            let inner = Packed::pack(&sample(codec, false).build().unwrap(), Codec::Zlib).unwrap();
            let mut slots = vec![Slot { raw: 0, stored: 77, data: Vec::new() }; 500];
            slots[4] = Slot { raw: inner.raw, stored: inner.data.len() as u32, data: inner.data };
            let raw = slots.iter().map(|s| s.raw + 8).sum();
            blocks.push(block(MEMORY, 0, 0, Body::Memory { raw, slots }));
        }
        let mut table = vec![None; SLOTS];
        for (i, b) in blocks.iter().enumerate() {
            table[b.dno as usize - 1] = Some(i);
        }
        Save { version: VERSION, count: blocks.len() as u32, limit: 1024, table, blocks }
    }

    #[test]
    fn round_trips() {
        for codec in [Codec::Zlib, Codec::Snappy] {
            let s = sample(codec, true);
            let b = s.build().unwrap();
            assert_eq!(Save::parse(&b).unwrap(), s);
            let text = s.to_text(CP).unwrap();
            assert!(text.contains("\"1,2\" = 9223372036854775807") && text.contains("id = \"$1128\"") && text.contains("\"value\" = 1.5"), "{text}");
            let t = crate::samples::TempDir::new("save");
            s.export(&t.0, CP).unwrap();
            let mut same = s.clone();
            assert_eq!(same.import(&t.0).unwrap(), 0);
            assert_eq!(same.build().unwrap(), b);
            // 改一个变量、一张图、内存存档里的一个变量：其余的块不动。
            let edit = |p: &Path, a: &str, c: &str| std::fs::write(p, std::fs::read_to_string(p).unwrap().replacen(a, c, 1)).unwrap();
            edit(&t.0.join("save.toml"), "\"0,1\" = 5", "\"0,0\" = 9");
            edit(&t.0.join("mem").join("004").join("save.toml"), "\"あ\"", "\"いい\"");
            let mut pic = s.picture(2).unwrap();
            pic.rgba[0] = 200;
            std::fs::write(t.0.join("3.png"), images::to_png(&pic).unwrap()).unwrap();
            let mut new = s.clone();
            assert_eq!(new.import(&t.0).unwrap(), 3);
            let back = Save::parse(&new.build().unwrap()).unwrap();
            assert_eq!(back.blocks[1], s.blocks[1]);
            assert_eq!(back.picture(2).unwrap(), pic);
            let Ok(Variable { values: Values::Int(v), .. }) = &back.variables()[0].2 else { panic!() };
            assert_eq!(v[..2], [9, 0]);
            let inner = back.slot(4, 4).unwrap();
            let Ok(Variable { values: Values::Text(v), .. }) = &inner.variables()[1].2 else { panic!() };
            assert_eq!(v[0], encoding::encode("いい", CP).unwrap());
        }
    }

    #[test]
    fn bad_edits_are_refused() {
        let s = sample(Codec::Zlib, false);
        let text = s.to_text(CP).unwrap();
        let refused = |t: &str| s.clone().read_text(t).is_err();
        assert_eq!(s.clone().read_text(&text).unwrap(), 0);
        for bad in ["\"2,0\" = 1", "\"0\" = 1", "\"0,0\" = \"x\"", "\"0,0\" = 1.5"] {
            assert!(refused(&text.replacen("\"0,1\" = 5", bad, 1)), "{bad}");
        }
        // 缺了的不补：编码、变量、values 表；说明改了、变量多了也不行。
        assert!(refused("") && refused(&text.replacen("encoding = \"cp932\"\n", "", 1)) && refused("encoding = \"cp932\"\n"));
        assert!(refused(text.rsplit_once("\n[[var]]").unwrap().0));
        let empty = "[var.values]\n\"value\" = 1.5\n";
        assert!(text.contains(empty) && refused(&text.replacen(empty, "", 1)));
        for (a, b) in [
            ("dims = [2, 3]", "dims = [3, 2]"),
            ("id = \"$1128\"", "id = \"$1\""),
            ("type = \"float\"", "type = \"int\""),
            ("path = \"1\"", "path = \"9\""),
            ("path = \"1\"", "path = \"2\""),
        ] {
            assert!(text.contains(a) && refused(&text.replacen(a, b, 1)), "{b}");
        }
        assert!(refused(&text.replacen("\"あ\"", &format!("\"{}\"", "x".repeat(5000)), 1)));
        // 总长和规则对不上的（别的版本的规则）：不写。
        let mut odd = s.clone();
        let Body::Group { raw, .. } = &mut odd.blocks[3].body else { panic!() };
        *raw += 1;
        assert!(odd.read_text(&text).is_err());
        // 图片头没有核实过的、变量解不开的：报错。
        let mut head = vec![0u8; 8 + 1600 + 24];
        head[..4].copy_from_slice(&1600u32.to_le_bytes());
        head[4..8].copy_from_slice(&24u32.to_le_bytes());
        head[128..132].copy_from_slice(&3u32.to_le_bytes());
        head[132..136].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(picture_head(&head).unwrap(), (1608, 3, 2));
        head[132] = 3;
        assert!(picture_head(&head).is_err());
        assert!(picture_head(&[&1604u32.to_le_bytes()[..], &20u32.to_le_bytes(), &[0; 1624]].concat()).is_err());
        let mut odd = s.clone();
        odd.blocks[0].body = Body::Variable(Packed::pack(b"nonsense", Codec::Zlib).unwrap());
        assert!(odd.to_text(CP).is_err());
        // 目录里对不上的文件、内存存档里的内存存档。
        let t = crate::samples::TempDir::new("save-bad");
        s.export(&t.0, CP).unwrap();
        std::fs::write(t.0.join("9.png"), b"").unwrap();
        assert!(s.clone().import(&t.0).is_err());
        let nested = sample(Codec::Zlib, true);
        let inner = Packed::pack(&nested.build().unwrap(), Codec::Zlib).unwrap();
        let mut twice = nested.clone();
        let Body::Memory { raw, slots } = &mut twice.blocks[4].body else { panic!() };
        *raw = *raw - slots[4].raw + inner.raw;
        slots[4] = Slot { raw: inner.raw, stored: inner.data.len() as u32, data: inner.data };
        assert!(twice.export(&t.0.join("x"), CP).is_err());
        let b = s.build().unwrap();
        for n in [0, 8, 20, 4112 + 10, b.len() - 1] {
            assert!(Save::parse(&b[..n]).is_err(), "{n}");
        }

        // 未知顶层键与 [[var]] 内未知键均拒绝。
        assert!(refused(&format!("extra = 1\n{text}")));
        assert!(refused(&text.replacen("path = \"1\"", "path = \"1\"\nunknown_field = 2", 1)));

        // set_slot 失败时不破坏原 s.data。
        let mut keep = sample(Codec::Zlib, true);
        let Body::Memory { slots, .. } = &mut keep.blocks[4].body else { panic!() };
        slots[4].data = vec![0xDE, 0xAD, 0xBE, 0xEF];
        slots[4].raw = 9999;
        let before = slots[4].data.clone();
        assert!(keep.set_slot(4, 4, &sample(Codec::Zlib, false)).is_err());
        let Body::Memory { slots, .. } = &keep.blocks[4].body else { panic!() };
        assert_eq!(slots[4].data, before);

        // 多个 Body::Memory 块按目录区分（mem / mem.1）不互相覆盖。
        let mut two_mem = sample(Codec::Zlib, true);
        let second_mem = two_mem.blocks[4].clone();
        two_mem.blocks.push(second_mem);
        two_mem.count = two_mem.blocks.len() as u32;
        let t2 = crate::samples::TempDir::new("save-two-mem");
        two_mem.export(&t2.0, CP).unwrap();
        assert!(t2.0.join("mem").join("004").join("save.toml").is_file());
        assert!(t2.0.join("mem.1").join("004").join("save.toml").is_file());
        let p2 = t2.0.join("mem.1").join("004").join("save.toml");
        std::fs::write(&p2, std::fs::read_to_string(&p2).unwrap().replacen("\"あ\"", "\"うう\"", 1)).unwrap();
        let mut edited_two = two_mem.clone();
        assert_eq!(edited_two.import(&t2.0).unwrap(), 1);
        let Ok(Variable { values: Values::Text(v0), .. }) = &edited_two.slot(4, 4).unwrap().variables()[1].2 else { panic!() };
        let Ok(Variable { values: Values::Text(v1), .. }) = &edited_two.slot(5, 4).unwrap().variables()[1].2 else { panic!() };
        assert_eq!(v0[0], encoding::encode("あ", CP).unwrap());
        assert_eq!(v1[0], encoding::encode("うう", CP).unwrap());

        // mem 是普通杂文件时报错。
        let t3 = crate::samples::TempDir::new("save-mem-file");
        let plain = sample(Codec::Zlib, false);
        plain.export(&t3.0, CP).unwrap();
        std::fs::write(t3.0.join("mem"), b"stray").unwrap();
        assert!(plain.clone().import(&t3.0).is_err());
        let t4 = crate::samples::TempDir::new("save-mem-file2");
        let with_mem = sample(Codec::Zlib, true);
        with_mem.export(&t4.0, CP).unwrap();
        std::fs::remove_dir_all(t4.0.join("mem")).unwrap();
        std::fs::write(t4.0.join("mem"), b"stray").unwrap();
        assert!(with_mem.clone().import(&t4.0).is_err());
    }
}
