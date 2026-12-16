//! 过滤器和密钥：在游戏的 exe、dll、tpm 里静态地找（不执行任何代码），封包用哪个由 Adler-32 验证。
//!
//! - Hxv4：exe 的资源 `STARTUP.TJS`、`BOOTSTRAP`（[`startup`]）。
//! - 经典 Cxdec：PARAMS / TABLE 记录，在插件里，或者在 exe 里 zlib 压着的内置模块里。
//! - 插件（tpm、dll）注册的回调：认出算法、取出参数（[`plugin`]）。
//! - 编进 exe 里的简单异或过滤器（找不到注册的地方）：由成员的已知文件头推出候选（[`derive`]），
//!   只有用 Adler-32 核对得上、而且只有一个核对得上的才用；都不行就报错，用 `--filter` 指定。
//!
//! 参考 vnlens 的 `vnlens-engine/src/krkr`、`krkrz_hxv4`（MIT）。

mod cxdec_fs;
pub mod native;
pub mod plugin;
pub mod startup;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context as _;

use crate::cxdec::{self, Filter};
use crate::hxv4::Keys;
use crate::io::u16_at;
use crate::pe::{Image, find_all};

mod arc_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::sync::Arc;

    pub fn serialize<S: Serializer, T: Serialize>(v: &Arc<T>, s: S) -> Result<S::Ok, S::Error> {
        v.as_ref().serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Arc<T>, D::Error> {
        T::deserialize(d).map(Arc::new)
    }
}

/// 一种过滤器。
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub enum Scheme {
    /// 没有过滤。
    Plain,
    /// 整个成员异或一个字节：哈希右移若干位。
    Byte { shift: u32 },
    /// 两个字节：开头 0x64 字节和位置的第 2 位是 1 的用哈希右移 5 位，其余用右移 8 位。
    Pair,
    /// 哈希异或种子后的 31 位循环移位，每 `period` 字节重来。
    Rolling { seed: u32, period: usize },
    /// 经典 Cxdec。
    Cxdec(#[serde(with = "arc_serde")] Arc<Filter>),
    /// Compiled CxFilterFS: hashed members are filtered; direct names bypass it.
    CxdecFs(#[serde(with = "arc_serde")] Arc<Filter>),
    /// Hxv4 加密。
    Hxv4(#[serde(with = "arc_serde")] Arc<Keys>, #[serde(with = "arc_serde")] Arc<Filter>),
    /// NEKOPARA Vol. 1：Adler-32 四字节折叠后异或 0x1A，零值回退 0x23。
    NekoparaVol1,
    /// NEKOPARA Vol. 2：首字节的异或量由明文 Adler-32 反推，其余字节沿用 Vol. 1 的折叠密钥。
    NekoparaVol2,
}

impl std::fmt::Debug for Scheme {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl Scheme {
    pub fn name(&self) -> &'static str {
        match self {
            Scheme::Plain => tr!("无", "none"),
            Scheme::NekoparaVol1 => "NEKOPARA Vol. 1 XOR",
            Scheme::NekoparaVol2 => "NEKOPARA Vol. 2 XOR",
            Scheme::Byte { .. } => tr!("单字节异或", "single-byte XOR"),
            Scheme::Pair => tr!("双字节异或", "two-byte XOR"),
            Scheme::Rolling { .. } => tr!("滚动异或", "rolling XOR"),
            Scheme::Cxdec(_) => "Cxdec",
            Scheme::CxdecFs(_) => "Cxdec FS",
            Scheme::Hxv4(..) => "Hxv4",
        }
    }

    /// 是同一套参数吗。
    pub fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Scheme::Plain, Scheme::Plain)
            | (Scheme::Pair, Scheme::Pair)
            | (Scheme::NekoparaVol1, Scheme::NekoparaVol1)
            | (Scheme::NekoparaVol2, Scheme::NekoparaVol2) => true,
            (Scheme::Byte { shift: a }, Scheme::Byte { shift: b }) => a == b,
            (Scheme::Rolling { seed: a, period: p }, Scheme::Rolling { seed: b, period: q }) => (a, p) == (b, q),
            (Scheme::Cxdec(a), Scheme::Cxdec(b)) => a == b,
            (Scheme::CxdecFs(a), Scheme::CxdecFs(b)) => a == b,
            (Scheme::Hxv4(a, _), Scheme::Hxv4(b, _)) => a == b,
            _ => false,
        }
    }

    /// 参数，给人看（Hxv4 的 64 位索引另行通过 [`Self::hxv4_index`] 单独展示）。
    pub fn detail(&self) -> String {
        let cxdec = |f: &Filter| {
            let (mask, offset) = f.params();
            format!("mask 0x{mask:04X}, offset 0x{offset:04X}")
        };
        match self {
            Scheme::Byte { shift } => trf!("{}（hash >> {shift}）", "{} (hash >> {shift})", self.name()),
            Scheme::Rolling { seed, period } => trf!("{}（seed 0x{seed:08X}, period {period}）", "{} (seed 0x{seed:08X}, period {period})", self.name()),
            Scheme::Cxdec(f) => trf!("Cxdec（{}）", "Cxdec ({})", cxdec(f)),
            Scheme::CxdecFs(f) => format!("Cxdec FS ({})", cxdec(f)),
            Scheme::Hxv4(_, f) => trf!("Hxv4（{}）", "Hxv4 ({})", cxdec(f)),
            _ => self.name().to_owned(),
        }
    }

    /// Hxv4 完整的 64 位十六进制索引密钥；非 Hxv4 为 None。
    pub fn hxv4_index(&self) -> Option<String> {
        match self {
            Scheme::Hxv4(k, _) => Some(crate::io::hex(&k.index)),
            _ => None,
        }
    }

    /// `--filter` 的写法：`plain`、`nekopara1`、`byte:<右移位数>`、`pair`、`rolling:<种子，十六进制>:<周期>`。
    /// Cxdec、Hxv4 的参数在游戏的文件里，不能这样写。
    pub fn parse(spec: &str) -> anyhow::Result<Self> {
        let bad = || {
            trf!(
                "过滤器写法不对：{spec}（plain、nekopara1、byte:<位数>、pair、rolling:<十六进制种子>:<周期>）",
                "bad filter: {spec} (plain, nekopara1, byte:<shift>, pair, rolling:<hex seed>:<period>)"
            )
        };
        let parts: Vec<&str> = spec.trim().split(':').collect();
        Ok(match parts.as_slice() {
            [p] if p.eq_ignore_ascii_case("plain") => Scheme::Plain,
            [p] if p.eq_ignore_ascii_case("nekopara1") => Scheme::NekoparaVol1,
            [p] if p.eq_ignore_ascii_case("pair") => Scheme::Pair,
            [p, s] if p.eq_ignore_ascii_case("byte") => {
                let shift: u32 = s.parse().ok().filter(|v| *v < 32).with_context(bad)?;
                Scheme::Byte { shift }
            }
            [p, s, n] if p.eq_ignore_ascii_case("rolling") => {
                let seed = u32::from_str_radix(s.trim_start_matches("0x"), 16).ok().with_context(bad)?;
                let period: usize = n.parse().ok().filter(|v| *v > 0).with_context(bad)?;
                Scheme::Rolling { seed, period }
            }
            _ => anyhow::bail!("{}", bad()),
        })
    }

    /// 过滤一个成员从 `offset` 起的一段。`hash` 是成员的 Adler-32，`key` 是 Hxv4 的成员密钥（Hxv4 必须有）。
    pub fn apply(&self, hash: u32, key: Option<(u64, bool)>, offset: u64, data: &mut [u8]) -> anyhow::Result<()> {
        match self {
            Scheme::Plain => {}
            Scheme::NekoparaVol1 => data.iter_mut().for_each(|b| *b ^= nekopara_vol1_key(hash)),
            Scheme::NekoparaVol2 => anyhow::bail!(
                "{}",
                tr!(
                    "NEKOPARA Vol. 2 需要完整成员的 Adler-32，不能逐块过滤或回封",
                    "NEKOPARA Vol. 2 needs the full member Adler-32; chunk filtering and repacking are unavailable"
                )
            ),
            Scheme::Byte { shift } => data.iter_mut().for_each(|b| *b ^= (hash >> shift) as u8),
            Scheme::Pair => {
                let (a, c) = ((hash >> 5) as u8, (hash >> 8) as u8);
                data.iter_mut().zip(offset..).for_each(|(b, at)| *b ^= if at <= 0x64 || at & 4 != 0 { a } else { c });
            }
            Scheme::Rolling { seed, period } => {
                let mut state = (hash ^ seed) & 0x7FFF_FFFF;
                state |= state << 31;
                let mut stack = [0u8; 64];
                let mut heap;
                let round: &mut [u8] = if *period <= stack.len() {
                    &mut stack[..*period]
                } else {
                    heap = vec![0u8; *period];
                    &mut heap
                };
                for b in round.iter_mut() {
                    *b = state as u8;
                    state = ((state & 0xFFFF_FFFE) << 23) | (state >> 8);
                }
                let skip = usize::try_from(offset % *period as u64)?;
                data.iter_mut().zip(round.iter().cycle().skip(skip)).for_each(|(b, k)| *b ^= k);
            }
            Scheme::Cxdec(f) | Scheme::CxdecFs(f) => f.apply_hash(hash, offset, data),
            Scheme::Hxv4(_, f) => {
                let (key, open) = key.context(tr!("Hxv4 的成员没有密钥（名字表里没有它）", "the Hxv4 member has no key (it is not in the name table)"))?;
                f.apply_key(key, open, offset, data);
            }
        }
        Ok(())
    }
}

pub(crate) fn nekopara_vol1_key(hash: u32) -> u8 {
    let folded = (hash ^ (hash >> 8) ^ (hash >> 16) ^ (hash >> 24)) as u8;
    let key = folded ^ 0x1A;
    if key == 0 { 0x23 } else { key }
}

/// 找到的一个过滤器，和它的出处。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Found {
    pub scheme: Scheme,
    /// 在哪个文件里找到的（相对游戏目录）。
    pub from: String,
}

/// 游戏目录里可能有过滤器的文件：根目录和一层子目录里的 exe、dll、tpm、dat、bin；
/// 跳过 `.` / `#` 开头的备份目录与 `workplace`，并把根目录文件排在子目录前面（确保主程序优先于子目录副本）。
pub fn candidates(root: &Path) -> Vec<PathBuf> {
    fn skip_dir(p: &Path) -> bool {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        name.starts_with(['.', '#']) || name.eq_ignore_ascii_case("workplace")
    }
    fn list(dir: &Path, deeper: bool, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for p in rd.flatten().map(|e| e.path()) {
            if p.is_dir() {
                if deeper && !skip_dir(&p) {
                    list(&p, false, out);
                }
                continue;
            }
            let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            if matches!(ext.as_str(), "exe" | "dll" | "tpm" | "dat" | "bin") {
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    list(root, true, &mut out);
    out.sort_by(|a, b| {
        let a_sub = a.parent() != Some(root);
        let b_sub = b.parent() != Some(root);
        a_sub.cmp(&b_sub).then_with(|| a.cmp(b))
    });
    out
}

const KEYS_CACHE_MAGIC: &[u8] = b"VKEY0005";

/// 在游戏目录里找全部过滤器。读不了、不认识的文件跳过；说明性的失败原因放在第二项。
/// 结果按所有候选 PE 文件元数据缓存到本地缓存池，重复打开跳过 PE 扫描与内嵌模块解压。
pub fn recover(root: &Path) -> (Vec<Found>, Vec<String>) {
    let list_files = candidates(root);
    recover_files(root, &list_files)
}

/// 使用调用方已枚举的候选 PE 文件列表恢复过滤器（避免重复扫描目录）。
pub fn recover_files(root: &Path, list_files: &[PathBuf]) -> (Vec<Found>, Vec<String>) {
    use rayon::prelude::*;
    let mut stamp = vnab_core::cache::Stamp::new("krkr-keys", 6);
    stamp.path(root);
    stamp.str(vnab_core::i18n::lang_code());
    for p in list_files {
        stamp.file(p);
    }
    let key = stamp.finish_hex();
    let scope = vnab_core::cache::Scope::engine("krkr", vnab_core::cache::kind::ANALYSIS);
    if let Some(raw) = vnab_core::cache::read_bytes(scope, &key, KEYS_CACHE_MAGIC)
        && let Ok(cached) = rmp_serde::from_slice::<(Vec<Found>, Vec<String>)>(&raw)
    {
        return cached;
    }
    let results: Vec<(Vec<Found>, Vec<String>)> = list_files
        .par_iter()
        .map(|p| {
            let (mut found, mut notes) = (Vec::new(), Vec::new());
            let from = p.strip_prefix(root).unwrap_or(p).display().to_string();
            if is_pe(p) {
                match crate::pe::read_pe(p) {
                    Ok(Some(bytes)) => {
                        if let Some(image) = Image::parse(&bytes) {
                            inspect(&image, 0, &mut |r| match r {
                                Ok(scheme) => found.push(Found { scheme, from: from.clone() }),
                                Err(e) => notes.push(format!("{from}：{e:#}")),
                            });
                        }
                    }
                    Ok(None) => {}
                    Err(e) => notes.push(format!("{from}：{e:#}")),
                }
            }
            (found, notes)
        })
        .collect();
    let (mut found, mut notes): (Vec<Found>, Vec<String>) = (Vec::new(), Vec::new());
    for (list, n) in results {
        // 打过补丁的 exe 副本里是同一套。
        for f in list {
            if !found.iter().any(|x| x.scheme.same(&f.scheme)) {
                found.push(f);
            }
        }
        notes.extend(n);
    }
    if let Ok(encoded) = rmp_serde::to_vec(&(&found, &notes)) {
        let _ = vnab_core::cache::write_bytes_for(scope, &key, KEYS_CACHE_MAGIC, &encoded, root);
    }
    (found, notes)
}

fn is_pe(p: &Path) -> bool {
    use std::io::Read as _;
    let mut head = [0u8; 2];
    std::fs::File::open(p).and_then(|mut f| f.read_exact(&mut head)).is_ok() && &head == b"MZ"
}

/// 一个 PE 里的过滤器。
fn inspect(image: &Image<'_>, depth: usize, put: &mut dyn FnMut(anyhow::Result<Scheme>)) {
    let mut found_main = false;
    match cxdec_fs::recover(image) {
        Ok(Some(filter)) => {
            found_main = true;
            put(Ok(Scheme::CxdecFs(Arc::new(filter))));
        }
        Ok(None) => {}
        Err(e) => put(Err(e)),
    }
    match startup::recover(image) {
        Ok(Some(startup::Recovered::Hxv4(keys))) => match Filter::hxv4(&keys.params, &keys.table, keys.holder()) {
            Ok(f) => {
                found_main = true;
                put(Ok(Scheme::Hxv4(Arc::new(keys), Arc::new(f))));
            }
            Err(e) => put(Err(e)),
        },
        Ok(Some(startup::Recovered::Cxdec(filters))) => {
            found_main = true;
            for f in filters {
                put(Ok(Scheme::Cxdec(Arc::new(f))));
            }
        }
        Ok(None) => {}
        Err(e) => put(Err(e)),
    }
    match plugin::registered(image) {
        Ok(Some(s)) => put(Ok(s)),
        Ok(None) => {}
        Err(e) => put(Err(e)),
    }
    for f in records(image.bytes) {
        found_main = true;
        put(Ok(Scheme::Cxdec(Arc::new(f))));
    }
    // 引擎的内置模块：zlib 压着的 DLL（sub_43A160、sub_43AAC0）；本映像已找到 Hxv4/Cxdec 时跳过扫描。
    if depth == 0 && !found_main {
        for r in modules_checked(image.bytes) {
            match r {
                Ok(module) => {
                    if let Some(inner) = Image::parse(&module) {
                        inspect(&inner, depth + 1, put);
                    }
                }
                Err(e) => put(Err(e)),
            }
        }
    }
}

/// PARAMS / TABLE 记录：名字、0、u16 长度、内容。
pub(super) fn records(b: &[u8]) -> Vec<Filter> {
    let record = |at: usize, tag: &[u8]| -> Option<(&[u8], usize)> {
        let body = at + tag.len();
        (b.get(at..body)? == tag).then_some(())?;
        let n = usize::from(u16_at(b, body)?);
        Some((b.get(body + 2..body + 2 + n)?, body + 2 + n))
    };
    let mut out = Vec::new();
    for at in find_all(b, b"PARAMS\0") {
        if let Some((params, next)) = record(at, b"PARAMS\0")
            && cxdec::valid_params(params)
            && let Some((table, _)) = record(next, b"TABLE\0")
            && let Ok(f) = Filter::classic(params, table)
        {
            out.push(f);
        }
    }
    out
}

/// 各种文件开头的固定字节。
fn header(ext: &str) -> &'static [&'static [u8]] {
    match ext {
        "png" => &[b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"],
        "ogg" | "opus" => &[b"OggS\0\x02\0\0\0\0\0\0\0\0"],
        "tlg" => &[b"TLG5.0\0raw\x1a", b"TLG6.0\0raw\x1a", b"TLG0.0\0sds\x1a"],
        "mpg" | "mpeg" => &[b"\0\0\x01\xBA"],
        _ => &[],
    }
}

/// 这种扩展名有没有已知的文件头（能推出候选）。
pub fn has_header(ext: &str) -> bool {
    !header(ext).is_empty()
}

/// 由一个成员开头没解的字节反推可能的过滤器：(扩展名, 哈希, 字节) → 参数待验证。
pub fn derive(ext: &str, hash: u32, raw: &[u8]) -> Vec<Scheme> {
    let mut out = Vec::new();
    for h in header(ext) {
        let key: Vec<u8> = raw.iter().zip(*h).map(|(a, b)| a ^ b).collect();
        let Some(&first) = key.first().filter(|_| key.len() == h.len()) else { continue };
        if key.iter().all(|&k| k == first) {
            out.extend((0..=24).filter(|s| (hash >> s) as u8 == first).map(|shift| Scheme::Byte { shift }));
            if (hash >> 5) as u8 == first {
                out.push(Scheme::Pair);
            }
        }
        if let Some(word) = key.first_chunk::<4>() {
            let seed = (u32::from_le_bytes(*word) ^ hash) & 0x7FFF_FFFF;
            let mut test = vec![0u8; key.len()];
            if (Scheme::Rolling { seed, period: 31 }).apply(hash, None, 0, &mut test).is_ok() && test == key {
                out.extend([31, 32].map(|period| Scheme::Rolling { seed, period }));
            }
        }
    }
    out
}

/// 一个文件里 zlib 压着的 PE（超过 32 MiB 上限报错而不静默截断）。
pub(crate) fn modules_checked(b: &[u8]) -> Vec<anyhow::Result<Vec<u8>>> {
    use std::io::Read as _;
    const LIMIT: usize = 32 << 20;
    let mut out = Vec::new();
    let mut probe = flate2::Decompress::new(true);
    for at in find_all(b, &[0x78]) {
        let Some(rest) = b.get(at..) else { continue };
        if !matches!(rest.get(1), Some(0x01 | 0x5E | 0x9C | 0xDA)) {
            continue;
        }
        // Deflate 首块 BTYPE=3 为保留非法值，先筛掉以减少无效探头解压。
        if rest.get(2).is_none_or(|&byte| (byte >> 1) & 3 == 3) {
            continue;
        }
        probe.reset(true);
        let mut head = [0u8; 2];
        let mut in_pos = 0usize;
        let mut out_pos = 0usize;
        while out_pos < 2 && in_pos < rest.len() {
            let before_in = probe.total_in();
            let before_out = probe.total_out();
            match probe.decompress(&rest[in_pos..], &mut head[out_pos..], flate2::FlushDecompress::None) {
                Ok(flate2::Status::Ok | flate2::Status::BufError) => {
                    in_pos = probe.total_in() as usize;
                    out_pos = probe.total_out() as usize;
                    if probe.total_in() == before_in && probe.total_out() == before_out {
                        break;
                    }
                }
                Ok(flate2::Status::StreamEnd) => {
                    out_pos = probe.total_out() as usize;
                    break;
                }
                Err(_) => break,
            }
        }
        if out_pos < 2 || &head != b"MZ" {
            continue;
        }
        let mut module = Vec::new();
        if flate2::read::ZlibDecoder::new(rest).take((LIMIT + 1) as u64).read_to_end(&mut module).is_ok() {
            if module.len() > LIMIT {
                out.push(Err(anyhow::anyhow!(
                    "{}",
                    trf!("内嵌 zlib PE 模块超过 32 MiB 上限（偏移 0x{at:X}）", "Embedded zlib PE module exceeds 32 MiB limit (at 0x{at:X})")
                )));
            } else {
                out.push(Ok(module));
            }
        }
    }
    out
}

/// 一个文件里 zlib 压着的 PE（复用单个 `flate2::Decompress` 探头避免每处 `0x78` 重复分配解压器）。
pub(crate) fn modules(b: &[u8]) -> Vec<Vec<u8>> {
    modules_checked(b).into_iter().filter_map(Result::ok).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_and_modules() {
        let (p, t) = cxdec::tests::sample();
        let mut b = b"xxPARAMS\0\x05\0abcde PARAMS\0".to_vec();
        b.extend((p.len() as u16).to_le_bytes());
        b.extend(&p);
        b.extend(b"TABLE\0");
        b.extend((t.len() as u16).to_le_bytes());
        b.extend(&t);
        assert_eq!(records(&b).len(), 1);
        assert!(records(&b[..b.len() - 1]).is_empty());
        let mut module = b"MZ".to_vec();
        module.extend([9; 500]);
        let mut file = b"junk x\x9c".to_vec();
        file.extend(crate::io::deflate(&module).unwrap());
        file.extend([1, 2, 3]);
        assert_eq!(modules(&file), [module]);
    }

    #[test]
    fn simple_schemes_are_seekable() {
        assert_eq!(nekopara_vol1_key(0x1A), 0x23);
        assert_eq!(nekopara_vol1_key(0), 0x1A);
        for s in [
            Scheme::Plain,
            Scheme::NekoparaVol1,
            Scheme::Byte { shift: 5 },
            Scheme::Pair,
            Scheme::Rolling { seed: 0x1234, period: 31 },
            Scheme::Rolling { seed: 0, period: 32 },
        ] {
            let mut whole = vec![0u8; 200];
            s.apply(0xDEAD_BEEF, None, 0, &mut whole).unwrap();
            let mut parts = vec![0u8; 200];
            let (a, b) = parts.split_at_mut(77);
            s.apply(0xDEAD_BEEF, None, 0, a).unwrap();
            s.apply(0xDEAD_BEEF, None, 77, b).unwrap();
            assert_eq!(parts, whole);
        }
    }

    #[test]
    fn candidates_skip_backup_and_workplace_and_prefer_root() {
        let dir = std::env::temp_dir().join(format!("vnab-krkr-keys-cand-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("#bk")).unwrap();
        std::fs::create_dir_all(dir.join(".hidden")).unwrap();
        std::fs::create_dir_all(dir.join("workplace")).unwrap();
        std::fs::create_dir_all(dir.join("plugin")).unwrap();
        std::fs::write(dir.join("#bk").join("hbunny_chs.exe"), b"MZ").unwrap();
        std::fs::write(dir.join(".hidden").join("a.exe"), b"MZ").unwrap();
        std::fs::write(dir.join("workplace").join("b.exe"), b"MZ").unwrap();
        std::fs::write(dir.join("plugin").join("cxdec.tpm"), b"MZ").unwrap();
        std::fs::write(dir.join("hbunny.exe"), b"MZ").unwrap();

        let got: Vec<String> = candidates(&dir).into_iter().map(|p| p.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/")).collect();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got, vec!["hbunny.exe", "plugin/cxdec.tpm"]);
    }
}
