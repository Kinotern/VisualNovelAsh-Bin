//! PAK 封包：一对文件 `NAME.idx`（索引）+ `NAME.pak`（成员数据首尾相接，没有文件头）。
//!
//! ```text
//! NAME.idx = 加密的索引行 × 容量  +  u32 种子（明文）
//! 索引行（解密后）：名字（以 0 结尾、0 填充）  偏移  长度；长度（低 32 位）是 0 的行就是表的结尾
//! ```
//!
//! | 表项 | 名字 | 偏移 / 长度 | 见于 |
//! |---|---|---|---|
//! | 长（40 字节） | 24 字节 | 各 u64 | 较新的版本（索引 400004 或 800004 字节 = 1 万 / 2 万行） |
//! | 短（28 字节） | 20 字节 | 各 u32 | 较老的版本（索引 280004 字节 = 1 万行） |
//!
//! 偏移字段比成员在 `.pak` 里的位置多 [`BASE`]（第一个成员的偏移字段就是 `BASE`）。
//! 加密见 [`crate::crypt`]：整个索引（不含末尾的种子）用 C 运行库发生器按索引密钥逐字节异或。
//! 用哪种表项看索引文件的大小：引擎（exe）按写死的长度读索引（逆向笔记 A1：old 10000×28、g2/g3 10000×40、g1 20000×40，
//! 后面 4 字节是种子），所以文件只有 280004 / 400004 / 800004 字节三种；别的长度引擎读不了，这里报错。
//!
//! 引擎那边的限制（反汇编里看到的，写回时会检查）：
//!
//! - 表的结尾看“长度为 0”，所以不能有 0 字节的成员——它后面的成员引擎全都看不到；
//! - 索引读进来以后重排成哈希表，表长是不超过 N 的最大素数（1 万行的索引 N = 10000 → 9973；2 万行的 N = 19000 → 18979），
//!   成员数到了表长引擎会死循环，所以成员最多“表长 − 1”个（见 [`member_limit`]）；
//! - 索引的行数是 exe 里写死的（文件必须正好“行数 × 行长 + 4”字节），新建封包要按目标游戏的行数；
//! - 新版的长度只读低 32 位；名字查找不分大小写；脚本封包整个只读前 10,000,000 字节。
//!
//! 读写无损：每行的名字字段原样保留，容量、种子、空行都照原文件，所以不改时写回逐字节相同。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use vnab_core::cache::{self, Stamp};
use vnab_kit::incremental::{atomic_write, base_archive, record_base_stamp};

use crate::crypt;
use crate::text::{self, Codepage};

const IDX_CACHE_NS: cache::Scope<'static> = cache::Scope::engine("eagls", cache::kind::INDEX);
const IDX_CACHE_MAGIC: &[u8; 16] = b"VNAB_EAGLS_IDX1\0";

/// 偏移字段的基数：成员在 `.pak` 里的位置 = 偏移字段 − `BASE`。
pub const BASE: u64 = 0x174B;

/// 索引行的布局。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// 名字 20 字节，偏移、长度各 u32。
    Short,
    /// 名字 24 字节，偏移、长度各 u64。
    Long,
}

/// 引擎认的三种索引：(行布局, 行数)。行数是 exe 里写死的（逆向笔记 A1、§6.2）。
pub const SHAPES: [(Layout, usize); 3] = [(Layout::Short, 10000), (Layout::Long, 10000), (Layout::Long, 20000)];

impl Layout {
    pub fn name_len(self) -> usize {
        match self {
            Layout::Short => 20,
            Layout::Long => 24,
        }
    }

    /// 一行的字节数。
    pub fn row(self) -> usize {
        match self {
            Layout::Short => 28,
            Layout::Long => 40,
        }
    }

    /// 给人看的写法：`短行 28 字节`。
    pub fn label(self) -> String {
        match self {
            Layout::Short => trf!("短行 {} 字节", "short {}-byte rows", self.row()),
            Layout::Long => trf!("长行 {} 字节", "long {}-byte rows", self.row()),
        }
    }
}

/// 一个成员。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    /// 名字字段原样（0 之后可能还有别的字节）。
    raw_name: Vec<u8>,
    /// 在 `.pak` 里的位置（已减去 [`BASE`]）。
    pub offset: u64,
    pub size: u64,
}

impl Entry {
    /// 新成员（名字用 CP932 写进名字字段）；名字放不下时出错。
    pub fn new(name: &str, layout: Layout) -> Result<Self> {
        let bytes = text::encode(name, Codepage::Cp932)?;
        ensure!(
            !bytes.is_empty() && bytes.len() < layout.name_len(),
            "{}",
            trf!("成员名 {name} 太长（最多 {} 字节）", "member name {name} is too long (at most {} bytes)", layout.name_len() - 1)
        );
        let mut raw_name = bytes;
        raw_name.resize(layout.name_len(), 0);
        Ok(Self { name: name.to_owned(), raw_name, offset: 0, size: 0 })
    }
}

/// 解出来的索引。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Index {
    pub layout: Layout,
    /// 种子（文件末 4 字节）。
    pub seed: u32,
    pub entries: Vec<Entry>,
    /// 成员之后的行（原样；一般全是 0）。
    rest: Vec<u8>,
}

impl Index {
    fn encode_cache(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(16 + self.entries.len() * (self.layout.name_len() + 16));
        buf.push(match self.layout {
            Layout::Short => 0,
            Layout::Long => 1,
        });
        buf.extend_from_slice(&self.seed.to_le_bytes());
        buf.extend_from_slice(&(self.capacity() as u32).to_le_bytes());
        buf.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for e in &self.entries {
            buf.extend_from_slice(&e.raw_name);
            buf.extend_from_slice(&e.offset.to_le_bytes());
            buf.extend_from_slice(&e.size.to_le_bytes());
        }
        let all_zero = self.rest.iter().all(|&b| b == 0);
        buf.push(u8::from(all_zero));
        if !all_zero {
            buf.extend_from_slice(&self.rest);
        }
        buf
    }

    fn decode_cache(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 13 {
            return None;
        }
        let layout = match bytes[0] {
            0 => Layout::Short,
            1 => Layout::Long,
            _ => return None,
        };
        let seed = u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
        let capacity = u32::from_le_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]) as usize;
        let count = u32::from_le_bytes([bytes[9], bytes[10], bytes[11], bytes[12]]) as usize;
        if count > capacity || !SHAPES.contains(&(layout, capacity)) {
            return None;
        }
        let name_len = layout.name_len();
        let entry_rec = name_len + 16;
        let entries_end = 13usize.checked_add(count.checked_mul(entry_rec)?)?;
        if entries_end >= bytes.len() {
            return None;
        }
        let mut entries = Vec::with_capacity(count);
        let mut pos = 13usize;
        for _ in 0..count {
            let raw_name = bytes[pos..pos + name_len].to_vec();
            let nul = raw_name.iter().position(|&b| b == 0)?;
            let name = text::decode(&raw_name[..nul], Codepage::Cp932);
            pos += name_len;
            let offset = u64::from_le_bytes(bytes[pos..pos + 8].try_into().ok()?);
            pos += 8;
            let size = u64::from_le_bytes(bytes[pos..pos + 8].try_into().ok()?);
            pos += 8;
            entries.push(Entry { name, raw_name, offset, size });
        }
        let rest_len = (capacity - count) * layout.row();
        let all_zero = bytes[pos];
        pos += 1;
        let rest = match all_zero {
            1 => {
                if pos != bytes.len() {
                    return None;
                }
                vec![0u8; rest_len]
            }
            0 => {
                if bytes.len() - pos != rest_len {
                    return None;
                }
                bytes[pos..].to_vec()
            }
            _ => return None,
        };
        Some(Self { layout, seed, entries, rest })
    }

    /// 容量：索引里一共多少行。
    pub fn capacity(&self) -> usize {
        self.entries.len() + self.rest.len() / self.layout.row()
    }

    /// 数据超出 `.pak` 末尾的成员有几个（`.pak` 被截断了）。
    pub fn missing(&self, pak_len: u64) -> usize {
        self.entries.iter().filter(|e| e.offset.checked_add(e.size).is_none_or(|end| end > pak_len)).count()
    }

    /// 引擎认的索引：文件长度 → (行布局, 行数)。见模块说明。
    pub fn shape_of(len: usize) -> Result<(Layout, usize)> {
        SHAPES.iter().find(|(l, rows)| rows * l.row() + 4 == len).copied().with_context(|| {
            tr!(
                format!("索引 {len} 字节：引擎只读 280004（1 万行 × 28）、400004（1 万行 × 40）、800004（2 万行 × 40）字节的索引"),
                format!(
                    "the index is {len} {}: the engine only reads 280004 (10000 × 28), 400004 (10000 × 40) or 800004 (20000 × 40) byte indexes",
                    vnab_core::log::noun(len, "bytes")
                )
            )
        })
    }

    /// 解密并解析。行布局按文件长度（[`Self::shape_of`]）；表在长度（低 32 位）为 0 的行结束（引擎的规则，逆向笔记 A2）。
    /// 名字没有结尾的 0、偏移比 [`BASE`] 小、成员前后重叠、长度的高 32 位不是 0（引擎不读它）时报错（多半是密钥不对）。
    pub fn parse(bytes: &[u8], key: &[u8]) -> Result<Self> {
        let (layout, _) = Self::shape_of(bytes.len())?;
        ensure!(!key.is_empty(), "{}", tr!("索引密钥是空的", "the index key is empty"));
        let n = bytes.len() - 4;
        let seed = u32::from_le_bytes([bytes[n], bytes[n + 1], bytes[n + 2], bytes[n + 3]]);
        let mut body = bytes[..n].to_vec();
        crypt::xor_crand(&mut body, seed, key, 1)?;
        let (row, name_len) = (layout.row(), layout.name_len());
        let wrong = |k: usize, why: &str| trf!("索引第 {k} 行：{why}（密钥不对，或文件已损坏）", "index row {k}: {why} (wrong key, or a damaged file)");
        let mut entries = Vec::new();
        let mut used = 0;
        let mut at = 0u64;
        for (k, r) in body.chunks_exact(row).enumerate() {
            let size_at = name_len + if layout == Layout::Long { 8 } else { 4 };
            if r[size_at..size_at + 4] == [0; 4] {
                break;
            }
            let raw_name = r[..name_len].to_vec();
            let end = raw_name.iter().position(|&b| b == 0).with_context(|| wrong(k, tr!("名字没有结尾的 0", "the name has no NUL")))?;
            ensure!(end > 0, "{}", wrong(k, tr!("名字是空的", "the name is empty")));
            let le4 = |a: usize| u64::from(u32::from_le_bytes([r[a], r[a + 1], r[a + 2], r[a + 3]]));
            let (offset, size) = match layout {
                Layout::Short => (le4(20), le4(24)),
                Layout::Long => {
                    ensure!(
                        le4(36) == 0,
                        "{}",
                        wrong(
                            k,
                            tr!("长度的高 32 位不是 0（引擎只读低 32 位）", "the high 32 bits of the size are not 0 (the engine reads the low 32 bits only)")
                        )
                    );
                    (le4(24) | (le4(28) << 32), le4(32))
                }
            };
            let offset = offset.checked_sub(BASE).with_context(|| wrong(k, tr!("偏移比 0x174B 小", "the offset is below 0x174B")))?;
            ensure!(offset >= at, "{}", wrong(k, tr!("和前一个成员重叠", "overlaps the previous member")));
            at = offset.checked_add(size).with_context(|| wrong(k, tr!("偏移 + 长度溢出", "offset + size overflows")))?;
            entries.push(Entry { name: text::decode(&raw_name[..end], Codepage::Cp932), raw_name, offset, size });
            used += row;
        }
        Ok(Self { layout, seed, entries, rest: body[used..].to_vec() })
    }

    /// 生成索引文件（加密）。
    pub fn build(&self, key: &[u8]) -> Result<Vec<u8>> {
        let row = self.layout.row();
        let cap = self
            .entries
            .len()
            .checked_mul(row)
            .and_then(|n| n.checked_add(self.rest.len()))
            .and_then(|n| n.checked_add(4))
            .context(tr!("索引太大", "index too large"))?;
        let mut body = Vec::with_capacity(cap);
        for e in &self.entries {
            body.extend_from_slice(&e.raw_name);
            let offset = e.offset.checked_add(BASE).with_context(|| trf!("{} 的偏移溢出", "offset of {} overflows", e.name))?;
            let size = e.size;
            match self.layout {
                Layout::Short => {
                    let o = u32::try_from(offset)
                        .ok()
                        .with_context(|| trf!("{} 的偏移超过 4 GB，短表项放不下", "offset of {} exceeds 4 GB (short rows)", e.name))?;
                    let s = u32::try_from(size).ok().with_context(|| trf!("{} 超过 4 GB，短表项放不下", "{} exceeds 4 GB (short rows)", e.name))?;
                    body.extend_from_slice(&o.to_le_bytes());
                    body.extend_from_slice(&s.to_le_bytes());
                }
                Layout::Long => {
                    let s = u32::try_from(size).ok().with_context(|| {
                        trf!("{} 超过 4 GB，引擎只读长度的低 32 位", "{} exceeds 4 GB; the engine reads the low 32 bits of the size only", e.name)
                    })?;
                    body.extend_from_slice(&offset.to_le_bytes());
                    body.extend_from_slice(&u64::from(s).to_le_bytes());
                }
            }
        }
        body.extend_from_slice(&self.rest);
        crypt::xor_crand(&mut body, self.seed, key, 1)?;
        body.extend_from_slice(&self.seed.to_le_bytes());
        Ok(body)
    }

    /// 换成新的成员表（长度按 `members`，偏移首尾相接），容量不变。`members` 的第一项是原索引里的第几个成员
    /// （沿用它的名字字段，0 之后的字节也照旧），`None` 是新成员（用第二项的名字）。
    /// 至少要留一个空行（引擎靠它知道表到哪结束）。
    pub fn with_members(&self, members: &[(Option<usize>, String, u64)]) -> Result<Self> {
        let capacity = self.capacity();
        let limit = member_limit(capacity)?;
        ensure!(
            members.len() <= limit,
            "{}",
            tr!(
                format!("成员 {} 个，超过了引擎的上限（{capacity} 行的索引最多 {limit} 个）", members.len()),
                format!(
                    "{} {} {} the engine limit ({limit} for an index of {capacity} {})",
                    members.len(),
                    vnab_core::log::noun(members.len(), "members"),
                    vnab_core::log::verb(members.len(), "exceeds", "exceed"),
                    vnab_core::log::noun(capacity, "rows")
                )
            )
        );
        if let Some((_, name, _)) = members.iter().find(|m| m.2 == 0) {
            bail!(
                "{}",
                trf!(
                    "成员 {name} 为空（0 字节）：引擎将长度为 0 的行视为表尾，后续成员均将无法读取",
                    "member {name} is empty (0 bytes): the engine treats a zero length as the end of the table and would lose every member after it"
                )
            );
        }
        let mut entries = Vec::with_capacity(members.len());
        let mut offset = 0u64;
        for (from, name, size) in members {
            let mut e = match from {
                Some(i) => self.entries.get(*i).cloned().context(tr!("成员序号越界", "member index out of range"))?,
                None => Entry::new(name, self.layout)?,
            };
            e.offset = offset;
            e.size = *size;
            offset = offset.checked_add(*size).context(tr!("封包总大小溢出", "archive total size overflows"))?;
            entries.push(e);
        }
        let row = self.layout.row();
        let mut rest = self.rest.clone();
        // 成员变少了：原来的成员行并进空行区并清零（否则引擎会把旧行当成员）；变多了：从空行区前面拿。
        let target = (capacity - entries.len()) * row;
        if target > rest.len() {
            let mut cleared = vec![0; target - rest.len()];
            cleared.extend_from_slice(&rest);
            rest = cleared;
        } else {
            rest.drain(..rest.len() - target);
        }
        Ok(Self { layout: self.layout, seed: self.seed, entries, rest })
    }
}

/// 一个索引最多能放多少个成员。引擎把索引重排成哈希表，表长是不超过 N 的最大素数，成员数必须比表长少；
/// N 是 exe 里写死的：g1（2 万行的索引）是 19000（0x421B90 `mov esi,4A38h`），1 万行的是 10000（old / g2 / g3）。
/// 别的行数不是引擎的索引，报错。
pub fn member_limit(capacity: usize) -> Result<usize> {
    let n = match capacity {
        20000 => 19000,
        10000 => 10000,
        _ => bail!(
            "{}",
            tr!(
                format!("索引 {capacity} 行：引擎没有这种索引"),
                format!("an index of {capacity} {} is not an engine index", vnab_core::log::noun(capacity, "rows"))
            )
        ),
    };
    let is_prime = |p: usize| p >= 2 && (2..).take_while(|d| d * d <= p).all(|d| !p.is_multiple_of(d));
    Ok((2..=n).rev().find(|&p| is_prime(p)).map_or(0, |p| p - 1))
}

/// 打开的封包（`.pak` 内存映射，成员按需读）。
pub struct Archive {
    pub idx_path: PathBuf,
    pub pak_path: PathBuf,
    pub index: Index,
    map: Option<memmap2::Mmap>,
}

/// 与 `NAME.idx` 配对的 `.pak`（同一目录、同名，不分大小写）。
pub fn pak_of(idx: &Path) -> Option<PathBuf> {
    let direct = idx.with_extension("pak");
    if direct.is_file() {
        return Some(direct);
    }
    let stem = idx.file_stem()?.to_string_lossy().to_lowercase();
    std::fs::read_dir(idx.parent()?).ok()?.flatten().map(|e| e.path()).find(|p| {
        p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pak")) && p.file_stem().is_some_and(|s| s.to_string_lossy().to_lowercase() == stem)
    })
}

impl Index {
    /// 读取并解析 `idx_path`，命中本地缓存池 `engine/eagls/index` 时直接反序列化，未命中再解密解析并回写缓存。
    pub fn open_cached(idx_path: &Path, key: &[u8]) -> Result<Self> {
        let mut stamp = Stamp::for_scope(IDX_CACHE_NS, 1);
        let can_cache = stamp.module() && stamp.file(idx_path);
        stamp.bytes(key);
        let cache_key = stamp.finish_hex();

        if can_cache
            && let Some(cached) = cache::read_bytes(IDX_CACHE_NS, &cache_key, IDX_CACHE_MAGIC)
            && let Some(idx) = Self::decode_cache(&cached)
        {
            return Ok(idx);
        }
        let bytes = std::fs::read(idx_path).with_context(|| trf!("无法读取 {}", "Cannot read {}", idx_path.display()))?;
        let idx = Self::parse(&bytes, key).with_context(|| idx_path.display().to_string())?;
        if can_cache {
            let _ = cache::write_bytes_for(IDX_CACHE_NS, &cache_key, IDX_CACHE_MAGIC, &idx.encode_cache(), idx_path);
        }
        Ok(idx)
    }
}

impl Archive {
    /// 打开 `NAME.idx` 和同目录的 `NAME.pak`（解码后的索引会缓存在本地缓存池 `engine/eagls/index`）。
    pub fn open(idx_path: &Path, key: &[u8]) -> Result<Self> {
        let pak_path = pak_of(idx_path).with_context(|| trf!("{} 旁边没有同名的 .pak", "no .pak next to {}", idx_path.display()))?;
        let file = std::fs::File::open(&pak_path).with_context(|| trf!("无法打开 {}", "Cannot open {}", pak_path.display()))?;
        let len = file.metadata()?.len();
        // SAFETY：只读映射；游戏目录只读，运行期间不会被本程序改写。空文件不能映射。
        let map = if len == 0 {
            None
        } else {
            Some(unsafe { memmap2::Mmap::map(&file) }.with_context(|| trf!("映射 {} 失败", "Failed to map {}", pak_path.display()))?)
        };
        let index = Index::open_cached(idx_path, key)?;
        Ok(Self { idx_path: idx_path.to_path_buf(), pak_path, index, map })
    }

    /// 封包名（`.idx` 的文件名）。
    pub fn name(&self) -> String {
        self.idx_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// 按名字找成员（不分大小写）。
    pub fn find(&self, name: &str) -> Option<usize> {
        self.index.entries.iter().position(|e| e.name.eq_ignore_ascii_case(name))
    }

    /// 第 `i` 个成员的原始数据（没解密的）。
    pub fn read(&self, i: usize) -> Result<&[u8]> {
        let e = self.index.entries.get(i).context(tr!("成员序号越界", "member index out of range"))?;
        let data = self.map.as_deref().unwrap_or_default();
        let end = e.offset.checked_add(e.size).with_context(|| trf!("{} 的数据超出了封包", "data of {} runs past the archive", e.name))?;
        let (from, to) = (usize::try_from(e.offset)?, usize::try_from(end)?);
        data.get(from..to).with_context(|| trf!("{} 的数据超出了封包", "data of {} runs past the archive", e.name))
    }

    /// 回封：换掉 `changes` 里的成员（序号 → 新内容），其余原样，原子写到 `out_idx` 和同名的 `.pak`。
    /// 成员数据首尾相接；什么都不换时两个文件与原来逐字节相同（原封包本来就是首尾相接的话）。
    pub fn repack(&self, changes: &BTreeMap<usize, Vec<u8>>, out_idx: &Path, key: &[u8]) -> Result<()> {
        self.repack_full(changes, &HashSet::new(), &[], out_idx, key)
    }

    /// 完整原子回封：支持替换、删除与新增成员（受索引容量上限 `9972` / `18978` 约束），
    /// `.idx` 与 `.pak` 均先写临时 `.vnab-part-*` 文件、全部落盘后再原子替换，避免两者失步。
    pub fn repack_full(
        &self, changes: &BTreeMap<usize, Vec<u8>>, removed: &HashSet<usize>, extra: &[(String, Vec<u8>)], out_idx: &Path, key: &[u8],
    ) -> Result<()> {
        if let Some(i) = changes.keys().find(|i| **i >= self.index.entries.len()) {
            bail!("{}", trf!("要换的成员序号 {i} 超出了封包", "member {i} to replace is not in the archive"));
        }
        if let Some(i) = removed.iter().find(|i| **i >= self.index.entries.len()) {
            bail!("{}", trf!("要删除的成员序号 {i} 超出了封包", "member {i} to remove is not in the archive"));
        }
        let mut members: Vec<(Option<usize>, String, u64)> = Vec::with_capacity(self.index.entries.len() + extra.len());
        for (i, e) in self.index.entries.iter().enumerate() {
            if removed.contains(&i) {
                continue;
            }
            members.push((Some(i), e.name.clone(), changes.get(&i).map_or(e.size, |c| c.len() as u64)));
        }
        for (name, data) in extra {
            members.push((None, name.clone(), data.len() as u64));
        }
        let index = self.index.with_members(&members)?;
        let idx_bytes = index.build(key)?;
        let out_pak = out_idx.with_extension("pak");
        ensure!(out_pak != self.pak_path && out_idx != self.idx_path, "{}", tr!("不能覆盖正在读的封包", "refusing to overwrite the archive being read"));
        // 先写临时 .idx，再在内部原子写并替换 .pak，最后原子替换 .idx；任一步失败两者均不受损。
        atomic_write(out_idx, |tmp_idx| {
            std::fs::write(tmp_idx, &idx_bytes).with_context(|| tmp_idx.display().to_string())?;
            atomic_write(&out_pak, |tmp_pak| {
                let mut out = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(tmp_pak).with_context(|| tmp_pak.display().to_string())?);
                for i in 0..self.index.entries.len() {
                    if removed.contains(&i) {
                        continue;
                    }
                    match changes.get(&i) {
                        Some(c) => out.write_all(c)?,
                        None => out.write_all(self.read(i)?)?,
                    }
                }
                for (_, data) in extra {
                    out.write_all(data)?;
                }
                out.flush()?;
                Ok(())
            })
        })
    }
}

/// 增量原子回封：若 `out_idx` 与对应 `.pak` 已存在且均与原封包指纹一致，则直接以 `out_idx` 为基底累积写入，
/// 支持按成员名（不分大小写）替换、删除与新增成员，避免连续导入时后一次覆盖前一次的修改。
pub fn repack_incremental(
    orig_idx: &Path, out_idx: &Path, key: &[u8], replace_by_name: &HashMap<String, Vec<u8>>, remove_by_name: &HashSet<String>, extra: &[(String, Vec<u8>)],
) -> Result<usize> {
    let orig_pak = pak_of(orig_idx).with_context(|| trf!("{} 旁边没有同名的 .pak", "no .pak next to {}", orig_idx.display()))?;
    let out_pak = out_idx.with_extension("pak");
    let reuse_pak = base_archive(&orig_pak, &out_pak, |_| Ok(true))? == out_pak;
    // 只打开一次底包：在校验复用可行性时留住已打开的句柄，避免重复 mmap 与解析索引。
    let mut reused: Option<Archive> = None;
    let reuse_idx = reuse_pak
        && base_archive(orig_idx, out_idx, |p| match Archive::open(p, key) {
            Ok(arc) => {
                reused = Some(arc);
                Ok(true)
            }
            Err(_) => Ok(false),
        })? == out_idx;
    let base_idx = if reuse_idx { out_idx.to_path_buf() } else { orig_idx.to_path_buf() };

    let mut rep_low: HashMap<String, (String, Vec<u8>)> = HashMap::with_capacity(replace_by_name.len());
    for (name, bytes) in replace_by_name {
        rep_low.insert(name.to_lowercase(), (name.clone(), bytes.clone()));
    }
    let rem_low: HashSet<String> = remove_by_name.iter().map(|s| s.to_lowercase()).collect();
    let mut extra_low: HashMap<String, Vec<u8>> = HashMap::with_capacity(extra.len());
    for (name, bytes) in extra {
        extra_low.insert(name.to_lowercase(), bytes.clone());
    }

    let mut touched = 0usize;
    atomic_write(out_idx, |tmp_idx| {
        let base = match reused.take() {
            Some(arc) => arc,
            None => Archive::open(&base_idx, key)?,
        };
        let mut changes: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
        let mut removed: HashSet<usize> = HashSet::new();
        let mut matched_rep: HashSet<String> = HashSet::new();
        let mut matched_extra: HashSet<String> = HashSet::new();

        for (i, e) in base.index.entries.iter().enumerate() {
            let low = e.name.to_lowercase();
            if rem_low.contains(&low) && !rep_low.contains_key(&low) && !extra_low.contains_key(&low) {
                removed.insert(i);
                continue;
            }
            if let Some((_, bytes)) = rep_low.get(&low) {
                changes.insert(i, bytes.clone());
                matched_rep.insert(low);
            } else if let Some(bytes) = extra_low.get(&low) {
                changes.insert(i, bytes.clone());
                matched_extra.insert(low);
            }
        }

        let mut final_extra: Vec<(String, Vec<u8>)> = Vec::new();
        let mut seen_extra: HashSet<String> = HashSet::new();
        for (low, (name, bytes)) in &rep_low {
            if !matched_rep.contains(low) && seen_extra.insert(low.clone()) {
                final_extra.push((name.clone(), bytes.clone()));
            }
        }
        for (name, bytes) in extra {
            let low = name.to_lowercase();
            if !matched_extra.contains(&low) && !rep_low.contains_key(&low) && seen_extra.insert(low) {
                final_extra.push((name.clone(), bytes.clone()));
            }
        }

        let mut members: Vec<(Option<usize>, String, u64)> = Vec::with_capacity(base.index.entries.len() + final_extra.len());
        for (i, e) in base.index.entries.iter().enumerate() {
            if removed.contains(&i) {
                continue;
            }
            members.push((Some(i), e.name.clone(), changes.get(&i).map_or(e.size, |c| c.len() as u64)));
        }
        for (name, data) in &final_extra {
            members.push((None, name.clone(), data.len() as u64));
        }

        let index = base.index.with_members(&members)?;
        let idx_bytes = index.build(key)?;
        touched = changes.len() + removed.len() + final_extra.len();
        std::fs::write(tmp_idx, &idx_bytes).with_context(|| tmp_idx.display().to_string())?;

        atomic_write(&out_pak, |tmp_pak| {
            let mut out = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(tmp_pak).with_context(|| tmp_pak.display().to_string())?);
            for i in 0..base.index.entries.len() {
                if removed.contains(&i) {
                    continue;
                }
                match changes.get(&i) {
                    Some(c) => out.write_all(c)?,
                    None => out.write_all(base.read(i)?)?,
                }
            }
            for (_, data) in &final_extra {
                out.write_all(data)?;
            }
            out.flush()?;
            // 释放 base 的 .pak 内存映射，避免 Windows 原子替换 out_pak 时占用冲突。
            drop(base);
            Ok(())
        })
    })?;
    record_base_stamp(orig_idx, out_idx)?;
    record_base_stamp(&orig_pak, &out_pak)?;
    Ok(touched)
}

/// 新建一个封包：`files` 是（名字, 内容），按给的顺序写（原子落盘）。`rows` 是索引容量，`seed` 是索引的种子。
pub fn create(files: &[(String, Vec<u8>)], layout: Layout, rows: usize, seed: u32, out_idx: &Path, key: &[u8]) -> Result<()> {
    ensure!(
        SHAPES.contains(&(layout, rows)),
        "{}",
        tr!(
            format!("{}，{rows} 行的索引引擎无法读取 — 只有短行 1 万行，长行 1 万行，长行 2 万行三种", layout.label()),
            format!(
                "the engine cannot read an index of {}, {rows} {} — only short 10000, long 10000 and long 20000",
                layout.label(),
                vnab_core::log::noun(rows, "rows")
            )
        )
    );
    let empty = Index { layout, seed, entries: Vec::new(), rest: vec![0; rows * layout.row()] };
    let members: Vec<(Option<usize>, String, u64)> = files.iter().map(|(n, d)| (None, n.clone(), d.len() as u64)).collect();
    let index = empty.with_members(&members)?;
    let idx_bytes = index.build(key)?;
    let out_pak = out_idx.with_extension("pak");
    atomic_write(out_idx, |tmp_idx| {
        std::fs::write(tmp_idx, &idx_bytes).with_context(|| tmp_idx.display().to_string())?;
        atomic_write(&out_pak, |tmp_pak| {
            let mut out = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(tmp_pak).with_context(|| tmp_pak.display().to_string())?);
            for (_, d) in files {
                out.write_all(d)?;
            }
            out.flush()?;
            Ok(())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Vec<u8> {
        crypt::Keys::default().index
    }

    #[test]
    fn build_and_parse() {
        let t = crate::samples::TempDir::new("pak");
        let dir = &t.0;
        let files = vec![("a01.gr".to_owned(), vec![1u8; 10]), ("日本語.dat".to_owned(), vec![2u8; 3]), ("last.bin".to_owned(), vec![3u8; 1])];
        for (layout, rows) in SHAPES {
            let idx = dir.join(format!("T{}-{rows}.idx", layout.row()));
            create(&files, layout, rows, 0xFFFF_FF83, &idx, &key()).unwrap();
            let bytes = std::fs::read(&idx).unwrap();
            assert_eq!(bytes.len(), rows * layout.row() + 4);
            let arc = Archive::open(&idx, &key()).unwrap();
            assert_eq!((arc.index.layout, arc.index.capacity(), arc.index.seed), (layout, rows, 0xFFFF_FF83));
            assert_eq!(
                arc.index.entries.iter().map(|e| (e.name.as_str(), e.offset, e.size)).collect::<Vec<_>>(),
                [("a01.gr", 0, 10), ("日本語.dat", 10, 3), ("last.bin", 13, 1)]
            );
            assert_eq!(arc.read(1).unwrap(), [2, 2, 2]);
            assert_eq!(arc.index.build(&key()).unwrap(), bytes, "写回逐字节相同");
            // 换一个成员：后面的偏移跟着变。
            let out = dir.join("out").join(format!("T{}-{rows}.idx", layout.row()));
            arc.repack(&BTreeMap::from([(0, vec![9u8; 4])]), &out, &key()).unwrap();
            let re = Archive::open(&out, &key()).unwrap();
            assert_eq!(re.index.entries.iter().map(|e| (e.offset, e.size)).collect::<Vec<_>>(), [(0, 4), (4, 3), (7, 1)]);
            assert_eq!(re.read(0).unwrap(), [9; 4]);
            assert_eq!(re.read(1).unwrap(), [2; 3]);
            assert_eq!(re.index.capacity(), rows);
            assert!(arc.repack(&BTreeMap::from([(9, vec![1])]), &out, &key()).is_err(), "序号越界");
        }
        let long = std::fs::read(dir.join("T40-10000.idx")).unwrap();
        // 密钥不对：解不出来（名字没有 0、偏移不对、重叠……）。
        assert!(Index::parse(&long, b"wrong key").is_err());
        assert!(Index::parse(&long, b"").is_err());
        // 引擎读不了的长度：报错，不按自洽猜。
        assert!(Index::parse(&long[..40 * 8 + 4], &key()).is_err());
        assert!(create(&files, Layout::Long, 16, 1, &dir.join("X.idx"), &key()).is_err());
        assert!(Entry::new("this-name-is-far-too-long.dat", Layout::Short).is_err());
        // 引擎的限制：0 字节的成员不行（长度 0 是表的结尾）；成员数的上限是哈希表长 − 1。
        assert!(
            create(
                &[("a".to_owned(), vec![1]), ("empty".to_owned(), Vec::new()), ("b".to_owned(), vec![2])],
                Layout::Long,
                10000,
                1,
                &dir.join("E.idx"),
                &key()
            )
            .is_err()
        );
        assert_eq!((member_limit(10000).unwrap(), member_limit(20000).unwrap()), (9972, 18978));
        assert!(member_limit(16).is_err());
        // .pak 被截断：照样打开（引擎读索引时也不管），超出末尾的成员读的时候报错，回封也就不写。
        let pak = dir.join("T40-10000.pak");
        std::fs::write(&pak, [1u8; 12]).unwrap();
        let cut = Archive::open(&dir.join("T40-10000.idx"), &key()).unwrap();
        assert_eq!(cut.index.missing(12), 2);
        assert!(cut.read(0).is_ok() && cut.read(1).is_err());
        assert!(cut.repack(&BTreeMap::new(), &dir.join("cut").join("T.idx"), &key()).is_err());
    }

    #[test]
    fn incremental_repack_accumulates_adds_deletes_and_cache_hits() {
        let t = crate::samples::TempDir::new("pak-inc");
        let orig = t.0.join("CGPACK.idx");
        let out = t.0.join("out").join("CGPACK.idx");
        create(
            &[("a.gr".into(), b"orig_a".to_vec()), ("b.gr".into(), b"orig_b".to_vec()), ("c.gr".into(), b"orig_c".to_vec())],
            Layout::Long,
            10000,
            0x42,
            &orig,
            &key(),
        )
        .unwrap();

        // 首次打开写入缓存，二次打开命中缓存且结果一致
        let a1 = Archive::open(&orig, &key()).unwrap();
        let a2 = Archive::open(&orig, &key()).unwrap();
        assert_eq!(a1.index, a2.index);
        drop(a1);
        drop(a2);

        // 第一次编辑：替换 a.gr
        let rep1 = HashMap::from([("a.gr".into(), b"edit_a".to_vec())]);
        assert_eq!(repack_incremental(&orig, &out, &key(), &rep1, &HashSet::new(), &[]).unwrap(), 1);

        // 第二次编辑：替换 b.gr + 新增 d.gr + 删除 c.gr → a.gr 必须仍保持 edit_a
        let rep2 = HashMap::from([("b.gr".into(), b"edit_b".to_vec())]);
        let rem2 = HashSet::from(["c.gr".to_owned()]);
        let add2 = vec![("d.gr".to_owned(), b"new_d".to_vec())];
        assert_eq!(repack_incremental(&orig, &out, &key(), &rep2, &rem2, &add2).unwrap(), 3);

        let reopened = Archive::open(&out, &key()).unwrap();
        assert_eq!(reopened.index.entries.len(), 3);
        assert_eq!(reopened.read(reopened.find("a.gr").unwrap()).unwrap(), b"edit_a");
        assert_eq!(reopened.read(reopened.find("b.gr").unwrap()).unwrap(), b"edit_b");
        assert!(reopened.find("c.gr").is_none());
        assert_eq!(reopened.read(reopened.find("d.gr").unwrap()).unwrap(), b"new_d");
    }

    /// 样本：每个 idx 都能解，写回逐字节相同，成员首尾相接正好到 pak 末尾。
    #[test]
    #[ignore]
    fn samples_roundtrip() {
        let (mut archives, mut members) = (0, 0);
        for g in crate::samples::games() {
            for p in crate::samples::find(&g, "idx") {
                if pak_of(&p).is_none() {
                    continue;
                }
                let arc = Archive::open(&p, &key()).unwrap_or_else(|e| panic!("{}: {e:#}", p.display()));
                assert_eq!(arc.index.build(&key()).unwrap(), std::fs::read(&p).unwrap(), "{} 写回", p.display());
                let pak_len = std::fs::metadata(&arc.pak_path).unwrap().len();
                let mut at = 0;
                for e in arc.index.entries.iter().filter(|e| e.offset + e.size <= pak_len) {
                    assert_eq!(e.offset, at, "{} / {} 不是首尾相接", p.display(), e.name);
                    at += e.size;
                }
                let missing = arc.index.missing(pak_len);
                if missing > 0 {
                    eprintln!("{}：.pak 不完整，{missing} 个成员超出末尾", p.display());
                } else {
                    assert_eq!(at, pak_len, "{} 末尾", p.display());
                }
                archives += 1;
                members += arc.index.entries.len();
            }
        }
        eprintln!("{archives} 个封包，{members} 个成员");
        assert!(archives >= 9);
    }
}
