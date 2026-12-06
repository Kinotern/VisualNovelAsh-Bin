//! BISHOP `BSArc` v1 / v2 / v3 封包容器解析与无损回封（`.bsa` / `.mod`）。
//!
//! 二进制依据（原引擎 exe `sub_4723A0` RVA `0x723A0`、`UBSAIndex1/2/3`）：
//! - 16 字节固定头：`char magic[8] = "BSArc\0\0\0"`、`u16 version (1..=3)`、`u16 raw_count`、`u32 index_offset`；
//! - 数据区自偏移 `0x10` 起紧凑排列，无压缩无加密；
//! - v1：`raw_count × 40B`（`char name[32]` + `u32 offset` + `u32 size`），禁止目录标记；
//! - v2：`raw_count × 40B`，支持 `>dir` 压栈与 `<` 弹栈；
//! - v3：`raw_count × 12B`（`u32 name_off` + `u32 offset` + `u32 size`）+ CP932 NUL 结尾名称池，支持 `>dir` / `<`；
//! - 索引缓存严格归属 [`cache::Scope::engine`]`("bishop", kind::INDEX)` 并通过 [`cache::write_bytes_for`] 绑定源封包路径。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail, ensure};
use memmap2::Mmap;
use vnab_core::cache::{self, Scope, Stamp, kind};
use vnab_core::encoding::{self, Codepage};
use vnab_kit::incremental::atomic_write;

/// 封包魔数（前 8 字节）。
pub const BSA_MAGIC: &[u8; 8] = b"BSArc\0\0\0";

const INDEX_CACHE_SCOPE: Scope<'static> = Scope::engine("bishop", kind::INDEX);
const INDEX_CACHE_MAGIC: &[u8; 16] = b"VNAB_BSH_BSA01\0\0";

/// `BSArc` 容器版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Version {
    V1 = 1,
    V2 = 2,
    V3 = 3,
}

impl Version {
    /// 从头部 `u16` 解析版本号。
    pub fn from_u16(v: u16) -> Result<Self> {
        match v {
            1 => Ok(Self::V1),
            2 => Ok(Self::V2),
            3 => Ok(Self::V3),
            _ => bail!("{}", trf!("不支持的 BSArc 版本号：{v}（仅支持 1 / 2 / 3）", "Unsupported BSArc version: {v} (only 1 / 2 / 3 supported)")),
        }
    }

    /// 面向展示的版本名称。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::V1 => "BSArc v1",
            Self::V2 => "BSArc v2",
            Self::V3 => "BSArc v3",
        }
    }
}

/// 原始索引表条目（包含 `>dir` / `<` 目录栈操作，用于逐字节无损回封）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawEntry {
    /// CP932 原始名称字节（不含终止 NUL）。
    pub raw_name: Vec<u8>,
    /// 数据偏移（目录标记为 `0`）。
    pub offset: u32,
    /// 数据字节数（目录标记为 `0`）。
    pub size: u32,
}

/// 展开目录栈后的单个文件成员。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// 含目录的逻辑相对路径（`/` 分隔，如 `01/a/f/body/bu01f0011a.bsg`）。
    pub path: String,
    /// 单个文件名（不含目录前缀，如 `bu01f0011a.bsg`）。
    pub file_name: String,
    /// 对应原始索引表中的下标。
    pub raw_index: usize,
    pub offset: u64,
    pub size: u64,
}

/// 已挂载的 `BSArc` 封包（内存映射只读访问）。
pub struct Archive {
    pub path: PathBuf,
    pub version: Version,
    pub file_size: u64,
    pub index_offset: u32,
    /// 完整原始索引表（含目录推入/弹出条目）。
    pub raw_entries: Vec<RawEntry>,
    /// 展开后的全部文件条目（不含 `>dir` / `<` 目录标记）。
    pub entries: Vec<Entry>,
    /// 按路径小写查成员下标。
    by_path_lower: HashMap<String, usize>,
    mmap: Arc<Mmap>,
}

impl std::fmt::Debug for Archive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Archive").field("path", &self.path).field("version", &self.version).field("entries", &self.entries.len()).finish()
    }
}

/// 仅读前 16 字节快速探测是否为合法 `BSArc` 封包，返回 `(版本, 原始条目数)`。
pub fn probe_file(path: &Path) -> Result<Option<(Version, u16)>> {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(anyhow::Error::from(e).context(path.display().to_string())),
    };
    let mut hdr = [0u8; 16];
    let n = f.read(&mut hdr).with_context(|| path.display().to_string())?;
    if n < 16 {
        return Ok(None);
    }
    Ok(probe_head(&hdr))
}

/// 检查 16 字节头是否为合法 `BSArc`（`sub_4723A0` 对前 8 字节使用 `_stricmp("BSArc")`）。
#[must_use]
pub fn probe_head(head: &[u8]) -> Option<(Version, u16)> {
    if head.len() < 16 {
        return None;
    }
    if !head[0..5].eq_ignore_ascii_case(b"BSArc") || head[5] != 0 {
        return None;
    }
    let ver = Version::from_u16(u16::from_le_bytes([head[8], head[9]])).ok()?;
    let count = u16::from_le_bytes([head[10], head[11]]);
    Some((ver, count))
}

/// 提取封包成员的引擎 VFS 逻辑键名（`sub_45F1E0`：仅取单文件名，自首个 `.` 起截断扩展名）。
#[must_use]
pub fn archive_member_key(file_name: &str) -> &str {
    match file_name.find('.') {
        Some(dot) => &file_name[..dot],
        None => file_name,
    }
}

/// 判断扩展名是否为 `.link`（不区分大小写）。
#[must_use]
pub fn is_link_file(file_name: &str) -> bool {
    file_name.rsplit_once('.').is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("link"))
}

impl Archive {
    /// 打开并解析 `BSArc` 封包（优先命中磁盘索引缓存，否则扫描后写入缓存）。
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| path.display().to_string())?;
        let file_size = file.metadata().with_context(|| path.display().to_string())?.len();
        ensure!(file_size >= 16, "{}", trf!("封包 {} 小于 16 字节头", "Archive {} is smaller than 16-byte header", path.display()));
        // SAFETY: The archive file is opened read-only and remains immutable during vnab sessions.
        let mmap = Arc::new(unsafe { Mmap::map(&file) }.with_context(|| path.display().to_string())?);

        let (version, raw_count) = probe_head(&mmap[0..16])
            .ok_or_else(|| anyhow::anyhow!("{}", trf!("{} 不是合法的 BSArc 封包", "{} is not a valid BSArc archive", path.display())))?;
        let index_offset = u32::from_le_bytes([mmap[12], mmap[13], mmap[14], mmap[15]]);
        ensure!(
            u64::from(index_offset) <= file_size && index_offset >= 16,
            "{}",
            trf!("{} 的索引偏移 0x{index_offset:X} 超出文件范围", "{} has out-of-range index offset 0x{index_offset:X}", path.display())
        );

        let cache_key = index_cache_key(path);
        let raw_entries = match read_cached_index(&cache_key, version, index_offset, usize::from(raw_count)) {
            Some(cached) => cached,
            None => {
                let parsed = parse_raw_entries(&mmap, version, usize::from(raw_count), index_offset as usize)?;
                let _ = write_cached_index(&cache_key, path, version, index_offset, &parsed);
                parsed
            }
        };

        let entries = build_file_entries(&raw_entries, version, file_size)?;
        let mut by_path_lower = HashMap::with_capacity(entries.len());
        for (idx, e) in entries.iter().enumerate() {
            by_path_lower.insert(e.path.to_ascii_lowercase(), idx);
        }

        Ok(Self { path: path.to_path_buf(), version, file_size, index_offset, raw_entries, entries, by_path_lower, mmap })
    }

    /// 按相对路径查找成员下标（忽略 `/` 与 `\` 差异及 ASCII 大小写）。
    #[must_use]
    pub fn find(&self, rel_path: &str) -> Option<usize> {
        let norm = rel_path.replace('\\', "/").trim_start_matches('/').to_ascii_lowercase();
        self.by_path_lower.get(&norm).copied()
    }

    /// 零拷贝读取第 `index` 个成员的原始字节切片。
    pub fn raw_slice(&self, index: usize) -> Result<&[u8]> {
        let e = self.entries.get(index).ok_or_else(|| anyhow::anyhow!("{}", trf!("封包成员下标 {index} 越界", "Archive member index {index} out of range")))?;
        let start = usize::try_from(e.offset).context("member offset overflow")?;
        let end = start.checked_add(usize::try_from(e.size).context("member size overflow")?).context("member end overflow")?;
        self.mmap.get(start..end).ok_or_else(|| anyhow::anyhow!("{}", trf!("封包成员 {} 数据区越界", "Archive member {} data out of range", e.path)))
    }

    /// 读取第 `index` 个成员的独立字节拷贝。
    pub fn read_raw(&self, index: usize) -> Result<Vec<u8>> {
        Ok(self.raw_slice(index)?.to_vec())
    }
}

fn parse_raw_entries(data: &[u8], version: Version, raw_count: usize, index_offset: usize) -> Result<Vec<RawEntry>> {
    let mut out = Vec::with_capacity(raw_count);
    match version {
        Version::V1 | Version::V2 => {
            let table_len = raw_count.checked_mul(40).context("BSArc v1/v2 index table overflow")?;
            let table_end = index_offset.checked_add(table_len).context("BSArc v1/v2 index end overflow")?;
            ensure!(table_end <= data.len(), "{}", tr!("BSArc v1/v2 索引表超出文件末尾", "BSArc v1/v2 index table exceeds EOF"));
            for i in 0..raw_count {
                let base = index_offset + i * 40;
                let name_slot = &data[base..base + 32];
                let nul = name_slot.iter().position(|&b| b == 0).unwrap_or(32);
                let raw_name = name_slot[..nul].to_vec();
                let offset = u32::from_le_bytes([data[base + 32], data[base + 33], data[base + 34], data[base + 35]]);
                let size = u32::from_le_bytes([data[base + 36], data[base + 37], data[base + 38], data[base + 39]]);
                out.push(RawEntry { raw_name, offset, size });
            }
        }
        Version::V3 => {
            let table_len = raw_count.checked_mul(12).context("BSArc v3 index table overflow")?;
            let pool_start = index_offset.checked_add(table_len).context("BSArc v3 name pool overflow")?;
            ensure!(pool_start <= data.len(), "{}", tr!("BSArc v3 索引表超出文件末尾", "BSArc v3 index table exceeds EOF"));
            let pool = &data[pool_start..];
            for i in 0..raw_count {
                let base = index_offset + i * 12;
                let name_off = u32::from_le_bytes([data[base], data[base + 1], data[base + 2], data[base + 3]]) as usize;
                let offset = u32::from_le_bytes([data[base + 4], data[base + 5], data[base + 6], data[base + 7]]);
                let size = u32::from_le_bytes([data[base + 8], data[base + 9], data[base + 10], data[base + 11]]);
                ensure!(
                    name_off < pool.len(),
                    "{}",
                    trf!("BSArc v3 第 {i} 项名称偏移 0x{name_off:X} 越界", "BSArc v3 entry {i} name_off 0x{name_off:X} out of bounds")
                );
                let rel_end = pool[name_off..]
                    .iter()
                    .position(|&b| b == 0)
                    .ok_or_else(|| anyhow::anyhow!("{}", trf!("BSArc v3 第 {i} 项名称缺少 NUL 终止符", "BSArc v3 entry {i} name missing NUL terminator")))?;
                let raw_name = pool[name_off..name_off + rel_end].to_vec();
                out.push(RawEntry { raw_name, offset, size });
            }
        }
    }
    Ok(out)
}

fn build_file_entries(raw_entries: &[RawEntry], version: Version, file_size: u64) -> Result<Vec<Entry>> {
    let mut dir_stack: Vec<String> = Vec::new();
    let mut entries = Vec::with_capacity(raw_entries.len());
    for (raw_index, raw) in raw_entries.iter().enumerate() {
        let name = encoding::decode(&raw.raw_name, Codepage::Cp932);
        if let Some(dir) = name.strip_prefix('>') {
            ensure!(version != Version::V1, "{}", tr!("BSArc v1 不允许目录标记", "BSArc v1 does not allow directory markers"));
            dir_stack.push(dir.to_owned());
            continue;
        }
        if name == "<" {
            ensure!(version != Version::V1, "{}", tr!("BSArc v1 不允许目录标记", "BSArc v1 does not allow directory markers"));
            ensure!(dir_stack.pop().is_some(), "{}", tr!("BSArc 目录栈弹出下溢", "BSArc directory stack underflow"));
            continue;
        }
        let offset = u64::from(raw.offset);
        let size = u64::from(raw.size);
        let end = offset.checked_add(size).context("BSArc member end overflow")?;
        ensure!(
            end <= file_size,
            "{}",
            trf!(
                "封包成员 {name} 区间 0x{offset:X}+0x{size:X} 超出文件大小 0x{file_size:X}",
                "Archive member {name} range 0x{offset:X}+0x{size:X} exceeds file size 0x{file_size:X}"
            )
        );
        let path = if dir_stack.is_empty() { name.clone() } else { format!("{}/{name}", dir_stack.join("/")) };
        entries.push(Entry { path, file_name: name, raw_index, offset, size });
    }
    ensure!(dir_stack.is_empty(), "{}", tr!("BSArc 目录栈未闭合", "BSArc directory stack not closed"));
    Ok(entries)
}

// ============================================================================
// 磁盘索引缓存（Scope::engine("bishop", kind::INDEX)）
// ============================================================================

fn index_cache_key(path: &Path) -> String {
    let mut st = Stamp::for_scope(INDEX_CACHE_SCOPE, 1);
    st.path(path);
    st.file(path);
    st.finish_hex()
}

fn read_cached_index(key: &str, expected_ver: Version, expected_idx_off: u32, expected_count: usize) -> Option<Vec<RawEntry>> {
    let bytes = cache::read_bytes(INDEX_CACHE_SCOPE, key, INDEX_CACHE_MAGIC)?;
    if bytes.len() < 12 {
        return None;
    }
    let ver = u16::from_le_bytes([bytes[0], bytes[1]]);
    let idx_off = u32::from_le_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]);
    let count = u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]) as usize;
    if ver != expected_ver as u16 || idx_off != expected_idx_off || count != expected_count {
        return None;
    }
    let mut pos = 10usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if pos + 10 > bytes.len() {
            return None;
        }
        let nlen = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        let offset = u32::from_le_bytes([bytes[pos + 2], bytes[pos + 3], bytes[pos + 4], bytes[pos + 5]]);
        let size = u32::from_le_bytes([bytes[pos + 6], bytes[pos + 7], bytes[pos + 8], bytes[pos + 9]]);
        pos += 10;
        if pos + nlen > bytes.len() {
            return None;
        }
        let raw_name = bytes[pos..pos + nlen].to_vec();
        pos += nlen;
        out.push(RawEntry { raw_name, offset, size });
    }
    (pos == bytes.len()).then_some(out)
}

fn write_cached_index(key: &str, source_path: &Path, version: Version, index_offset: u32, raw_entries: &[RawEntry]) -> Result<()> {
    let mut buf = Vec::with_capacity(10 + raw_entries.len() * 24);
    buf.extend_from_slice(&(version as u16).to_le_bytes());
    buf.extend_from_slice(&index_offset.to_le_bytes());
    let cnt = u32::try_from(raw_entries.len()).context("cache entry count overflow")?;
    buf.extend_from_slice(&cnt.to_le_bytes());
    for e in raw_entries {
        let nlen = u16::try_from(e.raw_name.len()).context("cache name len overflow")?;
        buf.extend_from_slice(&nlen.to_le_bytes());
        buf.extend_from_slice(&e.offset.to_le_bytes());
        buf.extend_from_slice(&e.size.to_le_bytes());
        buf.extend_from_slice(&e.raw_name);
    }
    let _ = cache::write_bytes_for(INDEX_CACHE_SCOPE, key, INDEX_CACHE_MAGIC, &buf, source_path)?;
    Ok(())
}

// ============================================================================
// 无损回封与从零建包（v1 / v2 / v3）
// ============================================================================

/// 将扁平文件列表 `(逻辑路径, 字节)` 打包为新的 `BSArc` v1/v2/v3 封包（原子写入）。
pub fn pack(out_path: &Path, version: Version, files: &[(&str, &[u8])]) -> Result<()> {
    let raw_items = build_raw_stream_for_files(version, files)?;
    write_archive_stream(out_path, version, &raw_items)
}

/// 基于原封包执行增量回封：
/// - 未修改且未删除成员保留原始 `raw_entries` 顺序、原始 CP932 名称与原始字节（0 改动时逐字节一致）；
/// - `replacements` 按文件条目下标（`Archive::entries` 下标）替换载荷；
/// - `deletions` 按文件条目下标移除成员；
/// - `additions` 新增文件（挂在根目录或按 `/` 路径压入目录树）。
pub fn repack(orig: &Archive, replacements: &HashMap<usize, Vec<u8>>, additions: &[(&str, &[u8])], deletions: &HashSet<usize>, out_path: &Path) -> Result<()> {
    // 映射 raw_index -> file_entry_index
    let mut raw_to_entry: HashMap<usize, usize> = HashMap::with_capacity(orig.entries.len());
    for (ei, e) in orig.entries.iter().enumerate() {
        raw_to_entry.insert(e.raw_index, ei);
    }

    let mut stream: Vec<(Vec<u8>, Option<&[u8]>)> = Vec::with_capacity(orig.raw_entries.len() + additions.len() * 2);
    for (ri, raw) in orig.raw_entries.iter().enumerate() {
        if let Some(&ei) = raw_to_entry.get(&ri) {
            if deletions.contains(&ei) {
                continue;
            }
            if let Some(rep) = replacements.get(&ei) {
                stream.push((raw.raw_name.clone(), Some(rep.as_slice())));
            } else {
                stream.push((raw.raw_name.clone(), Some(orig.raw_slice(ei)?)));
            }
        } else {
            // 原始目录标记（`>dir` / `<`）原样保留
            stream.push((raw.raw_name.clone(), None));
        }
    }

    if !additions.is_empty() {
        let extra = build_raw_stream_for_files(orig.version, additions)?;
        stream.extend(extra);
    }

    write_archive_stream(out_path, orig.version, &stream)
}

/// 构造目录树节点，生成对应的 `>dir` / 文件 / `<` 序列。
#[derive(Default)]
struct DirNode<'a> {
    files: Vec<(String, &'a [u8])>,
    subdirs: BTreeMap<String, DirNode<'a>>,
}

type RawStreamItem<'a> = (Vec<u8>, Option<&'a [u8]>);

fn build_raw_stream_for_files<'a>(version: Version, files: &[(&str, &'a [u8])]) -> Result<Vec<RawStreamItem<'a>>> {
    if version == Version::V1 {
        let mut out = Vec::with_capacity(files.len());
        for &(rel, bytes) in files {
            let norm = rel.replace('\\', "/");
            ensure!(!norm.contains('/'), "{}", trf!("BSArc v1 不支持子目录路径：{rel}", "BSArc v1 does not support subdirectory paths: {rel}"));
            ensure!(
                !norm.starts_with('<') && !norm.starts_with('>'),
                "{}",
                trf!("BSArc v1 文件名不能以 < 或 > 开头：{rel}", "BSArc v1 filename cannot start with < or >: {rel}")
            );
            let raw = encode_cp932_name(&norm, true)?;
            out.push((raw, Some(bytes)));
        }
        return Ok(out);
    }

    let mut root = DirNode::default();
    for &(rel, bytes) in files {
        let norm = rel.replace('\\', "/");
        let parts: Vec<&str> = norm.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
        ensure!(!parts.is_empty(), "{}", tr!("封包成员路径为空", "Archive member path is empty"));
        let mut cur = &mut root;
        for &dir in &parts[..parts.len() - 1] {
            cur = cur.subdirs.entry(dir.to_owned()).or_default();
        }
        let leaf = parts[parts.len() - 1];
        cur.files.push((leaf.to_owned(), bytes));
    }

    let fixed_32 = version == Version::V2;
    let mut out = Vec::new();
    emit_dir_node(&root, fixed_32, &mut out)?;
    Ok(out)
}

fn emit_dir_node<'a>(node: &DirNode<'a>, fixed_32: bool, out: &mut Vec<(Vec<u8>, Option<&'a [u8]>)>) -> Result<()> {
    for (dir_name, child) in &node.subdirs {
        out.push((encode_cp932_name(&format!(">{dir_name}"), fixed_32)?, None));
        emit_dir_node(child, fixed_32, out)?;
        out.push((b"<".to_vec(), None));
    }
    for (file_name, bytes) in &node.files {
        out.push((encode_cp932_name(file_name, fixed_32)?, Some(*bytes)));
    }
    Ok(())
}

fn encode_cp932_name(name: &str, fixed_32: bool) -> Result<Vec<u8>> {
    let raw = encoding::encode(name, Codepage::Cp932)?;
    ensure!(!raw.contains(&0), "{}", trf!("成员名包含 NUL 字节：{name}", "Member name contains NUL byte: {name}"));
    if fixed_32 {
        ensure!(raw.len() <= 31, "{}", trf!("BSArc v1/v2 成员名超出 31 字节 CP932 上限：{name}", "BSArc v1/v2 member name exceeds 31 CP932 bytes: {name}"));
    }
    Ok(raw)
}

fn write_archive_stream(out_path: &Path, version: Version, items: &[(Vec<u8>, Option<&[u8]>)]) -> Result<()> {
    let raw_count = u16::try_from(items.len())
        .map_err(|_| anyhow::anyhow!("{}", trf!("BSArc 条目数 {} 超出 u16 上限（65,535）", "BSArc entry count {} exceeds u16 limit (65,535)", items.len())))?;

    // 先计算全部偏移并校验不超过 u32
    let mut cur_off: u64 = 16;
    let mut meta: Vec<(u32, u32)> = Vec::with_capacity(items.len());
    for (_, payload) in items {
        match payload {
            Some(bytes) => {
                let off = u32::try_from(cur_off).context(tr!("BSArc 数据区偏移超出 4 GiB 上限", "BSArc data offset exceeds 4 GiB limit"))?;
                let sz = u32::try_from(bytes.len()).context(tr!("BSArc 成员大小超出 4 GiB 上限", "BSArc member size exceeds 4 GiB limit"))?;
                meta.push((off, sz));
                cur_off = cur_off.checked_add(u64::from(sz)).context("BSArc total size overflow")?;
            }
            None => meta.push((0, 0)),
        }
    }
    let index_offset = u32::try_from(cur_off).context(tr!("BSArc 索引偏移超出 4 GiB 上限", "BSArc index offset exceeds 4 GiB limit"))?;

    atomic_write(out_path, |tmp| {
        let mut f = std::io::BufWriter::new(File::create(tmp)?);
        let mut hdr = [0u8; 16];
        hdr[0..8].copy_from_slice(BSA_MAGIC);
        hdr[8..10].copy_from_slice(&(version as u16).to_le_bytes());
        hdr[10..12].copy_from_slice(&raw_count.to_le_bytes());
        hdr[12..16].copy_from_slice(&index_offset.to_le_bytes());
        f.write_all(&hdr)?;

        for (_, payload) in items {
            if let Some(bytes) = payload {
                f.write_all(bytes)?;
            }
        }

        match version {
            Version::V1 | Version::V2 => {
                for ((raw_name, _), &(off, sz)) in items.iter().zip(&meta) {
                    ensure!(raw_name.len() <= 31, "{}", tr!("BSArc v1/v2 名称超出 31 字节", "BSArc v1/v2 name exceeds 31 bytes"));
                    let mut entry = [0u8; 40];
                    entry[..raw_name.len()].copy_from_slice(raw_name);
                    entry[32..36].copy_from_slice(&off.to_le_bytes());
                    entry[36..40].copy_from_slice(&sz.to_le_bytes());
                    f.write_all(&entry)?;
                }
            }
            Version::V3 => {
                let mut pool = Vec::new();
                let mut table = Vec::with_capacity(items.len() * 12);
                for ((raw_name, _), &(off, sz)) in items.iter().zip(&meta) {
                    let name_off = u32::try_from(pool.len()).context("BSArc v3 name pool overflow")?;
                    pool.extend_from_slice(raw_name);
                    pool.push(0);
                    table.extend_from_slice(&name_off.to_le_bytes());
                    table.extend_from_slice(&off.to_le_bytes());
                    table.extend_from_slice(&sz.to_le_bytes());
                }
                f.write_all(&table)?;
                f.write_all(&pool)?;
            }
        }
        f.flush()?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_and_repack_all_versions_losslessly() {
        let tmp = std::env::temp_dir().join(format!("vnab_bishop_bsa_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        // v1: 扁平
        let p1 = tmp.join("v1.bsa");
        pack(&p1, Version::V1, &[("a.bin", b"hello"), ("b.txt", b"world")]).unwrap();
        let a1 = Archive::open(&p1).unwrap();
        assert_eq!(a1.version, Version::V1);
        assert_eq!(a1.entries.len(), 2);
        assert_eq!(a1.raw_slice(a1.find("a.bin").unwrap()).unwrap(), b"hello");
        assert!(pack(&tmp.join("v1_bad.bsa"), Version::V1, &[("sub/a.bin", b"x")]).is_err());

        // v2 & v3: 嵌套目录树 + 无改动回封逐字节一致
        for (ver, name) in [(Version::V2, "v2.bsa"), (Version::V3, "v3.mod")] {
            let p = tmp.join(name);
            pack(&p, ver, &[("bg/sub/bg01.bsg", b"IMGDATA1"), ("bg/sub/bg02.bsg", b"IMGDATA2"), ("root.txt", b"ROOT")]).unwrap();
            let orig_bytes = std::fs::read(&p).unwrap();
            let arc = Archive::open(&p).unwrap();
            assert_eq!(arc.version, ver);
            assert_eq!(arc.entries.len(), 3);
            assert_eq!(arc.raw_slice(arc.find("bg/sub/bg01.bsg").unwrap()).unwrap(), b"IMGDATA1");

            let out = tmp.join(format!("repack_{name}"));
            repack(&arc, &HashMap::new(), &[], &HashSet::new(), &out).unwrap();
            assert_eq!(std::fs::read(&out).unwrap(), orig_bytes, "repack of {name} must be byte-exact");

            // 替换 + 删除 + 新增
            let mut reps = HashMap::new();
            reps.insert(arc.find("root.txt").unwrap(), b"UPDATED".to_vec());
            let mut dels = HashSet::new();
            dels.insert(arc.find("bg/sub/bg02.bsg").unwrap());
            let out2 = tmp.join(format!("mod_{name}"));
            repack(&arc, &reps, &[("extra/new.ogg", b"OggS")], &dels, &out2).unwrap();
            let arc2 = Archive::open(&out2).unwrap();
            assert_eq!(arc2.entries.len(), 3);
            assert_eq!(arc2.raw_slice(arc2.find("root.txt").unwrap()).unwrap(), b"UPDATED");
            assert!(arc2.find("bg/sub/bg02.bsg").is_none());
            assert_eq!(arc2.raw_slice(arc2.find("extra/new.ogg").unwrap()).unwrap(), b"OggS");
        }

        // 错误路径：坏魔数 / 非法版本
        let bad = tmp.join("bad.bsa");
        std::fs::write(&bad, b"NOTBSA00\x03\x00\x00\x00\x10\x00\x00\x00").unwrap();
        assert!(Archive::open(&bad).is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn archive_key_strips_at_first_dot() {
        assert_eq!(archive_member_key("bg01001ab.bsg"), "bg01001ab");
        assert_eq!(archive_member_key("foo.bar.baz"), "foo");
        assert_eq!(archive_member_key("bgm_select"), "bgm_select");
        assert!(is_link_file("bu01f0012a.link"));
        assert!(!is_link_file("bu01f0012a.bsg"));
    }
}
