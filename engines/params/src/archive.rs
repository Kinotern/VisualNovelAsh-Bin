//! LINK 封包的解包 / 回封工作流：解出的文件旁放一份 `_link.toml` 清单。
//!
//! 回封时：加密条目按 params 密钥重新异或；BMR / LZSS 条目若内容没改（与清单里的哈希相同），
//! 直接沿用原封包里的压缩数据（原封包按条目序号、名字、载荷哈希核对，对不上就报错），因此没改过的封包回封后
//! 与原文件逐字节相同；改过的才重新压缩。清单、文件、原封包有一样缺了或对不上就报错，不写输出。
//! 清单里没有的文件只有给了 flags（[`PackInput::add_flags`]）才追加在末尾。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::link::{Archive, Entry, PackOptions, Timestamp};

pub const MANIFEST: &str = "_link.toml";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// LINK 版本（3～6）。
    pub version: u8,
    pub flags: u16,
    /// 头部名字的原始字节（十六进制，通常为空）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name_hex: String,
    /// 解包来源；回封时从这里取没改过的压缩数据。
    pub source: String,
    /// true 表示文件是未解码的原始载荷（`--raw` 解包）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub raw: bool,
    /// 来源封包不完整（`--partial` 解包），只有前面完整的成员；不能回封。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// 封包结尾之后的字节（十六进制，通常是空的），回封时原样写回。必填。
    pub trailing: String,
    pub entries: Vec<ManifestEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestEntry {
    pub name: String,
    pub flags: u16,
    pub time: String,
    /// 名字原始字节与默认写法不同时才有。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name_hex: String,
    /// LINK3/4/5 的保留字节（非零时才有）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reserved: String,
    /// 压缩条目解压后内容的哈希，用于判断是否改过。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hash: String,
    /// 压缩条目在原封包里的载荷（未解压）的哈希；回封时原封包的载荷匹配才沿用。压缩条目必填（和 `hash` 一起）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub payload_hash: String,
}

/// 64 位 FNV-1a。
pub fn hash(data: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ExtractStats {
    pub files: usize,
    pub bytes: u64,
    pub decrypted: usize,
    pub decompressed: usize,
    /// 封包不完整：条目表在这个偏移处被截断，只解出了前面完整的成员。
    pub truncated: Option<usize>,
}

/// 解包到 `out`。有加密条目而 `key` 为 None 时报错；`raw` 时一律不解码。封包不完整时报错，`partial` 才解出前面完整的成员
/// （清单里记着，这样的目录不能回封）。
/// 读完目录后 `task.set_total(条目数)`，每写完一个文件 `task.advance(1)`；取消时返回 [`vnab_core::Cancelled`]。
pub fn extract(arc_path: &Path, out: &Path, key: Option<&[u8]>, raw: bool, partial: bool, task: &vnab_core::Task) -> Result<ExtractStats> {
    let bytes = crate::link::map(arc_path)?;
    let arc = Archive::parse_partial(&bytes).with_context(|| trf!("解析 {} 失败", "failed to parse {}", arc_path.display()))?;
    if let Some(at) = arc.truncated.filter(|_| !partial) {
        bail!(
            "{}",
            tr!(
                format!(
                    "{} 不完整：条目表在 0x{at:X} 处断掉（文件可能被截断了）；只要前面完整的 {} 个成员时加 --partial",
                    arc_path.display(),
                    arc.entries.len()
                ),
                format!(
                    "{} is incomplete: the entry table breaks off at 0x{at:X} (the file was probably truncated); add --partial to extract only the {} {} before it",
                    arc_path.display(),
                    arc.entries.len(),
                    vnab_core::log::noun(arc.entries.len(), "complete members")
                )
            )
        );
    }
    task.set_total(arc.entries.len() as u64);
    if !raw && key.is_none() && arc.entries.iter().any(|e| e.is_keyed(arc.version)) {
        bail!(
            "{}",
            trf!(
                "{} 有加密条目，需要游戏的 params.dat（用 --game 指定游戏目录），或用 --raw 原样解包",
                "{} has encrypted entries; it needs the game's params.dat (use --game to give the game directory), or use --raw to unpack as-is",
                arc_path.display()
            )
        );
    }
    // 先查路径冲突（Windows 不分大小写），免得后写的文件悄悄覆盖先写的。
    let mut paths = Vec::with_capacity(arc.entries.len());
    let mut seen: HashMap<String, &str> = HashMap::new();
    for e in &arc.entries {
        let p = safe_path(&e.path())?;
        let key = p.to_string_lossy().replace('/', "\\").to_lowercase();
        if let Some(first) = seen.insert(key, &e.name) {
            bail!(
                "{}",
                trf!(
                    "条目“{first}”和“{}”解包到同一个文件（路径只差大小写或完全相同）",
                    "entries \"{first}\" and \"{}\" unpack to the same file (paths identical or differ only in case)",
                    e.name
                )
            );
        }
        paths.push(p);
    }
    crate::fsx::create_dir(out)?;
    let results: Vec<Result<(ManifestEntry, u64, bool, bool)>> = arc
        .entries
        .par_iter()
        .zip(paths.par_iter())
        .map(|(e, rel)| {
            task.check()?;
            let payload = arc.payload(&bytes, e);
            let compressed = e.is_bmr(arc.version) || e.is_lzss(arc.version);
            let data = if raw { payload.to_vec() } else { e.decode(payload, arc.version, key)? };
            let path = out.join(rel);
            crate::fsx::write(&path, &data)?;
            task.advance(1);
            let default_name = arc.encode_name(&e.name).ok();
            let entry = ManifestEntry {
                name: e.name.clone(),
                flags: e.flags,
                time: e.time.to_string(),
                name_hex: if default_name.as_deref() == Some(&e.name_raw[..]) { String::new() } else { crate::io::hex(&e.name_raw) },
                reserved: if e.reserved == [0, 0] { String::new() } else { crate::io::hex(&e.reserved) },
                hash: if compressed && !raw { hash(&data) } else { String::new() },
                payload_hash: if compressed && !raw { hash(payload) } else { String::new() },
            };
            Ok((entry, data.len() as u64, !raw && e.is_keyed(arc.version), !raw && compressed))
        })
        .collect();
    let mut stats = ExtractStats { truncated: arc.truncated, ..Default::default() };
    let mut entries = Vec::with_capacity(results.len());
    for r in results {
        let (entry, size, keyed, compressed) = r?;
        stats.files += 1;
        stats.bytes += size;
        stats.decrypted += usize::from(keyed);
        stats.decompressed += usize::from(compressed);
        entries.push(entry);
    }
    let manifest = Manifest {
        version: arc.version,
        flags: arc.flags,
        name_hex: crate::io::hex(&arc.name_raw),
        source: std::path::absolute(arc_path).unwrap_or_else(|_| arc_path.to_path_buf()).display().to_string(),
        raw,
        truncated: arc.truncated.is_some(),
        trailing: crate::io::hex(&arc.trailing),
        entries,
    };
    let comment = tr!(
        "vnab 解包清单。回封：vnab params pak pack <本目录> <输出.arc>\n条目顺序、flags（1 LZSS、2 BMR、4 图片加密）和时间按原封包保留；hash 用来判断压缩条目是否改过。",
        "vnab unpack manifest. Repack: vnab params pak pack <this dir> <out.arc>\nEntry order, flags (1 LZSS, 2 BMR, 4 image encryption) and times follow the original archive; hash tells whether a compressed entry changed."
    );
    crate::fsx::write(&out.join(MANIFEST), crate::tomlfmt::to_string(&manifest, comment)?.as_bytes())?;
    Ok(stats)
}

/// 防止条目名里的 `..` 或盘符把文件写到目录外面。
fn safe_path(name: &str) -> Result<PathBuf> {
    let p = PathBuf::from(name);
    if p.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        bail!("{}", trf!("条目名“{name}”含有非法路径", "entry name \"{name}\" contains an illegal path"));
    }
    Ok(p)
}

#[derive(Debug, Default, Clone)]
pub struct PackStats {
    pub files: usize,
    pub reused: usize,
    pub recompressed: usize,
    pub encrypted: usize,
    pub added: usize,
}

/// 新封包的头（目录里没有清单时用）。
#[derive(Debug, Clone)]
pub struct NewArchive {
    /// LINK 版本（3～6）。
    pub version: u8,
    /// 头部名字（ASCII；LINK3～5 正好 3 字节）。
    pub name: String,
    pub flags: u16,
}

impl NewArchive {
    fn manifest(&self) -> Result<Manifest> {
        if !self.name.is_ascii() || (self.version != 6 && self.name.len() != 3) {
            bail!(
                "{}",
                trf!(
                    "新封包的名字“{}”不行：要 ASCII，LINK3～5 要正好 3 字节",
                    "bad new archive name \"{}\": it must be ASCII, exactly 3 bytes for LINK3–5",
                    self.name
                )
            );
        }
        Ok(Manifest {
            version: self.version,
            flags: self.flags,
            name_hex: crate::io::hex(self.name.as_bytes()),
            source: String::new(),
            raw: false,
            truncated: false,
            trailing: String::new(),
            entries: Vec::new(),
        })
    }
}

/// 回封的要求。
#[derive(Debug, Clone, Default)]
pub struct PackInput {
    pub options: PackOptions,
    /// 不沿用原封包的压缩数据，压缩条目全部重新压缩（不需要原封包）。
    pub recompress: bool,
    /// 清单里没有的文件按这个 flags 追加；None 时有这样的文件就报错。
    pub add_flags: Option<u16>,
    /// 目录里没有清单时按它新建封包；None 时没有清单就报错。
    pub new: Option<NewArchive>,
}

/// 读目录里的清单。没有清单时用 `new` 新建，没给就报错。
pub fn manifest(dir: &Path, new: Option<&NewArchive>) -> Result<Manifest> {
    let path = dir.join(MANIFEST);
    match (path.try_exists(), new) {
        (Ok(true), None) => {}
        (Ok(true), Some(_)) => bail!(
            "{}",
            trf!(
                "{} 里已有 {MANIFEST}，不能当新封包打（去掉 --new）",
                "{} already has {MANIFEST}; it cannot be packed as a new archive (drop --new)",
                dir.display()
            )
        ),
        (Ok(false), Some(n)) => return n.manifest(),
        (Ok(false), None) => bail!(
            "{}",
            trf!(
                "{} 里没有 {MANIFEST}（先用 pak extract 解包；要打成新封包用 --new 版本 --arc-name 名字 --arc-flags N --add-flags N）",
                "{} has no {MANIFEST} (extract with pak extract first; to make a new archive give --new version --arc-name name --arc-flags N --add-flags N)",
                dir.display()
            )
        ),
        (Err(e), _) => return Err(anyhow::Error::from(e).context(trf!("无法读取 {}", "cannot read {}", path.display()))),
    }
    let m: Manifest =
        toml::from_str(&crate::fsx::read_text(&path)?).map_err(|e| anyhow::anyhow!("{}", trf!("{} 格式错误：{e}", "{} is malformed: {e}", path.display())))?;
    if !(3..=6).contains(&m.version) {
        bail!("{}", trf!("{} 的 version 是 {}，只支持 3～6", "{} has version {}; only 3–6 are supported", path.display(), m.version));
    }
    if m.truncated {
        bail!(
            "{}",
            trf!(
                "{} 是从不完整的封包解出来的（--partial），缺后面的成员，不能回封",
                "{} was extracted from an incomplete archive (--partial); later members are missing, so it cannot be repacked",
                dir.display()
            )
        );
    }
    Ok(m)
}

/// 按目录里的清单回封（没有清单时按 [`PackInput::new`] 新建）。`input.options` 可以选择不压缩、不加密（改了 flags 的条目不再沿用原压缩数据）。
/// 确定文件数后 `task.set_total(文件数)`，每读完一个文件 `task.advance(1)`；取消时返回 [`vnab_core::Cancelled`]。有任何一项失败都不写输出。
pub fn pack(dir: &Path, out: &Path, key: Option<&[u8]>, input: &PackInput, task: &vnab_core::Task) -> Result<PackStats> {
    let opts = input.options;
    let manifest = manifest(dir, input.new.as_ref())?;
    let mut arc = Archive {
        version: manifest.version,
        flags: manifest.flags,
        name_raw: crate::io::unhex(&manifest.name_hex)?,
        entries: Vec::new(),
        trailing: crate::io::unhex(&manifest.trailing).context("trailing")?,
        truncated: None,
    };
    let version = arc.version;
    let mut known = std::collections::HashSet::new();
    for m in &manifest.entries {
        if !known.insert(m.name.replace('\\', "/").to_lowercase()) {
            bail!("{}", trf!("清单里的“{}”重复（不分大小写）", "\"{}\" appears twice in the manifest (case-insensitively)", m.name));
        }
        let name_raw = if m.name_hex.is_empty() { arc.encode_name(&m.name)? } else { crate::io::unhex(&m.name_hex)? };
        let reserved = if m.reserved.is_empty() {
            [0, 0]
        } else {
            crate::io::unhex(&m.reserved)?.try_into().map_err(|_| anyhow::anyhow!("{}", tr!("reserved 必须是 2 字节", "reserved must be 2 bytes")))?
        };
        let time: Timestamp = m.time.parse()?;
        let mut e = Entry { name: m.name.clone(), name_raw, reserved, flags: m.flags, time, offset: 0, len: 0 };
        if !manifest.raw {
            e.flags = e.flags_with(version, opts);
        }
        arc.entries.push(e);
    }
    let compressed = |e: &Entry| e.is_bmr(version) || e.is_lzss(version);
    // 原封包只在有压缩条目要沿用时才读；读不到就报错（要不靠它就明说 --recompress）。
    let reuse = !manifest.raw && !input.recompress;
    let needs_source = reuse && arc.entries.iter().zip(&manifest.entries).any(|(e, m)| compressed(e) && !m.hash.is_empty());
    let source_bytes = if needs_source {
        Some(crate::link::map(Path::new(&manifest.source)).with_context(|| {
            tr!(
                "没改过的压缩条目要沿用原封包的数据；原封包没有了就加 --recompress 全部重新压缩",
                "unchanged compressed entries reuse the data of the original archive; if it is gone, add --recompress to recompress everything"
            )
        })?)
    } else {
        None
    };
    let source = match source_bytes.as_deref() {
        Some(b) => Some((Archive::parse(b).with_context(|| trf!("原封包 {} 解析失败", "failed to parse the original archive {}", manifest.source))?, b)),
        None => None,
    };
    // 清单之外的文件。
    let mut added = Vec::new();
    collect_files(dir, dir, &mut added)?;
    added.retain(|rel| !known.contains(&rel.to_lowercase()) && rel != MANIFEST);
    added.sort();
    if !added.is_empty() {
        let Some(flags) = input.add_flags else {
            let shown: Vec<&str> = added.iter().take(10).map(String::as_str).collect();
            bail!(
                "{}",
                tr!(
                    format!("目录里有 {} 个清单里没有的文件：{}；要追加进封包就用 --add-flags 给它们的 flags，不要就移走", added.len(), shown.join("、")),
                    format!(
                        "{} {} in the directory {} not in the manifest: {}; to add them give their flags with --add-flags, otherwise move them away",
                        added.len(),
                        vnab_core::log::noun(added.len(), "files"),
                        vnab_core::log::verb(added.len(), "is", "are"),
                        shown.join(", ")
                    )
                )
            );
        };
        for rel in &added {
            let name = rel.replace('/', "\\");
            let path = dir.join(rel);
            let time = std::fs::metadata(&path).and_then(|m| m.modified()).map_err(anyhow::Error::from).and_then(timestamp);
            let time = time.with_context(|| trf!("无法获取 {} 的修改时间", "cannot get the modification time of {}", path.display()))?;
            let mut e = Entry { name_raw: arc.encode_name(&name)?, name, reserved: [0, 0], flags, time, offset: 0, len: 0 };
            if !manifest.raw {
                e.flags = e.flags_with(version, opts);
            }
            arc.entries.push(e);
        }
    }

    task.set_total(arc.entries.len() as u64);
    enum PackedData {
        Owned(Vec<u8>),
        Reused(usize, usize),
    }
    // (载荷, 沿用原数据, 重新压缩, 重新加密)
    type Packed = (PackedData, bool, bool, bool);
    let fallback_index: std::sync::OnceLock<HashMap<(String, u16), Vec<usize>>> = std::sync::OnceLock::new();
    let results: Vec<Result<Packed>> = arc
        .entries
        .par_iter()
        .enumerate()
        .map(|(i, e)| {
            task.check()?;
            let data = crate::fsx::read(&dir.join(safe_path(&e.path())?))
                .with_context(|| trf!("清单里的“{}”不在目录里", "\"{}\" from the manifest is not in the directory", e.name))?;
            task.advance(1);
            if manifest.raw {
                return Ok((PackedData::Owned(data), false, false, false));
            }
            if compressed(e)
                && let (Some(m), Some((src, src_bytes))) = (manifest.entries.get(i).filter(|m| !m.hash.is_empty() && m.hash == hash(&data)), &source)
                && m.flags == e.flags
            {
                let (offset, len) = original(src, src_bytes, i, m, &fallback_index)?;
                return Ok((PackedData::Reused(offset, len), true, false, false));
            }
            Ok((PackedData::Owned(e.encode(&data, version, key)?), false, compressed(e), e.is_keyed(version)))
        })
        .collect();
    let mut stats = PackStats { added: added.len(), ..Default::default() };
    let mut payloads = Vec::with_capacity(results.len());
    for r in results {
        let (p, reused, recompressed, encrypted) = r?;
        stats.files += 1;
        stats.reused += usize::from(reused);
        stats.recompressed += usize::from(recompressed);
        stats.encrypted += usize::from(encrypted);
        payloads.push(p);
    }
    drop(source);
    vnab_kit::incremental::atomic_write(out, move |tmp| {
        use std::io::Write;
        let src_slice = source_bytes.as_deref().unwrap_or(&[]);
        let refs: Vec<&[u8]> = payloads
            .iter()
            .map(|p| match p {
                PackedData::Owned(v) => v.as_slice(),
                PackedData::Reused(off, len) => &src_slice[*off..*off + *len],
            })
            .collect();
        let file = std::fs::File::create(tmp).with_context(|| trf!("无法写入 {}", "Cannot write {}", tmp.display()))?;
        let mut w = std::io::BufWriter::with_capacity(1 << 20, file);
        arc.write_to(&mut w, &refs)?;
        w.flush().with_context(|| trf!("无法写入 {}", "Cannot write {}", tmp.display()))?;
        Ok(())
    })?;
    Ok(stats)
}

/// 原封包里清单第 `i` 条的压缩载荷范围 `(offset, len)`：先按序号尝试（兼顾重名条目），清单删改/重排时按成员名（不分大小写）+ flags + 载荷哈希匹配。
fn original(
    src: &Archive, bytes: &[u8], i: usize, m: &ManifestEntry, fallback: &std::sync::OnceLock<HashMap<(String, u16), Vec<usize>>>,
) -> Result<(usize, usize)> {
    if m.payload_hash.is_empty() {
        bail!("{}", trf!("清单条目“{}”缺少 payload_hash，无法复用原压缩载荷；请重新解包", "manifest entry \"{}\" lacks payload_hash; extract again", m.name));
    }
    let changed = || {
        trf!(
            "原封包里第 {i} 条和清单里的“{}”不匹配（解包之后原封包换过了）；加 --recompress 全部重新压缩，或重新解包",
            "entry {i} of the original archive does not match \"{}\" in the manifest (the archive was replaced after extraction); add --recompress to recompress everything, or extract again",
            m.name
        )
    };
    if let Some(old) = src.entries.get(i).filter(|e| e.name.eq_ignore_ascii_case(&m.name) && e.flags == m.flags) {
        let payload = src.payload(bytes, old);
        if hash(payload) == m.payload_hash {
            return Ok((old.offset, old.len));
        }
    }
    let index = fallback.get_or_init(|| {
        let mut map: HashMap<(String, u16), Vec<usize>> = HashMap::with_capacity(src.entries.len());
        for (idx, old) in src.entries.iter().enumerate() {
            map.entry((old.name.replace('/', "\\").to_ascii_lowercase(), old.flags)).or_default().push(idx);
        }
        map
    });
    let key = (m.name.replace('/', "\\").to_ascii_lowercase(), m.flags);
    if let Some(candidates) = index.get(&key) {
        for &idx in candidates {
            let old = &src.entries[idx];
            let payload = src.payload(bytes, old);
            if hash(payload) == m.payload_hash {
                return Ok((old.offset, old.len));
            }
        }
    }
    bail!("{}", changed())
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| trf!("无法读取目录 {}", "cannot read directory {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            collect_files(root, &path, out)?;
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}

/// 文件修改时间 → 本地时间戳（原版封包里存的是本地时间）。
#[cfg(windows)]
fn timestamp(t: std::time::SystemTime) -> Result<Timestamp> {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    use windows_sys::Win32::System::Time::FileTimeToSystemTime;
    // FILETIME：从 1601 年起的 100 纳秒数。
    let since = t.duration_since(std::time::UNIX_EPOCH)?;
    let ticks = u64::try_from(since.as_nanos() / 100)? + 116_444_736_000_000_000;
    let utc = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut local = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    // SAFETY: `SYSTEMTIME` is a plain C struct of integer fields where all-zero is a valid initial value.
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    // SAFETY: both Win32 calls only read from and write to the provided structs.
    let ok = unsafe { FileTimeToLocalFileTime(&utc, &mut local) != 0 && FileTimeToSystemTime(&local, &mut st) != 0 };
    if !ok {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(Timestamp { year: st.wYear, month: st.wMonth as u8, day: st.wDay as u8, hour: st.wHour as u8, minute: st.wMinute as u8, second: st.wSecond as u8 })
}

#[cfg(not(windows))]
fn timestamp(t: std::time::SystemTime) -> Result<Timestamp> {
    Ok(utc_timestamp(t.duration_since(std::time::UNIX_EPOCH)?.as_secs()))
}

/// UTC 秒数 → 时间戳。
#[cfg(not(windows))]
fn utc_timestamp(secs: u64) -> Timestamp {
    let secs = secs as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = vnab_kit::preview::civil_from_days(days);
    Timestamp { year: year as u16, month: month as u8, day: day as u8, hour: (rem / 3600) as u8, minute: (rem % 3600 / 60) as u8, second: (rem % 60) as u8 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vnab_core::Task;

    struct Dir(PathBuf);

    impl Dir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("vnab-params-archive-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 两个成员（第一个 LZSS）、带尾随字节的封包。
    fn sample() -> Vec<u8> {
        let mut arc = Archive { version: 6, flags: 0, name_raw: b"x".to_vec(), entries: Vec::new(), trailing: vec![9, 8, 7], truncated: None };
        for (n, flags) in [("a.txt", crate::link::FLAG_LZSS), ("b.txt", 0)] {
            let e = Entry { name: n.into(), name_raw: arc.encode_name(n).unwrap(), reserved: [0; 2], flags, time: Timestamp::default(), offset: 0, len: 0 };
            arc.entries.push(e);
        }
        let lz = crate::compress::lzss::encode(b"aaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        arc.build(&[&lz, b"bbbb"]).unwrap()
    }

    fn unpack(d: &Dir) -> PathBuf {
        let arc = d.0.join("x.arc");
        std::fs::write(&arc, sample()).unwrap();
        let dir = d.0.join("x");
        extract(&arc, &dir, None, false, false, &Task::silent()).unwrap();
        dir
    }

    /// 尾随字节记在清单里，没改过的封包回封逐字节相同。
    #[test]
    fn round_trip_keeps_trailing() {
        let d = Dir::new("trailing");
        let dir = unpack(&d);
        let out = d.0.join("out.arc");
        let s = pack(&dir, &out, None, &PackInput::default(), &Task::silent()).unwrap();
        assert_eq!((s.files, s.reused, s.added), (2, 1, 0));
        assert_eq!(std::fs::read(&out).unwrap(), sample());
    }

    /// 清单按现行格式严格读：缺 trailing 报错，不从原封包补。
    #[test]
    fn manifest_without_trailing_is_an_error() {
        let d = Dir::new("no-trailing");
        let dir = unpack(&d);
        let path = dir.join(MANIFEST);
        let text = std::fs::read_to_string(&path).unwrap();
        let cut: String = text.lines().filter(|l| !l.trim_start().starts_with("trailing")).map(|l| format!("{l}\n")).collect();
        assert_ne!(cut, text);
        std::fs::write(&path, cut).unwrap();
        let out = d.0.join("out.arc");
        assert!(pack(&dir, &out, None, &PackInput::default(), &Task::silent()).is_err());
        assert!(!out.exists());
    }

    /// 缺清单、多出文件、缺文件、原封包没了 / 换过：报错，不写输出；给了对应的选项才照做。
    #[test]
    fn pack_errors_write_nothing() {
        let d = Dir::new("errors");
        let dir = unpack(&d);
        let out = d.0.join("out.arc");
        let run = |input: &PackInput| pack(&dir, &out, None, input, &Task::silent());
        // 多出的文件。
        std::fs::write(dir.join("Thumbs.db"), b"x").unwrap();
        assert!(format!("{:#}", run(&PackInput::default()).unwrap_err()).contains("--add-flags"));
        assert!(!out.exists());
        assert_eq!(run(&PackInput { add_flags: Some(0), ..Default::default() }).unwrap().added, 1);
        std::fs::remove_file(dir.join("Thumbs.db")).unwrap();
        std::fs::remove_file(&out).unwrap();
        // 原封包换过：第 0 条的载荷对不上。
        let other = crate::compress::lzss::encode(b"another payload");
        let mut arc = Archive::parse(&sample()).unwrap();
        arc.trailing.clear();
        std::fs::write(d.0.join("x.arc"), arc.build(&[&other, b"bbbb"]).unwrap()).unwrap();
        assert!(format!("{:#}", run(&PackInput::default()).unwrap_err()).contains("--recompress"));
        // 原封包没了。
        std::fs::remove_file(d.0.join("x.arc")).unwrap();
        assert!(format!("{:#}", run(&PackInput::default()).unwrap_err()).contains("--recompress"));
        assert!(!out.exists());
        assert_eq!(run(&PackInput { recompress: true, ..Default::default() }).unwrap().recompressed, 1);
        // 清单里的文件缺了。
        std::fs::remove_file(&out).unwrap();
        std::fs::remove_file(dir.join("b.txt")).unwrap();
        assert!(run(&PackInput { recompress: true, ..Default::default() }).is_err());
        // 没有清单。
        std::fs::write(dir.join("b.txt"), b"bbbb").unwrap();
        std::fs::remove_file(dir.join(MANIFEST)).unwrap();
        assert!(format!("{:#}", run(&PackInput::default()).unwrap_err()).contains("--new"));
        let new = NewArchive { version: 5, name: "toolong".into(), flags: 0 };
        assert!(run(&PackInput { new: Some(new), add_flags: Some(0), ..Default::default() }).is_err());
        assert!(!out.exists());
        let new = NewArchive { version: 6, name: "x".into(), flags: 0 };
        assert!(run(&PackInput { new: Some(new.clone()), ..Default::default() }).is_err(), "没给 --add-flags");
        assert_eq!(run(&PackInput { new: Some(new), add_flags: Some(0), ..Default::default() }).unwrap().added, 2);
    }

    /// 不完整的封包：默认报错，--partial 才解出前面完整的，这样的目录不能回封。
    #[test]
    fn truncated_archive_needs_partial() {
        let d = Dir::new("partial");
        let arc = d.0.join("x.arc");
        let bytes = sample();
        let cut = Archive::parse(&bytes).unwrap().entries[1].offset + 1;
        std::fs::write(&arc, &bytes[..cut]).unwrap();
        let dir = d.0.join("x");
        assert!(extract(&arc, &dir, None, false, false, &Task::silent()).is_err());
        assert!(!dir.exists());
        assert_eq!(extract(&arc, &dir, None, false, true, &Task::silent()).unwrap().files, 1);
        assert!(pack(&dir, &d.0.join("out.arc"), None, &PackInput::default(), &Task::silent()).is_err());
    }

    /// 压缩条目缺载荷哈希：报错（不改为比较解压后的内容）。
    #[test]
    fn manifest_without_payload_hash_is_an_error() {
        let d = Dir::new("no-payload-hash");
        let dir = unpack(&d);
        let path = dir.join(MANIFEST);
        let text = std::fs::read_to_string(&path).unwrap();
        let mut m: Manifest = toml::from_str(&text).unwrap();
        m.entries.iter_mut().for_each(|e| e.payload_hash.clear());
        std::fs::write(&path, toml::to_string(&m).unwrap()).unwrap();
        let out = d.0.join("out.arc");
        assert!(format!("{:#}", pack(&dir, &out, None, &PackInput::default(), &Task::silent()).unwrap_err()).contains("payload_hash"));
        assert!(!out.exists());
    }

    /// --add-flags 遵守 --no-compress/--no-encrypt；_link.toml 删改顺序后仍按成员名复用原压缩载荷。
    #[test]
    fn add_flags_and_manifest_reorder() {
        let d = Dir::new("reorder");
        let dir = unpack(&d);
        let out = d.0.join("out.arc");
        // 把 b.txt 挪到 a.txt 前面：a.txt 从下标 0 变成下标 1，仍应复用原封包里的压缩载荷。
        let mp = dir.join(MANIFEST);
        let mut m: Manifest = toml::from_str(&std::fs::read_to_string(&mp).unwrap()).unwrap();
        m.entries.reverse();
        std::fs::write(&mp, toml::to_string(&m).unwrap()).unwrap();
        let s = pack(&dir, &out, None, &PackInput::default(), &Task::silent()).unwrap();
        assert_eq!((s.files, s.reused, s.recompressed), (2, 1, 0));

        // --add-flags 带压缩/加密标志但指定 --no-compress --no-encrypt 时应清掉压缩/加密位。
        std::fs::write(dir.join("extra.bin"), b"payload-data").unwrap();
        let input = PackInput {
            options: PackOptions { compress: false, encrypt: false },
            add_flags: Some(crate::link::FLAG_LZSS | crate::link::FLAG_KEYED),
            ..Default::default()
        };
        let s2 = pack(&dir, &out, None, &input, &Task::silent()).unwrap();
        assert_eq!(s2.added, 1);
        let repacked = Archive::parse(&std::fs::read(&out).unwrap()).unwrap();
        let extra = repacked.entries.iter().find(|e| e.name.eq_ignore_ascii_case("extra.bin")).unwrap();
        assert_eq!(extra.flags, 0);
    }
}
