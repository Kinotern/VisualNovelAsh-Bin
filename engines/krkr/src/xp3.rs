//! XP3 封包：索引、读取、回封。
//!
//! 头是 11 字节的记号和索引位置；索引块是 1 字节的标志（低 3 位 1 = zlib；0x80 = 后面还有下一块的位置）、长度、内容。
//! 内容是一串块：`File` 里有 `info`（标志、原长、存长、UTF-16 名字）、`segm`（各段：压缩与否、位置、原长、存长）、
//! `adlr`（明文的 Adler-32）；Hxv4 另有一个 `Hxv4` 块，指向加密的名字表。过滤在解压之后、按成员内的位置进行。
//! 参考 vnlens 的 `vnlens-archive/src/krkr`（MIT）和引擎源码 XP3Archive.cpp。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use memmap2::Mmap;

use crate::hxv4::Binding;
use crate::io::{Adler, Reader, deflate_default, inflate, utf16, utf16_bytes};
use crate::keys::{Found, Scheme};
use crate::pe::{find, find_all};

mod zero_checksum;

pub const MAGIC: &[u8; 11] = b"XP3\r\n \n\x1a\x8bg\x01";

/// 受保护的标志。
pub const PROTECTED: u32 = 0x8000_0000;

/// 警告成员的名字开头。
const NOTICE: &str = "$$$ This is a protected archive. $$$ ";

fn hashed_name(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

// 0003：版权提示可能经 `neko` 名字块恢复；旧缓存的 notice/过滤器判断无效。
const XP3_CACHE_MAGIC: &[u8] = b"VXP30008";

/// 一段数据。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Segment {
    pub flags: u32,
    /// 从封包开头算的位置。
    pub offset: u64,
    pub size: u64,
    pub stored: u64,
}

impl Segment {
    pub fn packed(&self) -> bool {
        self.flags & 7 != 0
    }
}

/// 名字里哪部分还是哈希（Hxv4 的目录名、文件名分开存哈希）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Hashed {
    pub dir: bool,
    pub file: bool,
}

/// 一个成员。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    /// 索引里的名字。
    pub raw_name: String,
    /// 显示、查找用的名字（Hxv4 是哈希；认出来的换成真名）。`/` 分隔。
    pub name: String,
    pub flags: u32,
    pub size: u64,
    pub stored: u64,
    pub segments: Vec<Segment>,
    /// 明文的 Adler-32（`adlr`；引擎要求每个成员都有）。
    pub adler: u32,
    /// Hxv4 的名字和密钥。
    pub bindings: Vec<Binding>,
    /// Hxv4：名字里的目录、文件名还有没有是哈希的（没恢复出来）。
    pub hashed: Hashed,
    /// Hxv4：认出来的文件名从哪来（[`crate::names::Source`]）；不是 Hxv4、没认出的没有。
    pub named: Option<crate::names::Source>,
    /// 封包里的警告文字，不是游戏资源。
    pub notice: bool,
    /// `File` 块的原样内容。
    #[serde(with = "serde_bytes")]
    chunk: Vec<u8>,
}

impl Entry {
    pub fn packed(&self) -> bool {
        self.segments.iter().any(Segment::packed)
    }
}

/// 索引里的一块：成员以外的原样留着。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
enum Chunk {
    File(usize),
    Hxv4 { offset: u64, len: u32, flags: u16 },
    Other([u8; 4], #[serde(with = "serde_bytes")] Vec<u8>),
}

/// 持久化到本地缓存池的 XP3 索引元数据（不含文件内存映射与 Hxv4 改名后的名称）。
#[derive(serde::Serialize, serde::Deserialize)]
struct CachedArchive {
    base: u64,
    entries: Vec<Entry>,
    scheme: Option<Scheme>,
    scheme_from: String,
    problems: Vec<String>,
    chunks: Vec<Chunk>,
    zero_psb_keys: Vec<u32>,
}

/// 一个打开的封包。复制时共用同一个映射（认出新名字、换名字时复制，内容不另读）。
#[derive(Clone)]
pub struct Archive {
    pub path: PathBuf,
    pub entries: Vec<Entry>,
    /// 用的过滤器；认不出来时是 None（读出来的是没解的数据）。
    pub scheme: Option<Scheme>,
    /// 过滤器的出处。
    pub scheme_from: String,
    /// 打开时的问题（缺密钥等）。
    pub problems: Vec<String>,
    chunks: Vec<Chunk>,
    zero_psb_keys: Vec<u32>,
    /// 封包在文件里的开头（附在 exe 后面的不是 0）。
    base: u64,
    map: std::sync::Arc<Mmap>,
}

/// 在 PE / MZ 可执行文件附加数据（16 字节对齐）查找嵌入 XP3 的起始偏移。
fn embedded_xp3_offset(bytes: &[u8]) -> Option<usize> {
    if !bytes.starts_with(b"MZ") {
        return None;
    }
    // 合法 PE 仅扫描各段末尾之后的附加数据（overlay），避开 PE 本体 .rdata 里的 XP3 魔数字面量。
    let start = match crate::pe::Image::parse(bytes) {
        Some(img) => {
            let end = img.end();
            if bytes.len() < end.saturating_add(MAGIC.len()) {
                return None;
            }
            end
        }
        None => 16,
    };
    let tail = bytes.get(start..)?;
    find_all(tail, MAGIC).map(|rel| start + rel).find(|&off| off % 16 == 0)
}

/// 文件开头（或 exe 附加数据里）是不是 XP3。
pub fn is_xp3(p: &Path) -> bool {
    let Ok(mut f) = File::open(p) else { return false };
    let mut head = [0u8; 11];
    if f.read_exact(&mut head).is_err() {
        return false;
    }
    if &head == MAGIC {
        return true;
    }
    if !head.starts_with(b"MZ") {
        return false;
    }
    // SAFETY: read-only mapping to inspect whether an XP3 archive is appended to the exe; the file is never modified.
    let Ok(map) = (unsafe { Mmap::map(&f) }) else { return false };
    embedded_xp3_offset(&map).is_some()
}

fn chunk<'a>(r: &mut Reader<'a>) -> Result<([u8; 4], &'a [u8])> {
    let tag = r.array()?;
    let n = usize::try_from(r.u64()?)?;
    Ok((tag, r.take(n)?))
}

fn parse_file(b: &[u8]) -> Result<Entry> {
    let mut r = Reader::new(b);
    let (mut info, mut segments, mut adler) = (None, None, None);
    while r.remaining() > 0 {
        let (tag, data) = chunk(&mut r)?;
        let mut c = Reader::new(data);
        match &tag {
            b"info" => {
                let (flags, size, stored, n) = (c.u32()?, c.u64()?, c.u64()?, usize::from(c.u16()?));
                info = Some((flags, size, stored, utf16(c.take(n * 2)?)?));
            }
            b"segm" => {
                let mut list = Vec::new();
                while c.remaining() > 0 {
                    list.push(Segment { flags: c.u32()?, offset: c.u64()?, size: c.u64()?, stored: c.u64()? });
                }
                segments = Some(list);
            }
            b"adlr" => adler = Some(c.u32()?),
            _ => {}
        }
    }
    let (flags, size, stored, raw_name) = info.context(tr!("XP3 成员没有 info", "XP3 entry without info"))?;
    let segments = segments.context(tr!("XP3 成员没有 segm", "XP3 entry without segm"))?;
    // 引擎（XP3Archive.cpp）找不到 adlr 时报读取错误。
    let adler = adler.with_context(|| trf!("XP3 成员 {raw_name} 没有 adlr（Adler-32）", "XP3 entry {raw_name} has no adlr (Adler-32)"))?;
    for s in &segments {
        ensure!(s.flags & 7 <= 1, "{}", trf!("未知的 XP3 段压缩方式 {}", "unknown XP3 segment encoding {}", s.flags & 7));
    }
    let name = raw_name.replace('\\', "/");
    Ok(Entry {
        raw_name,
        name,
        flags,
        size,
        stored,
        segments,
        adler,
        bindings: Vec::new(),
        hashed: Hashed::default(),
        named: None,
        notice: false,
        chunk: b.to_vec(),
    })
}

impl Archive {
    /// 打开；`found` 是游戏里找到的过滤器，用哪个按 Adler-32 定。
    pub fn open(path: &Path, found: &[Found]) -> Result<Self> {
        let cannot = || trf!("无法读取 {}", "cannot read {}", path.display());
        let file = File::open(path).with_context(cannot)?;
        // SAFETY: read-only mapping; archive files belong to the game directory and are never modified.
        let map = unsafe { Mmap::map(&file) }.with_context(cannot)?;
        let base = if map.starts_with(MAGIC) {
            0
        } else if map.starts_with(b"MZ") {
            // 附在 exe 后面：记号在附加数据里的 16 字节对齐处。
            embedded_xp3_offset(&map).with_context(|| trf!("{} 里没有 XP3", "no XP3 in {}", path.display()))? as u64
        } else {
            bail!("{}", trf!("{} 不是 XP3 封包", "{} is not an XP3 archive", path.display()));
        };
        let mut a = Self {
            path: path.to_path_buf(),
            entries: Vec::new(),
            scheme: None,
            scheme_from: String::new(),
            problems: Vec::new(),
            chunks: Vec::new(),
            zero_psb_keys: Vec::new(),
            base,
            map: std::sync::Arc::new(map),
        };
        a.index().with_context(|| path.display().to_string())?;
        a.bind(found);
        a.mark_notices();
        a.choose(found);
        Ok(a)
    }

    /// 尝试从本地缓存池加载已解析的 XP3 索引元数据（命中时跳过索引解压、Hxv4 索引解密与过滤器探测）。
    pub fn open_cached(path: &Path, stamp: &vnab_core::cache::Stamp) -> Result<Option<Self>> {
        let key = stamp.finish_hex();
        let Some(raw) = vnab_core::cache::read_bytes(vnab_core::cache::Scope::engine("krkr", vnab_core::cache::kind::INDEX), &key, XP3_CACHE_MAGIC) else {
            return Ok(None);
        };
        let Ok(cached) = rmp_serde::from_slice::<CachedArchive>(&raw) else {
            return Ok(None);
        };
        let cannot = || trf!("无法读取 {}", "cannot read {}", path.display());
        let file = File::open(path).with_context(cannot)?;
        // SAFETY: read-only mapping; archive files belong to the game directory and are never written in place.
        let map = unsafe { Mmap::map(&file) }.with_context(cannot)?;
        if usize::try_from(cached.base).ok().is_none_or(|b| b > map.len()) {
            return Ok(None);
        }
        Ok(Some(Self {
            path: path.to_path_buf(),
            entries: cached.entries,
            scheme: cached.scheme,
            scheme_from: cached.scheme_from,
            problems: cached.problems,
            chunks: cached.chunks,
            zero_psb_keys: cached.zero_psb_keys,
            base: cached.base,
            map: std::sync::Arc::new(map),
        }))
    }

    /// 将当前已解析的 XP3 索引元数据写入本地缓存池（应在 Hxv4 `rename` 前调用）。
    pub fn save_cache(&self, stamp: &vnab_core::cache::Stamp) {
        let wire = CachedArchive {
            base: self.base,
            entries: self.entries.clone(),
            scheme: self.scheme.clone(),
            scheme_from: self.scheme_from.clone(),
            problems: self.problems.clone(),
            chunks: self.chunks.clone(),
            zero_psb_keys: self.zero_psb_keys.clone(),
        };
        if let Ok(encoded) = rmp_serde::to_vec(&wire) {
            let _ = vnab_core::cache::write_bytes_for(
                vnab_core::cache::Scope::engine("krkr", vnab_core::cache::kind::INDEX),
                &stamp.finish_hex(),
                XP3_CACHE_MAGIC,
                &encoded,
                &self.path,
            );
        }
    }

    /// 封包名（文件名）。
    pub fn name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    fn slice(&self, offset: u64, len: u64) -> Result<&[u8]> {
        let start_u64 = self.base.checked_add(offset).with_context(|| trf!("XP3 的位置溢出（0x{offset:X}）", "XP3 offset overflow (0x{offset:X})"))?;
        let start = usize::try_from(start_u64)?;
        let len_usize = usize::try_from(len)?;
        let end = start
            .checked_add(len_usize)
            .with_context(|| trf!("XP3 的数据超出了文件（0x{offset:X} + {len}）", "XP3 data runs past the file (0x{offset:X} + {len})"))?;
        self.map.get(start..end).with_context(|| trf!("XP3 的数据超出了文件（0x{offset:X} + {len}）", "XP3 data runs past the file (0x{offset:X} + {len})"))
    }

    fn index(&mut self) -> Result<()> {
        let mut at = Reader::new(self.slice(11, 8)?).u64()?;
        let mut seen = std::collections::HashSet::new();
        loop {
            ensure!(seen.insert(at), "{}", tr!("XP3 的索引绕圈了", "cyclic XP3 index"));
            let flag = Reader::new(self.slice(at, 1)?).u8()?;
            let packed = match flag & 7 {
                0 => false,
                1 => true,
                n => bail!("{}", trf!("未知的 XP3 索引压缩方式 {n}", "unknown XP3 index encoding {n}")),
            };
            let after_flag = at.checked_add(1).context(tr!("XP3 索引位置溢出", "XP3 index offset overflow"))?;
            let mut h = Reader::new(self.slice(after_flag, if packed { 16 } else { 8 })?);
            let stored = h.u64()?;
            let size = if packed { h.u64()? } else { stored };
            let start = after_flag.checked_add(h.pos() as u64).context(tr!("XP3 索引位置溢出", "XP3 index offset overflow"))?;
            let body = self.slice(start, stored)?;
            let body = if packed { inflate(body, usize::try_from(size)?)? } else { body.to_vec() };
            let mut r = Reader::new(&body);
            while r.remaining() > 0 {
                let (tag, data) = chunk(&mut r)?;
                match &tag {
                    b"File" => {
                        self.chunks.push(Chunk::File(self.entries.len()));
                        self.entries.push(parse_file(data)?);
                    }
                    b"Hxv4" => {
                        let mut d = Reader::new(data);
                        self.chunks.push(Chunk::Hxv4 { offset: d.u64()?, len: d.u32()?, flags: d.u16()? });
                    }
                    _ => self.chunks.push(Chunk::Other(tag, data.to_vec())),
                }
            }
            if flag & 0x80 == 0 {
                break;
            }
            let next_slot = start.checked_add(stored).context(tr!("XP3 索引位置溢出", "XP3 index offset overflow"))?;
            at = Reader::new(self.slice(next_slot, 8)?).u64()?;
        }
        self.apply_elif_names()
    }

    /// `eliF`、`hnfn` 和 `neko` 块保存 Adler-32 与游戏中的 UTF-16 路径。
    /// 优先按相邻块配对并核对 Adler-32。仅在顺序不匹配时才按唯一校验值回退，避免大量 Adler 碰撞丢名。
    fn apply_elif_names(&mut self) -> Result<()> {
        let mut names: HashMap<u32, Option<String>> = HashMap::new();
        let mut ordered = vec![None; self.entries.len()];
        let mut neko_ordered = Vec::new();
        let mut hnfn_ordered = Vec::new();
        let mut previous_name: Option<(u32, String)> = None;
        for c in &self.chunks {
            if let Chunk::File(index) = c {
                if let Some((hash, name)) = previous_name.take()
                    && self.entries.get(*index).is_some_and(|e| e.adler == hash)
                {
                    ordered[*index] = Some(name);
                }
                continue;
            }
            let Chunk::Other(tag, data) = c else { continue };
            if tag != b"eliF" && tag != b"neko" && tag != b"hnfn" {
                previous_name = None;
                continue;
            }
            let mut r = Reader::new(data);
            let hash = r.u32()?;
            let count = usize::from(r.u16()?);
            let name = utf16(r.take(count.checked_mul(2).context("eliF name length overflow")?)?)?.replace('\\', "/");
            ensure!(r.remaining() == 0 || (r.remaining() == 2 && r.take(2)? == [0, 0]), "eliF has unexpected trailing bytes");
            let safe = !name.is_empty()
                && !name.starts_with('/')
                && !name.contains(':')
                && !name.chars().any(char::is_control)
                && name.split('/').all(|p| !p.is_empty() && p != "." && p != "..");
            if !safe {
                previous_name = None;
                continue;
            }
            previous_name = Some((hash, name.clone()));
            if tag == b"neko" {
                neko_ordered.push((hash, name.clone()));
            }
            if tag == b"hnfn" {
                hnfn_ordered.push((hash, name.clone()));
            }
            names
                .entry(hash)
                .and_modify(|old| {
                    if old.as_deref() != Some(&name) {
                        *old = None;
                    }
                })
                .or_insert(Some(name));
        }
        // `neko` 的名字表包括未设置 PROTECTED 的版权提示；按保护位筛选会使
        // 整表错位并令有 Adler-32 碰撞的文件名无法恢复。
        let hashed: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| (e.raw_name.len() == 32 && e.raw_name.bytes().all(|b| b.is_ascii_hexdigit())).then_some(i))
            .collect();
        for table in [neko_ordered, hnfn_ordered] {
            if table.len() == hashed.len() && table.iter().zip(&hashed).all(|((hash, _), &i)| self.entries[i].adler == *hash) {
                for ((_, name), &i) in table.into_iter().zip(&hashed) {
                    ordered[i] = Some(name);
                }
            }
        }
        for (index, e) in self.entries.iter_mut().enumerate() {
            if e.raw_name.len() == 32
                && e.raw_name.bytes().all(|c| c.is_ascii_hexdigit())
                && let Some(name) = ordered[index].as_ref().or_else(|| names.get(&e.adler).and_then(Option::as_ref))
            {
                e.name.clone_from(name);
            }
        }
        Ok(())
    }

    fn has_elif(&self) -> bool {
        self.chunks.iter().any(|c| matches!(c, Chunk::Other(tag, _) if tag == b"eliF"))
    }

    fn has_neko_names(&self) -> bool {
        self.chunks.iter().any(|c| matches!(c, Chunk::Other(tag, _) if tag == b"neko"))
    }

    /// 有没有 Hxv4 的名字表。
    pub fn is_hxv4(&self) -> bool {
        self.chunks.iter().any(|c| matches!(c, Chunk::Hxv4 { .. }))
    }

    #[cfg(test)]
    pub(crate) fn mark_hxv4_for_test(&mut self) {
        self.chunks.push(Chunk::Hxv4 { offset: 0, len: 0, flags: 0 });
    }

    /// Hxv4 的名字表：试每一套找到的密钥。
    fn bind(&mut self, found: &[Found]) {
        let Some((offset, len, flags)) = self.chunks.iter().find_map(|c| match c {
            Chunk::Hxv4 { offset, len, flags } => Some((*offset, *len, *flags)),
            _ => None,
        }) else {
            return;
        };
        if self.chunks.iter().filter(|c| matches!(c, Chunk::Hxv4 { .. })).count() > 1 {
            self.problems.push(tr!("索引里有几个 Hxv4 块，不知道用哪个", "the index has several Hxv4 chunks").to_owned());
            return;
        }
        let mut reason = tr!("未在可执行文件中找到 Hxv4 密钥", "No Hxv4 keys found in executables").to_owned();
        for f in found {
            let Scheme::Hxv4(keys, _) = &f.scheme else { continue };
            match self.slice(offset, u64::from(len)).and_then(|b| keys.open(b, flags & 1 != 0)) {
                Ok(mut names) => {
                    let mut conflicts = Vec::new();
                    for e in &mut self.entries {
                        if let Some(b) = names.remove(&e.raw_name) {
                            if let Some(first) = b.first() {
                                e.name = format!("{}/{}", crate::io::hex(&first.directory), crate::io::hex(&first.file));
                                // 一份数据的几个名字必须是同一把成员密钥，否则不知道用哪个解。
                                if b.iter().any(|x| (x.key, x.open) != (first.key, first.open)) {
                                    conflicts.push(e.raw_name.clone());
                                }
                            }
                            e.bindings = b;
                        }
                    }
                    if !conflicts.is_empty() {
                        reason = trf!(
                            "Hxv4 名字表里 {} 个成员的几个名字密钥不同：{}",
                            "{} members have names with different keys in the Hxv4 name table: {}",
                            conflicts.len(),
                            conflicts.iter().take(5).cloned().collect::<Vec<_>>().join("、")
                        );
                        break;
                    }
                    // 名字表里有索引里没有的成员：名字表和索引对不上。
                    if !names.is_empty() {
                        let mut list: Vec<String> = names.keys().cloned().collect();
                        list.sort();
                        list.truncate(5);
                        reason = trf!(
                            "Hxv4 名字表里有 {} 个成员索引里没有：{}",
                            "the Hxv4 name table has {} members missing from the index: {}",
                            names.len(),
                            list.join("、")
                        );
                        break;
                    }
                    self.scheme = Some(f.scheme.clone());
                    self.scheme_from.clone_from(&f.from);
                    return;
                }
                Err(e) => reason = format!("{}：{e:#}", f.from),
            }
        }
        self.problems.push(reason);
    }

    /// 警告文字：标志是 0、一段没压缩的数据，没有过滤。
    fn mark_notices(&mut self) {
        let hx = self.is_hxv4();
        for e in &mut self.entries {
            // `neko` 块会把哈希化的版权提示恢复成真名；此时只看 raw_name
            // 会把提示当成加密成员抽查，导致整包的 Adler-32 过滤器误判。
            let named = e.name.starts_with(NOTICE) || e.raw_name.starts_with(NOTICE) || (hx && e.raw_name == "\u{5000}");
            e.notice = named && e.flags == 0 && matches!(e.segments.as_slice(), [s] if !s.packed());
        }
    }

    /// 定过滤器（靠踩）：`found` 里的候选逐个试，抽查的成员的 Adler-32 全部匹配的才算；只有一个匹配就用它，
    /// 几个都匹配、或都不匹配，记下问题（封包不能用），说明用 `--filter` 指定。
    /// 抽查只为挑出过滤器；每个成员读的时候还要再用它自己的 Adler-32 核对（[`Archive::read`]）。
    fn choose(&mut self, found: &[Found]) {
        if self.is_hxv4() {
            return;
        }
        let probes = self.probes();
        if probes.is_empty() {
            self.problems
                .push(tr!("封包里没有能核对过滤器的成员（都是空的）", "the archive has no member to check a filter against (all are empty)").to_owned());
            return;
        }
        if !found.iter().any(|f| f.from == "--filter") && self.has_neko_names() && probes.iter().all(|&i| self.matches(i, &Scheme::NekoparaVol2)) {
            self.scheme = Some(Scheme::NekoparaVol2);
            self.scheme_from = "neko / Adler-32".into();
            return;
        }
        if !found.iter().any(|f| f.from == "--filter")
            && self.has_elif()
            && probes.iter().all(|&i| self.matches(i, &Scheme::NekoparaVol1))
            && probes.iter().any(|&i| !self.matches(i, &Scheme::Plain))
        {
            self.scheme = Some(Scheme::NekoparaVol1);
            self.scheme_from = "eliF / Adler-32".into();
            return;
        }
        let mut fits: Vec<&Found> = Vec::new();
        for f in found.iter().filter(|f| !matches!(f.scheme, Scheme::Hxv4(..))) {
            if !fits.iter().any(|x| x.scheme.same(&f.scheme)) && probes.iter().all(|&i| self.matches(i, &f.scheme)) {
                fits.push(f);
            }
        }
        let names = |list: &mut dyn Iterator<Item = &Found>| list.map(|f| f.scheme.detail()).collect::<Vec<_>>().join("；");
        match fits.as_slice() {
            [f] => {
                self.scheme = Some(f.scheme.clone());
                self.scheme_from.clone_from(&f.from);
            }
            [] => self.problems.push(trf!(
                "Adler-32 校验不匹配（已尝试：{}），请通过 --filter 指定",
                "Adler-32 mismatch (tried: {}); specify with --filter",
                names(&mut found.iter().filter(|f| !matches!(f.scheme, Scheme::Hxv4(..))))
            )),
            _ => self.problems.push(trf!(
                "多个过滤器均匹配（{}），请通过 --filter 指定",
                "Multiple filters match ({}); specify with --filter",
                names(&mut fits.iter().copied())
            )),
        }
    }

    /// 重新定过滤器（候选多了的时候）。Hxv4 的不变。
    pub fn rechoose(&mut self, found: &[Found]) {
        if !self.is_hxv4() {
            self.scheme = None;
            self.scheme_from.clear();
            self.problems.clear();
            self.choose(found);
        }
    }

    /// 正文密钥尚未验证的零校验字段补丁，需要从同游戏可信头样本补充候选。
    pub(crate) fn needs_zero_psb_keys(&self) -> bool {
        self.zero_psb_keys.is_empty()
            && self.scheme.as_ref().is_none_or(|s| matches!(s, Scheme::CxdecFs(_)))
            && self.entries.iter().any(|e| e.adler == 0 && hashed_name(&e.raw_name) && e.name != e.raw_name)
    }

    pub(crate) fn rechoose_zero_psb_keys(&mut self, found: &[Found], keys: &[u32]) {
        self.zero_psb_keys = keys.to_vec();
        self.rechoose(found);
    }

    /// 抽查哪些成员：最小的 16 个，和至少 4 KB 的最小的 4 个（有的过滤器开头一段和后面不一样）。
    fn probes(&self) -> Vec<usize> {
        let mut list: Vec<usize> = (0..self.entries.len()).filter(|&i| self.entries.get(i).is_some_and(|e| !e.notice && e.size > 0)).collect();
        let size = |i: &usize| self.entries.get(*i).map_or(0, |e| e.size);
        list.sort_by_key(|i| (size(i), *i));
        let mut out: Vec<usize> = list.iter().copied().take(16).collect();
        out.extend(list.iter().copied().filter(|i| size(i) >= 4096).take(4));
        out.sort_unstable();
        out.dedup();
        out
    }

    /// 由成员的已知文件头推出的过滤器候选（扩展名是 png、ogg、tlg、mpg 的成员）：只是候选，要核对。
    /// 过滤器对每个成员都一样，真的那个从任何一个已知文件头的成员都推得出来；每种扩展名看索引里最前面的 4 个
    /// （只为少读，选哪个由 Adler-32 核对和“唯一”决定）。
    pub fn derive(&self) -> Result<Vec<Scheme>> {
        use rayon::prelude::*;
        let mut seen: HashMap<String, usize> = HashMap::new();
        let list: Vec<(&Entry, String)> = self
            .entries
            .iter()
            .filter(|e| !e.notice && e.size >= 64)
            .map(|e| (e, crate::game::ext_of(&e.name)))
            .filter(|(_, ext)| crate::keys::has_header(ext))
            .filter(|(_, ext)| {
                let n = seen.entry(ext.clone()).or_default();
                *n += 1;
                *n <= 4
            })
            .collect();
        let each: Vec<Vec<Scheme>> = list
            .par_iter()
            .map(|(e, ext)| Ok(crate::keys::derive(ext, e.adler, &self.raw_head(e, 64).with_context(|| e.name.clone())?)))
            .collect::<Result<_>>()?;
        let mut out: Vec<Scheme> = Vec::new();
        for s in each.into_iter().flatten() {
            if !out.iter().any(|t| t.same(&s)) {
                out.push(s);
            }
        }
        Ok(out)
    }

    fn matches(&self, i: usize, scheme: &Scheme) -> bool {
        let Some(e) = self.entries.get(i) else { return false };
        let Ok(mut b) = self.unpacked(e) else { return false };
        if matches!(scheme, Scheme::CxdecFs(_)) && !hashed_name(&e.raw_name) {
            return Adler::of(&b) == e.adler;
        }
        if matches!(scheme, Scheme::NekoparaVol2) {
            if Adler::of(&b) == e.adler {
                return true;
            }
            return nekopara_vol2_filter(e.adler, &b).is_some_and(|f| {
                f.apply(0, &mut b);
                Adler::of(&b) == e.adler
            });
        }
        if matches!(scheme, Scheme::NekoparaVol1) && Adler::of(&b) == e.adler {
            return true;
        }
        scheme.apply(e.adler, self.key(e).ok().flatten(), 0, &mut b).is_ok()
            && if zero_checksum::applies(e, scheme) { zero_checksum::valid(&e.name, &b, &self.zero_psb_keys) } else { Adler::of(&b) == e.adler }
    }

    pub fn entry(&self, i: usize) -> Result<&Entry> {
        self.entries.get(i).context(tr!("成员序号越界", "member index out of range"))
    }

    /// Hxv4 的成员密钥（不是 Hxv4 的封包是 None）。
    fn key(&self, e: &Entry) -> Result<Option<(u64, bool)>> {
        if !self.is_hxv4() {
            return Ok(None);
        }
        let b = e
            .bindings
            .first()
            .with_context(|| trf!("{}：Hxv4 名字表里没有这个成员，没有密钥", "{}: the member is not in the Hxv4 name table, it has no key", e.name))?;
        Ok(Some((b.key, b.open)))
    }

    /// 解压、还没过滤的内容；长度要和索引里写的一样。
    fn unpacked(&self, e: &Entry) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(usize::try_from(e.size).unwrap_or(0).min(1 << 30));
        for s in &e.segments {
            let b = self.slice(s.offset, s.stored)?;
            if s.packed() { out.extend(inflate(b, usize::try_from(s.size)?)?) } else { out.extend_from_slice(b) }
        }
        ensure!(
            out.len() as u64 == e.size,
            "{}",
            trf!("{}：各段合起来 {} 字节，索引里写的是 {}", "{}: the segments add up to {} bytes, the index says {}", e.name, out.len(), e.size)
        );
        Ok(out)
    }

    fn filter(&self, e: &Entry, offset: u64, data: &mut [u8]) -> Result<()> {
        let s =
            self.scheme.as_ref().with_context(|| trf!("{} 的过滤器不明，无法读取成员", "the filter of {} is unknown; members cannot be read", self.name()))?;
        // Hxv4 封包里名字表没有的成员：索引里写的是真名（样本里只有 data.xp3 的 startup.tjs，引擎按普通 XP3 的名字找到它），
        // 原样存放、不过滤。样本 3 部的这类成员原样的 Adler-32 都对得上；读的时候照样核对，不对就报错。
        if self.is_hxv4() && e.bindings.is_empty() {
            return Ok(());
        }
        if matches!(s, Scheme::NekoparaVol2) {
            ensure!(offset == 0 && data.len() as u64 == e.size, "NEKOPARA Vol. 2 needs the full member");
            if Adler::of(data) == e.adler {
                return Ok(());
            }
            let filter = nekopara_vol2_filter(e.adler, data).context("NEKOPARA Vol. 2 first byte could not be recovered")?;
            filter.apply(0, data);
            return Ok(());
        }
        if matches!(s, Scheme::NekoparaVol1) && offset == 0 && data.len() as u64 == e.size && Adler::of(data) == e.adler {
            return Ok(());
        }
        if matches!(s, Scheme::CxdecFs(_)) && !hashed_name(&e.raw_name) {
            return Ok(());
        }
        s.apply(e.adler, self.key(e)?, offset, data)
    }

    fn entry_filter_of(&self, e: &Entry) -> Result<EntryFilter> {
        if e.notice {
            return Ok(EntryFilter::Plain);
        }
        let s =
            self.scheme.as_ref().with_context(|| trf!("{} 的过滤器不明，无法读取成员", "the filter of {} is unknown; members cannot be read", self.name()))?;
        if self.is_hxv4() && e.bindings.is_empty() {
            return Ok(EntryFilter::Plain);
        }
        if matches!(s, Scheme::CxdecFs(_)) && !hashed_name(&e.raw_name) {
            return Ok(EntryFilter::Plain);
        }
        if matches!(s, Scheme::NekoparaVol2) {
            let raw = self.unpacked(e)?;
            if Adler::of(&raw) == e.adler {
                return Ok(EntryFilter::Plain);
            }
            let filter = nekopara_vol2_filter(e.adler, &raw).context("NEKOPARA Vol. 2 first byte could not be recovered")?;
            let mut check = raw;
            filter.apply(0, &mut check);
            ensure!(Adler::of(&check) == e.adler, "NEKOPARA Vol. 2 Adler-32 mismatch");
            return Ok(filter);
        }
        if matches!(s, Scheme::NekoparaVol1) && e.size <= 1 << 20 && Adler::of(&self.unpacked(e)?) == e.adler {
            return Ok(EntryFilter::Plain);
        }
        EntryFilter::prepare(s, e.adler, self.key(e)?)
    }

    /// 预计算成员 `i` 的过滤器状态（供多次 `peek_at_with` / 流式读取复用，避免重复跑 Cxdec VM）。
    pub(crate) fn entry_filter(&self, i: usize) -> Result<EntryFilter> {
        let e = self.entry(i)?;
        self.entry_filter_of(e)
    }

    /// 一个成员的内容，用它的 Adler-32 核对过（不匹配报错）。警告文字原样（不是游戏资源，引擎不用）。
    pub fn read(&self, i: usize) -> Result<Vec<u8>> {
        let e = self.entry(i)?;
        let mut b = self.unpacked(e).with_context(|| e.name.clone())?;
        if e.notice {
            return Ok(b);
        }
        self.filter(e, 0, &mut b).with_context(|| e.name.clone())?;
        self.check_adler(e, &b)?;
        Ok(b)
    }

    /// 复用已预计算 [`EntryFilter`] 的整成员读取（同样校验 Adler-32）。
    pub(crate) fn read_with_filter(&self, i: usize, filter: &EntryFilter) -> Result<Vec<u8>> {
        let e = self.entry(i)?;
        let mut b = self.unpacked(e).with_context(|| e.name.clone())?;
        if e.notice {
            return Ok(b);
        }
        filter.apply(0, &mut b);
        self.check_adler(e, &b)?;
        Ok(b)
    }

    fn check_adler(&self, e: &Entry, b: &[u8]) -> Result<()> {
        if self.scheme.as_ref().is_some_and(|s| zero_checksum::applies(e, s)) {
            ensure!(zero_checksum::valid(&e.name, b, &self.zero_psb_keys), "{}: zero-Adler CxFilterFS member failed full format validation", e.name);
            return Ok(());
        }
        let sum = Adler::of(b);
        ensure!(
            sum == e.adler,
            "{}",
            trf!(
                "{}：Adler-32 不匹配（索引里是 {:08X}，解出来是 {sum:08X}）：过滤器（{}）对这个成员不对，或者数据已损坏",
                "{}: Adler-32 mismatch (index {:08X}, decoded {sum:08X}): the filter ({}) is wrong for this member, or the data is damaged",
                e.name,
                e.adler,
                self.scheme.as_ref().map_or_else(String::new, Scheme::detail)
            )
        );
        Ok(())
    }

    /// 没压缩、没过滤、连着存放的成员在封包文件里的位置和长度（含 exe 前缀 `base`）。
    pub fn plain_range(&self, i: usize) -> Option<(u64, u64)> {
        let e = self.entries.get(i)?;
        match e.segments.as_slice() {
            [s] if !s.packed() && (e.notice || matches!(self.scheme, Some(Scheme::Plain))) => Some((self.base.checked_add(s.offset)?, s.stored)),
            _ => None,
        }
    }

    /// 内容的开头一段：按需流式读取前 `n` 字节并过滤，不做整成员全量解压与整文件 Adler-32 核对（整文件核对保留在 [`Archive::read`]）。
    pub fn head(&self, i: usize, n: usize) -> Result<Vec<u8>> {
        let e = self.entry(i)?;
        let filter = self.entry_filter_of(e).with_context(|| e.name.clone())?;
        let mut out = self.raw_head(e, n).with_context(|| e.name.clone())?;
        filter.apply(0, &mut out);
        Ok(out)
    }

    /// 没核对的开头一段（只给找 Hxv4 名字用：认出来的名字有哈希核对，这里错了只是少认几个）。
    #[cfg(test)]
    pub(crate) fn peek(&self, i: usize, n: usize) -> Result<Vec<u8>> {
        self.head(i, n)
    }

    /// 复用已预计算 [`EntryFilter`] 的流式开头读取。
    pub(crate) fn peek_with(&self, i: usize, n: usize, filter: &EntryFilter) -> Result<Vec<u8>> {
        let e = self.entry(i)?;
        let mut out = self.raw_head(e, n).with_context(|| e.name.clone())?;
        filter.apply(0, &mut out);
        Ok(out)
    }

    /// 没核对的一段内容 `[at, at + n)`（找 Hxv4 名字时读图、声音里的文字块用；超出成员末尾的截掉）。各段都没压缩时直接取
    /// 封包里的那几段（只碰到这些字节，跳过的图像数据不读）；有压缩的段时整个解开一次，留在 `whole` 里给下一次用。
    pub(crate) fn peek_at(&self, i: usize, at: u64, n: usize, whole: &mut Option<Vec<u8>>) -> Result<Vec<u8>> {
        let e = self.entry(i)?;
        let end = at.saturating_add(n as u64).min(e.size);
        if at >= end {
            return Ok(Vec::new());
        }
        let filter = self.entry_filter_of(e)?;
        self.peek_at_with(i, at, n, &filter, whole)
    }

    /// 复用已预计算 [`EntryFilter`] 的随机区间读取 `[at, at + n)`。
    pub(crate) fn peek_at_with(&self, i: usize, at: u64, n: usize, filter: &EntryFilter, whole: &mut Option<Vec<u8>>) -> Result<Vec<u8>> {
        let e = self.entry(i)?;
        let end = at.saturating_add(n as u64).min(e.size);
        if at >= end {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(usize::try_from(end - at)?);
        if e.segments.iter().any(Segment::packed) {
            if whole.is_none() {
                *whole = Some(self.unpacked(e)?);
            }
            let w = whole.as_deref().unwrap_or_default();
            out.extend_from_slice(w.get(usize::try_from(at)?..usize::try_from(end)?).unwrap_or_default());
        } else {
            let mut pos = 0u64;
            for s in &e.segments {
                let next = pos.checked_add(s.size).context(tr!("XP3 成员段长度溢出", "XP3 segment length overflow"))?;
                let (lo, hi) = (pos.max(at), next.min(end));
                if lo < hi {
                    let off = s.offset.checked_add(lo - pos).context(tr!("XP3 段位置溢出", "XP3 segment offset overflow"))?;
                    out.extend_from_slice(self.slice(off, hi - lo)?);
                }
                pos = next;
            }
        }
        filter.apply(at, &mut out);
        Ok(out)
    }

    /// 创建按需流式读取成员 `i` 的 [`EntryReader`]（逐段惰性解压、精确偏移过滤、`skip` 零解密跳过载荷）。
    pub(crate) fn entry_reader<'a>(&'a self, i: usize, filter: &'a EntryFilter) -> Result<EntryReader<'a>> {
        let entry = self.entry(i)?;
        Ok(EntryReader { arc: self, entry, filter, seg_idx: 0, cur: None, pos: 0 })
    }

    /// 成员的数据在封包文件里从哪开始（第一段的位置；找名字时按它的先后读，读盘是顺序的）。
    pub(crate) fn data_offset(&self, i: usize) -> u64 {
        self.entries.get(i).and_then(|e| e.segments.first()).map_or(u64::MAX, |s| s.offset)
    }

    /// 批量向操作系统提示预取一批成员首段的前 `bytes_each` 字节；仅合并同页或紧邻（间隔 ≤ 4 KB）的区间，
    /// 既避免重复页表项又不会把几十 KB 的音频/像素载荷拉进内存，使 USB-NVMe / NVMe 高队列深度并发预读首部。
    #[cfg(windows)]
    pub(crate) fn prefetch_entries(&self, indices: &[usize], bytes_each: usize) {
        const MERGE_GAP: usize = 4096;
        const MAX_RUN: usize = 256 << 10;
        #[repr(C)]
        struct MemoryRangeEntry {
            virtual_address: *mut std::ffi::c_void,
            number_of_bytes: usize,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;
            fn PrefetchVirtualMemory(h_process: *mut std::ffi::c_void, number_of_entries: usize, virtual_addresses: *const MemoryRangeEntry, flags: u32)
            -> i32;
        }
        let map_ptr = self.map.as_ptr();
        let map_len = self.map.len();
        let mut spans: Vec<(usize, usize)> = Vec::with_capacity(indices.len());
        for &i in indices {
            let Some(e) = self.entries.get(i) else { continue };
            let Some(s) = e.segments.first() else { continue };
            let Some(start) = self.base.checked_add(s.offset).and_then(|v| usize::try_from(v).ok()) else { continue };
            if start >= map_len {
                continue;
            }
            let len = usize::try_from(s.stored).unwrap_or(bytes_each).min(bytes_each).min(map_len - start);
            if len == 0 {
                continue;
            }
            let end = start + len;
            if let Some(last) = spans.last_mut()
                && start >= last.1
                && start - last.1 <= MERGE_GAP
                && end - last.0 <= MAX_RUN
            {
                last.1 = end;
            } else {
                spans.push((start, end));
            }
        }
        if spans.is_empty() {
            return;
        }
        let ranges: Vec<MemoryRangeEntry> = spans
            .into_iter()
            .map(|(start, end)| {
                // SAFETY: `start < end <= map_len`, so the range lies strictly within the read-only `self.map`.
                MemoryRangeEntry { virtual_address: unsafe { map_ptr.add(start).cast_mut().cast() }, number_of_bytes: end - start }
            })
            .collect();
        // SAFETY: every entry in `ranges` points to a valid mapped region in this process; PrefetchVirtualMemory is a read-ahead hint only.
        let _ = unsafe { PrefetchVirtualMemory(GetCurrentProcess(), ranges.len(), ranges.as_ptr(), 0) };
    }

    #[cfg(not(windows))]
    pub(crate) fn prefetch_entries(&self, _indices: &[usize], _bytes_each: usize) {}

    /// 解压、还没过滤的开头一段。
    fn raw_head(&self, e: &Entry, n: usize) -> Result<Vec<u8>> {
        let cap = n.min(usize::try_from(e.size).unwrap_or(n)).min(1 << 20);
        let mut out = Vec::with_capacity(cap);
        for s in &e.segments {
            if out.len() >= n {
                break;
            }
            let b = self.slice(s.offset, s.stored)?;
            let want = (n - out.len()).min(usize::try_from(s.size)?);
            if s.packed() {
                let before = out.len();
                flate2::read::ZlibDecoder::new(b).take(want as u64).read_to_end(&mut out)?;
                ensure!(out.len() - before == want, "{}", tr!("XP3 压缩段比记录的短", "XP3 compressed segment is shorter than stated"));
            } else {
                out.extend_from_slice(b.get(..want).context(tr!("XP3 段比记录的短", "XP3 segment is shorter than stated"))?);
            }
        }
        Ok(out)
    }

    /// 内容和索引里的 Adler-32 对不对。
    pub fn verify(&self, i: usize, content: &[u8]) -> bool {
        self.entry(i).is_ok_and(|e| {
            e.notice
                || if self.scheme.as_ref().is_some_and(|s| zero_checksum::applies(e, s)) {
                    zero_checksum::valid(&e.name, content, &self.zero_psb_keys)
                } else {
                    e.adler == Adler::of(content)
                }
        })
    }

    /// 按名字找（不分大小写，`/`、`\` 一样；跳过警告成员，同名取索引里最后生效的一条）。
    pub fn find(&self, name: &str) -> Option<usize> {
        let n = normal(name);
        self.entries.iter().rposition(|e| !e.notice && (normal(&e.name) == n || normal(&e.raw_name) == n))
    }

    /// 换成认出来的名字（Hxv4）。
    pub fn rename(&mut self, names: &crate::names::Names) {
        for e in &mut self.entries {
            if let Some(b) = e.bindings.iter().find(|b| names.known(b)).or(e.bindings.first()) {
                e.name = names.resolve(b);
                e.hashed = names.hashed(b);
                e.named = names.source(b);
            }
        }
    }

    /// 写一个换过成员的封包：`changes` 里的用新内容（压缩、过滤照原来），其余的数据原样搬。
    pub fn repack(&self, changes: &BTreeMap<usize, Vec<u8>>, out: &Path) -> Result<()> {
        self.repack_with_ops(changes, &[], &BTreeSet::new(), out)
    }

    /// 写一个支持替换、新增、删除成员的封包（非 Hxv4 封包支持新增与删除；Hxv4 仅允许原地替换）。
    pub fn repack_with_ops(&self, changes: &BTreeMap<usize, Vec<u8>>, add: &[(String, Vec<u8>)], remove: &BTreeSet<usize>, out: &Path) -> Result<()> {
        let tmp = self.repack_staged_with_ops(changes, add, remove, out)?;
        if let Err(e) = std::fs::rename(&tmp, out).with_context(|| trf!("无法写入 {}", "cannot write {}", out.display())) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }

    /// 支持替换 / 新增 / 删除的暂存回封：先写同目录独立临时文件，不改目标。
    pub(crate) fn repack_staged_with_ops(
        &self, changes: &BTreeMap<usize, Vec<u8>>, add: &[(String, Vec<u8>)], remove: &BTreeSet<usize>, out: &Path,
    ) -> Result<PathBuf> {
        ensure!(self.scheme.is_some(), "{}", trf!("{} 的过滤器不明，不能回封", "the filter of {} is unknown; it cannot be repacked", self.name()));
        if self.is_hxv4() && (!add.is_empty() || !remove.is_empty()) {
            bail!(
                "{}",
                trf!(
                    "{} 是 Hxv4 封包，不支持新增或删除成员（仅支持替换已有成员内容）",
                    "{} is an Hxv4 archive; adding or removing members is not supported (only replacing existing members)",
                    self.name()
                )
            );
        }
        crate::fsx::check_writable(out)?;
        let tmp = temp_path(out);
        if let Err(e) = self.write_with_ops(changes, add, remove, &tmp) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(tmp)
    }

    /// 从零创建一个全新的非 Hxv4 XP3 封包（`files` 为 `(成员路径, 原始字节)`）。
    pub fn create_new(files: &[(String, Vec<u8>)], scheme: &Scheme, out: &Path) -> Result<()> {
        use rayon::prelude::*;
        ensure!(!matches!(scheme, Scheme::Hxv4(..)), "{}", tr!("新建封包不支持 Hxv4 加密格式", "creating a new archive does not support Hxv4"));
        ensure!(!matches!(scheme, Scheme::CxdecFs(_)), "{}", tr!("Cxdec FS 名字表回封尚未实现", "Cxdec FS name-table writing is not implemented"));
        crate::fsx::check_writable(out)?;
        let prepared: Vec<PreparedAdd<'_>> = files.par_iter().map(|(name, content)| prepare_new_member(name, content, scheme)).collect::<Result<_>>()?;
        let tmp = temp_path(out);
        let res = (|| -> Result<()> {
            let mut w = std::io::BufWriter::with_capacity(4 << 20, crate::fsx::create(&tmp)?);
            w.write_all(MAGIC)?;
            w.write_all(&[0u8; 8])?;
            let mut at = 19u64;
            let mut index = Vec::new();
            for item in &prepared {
                let (file_chunk, next_at) = write_prepared_member(item, scheme, at, &mut w)?;
                at = next_at;
                put_chunk(&mut index, b"File", &file_chunk);
            }
            let packed = deflate_default(&index)?;
            w.write_all(&[1])?;
            w.write_all(&(packed.len() as u64).to_le_bytes())?;
            w.write_all(&(index.len() as u64).to_le_bytes())?;
            w.write_all(&packed)?;
            w.flush()?;
            let mut f = w.into_inner().map_err(|e| e.into_error())?;
            use std::io::Seek as _;
            f.seek(std::io::SeekFrom::Start(11))?;
            f.write_all(&at.to_le_bytes())?;
            drop(f);
            Ok(())
        })();
        if let Err(e) = res {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if let Err(e) = std::fs::rename(&tmp, out).with_context(|| trf!("无法写入 {}", "cannot write {}", out.display())) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }

    pub(crate) fn write_with_ops(&self, changes: &BTreeMap<usize, Vec<u8>>, add: &[(String, Vec<u8>)], remove: &BTreeSet<usize>, tmp: &Path) -> Result<()> {
        use rayon::prelude::*;
        if self.is_hxv4() && (!add.is_empty() || !remove.is_empty()) {
            bail!(
                "{}",
                trf!(
                    "{} 是 Hxv4 封包，不支持新增或删除成员（仅支持替换已有成员内容）",
                    "{} is an Hxv4 archive; adding or removing members is not supported (only replacing existing members)",
                    self.name()
                )
            );
        }
        let scheme =
            self.scheme.as_ref().with_context(|| trf!("{} 的过滤器不明，不能回封", "the filter of {} is unknown; it cannot be repacked", self.name()))?;
        ensure!(!matches!(scheme, Scheme::CxdecFs(_)), "{}", tr!("Cxdec FS 名字表回封尚未实现", "Cxdec FS name-table writing is not implemented"));
        struct PreparedChange {
            adler: u32,
            flags: u32,
            size: u64,
            body: Vec<u8>,
        }
        let change_list: Vec<(usize, &Vec<u8>)> = changes.iter().filter(|(i, _)| !remove.contains(*i)).map(|(&i, c)| (i, c)).collect();
        let mut prepared_changes: HashMap<usize, PreparedChange> = change_list
            .into_par_iter()
            .map(|(i, content)| -> Result<(usize, PreparedChange)> {
                let e = self.entry(i)?;
                let adler = Adler::of(content);
                let mut probe = e.clone();
                probe.adler = adler;
                let mut b = content.clone();
                self.filter(&probe, 0, &mut b).with_context(|| e.name.clone())?;
                let packed = e.packed().then(|| deflate_default(&b)).transpose()?.filter(|p| p.len() < b.len());
                let flags = e.segments.first().map_or(0, |s| s.flags & !7) | u32::from(packed.is_some());
                let size = b.len() as u64;
                let body = packed.unwrap_or(b);
                Ok((i, PreparedChange { adler, flags, size, body }))
            })
            .collect::<Result<_>>()?;
        let prepared_adds: Vec<PreparedAdd<'_>> = add.par_iter().map(|(name, content)| prepare_new_member(name, content, scheme)).collect::<Result<_>>()?;

        let mut w = std::io::BufWriter::with_capacity(4 << 20, crate::fsx::create(tmp)?);
        if self.base > 0 {
            let stub = self.map.get(..usize::try_from(self.base)?).context(tr!("XP3 前置程序段超出了文件", "XP3 executable prefix runs past the file"))?;
            w.write_all(stub)?;
        }
        // 头：记号、（版本 2.30 的）假索引块，到第一段数据为止原样搬。
        let first = self.data_start();
        w.write_all(self.slice(0, first)?)?;
        let mut at = first;
        // 几个成员可以共用一段数据：只写一次。
        let mut moved: HashMap<(u64, u64), u64> = HashMap::new();
        let mut chunks: Vec<Vec<u8>> = vec![Vec::new(); self.entries.len()];
        let mut order: Vec<usize> = (0..self.entries.len()).filter(|i| !remove.contains(i)).collect();
        order.sort_by_key(|&i| self.entries.get(i).and_then(|e| e.segments.first()).map_or(0, |s| s.offset));
        for i in order {
            let e = self.entry(i)?;
            let mut new = e.clone();
            if let Some(prep) = prepared_changes.remove(&i) {
                new.adler = prep.adler;
                w.write_all(&prep.body)?;
                let stored = prep.body.len() as u64;
                new.segments = vec![Segment { flags: prep.flags, offset: at, size: prep.size, stored }];
                (new.size, new.stored) = (prep.size, stored);
                at = at.checked_add(stored).context(tr!("XP3 封包大小溢出", "XP3 archive size overflow"))?;
            } else {
                for s in &mut new.segments {
                    let from = (s.offset, s.stored);
                    s.offset = match moved.get(&from) {
                        Some(&o) => o,
                        None => {
                            let start = at;
                            w.write_all(self.slice(s.offset, s.stored)?)?;
                            moved.insert(from, start);
                            at = at.checked_add(s.stored).context(tr!("XP3 封包大小溢出", "XP3 archive size overflow"))?;
                            start
                        }
                    };
                }
            }
            if let Some(c) = chunks.get_mut(i) {
                *c = new.build()?;
            }
        }
        let mut added_chunks: Vec<Vec<u8>> = Vec::with_capacity(prepared_adds.len());
        for item in &prepared_adds {
            let (file_chunk, next_at) = write_prepared_member(item, scheme, at, &mut w)?;
            at = next_at;
            added_chunks.push(file_chunk);
        }
        let mut index = Vec::new();
        for c in &self.chunks {
            if let Chunk::File(i) = c
                && remove.contains(i)
            {
                continue;
            }
            let (tag, body) = match c {
                Chunk::File(i) => (*b"File", chunks.get(*i).cloned().unwrap_or_default()),
                Chunk::Hxv4 { offset, len, flags } => {
                    w.write_all(self.slice(*offset, u64::from(*len))?)?;
                    let mut b = at.to_le_bytes().to_vec();
                    b.extend(len.to_le_bytes());
                    b.extend(flags.to_le_bytes());
                    at = at.checked_add(u64::from(*len)).context(tr!("XP3 封包大小溢出", "XP3 archive size overflow"))?;
                    (*b"Hxv4", b)
                }
                Chunk::Other(tag, b) => (*tag, b.clone()),
            };
            put_chunk(&mut index, &tag, &body);
        }
        for file_chunk in added_chunks {
            put_chunk(&mut index, b"File", &file_chunk);
        }
        let packed = deflate_default(&index)?;
        w.write_all(&[1])?;
        w.write_all(&(packed.len() as u64).to_le_bytes())?;
        w.write_all(&(index.len() as u64).to_le_bytes())?;
        w.write_all(&packed)?;
        w.flush()?;
        let mut f = w.into_inner().map_err(|e| e.into_error())?;
        use std::io::Seek as _;
        let slot = self.base.checked_add(self.index_slot()?).context(tr!("XP3 索引槽位置溢出", "XP3 index slot offset overflow"))?;
        f.seek(std::io::SeekFrom::Start(slot))?;
        f.write_all(&at.to_le_bytes())?;
        drop(f);
        Ok(())
    }

    /// 第一段数据的位置（头到这里为止）。
    fn data_start(&self) -> u64 {
        let segments = self.entries.iter().flat_map(|e| &e.segments).map(|s| s.offset);
        let special = self.chunks.iter().filter_map(|c| if let Chunk::Hxv4 { offset, .. } = c { Some(*offset) } else { None });
        segments.chain(special).min().unwrap_or(19)
    }

    /// 真正的索引位置写在哪：头里的位置指向一个空的、带“后面还有”标志的块时（版本 2.30 的头），在那一块后面。
    fn index_slot(&self) -> Result<u64> {
        let mut slot = 11u64;
        let mut seen = std::collections::HashSet::new();
        loop {
            ensure!(seen.insert(slot), "{}", tr!("XP3 的索引头绕圈了", "cyclic XP3 index header"));
            let at = Reader::new(self.slice(slot, 8)?).u64()?;
            let mut h = Reader::new(self.slice(at, 9)?);
            let (flag, stored) = (h.u8()?, h.u64()?);
            if flag & 0x80 == 0 || flag & 7 != 0 || stored != 0 || at >= self.data_start() {
                return Ok(slot);
            }
            slot = at.checked_add(9).context(tr!("XP3 索引头位置溢出", "XP3 index header offset overflow"))?;
        }
    }
}

/// 由完整成员的 Adler-32 反推 NEKOPARA Vol. 2 首字节的异或值。
fn nekopara_vol2_filter(adler: u32, raw: &[u8]) -> Option<EntryFilter> {
    let (&first, rest) = raw.split_first()?;
    let key = crate::keys::nekopara_vol1_key(adler);
    let sum = rest.iter().map(|&b| u64::from(b ^ key)).sum::<u64>() % 65_521;
    let plain_first = (u64::from(adler & 0xFFFF) + 65_521 - 1 - sum) % 65_521;
    let plain_first = u8::try_from(plain_first).ok()?;
    Some(EntryFilter::FirstByte { first: first ^ plain_first, rest: key })
}

/// 单成员预计算的过滤状态：对同一成员多次分段或流式读取时只算一次（避免重复跑 Cxdec VM）。
#[derive(Debug, Clone)]
pub(crate) enum EntryFilter {
    Plain,
    Byte(u8),
    FirstByte { first: u8, rest: u8 },
    Pair(u8, u8),
    Rolling(Vec<u8>),
    Cxdec(crate::cxdec::PreparedState),
}

impl EntryFilter {
    fn prepare(scheme: &Scheme, hash: u32, key: Option<(u64, bool)>) -> Result<Self> {
        Ok(match scheme {
            Scheme::Plain => Self::Plain,
            Scheme::NekoparaVol1 => Self::Byte(crate::keys::nekopara_vol1_key(hash)),
            Scheme::NekoparaVol2 => bail!("NEKOPARA Vol. 2 needs the full member"),
            Scheme::Byte { shift } => Self::Byte((hash >> shift) as u8),
            Scheme::Pair => Self::Pair((hash >> 5) as u8, (hash >> 8) as u8),
            Scheme::Rolling { seed, period } => {
                ensure!(*period > 0, "{}", tr!("滚动异或周期不能为 0", "rolling XOR period is 0"));
                let mut state = (hash ^ seed) & 0x7FFF_FFFF;
                state |= state << 31;
                let mut round = vec![0u8; *period];
                for b in &mut round {
                    *b = state as u8;
                    state = ((state & 0xFFFF_FFFE) << 23) | (state >> 8);
                }
                Self::Rolling(round)
            }
            Scheme::Cxdec(f) | Scheme::CxdecFs(f) => Self::Cxdec(f.prepare_hash(hash)),
            Scheme::Hxv4(_, f) => {
                let (key, open) = key.context(tr!("Hxv4 的成员没有密钥（名字表里没有它）", "the Hxv4 member has no key (it is not in the name table)"))?;
                Self::Cxdec(f.prepare_key(key, open))
            }
        })
    }

    pub(crate) fn apply(&self, offset: u64, data: &mut [u8]) {
        match self {
            Self::Plain => {}
            Self::Byte(k) => {
                if *k != 0 {
                    data.iter_mut().for_each(|b| *b ^= *k);
                }
            }
            Self::FirstByte { first, rest } => {
                data.iter_mut().zip(offset..).for_each(|(b, at)| *b ^= if at == 0 { *first } else { *rest });
            }
            Self::Pair(a, c) => {
                data.iter_mut().zip(offset..).for_each(|(b, at)| *b ^= if at <= 0x64 || at & 4 != 0 { *a } else { *c });
            }
            Self::Rolling(round) => {
                if !round.is_empty() {
                    let skip = usize::try_from(offset % round.len() as u64).unwrap_or(0);
                    data.iter_mut().zip(round.iter().cycle().skip(skip)).for_each(|(b, k)| *b ^= k);
                }
            }
            Self::Cxdec(state) => state.apply(offset, data),
        }
    }
}

enum SegStream<'a> {
    Raw(&'a [u8]),
    Packed { dec: flate2::read::ZlibDecoder<&'a [u8]>, left: u64 },
}

/// 单个 XP3 成员的按需流式读取器：惰性解压段并在精确成员偏移处应用 [`EntryFilter`]。
pub(crate) struct EntryReader<'a> {
    arc: &'a Archive,
    entry: &'a Entry,
    filter: &'a EntryFilter,
    seg_idx: usize,
    cur: Option<SegStream<'a>>,
    pos: u64,
}

impl EntryReader<'_> {
    pub(crate) fn pos(&self) -> u64 {
        self.pos
    }

    pub(crate) fn remaining(&self) -> u64 {
        self.entry.size.saturating_sub(self.pos)
    }

    fn ensure_seg(&mut self) -> Result<bool> {
        while self.cur.is_none() {
            let Some(s) = self.entry.segments.get(self.seg_idx) else {
                return Ok(false);
            };
            self.seg_idx += 1;
            if s.size == 0 {
                continue;
            }
            let b = self.arc.slice(s.offset, s.stored)?;
            if s.packed() {
                self.cur = Some(SegStream::Packed { dec: flate2::read::ZlibDecoder::new(b), left: s.size });
            } else {
                let sz = usize::try_from(s.size)?;
                let raw = b.get(..sz).context(tr!("XP3 段比记录的短", "XP3 segment is shorter than stated"))?;
                self.cur = Some(SegStream::Raw(raw));
            }
        }
        Ok(true)
    }

    /// 向前跳过最多 `n` 字节并返回实际跳过字节数：未压缩段 O(1) 跳过，压缩段用 8 KB 栈缓冲弃置且不做解密。
    pub(crate) fn skip(&mut self, n: u64) -> Result<u64> {
        let mut todo = n.min(self.remaining());
        let mut skipped = 0u64;
        let mut scratch = [0u8; 8192];
        while todo > 0 {
            if !self.ensure_seg()? {
                break;
            }
            match self.cur.as_mut() {
                Some(SegStream::Raw(slice)) => {
                    let take = usize::try_from(todo.min(slice.len() as u64))?;
                    *slice = slice.get(take..).unwrap_or_default();
                    if slice.is_empty() {
                        self.cur = None;
                    }
                    self.pos += take as u64;
                    todo -= take as u64;
                    skipped += take as u64;
                }
                Some(SegStream::Packed { dec, left }) => {
                    let cap = scratch.len().min(usize::try_from(todo.min(*left)).unwrap_or(scratch.len()));
                    let got = dec.read(&mut scratch[..cap])?;
                    if got == 0 {
                        ensure!(*left == 0, "{}", tr!("XP3 压缩段比记录的短", "XP3 compressed segment is shorter than stated"));
                        self.cur = None;
                        continue;
                    }
                    *left -= got as u64;
                    if *left == 0 {
                        self.cur = None;
                    }
                    self.pos += got as u64;
                    todo -= got as u64;
                    skipped += got as u64;
                }
                None => break,
            }
        }
        Ok(skipped)
    }
}

impl std::io::Read for EntryReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let rem = self.remaining();
        if buf.is_empty() || rem == 0 {
            return Ok(0);
        }
        let max_len = buf.len().min(usize::try_from(rem).unwrap_or(usize::MAX));
        let dst = &mut buf[..max_len];
        loop {
            if !self.ensure_seg().map_err(std::io::Error::other)? {
                return Ok(0);
            }
            match self.cur.as_mut() {
                Some(SegStream::Raw(slice)) => {
                    let take = dst.len().min(slice.len());
                    dst[..take].copy_from_slice(&slice[..take]);
                    *slice = slice.get(take..).unwrap_or_default();
                    if slice.is_empty() {
                        self.cur = None;
                    }
                    self.filter.apply(self.pos, &mut dst[..take]);
                    self.pos += take as u64;
                    return Ok(take);
                }
                Some(SegStream::Packed { dec, left }) => {
                    let cap = dst.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
                    let got = dec.read(&mut dst[..cap])?;
                    if got == 0 {
                        if *left > 0 {
                            return Err(std::io::Error::other(tr!("XP3 压缩段比记录的短", "XP3 compressed segment is shorter than stated")));
                        }
                        self.cur = None;
                        continue;
                    }
                    *left -= got as u64;
                    if *left == 0 {
                        self.cur = None;
                    }
                    self.filter.apply(self.pos, &mut dst[..got]);
                    self.pos += got as u64;
                    return Ok(got);
                }
                None => return Ok(0),
            }
        }
    }
}

static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 保留完整文件名再附 PID 与自增序号的临时路径，避免 `bg.bin`/`bg.xp3` 等互撞。
pub(crate) fn temp_path(out: &Path) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = out.file_name().map(std::ffi::OsString::from).unwrap_or_else(|| std::ffi::OsString::from("xp3"));
    name.push(format!(".{}.{seq}.tmp", std::process::id()));
    out.with_file_name(name)
}

fn put_chunk(out: &mut Vec<u8>, tag: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(tag);
    out.extend_from_slice(&(body.len() as u64).to_le_bytes());
    out.extend_from_slice(body);
}

struct PreparedAdd<'a> {
    name: &'a str,
    adler: u32,
    is_packed: bool,
    size: u64,
    body: Vec<u8>,
}

fn prepare_new_member<'a>(name: &'a str, content: &[u8], scheme: &Scheme) -> Result<PreparedAdd<'a>> {
    ensure!(!name.is_empty(), "{}", tr!("成员路径不能为空", "member path cannot be empty"));
    let adler = Adler::of(content);
    let mut b = content.to_vec();
    scheme.apply(adler, None, 0, &mut b).with_context(|| name.to_owned())?;
    let packed = deflate_default(&b).ok().filter(|p| p.len() < b.len());
    let is_packed = packed.is_some();
    let size = content.len() as u64;
    let body = packed.unwrap_or(b);
    Ok(PreparedAdd { name, adler, is_packed, size, body })
}

fn write_prepared_member(item: &PreparedAdd<'_>, scheme: &Scheme, at: u64, w: &mut impl std::io::Write) -> Result<(Vec<u8>, u64)> {
    let stored = item.body.len() as u64;
    w.write_all(&item.body)?;
    let next_at = at.checked_add(stored).context(tr!("XP3 封包大小溢出", "XP3 archive size overflow"))?;

    let utf16_len = u16::try_from(item.name.encode_utf16().count()).with_context(|| trf!("成员名过长：{}", "member name too long: {}", item.name))?;
    let mut info = (if matches!(scheme, Scheme::Plain) { 0u32 } else { PROTECTED }).to_le_bytes().to_vec();
    info.extend_from_slice(&item.size.to_le_bytes());
    info.extend_from_slice(&stored.to_le_bytes());
    info.extend_from_slice(&utf16_len.to_le_bytes());
    info.extend_from_slice(&utf16_bytes(item.name));

    let mut segm = u32::from(item.is_packed).to_le_bytes().to_vec();
    for v in [at, item.size, stored] {
        segm.extend_from_slice(&v.to_le_bytes());
    }

    let mut file_chunk = Vec::new();
    put_chunk(&mut file_chunk, b"adlr", &item.adler.to_le_bytes());
    put_chunk(&mut file_chunk, b"info", &info);
    put_chunk(&mut file_chunk, b"segm", &segm);
    Ok((file_chunk, next_at))
}

impl Entry {
    /// `File` 块：在原样内容上改 info 的长度、segm、adlr。
    fn build(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut r = Reader::new(&self.chunk);
        while r.remaining() > 0 {
            let (tag, data) = chunk(&mut r)?;
            let body = match &tag {
                b"info" => {
                    let mut b = data.get(..4).unwrap_or_default().to_vec();
                    b.extend(self.size.to_le_bytes());
                    b.extend(self.stored.to_le_bytes());
                    b.extend_from_slice(data.get(20..).unwrap_or_default());
                    b
                }
                b"segm" => {
                    let mut b = Vec::new();
                    for s in &self.segments {
                        b.extend(s.flags.to_le_bytes());
                        [s.offset, s.size, s.stored].iter().for_each(|v| b.extend(v.to_le_bytes()));
                    }
                    b
                }
                b"adlr" => self.adler.to_le_bytes().to_vec(),
                _ => data.to_vec(),
            };
            out.extend(tag);
            out.extend((body.len() as u64).to_le_bytes());
            out.extend(body);
        }
        Ok(out)
    }
}

/// 名字的规范形式：小写、`/`。
pub fn normal(name: &str) -> String {
    name.replace('\\', "/").to_lowercase()
}

/// 一个 XP3 附在 exe 后面（段数据之后）吗。
pub fn embedded(b: &[u8]) -> bool {
    crate::pe::Image::parse(b).is_some_and(|i| b.get(i.end()..).is_some_and(|o| find(o, MAGIC).is_some()))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::Arc;

    use crate::cxdec::{Filter, tests::sample};

    #[test]
    fn nekopara_vol1_installed_archive() {
        let Ok(root) = std::env::var("NEKOPARA_VOL1_GAME") else { return };
        let mut total = 0;
        for (file, count) in [
            ("data.xp3", 1206),
            ("adultsonly.xp3", 1649),
            ("emote.xp3", 87),
            ("emotewin.xp3", 39),
            ("emotewin_low.xp3", 39),
            ("evimage.xp3", 93),
            ("patch.xp3", 91),
            ("patch2.xp3", 3),
            ("voice.xp3", 4844),
        ] {
            let a = Archive::open(&Path::new(&root).join(file), &[]).unwrap();
            assert_eq!(a.entries.iter().filter(|e| !e.notice).count(), count, "{file}");
            assert!(a.has_elif(), "{file}");
            assert!(a.scheme.as_ref().is_some_and(|s| s.same(&Scheme::NekoparaVol1)), "{file}: {:?}", a.problems);
            let hashed = a.entries.iter().filter(|e| !e.notice && e.raw_name.len() == 32 && e.raw_name.bytes().all(|c| c.is_ascii_hexdigit())).count();
            let named = a.entries.iter().filter(|e| !e.notice && e.name != e.raw_name).count();
            assert_eq!(named, hashed, "{file}: restored {named} of {hashed} hashed names");
            for (i, entry) in a.entries.iter().enumerate().filter(|(_, e)| !e.notice && e.size <= 64 << 20) {
                let bytes = a.read(i).unwrap_or_else(|e| panic!("{file}/{}: {e:#}", entry.name));
                let head = a.head(i, 256).unwrap();
                assert_eq!(head, bytes[..bytes.len().min(256)], "{file}/{}", entry.name);
            }
            if file == "data.xp3" {
                let forced = Archive::open(&Path::new(&root).join(file), &[Found { scheme: Scheme::Plain, from: "--filter".into() }]).unwrap();
                assert!(forced.scheme.is_none(), "explicit --filter plain was overridden");
                let i = a.entries.iter().position(|e| e.name.ends_with(".png") && e.size < 2 << 20).unwrap();
                let bytes = a.read(i).unwrap();
                let image = crate::images::decode(&bytes).unwrap();
                assert!(image.width > 0 && image.height > 0);
                for name in ["video/nekopara_ed.wmv", "video/nekopara_op.wmv"] {
                    let i = a.find(name).unwrap();
                    assert!(a.entries[i].size > 64 << 20);
                    let head = a.head(i, 4096).unwrap();
                    assert!(matches!(crate::ops::detect_member(name, &head), crate::ops::Kind::Video));
                }
            }
            if file == "voice.xp3" {
                let i = a.entries.iter().position(|e| e.name.ends_with(".ogg")).unwrap();
                let bytes = a.read(i).unwrap();
                assert!(matches!(crate::ops::detect_member(&a.entries[i].name, &bytes), crate::ops::Kind::Ogg));
            }
            if file == "emotewin.xp3" {
                let i = a.entries.iter().position(|e| e.name.ends_with(".psb")).unwrap();
                let bytes = a.read(i).unwrap();
                assert!(matches!(crate::ops::detect_member(&a.entries[i].name, &bytes), crate::ops::Kind::Psb));
            }
            eprintln!("{file}: {count} resources, {named} names restored, Adler-32 checks passed");
            total += count;
        }
        assert_eq!(total, 8051);
    }

    #[test]
    #[ignore = "requires VNAB_PURESTATION_GAME local installation"]
    fn purestation_compiled_fs_installed_game() -> Result<()> {
        let root = PathBuf::from(std::env::var("VNAB_PURESTATION_GAME")?);
        let (found, notes) = crate::keys::recover_files(&root, &[root.join("PureStation.crack.exe")]);
        println!("PureStation schemes: {found:?}; notes: {notes:?}");
        ensure!(found.iter().any(|f| matches!(f.scheme, Scheme::CxdecFs(_))), "compiled FS filter not recovered: {notes:?}");
        for file in ["fgimage.xp3", "data.xp3", "emotedx.xp3", "bgimage.xp3"] {
            let a = Archive::open(&root.join(file), &found)?;
            ensure!(a.scheme.as_ref().is_some_and(|s| matches!(s, Scheme::CxdecFs(_))), "{file}: {:?}", a.problems);
            ensure!(a.entries.iter().filter(|e| !e.notice).all(|e| !hashed_name(&e.name)), "{file}: names unresolved");
            let mut checked = 0;
            for (i, e) in a.entries.iter().enumerate().filter(|(_, e)| !e.notice).step_by((a.entries.len() / 25).max(1)) {
                let bytes = a.read(i).with_context(|| format!("{file}/{}", e.name))?;
                ensure!(a.verify(i, &bytes));
                ensure!(a.head(i, 100)? == bytes[..bytes.len().min(100)], "{file}/{} streaming head mismatch", e.name);
                if bytes.len() > 2000 {
                    ensure!(a.peek_at(i, 1900, 200, &mut None)? == bytes[1900..bytes.len().min(2100)], "split seek mismatch");
                }
                checked += 1;
            }
            if file == "data.xp3" {
                let startup = a.find("startup.tjs").context("startup missing")?;
                ensure!(a.read(startup)?.starts_with(b"TJS2100\0"), "plain direct-name startup was filtered");
            }
            println!("{file}: {} members, {} notices, {checked} read/seek samples verified", a.entries.len(), a.entries.iter().filter(|e| e.notice).count());
        }
        Ok(())
    }

    #[test]
    fn hnfn_batched_names_keep_adler_collisions_separate_and_reject_traversal() {
        let temp = crate::samples::TempDir::new("hnfn");
        let path = temp.0.join("names.xp3");
        create(&[("first", b"a", false), ("second", b"b", false)], &Scheme::Plain, &path);
        let mut a = Archive::open(&path, &[Found { scheme: Scheme::Plain, from: String::new() }]).unwrap();
        let hash = 0x12345678u32;
        for (i, e) in a.entries.iter_mut().enumerate() {
            e.adler = hash;
            e.raw_name = format!("{i:032x}");
            e.name = e.raw_name.clone();
        }
        let name = |text: &str, nul: bool| {
            let mut b = hash.to_le_bytes().to_vec();
            b.extend((text.encode_utf16().count() as u16).to_le_bytes());
            b.extend(utf16_bytes(text));
            if nul {
                b.extend([0, 0]);
            }
            Chunk::Other(*b"hnfn", b)
        };
        a.chunks = vec![name("bgm/first.ogg.sli", true), name("bgm/second.ogg.sli", false), Chunk::File(0), Chunk::File(1)];
        a.apply_elif_names().unwrap();
        assert_eq!(a.entries[0].name, "bgm/first.ogg.sli");
        assert_eq!(a.entries[1].name, "bgm/second.ogg.sli");
        a.entries[0].name = a.entries[0].raw_name.clone();
        for unsafe_name in ["../outside.tjs", "C:/outside.tjs", "/outside.tjs", "safe/../outside.tjs", "nul\0.tjs"] {
            a.chunks = vec![name(unsafe_name, false), Chunk::File(0)];
            a.apply_elif_names().unwrap();
            assert_eq!(a.entries[0].name, a.entries[0].raw_name);
        }
    }

    #[test]
    fn elif_order_resolves_adler_collisions_and_plain_exceptions() {
        let temp = crate::samples::TempDir::new("xp3-elif");
        let path = temp.0.join("names.xp3");
        create(&[("a", b"first", false), ("b", b"second", false)], &Scheme::Plain, &path);
        let mut a = Archive::open(&path, &[Found { scheme: Scheme::Plain, from: String::new() }]).unwrap();
        let hash = 0x1234_5678u32;
        let make_elif = |name: &str| {
            let mut data = hash.to_le_bytes().to_vec();
            data.extend((name.encode_utf16().count() as u16).to_le_bytes());
            data.extend(utf16_bytes(name));
            data.extend([0, 0]);
            Chunk::Other(*b"eliF", data)
        };
        for (i, ch) in ['a', 'b'].into_iter().enumerate() {
            let raw = ch.to_string().repeat(32);
            a.entries[i].raw_name = raw.clone();
            a.entries[i].name = raw;
            a.entries[i].adler = hash;
        }
        a.chunks = vec![make_elif("image/first.png"), Chunk::File(0), make_elif("image/second.png"), Chunk::File(1)];
        a.apply_elif_names().unwrap();
        assert_eq!(a.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["image/first.png", "image/second.png"]);

        let mut neko = a.clone();
        neko.entries[0].name = neko.entries[0].raw_name.clone();
        neko.chunks = vec![make_elif("bgm/bgm_01.ogg.sli"), Chunk::File(0)];
        if let Chunk::Other(tag, _) = &mut neko.chunks[0] {
            *tag = *b"neko";
        }
        neko.apply_elif_names().unwrap();
        assert_eq!(neko.entries[0].name, "bgm/bgm_01.ogg.sli");

        let mut plain = Archive::open(&path, &[Found { scheme: Scheme::Plain, from: String::new() }]).unwrap();
        plain.scheme = Some(Scheme::NekoparaVol1);
        plain.entries[0].flags = PROTECTED;
        assert_eq!(plain.read(0).unwrap(), b"first");
        assert_eq!(plain.head(0, 5).unwrap(), b"first");
    }

    #[test]
    fn nekopara_vol2_installed_archives_restore_names_and_content() {
        let Ok(root) = std::env::var("NEKOPARA_VOL2_GAME") else { return };
        for archive in ["patch.xp3", "data.xp3", "emote.xp3", "voice.xp3"] {
            let a = Archive::open(&Path::new(&root).join(archive), &[]).unwrap();
            assert!(a.scheme.as_ref().is_some_and(|s| s.same(&Scheme::NekoparaVol2)), "{archive}: {:?}", a.problems);
            // Some updates contain only root-level files. A slash is not evidence
            // of recovery; check the original hashed entry names directly.
            assert!(a.entries.iter().any(|e| hashed_name(&e.raw_name) && e.name != e.raw_name), "{archive}: names were not restored");
            assert!(a.entries.iter().filter(|e| hashed_name(&e.raw_name)).all(|e| e.name != e.raw_name), "{archive}: unresolved names");
            if archive == "data.xp3" {
                let startup = a.find("startup.tjs").unwrap();
                let bytes = a.read(startup).unwrap();
                if !bytes.starts_with(b"TJS2100") {
                    let text = crate::text::decode(&bytes, None).unwrap();
                    assert!(!text.lossy && !text.text.trim().is_empty(), "startup is neither bytecode nor readable source");
                }
            }
            for (i, _) in a.entries.iter().enumerate().filter(|(_, e)| !e.notice && e.size > 0).take(3) {
                let bytes = a.read(i).unwrap();
                assert!(a.verify(i, &bytes), "{archive}: {i}");
                assert_eq!(a.head(i, 16).unwrap(), bytes[..bytes.len().min(16)]);
            }
        }
    }

    #[test]
    fn nekopara_extra_installed_archives_ignore_hashed_notice() {
        let Ok(root) = std::env::var("NEKOPARA_EXTRA_GAME") else { return };
        for archive in ["data.xp3", "bgm.xp3", "bgimage.xp3", "emote.xp3", "emotedx.xp3", "koneko.xp3", "steam.xp3"] {
            let a = Archive::open(&Path::new(&root).join(archive), &[]).unwrap();
            assert!(a.scheme.as_ref().is_some_and(|s| s.same(&Scheme::NekoparaVol2)), "{archive}: {:?}", a.problems);
            for (i, _) in a.entries.iter().enumerate().filter(|(_, e)| !e.notice && e.size > 0).take(3) {
                let bytes = a.read(i).unwrap_or_else(|e| panic!("{archive}/{i}: {e:#}"));
                assert!(a.verify(i, &bytes), "{archive}/{i}");
            }
            if matches!(archive, "bgimage.xp3" | "emote.xp3" | "emotedx.xp3" | "steam.xp3") {
                assert_eq!(a.entries.iter().filter(|e| e.notice).count(), 1, "{archive}");
            }
            assert!(
                a.entries.iter().filter(|e| e.raw_name.len() == 32 && e.raw_name.bytes().all(|b| b.is_ascii_hexdigit())).all(|e| e.name != e.raw_name),
                "{archive}: unresolved hashed names"
            );
            if matches!(archive, "emote.xp3" | "emotedx.xp3") {
                let i = a.entries.iter().position(|e| e.name.ends_with(".psb")).unwrap();
                let bytes = a.read(i).unwrap();
                crate::psb::Psb::parse_key(&bytes, Some(742_877_301)).unwrap_or_else(|e| panic!("{archive}/{i}: {e:#}"));
            }
        }
    }

    /// 新建一个封包：(名字, 内容, 压缩)。
    pub fn create(files: &[(&str, &[u8], bool)], scheme: &Scheme, out: &Path) {
        let mut b = MAGIC.to_vec();
        b.extend([0; 8]);
        let mut index = Vec::new();
        let put = |out: &mut Vec<u8>, tag: &[u8], body: &[u8]| {
            out.extend(tag);
            out.extend((body.len() as u64).to_le_bytes());
            out.extend(body);
        };
        for (name, content, packed) in files {
            let adler = Adler::of(content);
            let mut raw = content.to_vec();
            scheme.apply(adler, None, 0, &mut raw).unwrap();
            let body = if *packed { deflate_default(&raw).unwrap() } else { raw };
            let mut info = (if matches!(scheme, Scheme::Plain) { 0 } else { PROTECTED }).to_le_bytes().to_vec();
            info.extend((content.len() as u64).to_le_bytes());
            info.extend((body.len() as u64).to_le_bytes());
            info.extend((name.encode_utf16().count() as u16).to_le_bytes());
            info.extend(crate::io::utf16_bytes(name));
            let mut segm = u32::from(*packed).to_le_bytes().to_vec();
            [b.len() as u64, content.len() as u64, body.len() as u64].iter().for_each(|v| segm.extend(v.to_le_bytes()));
            let mut file = Vec::new();
            put(&mut file, b"adlr", &adler.to_le_bytes());
            put(&mut file, b"info", &info);
            put(&mut file, b"segm", &segm);
            put(&mut file, b"xtra", b"keep");
            put(&mut index, b"File", &file);
            b.extend(body);
        }
        let at = b.len() as u64;
        b[11..19].copy_from_slice(&at.to_le_bytes());
        b.push(0);
        b.extend((index.len() as u64).to_le_bytes());
        b.extend(index);
        crate::fsx::write(out, &b).unwrap();
    }

    #[test]
    fn round_trips_with_every_scheme() {
        let t = crate::samples::TempDir::new("xp3");
        let (p, table) = sample();
        let big: Vec<u8> = (0..40000u32).map(|i| (i / 7) as u8).collect();
        let files: [(&str, &[u8], bool); 4] = [
            ("a/startup.tjs", b"some text that is longer than sixty-four bytes so that it is used as a probe", true),
            ("b.bin", &big, true),
            ("c\\d.png", &big, false),
            ("e", b"", false),
        ];
        let seed = Scheme::Rolling { seed: 0x0ABC_DEF0, period: 31 };
        for scheme in [
            Scheme::Plain,
            Scheme::NekoparaVol1,
            Scheme::Byte { shift: 5 },
            Scheme::Pair,
            seed.clone(),
            Scheme::Cxdec(Arc::new(Filter::classic(&p, &table).unwrap())),
        ] {
            let path = t.0.join("a.xp3");
            create(&files, &scheme, &path);
            let found = [Found { scheme: Scheme::Byte { shift: 1 }, from: "x".into() }, Found { scheme: scheme.clone(), from: "y".into() }];
            let a = Archive::open(&path, &found).unwrap();
            assert_eq!(a.scheme.as_ref().unwrap().name(), scheme.name());
            for (i, (_, content, _)) in files.iter().enumerate() {
                assert_eq!(a.read(i).unwrap(), *content);
                assert!(a.verify(i, content));
                assert_eq!(a.head(i, 10).unwrap(), &content[..content.len().min(10)]);
            }
            assert_eq!((a.find("C/D.PNG"), a.find("nope")), (Some(2), None));
            let q = t.0.join("b.xp3");
            a.repack(&BTreeMap::from([(0, b"new".to_vec()), (2, vec![5; 70000])]), &q).unwrap();
            let b = Archive::open(&q, &found).unwrap();
            assert_eq!((b.read(0).unwrap(), b.read(1).unwrap(), b.read(2).unwrap()), (b"new".to_vec(), big.clone(), vec![5; 70000]));
            assert!(b.entries.iter().enumerate().all(|(i, _)| b.verify(i, &b.read(i).unwrap())));
            assert!(b.entries[0].chunk.windows(4).any(|w| w == b"keep"));
        }
        // 没找到过滤器：由文件头反推参数。
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend((0..300u32).map(|i| (i * 5) as u8));
        for scheme in [Scheme::Byte { shift: 3 }, Scheme::Pair, Scheme::Rolling { seed: 0x2F91_DE55, period: 31 }, Scheme::Rolling { seed: 7, period: 32 }] {
            let path = t.0.join("derive.xp3");
            create(&[("a.png", &png, false), ("b.txt", &big, true)], &scheme, &path);
            let mut a = Archive::open(&path, &[]).unwrap();
            assert!(a.scheme.is_none());
            let mut tried = vec![Found { scheme: Scheme::Plain, from: String::new() }];
            tried.extend(a.derive().unwrap().into_iter().map(|scheme| Found { scheme, from: String::new() }));
            a.rechoose(&tried);
            assert!(a.scheme.as_ref().unwrap().same(&scheme), "{:?} {:?}", a.scheme, a.problems);
            assert_eq!(a.read(1).unwrap(), big);
        }
        // 没有对得上的过滤器。
        create(&files[..2], &seed, &t.0.join("c.xp3"));
        let a = Archive::open(&t.0.join("c.xp3"), &[]).unwrap();
        assert!(a.scheme.is_none() && !a.problems.is_empty() && a.repack(&BTreeMap::new(), &t.0.join("d.xp3")).is_err());
        std::fs::write(t.0.join("bad"), b"XP3").unwrap();
        assert!(Archive::open(&t.0.join("bad"), &[]).is_err());
    }

    fn found(list: &[Scheme]) -> Vec<Found> {
        list.iter().map(|s| Found { scheme: s.clone(), from: String::new() }).collect()
    }

    /// 几个候选都匹配、没有候选、空封包、Adler-32 不匹配、没有 adlr：都报错，不挑一个、不当对。
    #[test]
    fn filter_errors() {
        let t = crate::samples::TempDir::new("xp3err");
        let path = t.0.join("a.xp3");
        // 全是 0 字节：单字节异或里哈希右移出来是 0 的几个都对得上。
        let zeros = vec![0u8; 100];
        create(&[("a.bin", &zeros, false)], &Scheme::Plain, &path);
        let hash = Adler::of(&zeros);
        let same: Vec<Scheme> = (0..32).filter(|s| (hash >> s) as u8 == 0).map(|shift| Scheme::Byte { shift }).collect();
        assert!(!same.is_empty());
        let a = Archive::open(&path, &found(&[[Scheme::Plain].as_slice(), &same].concat())).unwrap();
        assert!(a.scheme.is_none() && a.problems.iter().any(|p| p.contains("--filter")), "{:?}", a.problems);
        drop(a);
        let a = Archive::open(&path, &[]).unwrap();
        assert!(a.scheme.is_none() && a.read(0).is_err() && a.head(0, 4).is_err());
        drop(a);
        // 空封包。
        create(&[("e", b"", false)], &Scheme::Plain, &path);
        assert!(Archive::open(&path, &found(&[Scheme::Plain])).unwrap().scheme.is_none());
        // 成员数据坏了：读的时候核对 Adler-32（抽查里没有它）。
        let text = b"a member long enough to be checked, a member long enough to be checked".to_vec();
        let other = b"another member".to_vec();
        create(&[("a.txt", &text, false), ("b.txt", &other, false)], &Scheme::Plain, &path);
        let mut b = std::fs::read(&path).unwrap();
        let at = b.windows(text.len()).position(|w| w == text.as_slice()).unwrap();
        b[at] ^= 1;
        std::fs::write(&path, &b).unwrap();
        let a = Archive::open(&path, &found(&[Scheme::Plain])).unwrap();
        assert!(a.scheme.is_none() || a.read(0).is_err());
        drop(a);
        // 没有 adlr：引擎报读取错误。
        create(&[("a.txt", &text, false)], &Scheme::Plain, &path);
        let mut b = std::fs::read(&path).unwrap();
        let at = b.windows(4).rposition(|w| w == b"adlr").unwrap();
        b[at..at + 4].copy_from_slice(b"xdlr");
        std::fs::write(&path, &b).unwrap();
        assert!(Archive::open(&path, &found(&[Scheme::Plain])).is_err());
    }

    /// 流式 head、find 逆序跳过警告成员、带 exe 前缀的 plain_range 与回封、自指索引头防死循环、唯一临时文件名。
    #[test]
    fn streaming_head_embedded_repack_and_guards() {
        let t = crate::samples::TempDir::new("xp3_extra");
        let path = t.0.join("dup.xp3");
        let probe = b"a longer text so that it can be used to choose the filter of the archive ......";
        let notice_name = format!("{NOTICE}info");
        create(
            &[("dup.txt", b"first", false), (&notice_name, b"notice", false), ("dup.txt", b"second", false), ("probe.txt", probe, true)],
            &Scheme::Plain,
            &path,
        );
        let a = Archive::open(&path, &found(&[Scheme::Plain])).unwrap();
        assert_eq!(a.find("dup.txt"), Some(2));
        assert!(a.entries[1].notice && a.find(&notice_name).is_none());
        // 流式 head 只解前 n 字节（多块压缩流末尾损坏时不解到末尾，也不校验整文件 Adler-32）；read 仍严格校验全文件。
        let big_path = t.0.join("head.xp3");
        let mut payload = b"HEADER64_".to_vec();
        let mut state = 0x1234_5678u32;
        for _ in 0..131_072 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            payload.push((state >> 24) as u8);
        }
        create(&[("probe.txt", probe, true), ("big.bin", &payload, true)], &Scheme::Plain, &big_path);
        // 篡改 big.bin 压缩流最后几个字节（影响末尾解压与整文件 Adler-32，但不影响前 9 字节流式解压）。
        let mut raw = std::fs::read(&big_path).unwrap();
        let a_ok = Archive::open(&big_path, &found(&[Scheme::Plain])).unwrap();
        let seg = &a_ok.entries[1].segments[0];
        let tail = (a_ok.base + seg.offset + seg.stored - 4) as usize;
        drop(a_ok);
        raw[tail] ^= 0xFF;
        std::fs::write(&big_path, &raw).unwrap();
        let mut a = Archive::open(&big_path, &found(&[Scheme::Plain])).unwrap();
        a.scheme = Some(Scheme::Plain);
        assert_eq!(a.head(1, 9).unwrap(), b"HEADER64_");
        assert!(a.read(1).is_err());
        drop(a);
        // 附在 exe 后的 XP3（base > 0）：plain_range 包含 base，回封后保留 exe 前缀且可重新打开。
        let stub = [b"MZ".as_slice(), &[0u8; 30]].concat();
        assert_eq!(stub.len(), 32);
        let raw_xp3 = std::fs::read(&path).unwrap();
        let exe_path = t.0.join("game.exe");
        std::fs::write(&exe_path, [&stub[..], &raw_xp3[..]].concat()).unwrap();
        assert!(is_xp3(&exe_path), "附带 XP3 的 exe 必须被 is_xp3 识别");
        let a = Archive::open(&exe_path, &found(&[Scheme::Plain])).unwrap();
        assert_eq!(a.base, 32);
        let (off, len) = a.plain_range(2).unwrap();
        let on_disk = std::fs::read(&exe_path).unwrap();
        assert_eq!(&on_disk[off as usize..(off + len) as usize], b"second");
        let out_exe = t.0.join("game_out.exe");
        a.repack(&BTreeMap::from([(2, b"patched".to_vec())]), &out_exe).unwrap();
        let out_bytes = std::fs::read(&out_exe).unwrap();
        assert!(out_bytes.starts_with(&stub));
        let b = Archive::open(&out_exe, &found(&[Scheme::Plain])).unwrap();
        assert_eq!(b.read(2).unwrap(), b"patched");
        // 临时文件名不把 bg.bin / bg.xp3 撞到一起。
        assert_ne!(temp_path(&t.0.join("bg.bin")), temp_path(&t.0.join("bg.xp3")));
        // 自指的假索引块：index_slot 报错而不是死循环。
        let mut cyc = MAGIC.to_vec();
        cyc.extend(19u64.to_le_bytes()); // 索引槽 11 -> 19
        cyc.push(0x80); // flag 0x80（还有下一块，不压缩）
        cyc.extend(0u64.to_le_bytes()); // 载荷长度 stored = 0
        cyc.extend(19u64.to_le_bytes()); // 下一块又指向 19
        let cyc_path = t.0.join("cyc.xp3");
        std::fs::write(&cyc_path, &cyc).unwrap();
        assert!(Archive::open(&cyc_path, &found(&[Scheme::Plain])).is_err());
    }
}
