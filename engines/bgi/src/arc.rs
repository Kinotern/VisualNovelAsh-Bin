//! BGI / Ethornell `.arc` 封包解析与无损回封：
//! - ARC1（`PackFile    `）：16 字节头 + 32 字节条目（16 字节文件名 + offset + size + 8 字节保留）
//! - ARC2（`BURIKO ARC20` / `HUNEXGGEFA10`）：16 字节头 + 128 字节条目（96 字节文件名 + offset + size + 24 字节保留）
//!
//! 依据：`ona.exe` `sub_140039600`（PackFile / BURIKO ARC20）与 `sub_140089710`（HUNEXGGEFA10）。

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail, ensure};
use memmap2::Mmap;
use vnab_core::encoding::{self, Codepage};
use vnab_kit::incremental::{atomic_write, base_archive, record_base_stamp};

pub const MAGIC_ARC1: &[u8; 12] = b"PackFile    ";
pub const MAGIC_ARC2: &[u8; 12] = b"BURIKO ARC20";
pub const MAGIC_HUNEX: &[u8; 12] = b"HUNEXGGEFA10";

/// 封包头版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    Arc1,
    Arc2,
    HunexArc2,
}

impl Version {
    #[must_use]
    pub const fn magic(self) -> &'static [u8; 12] {
        match self {
            Self::Arc1 => MAGIC_ARC1,
            Self::Arc2 => MAGIC_ARC2,
            Self::HunexArc2 => MAGIC_HUNEX,
        }
    }

    #[must_use]
    pub const fn record_size(self) -> usize {
        match self {
            Self::Arc1 => 32,
            Self::Arc2 | Self::HunexArc2 => 128,
        }
    }

    #[must_use]
    pub const fn name_size(self) -> usize {
        match self {
            Self::Arc1 => 16,
            Self::Arc2 | Self::HunexArc2 => 96,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Arc1 => "PackFile (ARC1)",
            Self::Arc2 => "BURIKO ARC20",
            Self::HunexArc2 => "HUNEXGGEFA10",
        }
    }

    /// 控制台概览与封包表使用的短格式名。
    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Arc1 => "ARC1",
            Self::Arc2 => "ARC2",
            Self::HunexArc2 => "Hunex",
        }
    }

    #[must_use]
    pub fn parse_magic(head: &[u8]) -> Option<Self> {
        let m = head.get(..12)?;
        if m == MAGIC_ARC2 {
            Some(Self::Arc2)
        } else if m == MAGIC_ARC1 {
            Some(Self::Arc1)
        } else if m == MAGIC_HUNEX {
            Some(Self::HunexArc2)
        } else {
            None
        }
    }
}

/// 检查一个文件路径的头部是不是合法的 BGI `.arc` 封包（只读前 16 字节并核对索引边界）。
pub fn probe_file(path: &Path) -> Result<Option<(Version, u32)>> {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(anyhow::Error::from(e).context(path.display().to_string())),
    };
    let len = f.metadata().with_context(|| path.display().to_string())?.len();
    if len < 16 {
        return Ok(None);
    }
    let mut head = [0u8; 16];
    if f.read_exact(&mut head).is_err() {
        return Ok(None);
    }
    let Some(ver) = Version::parse_magic(&head) else {
        return Ok(None);
    };
    let count = u32::from_le_bytes([head[12], head[13], head[14], head[15]]);
    let index_end = 16u64.checked_add(u64::from(count) * ver.record_size() as u64);
    if index_end.is_some_and(|e| e <= len) { Ok(Some((ver, count))) } else { Ok(None) }
}

/// 封包中的一条成员索引（保留原始文件名填充与保留字段，便于无损回封）。
#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub offset: u64,
    pub size: u32,
    pub raw_name: Vec<u8>,
    pub reserved: Vec<u8>,
}

/// 已打开的只读 BGI `.arc` 封包（内存映射）。
#[derive(Debug)]
pub struct Archive {
    pub path: PathBuf,
    pub version: Version,
    pub entries: Vec<Entry>,
    pub file_size: u64,
    mmap: Option<Mmap>,
    name_index: OnceLock<HashMap<String, usize>>,
}

impl Archive {
    pub fn open(path: &Path) -> Result<Self> {
        let f = File::open(path).with_context(|| trf!("无法打开封包 {}", "cannot open archive {}", path.display()))?;
        let file_size = f.metadata().with_context(|| path.display().to_string())?.len();
        ensure!(file_size >= 16, "{}", trf!("封包头不完整：{}", "incomplete archive header: {}", path.display()));
        // SAFETY: Game archives are opened read-only and never modified in place.
        let mmap = unsafe { Mmap::map(&f) }.with_context(|| trf!("无法映射封包 {}", "cannot map archive {}", path.display()))?;
        let parsed = parse_bytes(&mmap, path)?;
        Ok(Self { path: path.to_path_buf(), version: parsed.0, entries: parsed.1, file_size, mmap: Some(mmap), name_index: OnceLock::new() })
    }

    /// 获取某个成员的原始字节切片（不解 DSC/BSE）。
    pub fn raw_slice(&self, index: usize) -> Result<&[u8]> {
        let e = self.entries.get(index).ok_or_else(|| anyhow::anyhow!("{}", tr!("封包成员序号越界", "archive entry index out of range")))?;
        let map = self.mmap.as_ref().ok_or_else(|| anyhow::anyhow!("{}", tr!("封包未映射", "archive is not mapped")))?;
        let start = usize::try_from(e.offset).context("offset")?;
        let end = start
            .checked_add(e.size as usize)
            .filter(|&end| end <= map.len())
            .ok_or_else(|| anyhow::anyhow!("{}", tr!("封包成员区间越界", "archive entry slice out of range")))?;
        Ok(&map[start..end])
    }

    pub fn head(&self, index: usize, max: usize) -> Result<&[u8]> {
        let s = self.raw_slice(index)?;
        Ok(&s[..s.len().min(max)])
    }

    /// 读取成员原始字节。
    pub fn read_raw(&self, index: usize) -> Result<Vec<u8>> {
        Ok(self.raw_slice(index)?.to_vec())
    }

    /// 读取成员字节并自动解开单层 DSC / BSE 封装。
    pub fn read_unwrapped(&self, index: usize) -> Result<(Vec<u8>, crate::codec::Wrapper)> {
        crate::codec::unwrap_layer(self.raw_slice(index)?)
    }

    /// 按名字查成员（不分大小写，统一 `/`；首次查询惰性构建哈希索引，后续 O(1)）。
    #[must_use]
    pub fn find(&self, name: &str) -> Option<usize> {
        let idx = self.name_index.get_or_init(|| {
            let mut map = HashMap::with_capacity(self.entries.len());
            for (i, e) in self.entries.iter().enumerate() {
                map.entry(norm_member_key(&e.name)).or_insert(i);
            }
            map
        });
        idx.get(&norm_member_key(name)).copied()
    }

    /// 以原封包为基底回封到 `out`：只替换 `replacements` 中指定的成员，其余原样流式复制，保留索引填充与保留字。
    pub fn repack(&self, out: &Path, replacements: &HashMap<usize, Vec<u8>>, extra: &[(String, Vec<u8>)]) -> Result<usize> {
        self.repack_full(out, replacements, &HashSet::new(), extra)
    }

    /// 完整回封到 `out`：支持替换、删除与新增成员，并原子落盘。
    pub fn repack_full(&self, out: &Path, replacements: &HashMap<usize, Vec<u8>>, removed: &HashSet<usize>, extra: &[(String, Vec<u8>)]) -> Result<usize> {
        let mut changed = 0usize;
        atomic_write(out, |tmp| {
            changed = write_repacked_archive(self, tmp, replacements, removed, extra)?;
            Ok(())
        })?;
        Ok(changed)
    }
}

fn write_repacked_archive(
    base: &Archive, tmp: &Path, replacements: &HashMap<usize, Vec<u8>>, removed: &HashSet<usize>, extra: &[(String, Vec<u8>)],
) -> Result<usize> {
    let rec_size = base.version.record_size();
    let name_size = base.version.name_size();
    let kept_count = base.entries.len().saturating_sub(removed.iter().filter(|&&i| i < base.entries.len()).count());
    let total_entries = kept_count + extra.len();
    let count_u32 =
        u32::try_from(total_entries).map_err(|_| anyhow::anyhow!("{}", tr!("封包成员数超过 32 位上限", "archive member count exceeds 32-bit limit")))?;
    let mut index_buf = Vec::with_capacity(total_entries * rec_size);
    let mut rel_offset = 0u64;
    let mut changed = 0usize;
    for (i, e) in base.entries.iter().enumerate() {
        if removed.contains(&i) {
            changed += 1;
            continue;
        }
        let len = if let Some(rep) = replacements.get(&i) {
            changed += 1;
            rep.len() as u64
        } else {
            u64::from(e.size)
        };
        ensure!(rel_offset + len <= u64::from(u32::MAX), "{}", tr!("回封后超出 32 位偏移范围", "repacked archive exceeds 32-bit offset range"));
        let mut rec = vec![0u8; rec_size];
        let copy_name = e.raw_name.len().min(name_size);
        rec[..copy_name].copy_from_slice(&e.raw_name[..copy_name]);
        rec[name_size..name_size + 4].copy_from_slice(&(rel_offset as u32).to_le_bytes());
        rec[name_size + 4..name_size + 8].copy_from_slice(&(len as u32).to_le_bytes());
        let copy_res = e.reserved.len().min(rec_size - name_size - 8);
        rec[name_size + 8..name_size + 8 + copy_res].copy_from_slice(&e.reserved[..copy_res]);
        index_buf.extend_from_slice(&rec);
        rel_offset += len;
    }
    for (name, bytes) in extra {
        let enc = encode_name(name, base.version)?;
        let len = bytes.len() as u64;
        ensure!(rel_offset + len <= u64::from(u32::MAX), "{}", tr!("回封后超出 32 位偏移范围", "repacked archive exceeds 32-bit offset range"));
        let mut rec = vec![0u8; rec_size];
        rec[..enc.len()].copy_from_slice(&enc);
        rec[name_size..name_size + 4].copy_from_slice(&(rel_offset as u32).to_le_bytes());
        rec[name_size + 4..name_size + 8].copy_from_slice(&(len as u32).to_le_bytes());
        index_buf.extend_from_slice(&rec);
        rel_offset += len;
        changed += 1;
    }
    let mut w = std::io::BufWriter::with_capacity(1 << 20, File::create(tmp).with_context(|| tmp.display().to_string())?);
    w.write_all(base.version.magic())?;
    w.write_all(&count_u32.to_le_bytes())?;
    w.write_all(&index_buf)?;
    for i in 0..base.entries.len() {
        if removed.contains(&i) {
            continue;
        }
        if let Some(rep) = replacements.get(&i) {
            w.write_all(rep)?;
        } else {
            w.write_all(base.raw_slice(i)?)?;
        }
    }
    for (_, bytes) in extra {
        w.write_all(bytes)?;
    }
    w.flush()?;
    Ok(changed)
}

fn norm_member_key(name: &str) -> String {
    name.replace('\\', "/").to_ascii_lowercase()
}

/// 增量原子回封：若 `out` 已存在且与 `orig` 的底包指纹一致，则直接以 `out` 为基底累积写入，避免覆盖之前修改的成员。
pub fn repack_incremental(
    orig: &Path, out: &Path, replace_by_name: &HashMap<String, Vec<u8>>, remove_by_name: &HashSet<String>, extra: &[(String, Vec<u8>)],
) -> Result<usize> {
    let base_path = base_archive(orig, out, |p| Ok(Archive::open(p).is_ok()))?;
    let mut rep_norm: HashMap<String, (String, Vec<u8>)> = HashMap::with_capacity(replace_by_name.len());
    for (name, bytes) in replace_by_name {
        rep_norm.insert(norm_member_key(name), (name.clone(), bytes.clone()));
    }
    let rem_norm: HashSet<String> = remove_by_name.iter().map(|s| norm_member_key(s)).collect();

    let mut changed = 0usize;
    atomic_write(out, |tmp| {
        let base = Archive::open(&base_path)?;
        let mut replacements: HashMap<usize, Vec<u8>> = HashMap::new();
        let mut removed: HashSet<usize> = HashSet::new();
        let mut matched_rep: HashSet<String> = HashSet::new();
        let mut matched_extra: HashSet<String> = HashSet::new();

        let mut extra_by_key: HashMap<String, Vec<u8>> = HashMap::with_capacity(extra.len());
        for (name, bytes) in extra {
            extra_by_key.insert(norm_member_key(name), bytes.clone());
        }

        for (i, entry) in base.entries.iter().enumerate() {
            let key = norm_member_key(&entry.name);
            if rem_norm.contains(&key) && !rep_norm.contains_key(&key) && !extra_by_key.contains_key(&key) {
                removed.insert(i);
                continue;
            }
            if let Some((_, bytes)) = rep_norm.get(&key) {
                replacements.insert(i, bytes.clone());
                matched_rep.insert(key);
            } else if let Some(bytes) = extra_by_key.get(&key) {
                replacements.insert(i, bytes.clone());
                matched_extra.insert(key);
            }
        }

        let mut final_extra: Vec<(String, Vec<u8>)> = Vec::new();
        let mut seen_extra: HashSet<String> = HashSet::new();
        for (key, (orig_name, bytes)) in &rep_norm {
            if !matched_rep.contains(key) && seen_extra.insert(key.clone()) {
                final_extra.push((orig_name.clone(), bytes.clone()));
            }
        }
        for (name, bytes) in extra {
            let key = norm_member_key(name);
            if !matched_extra.contains(&key) && !rep_norm.contains_key(&key) && seen_extra.insert(key) {
                final_extra.push((name.clone(), bytes.clone()));
            }
        }

        changed = write_repacked_archive(&base, tmp, &replacements, &removed, &final_extra)?;
        // 必须在 atomic_write 重命名之前释放 base 的 Mmap，防止 Windows 句柄占用。
        drop(base);
        Ok(())
    })?;
    record_base_stamp(orig, out)?;
    Ok(changed)
}

/// 从零打包一组 `(名字, 字节)` 到 `out`（原子落盘）。
pub fn pack_new(out: &Path, version: Version, items: &[(&str, &[u8])]) -> Result<()> {
    let rec_size = version.record_size();
    let name_size = version.name_size();
    let count_u32 =
        u32::try_from(items.len()).map_err(|_| anyhow::anyhow!("{}", tr!("封包成员数超过 32 位上限", "archive member count exceeds 32-bit limit")))?;
    let mut index_buf = Vec::with_capacity(items.len() * rec_size);
    let mut rel_offset = 0u64;
    for (name, bytes) in items {
        let enc = encode_name(name, version)?;
        let len = bytes.len() as u64;
        ensure!(rel_offset + len <= u64::from(u32::MAX), "{}", tr!("封包超出 32 位偏移范围", "archive exceeds 32-bit offset range"));
        let mut rec = vec![0u8; rec_size];
        rec[..enc.len()].copy_from_slice(&enc);
        rec[name_size..name_size + 4].copy_from_slice(&(rel_offset as u32).to_le_bytes());
        rec[name_size + 4..name_size + 8].copy_from_slice(&(len as u32).to_le_bytes());
        index_buf.extend_from_slice(&rec);
        rel_offset += len;
    }
    atomic_write(out, |tmp| {
        let mut w = std::io::BufWriter::with_capacity(1 << 20, File::create(tmp).with_context(|| tmp.display().to_string())?);
        w.write_all(version.magic())?;
        w.write_all(&count_u32.to_le_bytes())?;
        w.write_all(&index_buf)?;
        for (_, bytes) in items {
            w.write_all(bytes)?;
        }
        w.flush()?;
        Ok(())
    })
}

fn encode_name(name: &str, version: Version) -> Result<Vec<u8>> {
    let limit = version.name_size();
    let bytes = match encoding::encode(name, Codepage::Cp932) {
        Ok(b) => b,
        Err(_) if version != Version::Arc1 => name.as_bytes().to_vec(),
        Err(e) => bail!("{}", trf!("封包文件名 {name} 无法编码为 CP932：{e}", "archive entry name {name} cannot be encoded as CP932: {e}")),
    };
    ensure!(bytes.len() <= limit, "{}", trf!("封包文件名过长（上限 {limit} 字节）：{name}", "archive entry name exceeds {limit} bytes: {name}"));
    Ok(bytes)
}

fn parse_bytes(data: &[u8], path: &Path) -> Result<(Version, Vec<Entry>)> {
    ensure!(data.len() >= 16, "{}", trf!("封包头不完整：{}", "incomplete archive header: {}", path.display()));
    let version = Version::parse_magic(data).ok_or_else(|| {
        anyhow::anyhow!("{}", trf!("不是 BGI PackFile / BURIKO ARC20 封包：{}", "not a BGI PackFile / BURIKO ARC20 archive: {}", path.display()))
    })?;
    let count = u32::from_le_bytes([data[12], data[13], data[14], data[15]]) as usize;
    let rec_size = version.record_size();
    let name_size = version.name_size();
    let index_len = count.checked_mul(rec_size).ok_or_else(|| anyhow::anyhow!("{}", tr!("封包索引大小溢出", "archive index size overflow")))?;
    let base = 16usize
        .checked_add(index_len)
        .filter(|&b| b <= data.len())
        .ok_or_else(|| anyhow::anyhow!("{}", trf!("封包索引不完整：{}", "incomplete archive index: {}", path.display())))?;
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let rec = &data[16 + i * rec_size..16 + (i + 1) * rec_size];
        let name_field = &rec[..name_size];
        let nul = name_field.iter().position(|&b| b == 0).unwrap_or(name_size);
        let name_bytes = &name_field[..nul];
        let name = if let Ok(s) = std::str::from_utf8(name_bytes) {
            s.to_owned()
        } else {
            let (s, _, had_err) = encoding_rs::SHIFT_JIS.decode(name_bytes);
            ensure!(!had_err, "{}", trf!("{} 第 {i} 项文件名 CP932 解码失败", "{}: entry {i} has invalid CP932 name", path.display()));
            s.into_owned()
        };
        let rel_off = u32::from_le_bytes([rec[name_size], rec[name_size + 1], rec[name_size + 2], rec[name_size + 3]]);
        let size = u32::from_le_bytes([rec[name_size + 4], rec[name_size + 5], rec[name_size + 6], rec[name_size + 7]]);
        let abs_off =
            (base as u64).checked_add(u64::from(rel_off)).ok_or_else(|| anyhow::anyhow!("{}", tr!("封包条目偏移溢出", "archive entry offset overflow")))?;
        let end = abs_off.checked_add(u64::from(size)).ok_or_else(|| anyhow::anyhow!("{}", tr!("封包条目范围溢出", "archive entry range overflow")))?;
        ensure!(end <= data.len() as u64, "{}", trf!("{} 中的成员 {name} 越界", "entry {name} in {} extends past EOF", path.display()));
        entries.push(Entry { name, offset: abs_off, size, raw_name: name_field.to_vec(), reserved: rec[name_size + 8..].to_vec() });
    }
    Ok((version, entries))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_open_repack_arc1_and_arc2() {
        let tmp = std::env::temp_dir().join(format!("vnab-bgi-arc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        for (ver, name) in [(Version::Arc1, "v1.arc"), (Version::Arc2, "v2.arc"), (Version::HunexArc2, "hx.arc")] {
            let p = tmp.join(name);
            pack_new(&p, ver, &[("alpha", b"hello"), ("beta", b"world123")]).unwrap();
            assert_eq!(probe_file(&p).unwrap(), Some((ver, 2)));
            let arc = Archive::open(&p).unwrap();
            assert_eq!(arc.entries.len(), 2);
            assert_eq!(arc.raw_slice(0).unwrap(), b"hello");
            assert_eq!(arc.raw_slice(1).unwrap(), b"world123");
            let p2 = tmp.join(format!("re_{name}"));
            let mut rep = HashMap::new();
            rep.insert(0, b"HELLO!".to_vec());
            let changed = arc.repack(&p2, &rep, &[]).unwrap();
            assert_eq!(changed, 1);
            let arc2 = Archive::open(&p2).unwrap();
            assert_eq!(arc2.raw_slice(0).unwrap(), b"HELLO!");
            assert_eq!(arc2.raw_slice(1).unwrap(), b"world123");
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn incremental_repack_accumulates_adds_deletes_and_resets_on_orig_change() {
        let tmp = std::env::temp_dir().join(format!("vnab-bgi-inc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let orig = tmp.join("data.arc");
        let out = tmp.join("out.arc");
        pack_new(&orig, Version::Arc2, &[("a", b"orig_a"), ("b", b"orig_b"), ("c", b"orig_c")]).unwrap();

        // 第一次编辑：替换 "a"
        let rep1 = HashMap::from([("a".to_owned(), b"edit_a".to_vec())]);
        assert_eq!(repack_incremental(&orig, &out, &rep1, &HashSet::new(), &[]).unwrap(), 1);

        // 第二次编辑：替换 "b" + 新增 "d" + 删除 "c" → "a" 必须仍保持 "edit_a"
        let rep2 = HashMap::from([("b".to_owned(), b"edit_b".to_vec())]);
        let rem2 = HashSet::from(["c".to_owned()]);
        let add2 = vec![("d".to_owned(), b"new_d".to_vec())];
        assert_eq!(repack_incremental(&orig, &out, &rep2, &rem2, &add2).unwrap(), 3);

        {
            let arc = Archive::open(&out).unwrap();
            assert_eq!(arc.entries.len(), 3);
            assert_eq!(arc.raw_slice(arc.find("a").unwrap()).unwrap(), b"edit_a");
            assert_eq!(arc.raw_slice(arc.find("b").unwrap()).unwrap(), b"edit_b");
            assert!(arc.find("c").is_none());
            assert_eq!(arc.raw_slice(arc.find("d").unwrap()).unwrap(), b"new_d");
        }

        // 原封包变更后自动重置增量基线
        pack_new(&orig, Version::Arc2, &[("a", b"v2_a"), ("b", b"v2_b"), ("c", b"v2_c")]).unwrap();
        let rep3 = HashMap::from([("b".to_owned(), b"v2_edit_b".to_vec())]);
        repack_incremental(&orig, &out, &rep3, &HashSet::new(), &[]).unwrap();
        {
            let arc = Archive::open(&out).unwrap();
            assert_eq!(arc.raw_slice(arc.find("a").unwrap()).unwrap(), b"v2_a");
            assert_eq!(arc.raw_slice(arc.find("b").unwrap()).unwrap(), b"v2_edit_b");
            assert_eq!(arc.raw_slice(arc.find("c").unwrap()).unwrap(), b"v2_c");
            assert!(arc.find("d").is_none());
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
