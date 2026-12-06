//! 引擎 exe 里的东西：脚本密钥用的产品名、双字节字符的表。
//!
//! 密钥 = 产品名的 CRC32（555 版 0x468A6C、482 版 0x461528、455 版 0x452228）。产品名是编译进 exe 的字符串，指向它的指针
//! 紧挨着指向 `"YU-RIS Debug Info."` 的指针（555 版 0x59B778 / 0x59B77C，455、462、482、494、554 版都是这样），按这个位置读。
//! 加了壳的原版 exe 外面是小程序，引擎本体原样附在各段之后；压缩过的 exe 读不出来。

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use vnab_core::cache::{self, Stamp};
use vnab_core::encoding::Codepage;

use crate::game::{ext_of, file_name};
use crate::io::u32_at;

const EXE_CACHE_NS: cache::Scope<'static> = cache::Scope::engine("yuris", cache::kind::INDEX);
const EXE_CACHE_MAGIC: &[u8; 6] = b"YREXE1";
const EXE_CACHE_VER: u32 = 3;

/// 产品名指针后面那个指针指着的字符串。
const NEIGHBOUR: &[u8] = b"YU-RIS Debug Info.\0";
/// 引擎 exe 的标志：脚本文件名的格式（0x450A1D）。
const ENGINE: &[u8] = b"ysbin\\yst%05d.ybn\0";

/// 一段：载入地址、文件里的位置和长度。
struct Section {
    va: u32,
    raw: usize,
    len: usize,
}

fn find(b: &[u8], what: &[u8]) -> Option<usize> {
    b.windows(what.len()).position(|w| w == what)
}

fn u16_at(b: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?)))
}

/// PE 的各段；不是 PE 的是 None。
fn sections(b: &[u8]) -> Option<Vec<Section>> {
    if b.get(..2)? != b"MZ" {
        return None;
    }
    let pe = u32_at(b, 0x3C)? as usize;
    if b.get(pe..pe.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    let (count, optional) = (u16_at(b, pe + 6)?, u16_at(b, pe + 20)?);
    let base = u32_at(b, pe + 24 + 28)?;
    (0..count)
        .map(|i| {
            let s = pe + 24 + optional + i * 40;
            let (va, len, raw) = (u32_at(b, s + 12)?, u32_at(b, s + 16)? as usize, u32_at(b, s + 20)? as usize);
            Some(Section { va: base.checked_add(va)?, raw, len })
        })
        .collect()
}

/// 一个引擎映像里的产品名。
fn product_in(b: &[u8]) -> Option<Vec<u8>> {
    let list = sections(b)?;
    let va_of = |at: usize| list.iter().find(|s| at >= s.raw && at - s.raw < s.len).map(|s| s.va + (at - s.raw) as u32);
    let offset_of = |va: u32| list.iter().find(|s| va >= s.va && ((va - s.va) as usize) < s.len).map(|s| s.raw + (va - s.va) as usize);
    let neighbour = va_of(find(b, NEIGHBOUR)?)?.to_le_bytes();
    let slot = b.windows(4).position(|w| w == neighbour)?;
    let at = offset_of(u32_at(b, slot.checked_sub(4)?)?)?;
    let rest = b.get(at..)?;
    let name = rest.get(..rest.iter().position(|c| *c == 0)?)?;
    (!name.is_empty()).then(|| name.to_vec())
}

/// 一个 exe 里的产品名（本体，或附在各段之后的本体）。不是引擎、压缩过的是 None。
pub fn product(b: &[u8]) -> Option<Vec<u8>> {
    find(b, ENGINE)?;
    product_in(b).or_else(|| {
        let end = sections(b)?.iter().map(|s| s.raw + s.len).max()?;
        product_in(b.get(end..)?)
    })
}

/// 编码 `cp` 的双字节字符表：引擎按它认双字节字符（555 版 0x59B4C0，482 版 0x5B30A0，455、462、494、554 版同），256 个字节，
/// 是首字节的为 1，其余为 0。首字节的范围是 Windows 代码页的（`CPINFO::LeadByte`）：932 是 0x81–0x9F、0xE0–0xFC，
/// 936、949、950（和 GB18030）是 0x81–0xFE；单字节的编码没有表。
pub fn lead_table(cp: Codepage) -> Option<[u8; 256]> {
    let ranges: &[(usize, usize)] = match cp {
        Codepage::Cp932 => &[(0x81, 0x9F), (0xE0, 0xFC)],
        Codepage::Gbk | Codepage::Gb18030 | Codepage::Big5 | Codepage::Cp949 => &[(0x81, 0xFE)],
        _ => return None,
    };
    let mut t = [0u8; 256];
    for &(a, b) in ranges {
        t[a..=b].fill(1);
    }
    Some(t)
}

/// exe 里的双字节字符表是 `candidates` 里哪几种编码的（表照原样在文件里，压缩过的找不到）。
pub fn tables_in(b: &[u8], candidates: &[Codepage]) -> Vec<Codepage> {
    candidates.iter().copied().filter(|cp| lead_table(*cp).is_some_and(|t| find(b, &t).is_some())).collect()
}

/// 从单个 PE 的资源 `YS_BIN/#148` 派生 4 字节 YSTB 脚本密钥（大端字节序）。
///
/// 静态分析依据（`0x4681CC` / `0x469DE1`）：`YS_BIN/#148` 由若干条 28 字节记录组成，
/// 每条记录 `u32_be(rec[24..28]).wrapping_add(u32_be(rec[20..24]))` 恒等于同一个 32 位脚本密钥。
/// 要求至少 1 条完整记录且全部记录的计算结果完全一致，避免任何误报。
fn license_key_in(b: &[u8]) -> Option<[u8; 4]> {
    if b.get(..2)? != b"MZ" {
        return None;
    }
    let pe = u32_at(b, 0x3C)? as usize;
    if b.get(pe..pe.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    let count = u16_at(b, pe + 6)?;
    let optional = u16_at(b, pe + 20)?;
    let opt = pe + 24;
    let magic = u16_at(b, opt)?;
    let dd_off = match magic {
        0x10B => opt + 96,
        0x20B => opt + 112,
        _ => return None,
    };
    // DataDirectory[2] = 资源目录（Resource Directory）
    let rsrc_rva = u32_at(b, dd_off + 16)?;
    let rsrc_size = u32_at(b, dd_off + 20)?;
    if rsrc_rva == 0 || rsrc_size == 0 {
        return None;
    }
    let mut secs: Vec<(u32, usize, usize)> = Vec::with_capacity(count);
    for i in 0..count {
        let s = opt + optional + i * 40;
        let va = u32_at(b, s + 12)?;
        let raw_len = u32_at(b, s + 16)? as usize;
        let raw_off = u32_at(b, s + 20)? as usize;
        secs.push((va, raw_off, raw_len));
    }
    let rva_slice = |rva: u32| -> Option<&[u8]> {
        secs.iter().find_map(|&(va, raw_off, raw_len)| {
            let delta = rva.checked_sub(va)? as usize;
            if delta >= raw_len {
                return None;
            }
            let start = raw_off.checked_add(delta)?;
            let end = raw_off.checked_add(raw_len)?.min(b.len());
            b.get(start..end)
        })
    };
    let root = rva_slice(rsrc_rva)?;
    let dir_entries = |dir: usize| -> Option<Vec<(u32, u32)>> {
        let n = u16_at(root, dir + 12)? + u16_at(root, dir + 14)?;
        (0..n).map(|i| Some((u32_at(root, dir + 16 + i * 8)?, u32_at(root, dir + 20 + i * 8)?))).collect()
    };
    let is_name = |id: u32, want: &str| -> bool {
        if id & 0x8000_0000 == 0 {
            return false;
        }
        let s = (id & 0x7FFF_FFFF) as usize;
        let Some(len) = u16_at(root, s) else { return false };
        let Some(units) = (0..len).map(|k| u16_at(root, s + 2 + k * 2).map(|v| v as u16)).collect::<Option<Vec<u16>>>() else {
            return false;
        };
        String::from_utf16_lossy(&units).eq_ignore_ascii_case(want)
    };
    let (_, type_off) = dir_entries(0)?.into_iter().find(|&(id, off)| off & 0x8000_0000 != 0 && is_name(id, "YS_BIN"))?;
    let (_, name_off) = dir_entries((type_off & 0x7FFF_FFFF) as usize)?.into_iter().find(|&(id, off)| off & 0x8000_0000 != 0 && id == 148)?;
    let (_, leaf_off) = dir_entries((name_off & 0x7FFF_FFFF) as usize)?.into_iter().find(|&(_, off)| off & 0x8000_0000 == 0)?;
    let leaf = leaf_off as usize;
    let data_rva = u32_at(root, leaf)?;
    let data_len = u32_at(root, leaf + 4)? as usize;
    let data = rva_slice(data_rva)?.get(..data_len)?;
    parse_license_records(data)
}

/// 解析 `YS_BIN/#148` 字节流中的 28 字节授权记录，返回大端 4 字节 YSTB 脚本密钥。
pub fn parse_license_records(data: &[u8]) -> Option<[u8; 4]> {
    if data.len() < 28 || !data.len().is_multiple_of(28) {
        return None;
    }
    let key_of = |rec: &[u8]| -> u32 {
        let a = u32::from_be_bytes([rec[20], rec[21], rec[22], rec[23]]);
        let b = u32::from_be_bytes([rec[24], rec[25], rec[26], rec[27]]);
        b.wrapping_add(a)
    };
    let first = key_of(&data[..28]);
    let count = data.len() / 28;
    for i in 1..count {
        if key_of(&data[i * 28..(i + 1) * 28]) != first {
            return None;
        }
    }
    Some(first.to_be_bytes())
}

/// 从 exe（含附在各段之后的引擎本体）提取 `YS_BIN/#148` 授权密钥。
pub fn license_key(b: &[u8]) -> Option<[u8; 4]> {
    license_key_in(b).or_else(|| {
        let end = sections(b)?.iter().map(|s| s.raw + s.len).max()?;
        license_key_in(b.get(end..)?)
    })
}

/// 若原 exe 旁已有 `<原名>.crack.exe`，优先读取它；否则若检测到支持的壳则在内存中静态解壳。
/// 读取脱壳产物或静态解壳失败时返回错误原因，调用方记录进 `Engines::warnings`。
fn unpacked_bytes(path: &Path, raw: &[u8]) -> Result<Option<Vec<u8>>> {
    if let Some(crack) = vnab_core::unpack::sibling_crack_path(path) {
        return crate::fsx::read(&crack).map(Some).with_context(|| trf!("读取脱壳文件 {} 失败", "failed to read unpacked file {}", crack.display()));
    }
    if vnab_core::unpack::detect(raw).is_some() {
        return vnab_core::unpack::unpack(raw).map(|u| Some(u.bytes)).with_context(|| trf!("静态解壳 {} 失败", "static unpack failed for {}", path.display()));
    }
    Ok(None)
}

/// 游戏目录里的引擎 exe / dll。
#[derive(Debug, Default)]
pub struct Engines {
    /// (文件名, 产品名)。
    pub products: Vec<(String, Vec<u8>)>,
    /// (文件名, PE 资源 `YS_BIN/#148` 派生的 4 字节脚本密钥)。
    pub license_keys: Vec<(String, [u8; 4])>,
    /// (文件名, 双字节字符表匹配的编码)；表找不到的（压缩过）是空的。
    pub tables: Vec<(String, Vec<Codepage>)>,
    /// 读取旁车 `.crack.exe` 或静态解壳失败时的警告原因。
    pub warnings: Vec<String>,
}

fn root_bins(root: &Path) -> Result<Vec<std::path::PathBuf>> {
    let mut bins = Vec::new();
    for e in std::fs::read_dir(root).with_context(|| trf!("无法读取 {}", "cannot read {}", root.display()))? {
        let p = e.with_context(|| root.display().to_string())?.path();
        if p.is_file() && matches!(ext_of(&file_name(&p)).as_str(), "exe" | "dll") {
            bins.push(p);
        }
    }
    bins.sort();
    Ok(bins)
}

fn stamp_bins(stamp: &mut Stamp, bins: &[std::path::PathBuf]) {
    for p in bins {
        stamp.file(p);
        if std::fs::metadata(p).is_ok_and(|m| m.len() <= 4096)
            && let Ok(small) = std::fs::read(p)
        {
            stamp.bytes(&small);
        }
    }
}

/// 游戏目录里各个引擎 exe / dll 的产品名：(文件名, 产品名)。
#[cfg(test)]
pub fn products(root: &Path) -> Result<Vec<(String, Vec<u8>)>> {
    Ok(scan(root, &[])?.products)
}

#[derive(Serialize, Deserialize)]
struct ExeScanCache {
    products: Vec<(String, Vec<u8>)>,
    license_keys: Vec<(String, [u8; 4])>,
    tables: Vec<(String, Vec<String>)>,
    warnings: Vec<String>,
}

/// 读游戏目录里的引擎 exe / dll：产品名、`YS_BIN/#148` 授权密钥和双字节字符表（结果按文件元数据缓存到本地缓存池）。
pub fn scan(root: &Path, candidates: &[Codepage]) -> Result<Engines> {
    let bins = root_bins(root)?;
    let mut stamp = Stamp::for_scope(EXE_CACHE_NS, EXE_CACHE_VER);
    stamp.str("exe-scan").path(root);
    for cp in candidates {
        stamp.str(cp.name());
    }
    stamp_bins(&mut stamp, &bins);
    let key = stamp.finish_hex();
    if let Some(raw) = cache::read_bytes(EXE_CACHE_NS, &key, EXE_CACHE_MAGIC)
        && let Ok(text) = std::str::from_utf8(&raw)
        && let Ok(c) = toml::from_str::<ExeScanCache>(text)
    {
        let mut tables = Vec::with_capacity(c.tables.len());
        let mut ok = true;
        for (file, cps) in c.tables {
            let parsed: Option<Vec<Codepage>> = cps.iter().map(|s| Codepage::parse(s).ok()).collect();
            match parsed {
                Some(v) => tables.push((file, v)),
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            return Ok(Engines { products: c.products, license_keys: c.license_keys, tables, warnings: c.warnings });
        }
    }
    let mut out = Engines::default();
    for p in bins {
        let name = file_name(&p);
        // 若同目录已有原 <stem>.exe / <stem>.dll，跳过对应的脱壳产物以免重复扫描（原 exe 会优先读它）。
        if vnab_core::unpack::original_for_crack(&p).is_some_and(|orig| orig.is_file()) {
            continue;
        }
        let raw = crate::fsx::read(&p)?;
        let unpacked = match unpacked_bytes(&p, &raw) {
            Ok(bytes) => bytes,
            Err(e) => {
                out.warnings.push(format!("{name}: {e:#}"));
                None
            }
        };
        let b = unpacked.as_deref().unwrap_or(&raw);
        if find(b, ENGINE).is_none() && find(&raw, ENGINE).is_none() {
            continue;
        }
        out.products.extend(product(b).map(|n| (name.clone(), n)));
        if let Some(k) = license_key(b).or_else(|| license_key(&raw)) {
            out.license_keys.push((name.clone(), k));
        }
        out.tables.push((name, tables_in(b, candidates)));
    }
    out.products.sort();
    out.license_keys.sort();
    out.tables.sort_by(|a, b| a.0.cmp(&b.0));
    let cached = ExeScanCache {
        products: out.products.clone(),
        license_keys: out.license_keys.clone(),
        tables: out.tables.iter().map(|(f, cps)| (f.clone(), cps.iter().map(|c| c.name().to_owned()).collect())).collect(),
        warnings: out.warnings.clone(),
    };
    if let Ok(text) = toml::to_string(&cached) {
        let _ = cache::write_bytes_for(EXE_CACHE_NS, &key, EXE_CACHE_MAGIC, text.as_bytes(), root);
    }
    Ok(out)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// 造一个只有一段的 PE，里面有引擎的标志和产品名。
    pub fn image(product: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; 0x400];
        b[..2].copy_from_slice(b"MZ");
        b[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        b[0x40..0x44].copy_from_slice(b"PE\0\0");
        b[0x46] = 1;
        b[0x54] = 0xE0;
        let mut put = |at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
        put(0x40 + 24 + 28, &0x40_0000u32.to_le_bytes());
        let s = 0x40 + 24 + 0xE0;
        put(s + 12, &0x1000u32.to_le_bytes());
        put(s + 16, &0x200u32.to_le_bytes());
        put(s + 20, &0x200u32.to_le_bytes());
        put(0x200, ENGINE);
        put(0x220, NEIGHBOUR);
        put(0x240, product);
        put(0x300, &0x40_1040u32.to_le_bytes());
        put(0x304, &0x40_1020u32.to_le_bytes());
        b
    }

    /// 只有引擎的标志和 `cp` 的双字节字符表（读不出产品名）。
    pub fn with_table(cp: Codepage) -> Vec<u8> {
        let mut b = b"MZ".to_vec();
        b.extend(ENGINE);
        b.extend(lead_table(cp).unwrap());
        b
    }

    #[test]
    fn product_names_are_read_from_the_image() {
        let plain = image(b"some product\0");
        assert_eq!(product(&plain).unwrap(), b"some product");
        // 非 4 字节对齐的指针槽同样能读出产品名。
        let mut unaligned = image(b"unaligned\0");
        unaligned[0x300..0x308].fill(0);
        unaligned[0x301..0x305].copy_from_slice(&0x40_1040u32.to_le_bytes());
        unaligned[0x305..0x309].copy_from_slice(&0x40_1020u32.to_le_bytes());
        assert_eq!(product(&unaligned).unwrap(), b"unaligned");
        // 壳：外面是另一个 PE，本体附在各段之后。
        let mut shell = image(b"x\0");
        shell[0x220..0x230].fill(0);
        shell.extend(&plain);
        assert_eq!(product(&shell).unwrap(), b"some product");
        // 压缩过的、不是引擎的。
        assert!(product(&plain[..0x210]).is_none() && product(b"MZ").is_none());
        let t = crate::samples::TempDir::new("exe");
        std::fs::write(t.0.join("a.exe"), &plain).unwrap();
        std::fs::write(t.0.join("b.exe"), b"MZ").unwrap();
        assert_eq!(products(&t.0).unwrap(), [("a.exe".to_owned(), b"some product".to_vec())]);
        assert!(products(&t.0.join("none")).is_err());
    }

    #[test]
    fn lead_tables_are_found() {
        let range = |t: &[u8; 256]| (t.iter().position(|x| *x == 1), t.iter().rposition(|x| *x == 1), t.iter().filter(|x| **x == 1).count());
        // 555 版 exe 里的表：0x81–0x9F、0xE0–0xFC。
        assert_eq!(range(&lead_table(Codepage::Cp932).unwrap()), (Some(0x81), Some(0xFC), 31 + 29));
        assert_eq!(range(&lead_table(Codepage::Gbk).unwrap()), (Some(0x81), Some(0xFE), 126));
        assert!(lead_table(Codepage::Utf8).is_none());
        let all = [Codepage::Cp932, Codepage::Gbk, Codepage::Gb18030];
        let mut b = image(b"x\0");
        b.extend(lead_table(Codepage::Gbk).unwrap());
        assert_eq!(tables_in(&b, &all), [Codepage::Gbk, Codepage::Gb18030]);
        let t = crate::samples::TempDir::new("exe-tables");
        std::fs::write(t.0.join("a.exe"), &b).unwrap();
        std::fs::write(t.0.join("b.exe"), image(b"y\0")).unwrap();
        let e = scan(&t.0, &all).unwrap();
        assert_eq!(e.tables, [("a.exe".to_owned(), vec![Codepage::Gbk, Codepage::Gb18030]), ("b.exe".to_owned(), Vec::new())]);
    }

    #[test]
    fn ys_bin_148_license_key_derivation() {
        let want: u32 = 0x9C28_430C;
        let mut buf = Vec::new();
        for salt in [0x1122_3344u32, 0xDEAD_BEEF, 0x0102_0304] {
            let mut rec = [0u8; 28];
            let hi = want.wrapping_sub(salt);
            rec[20..24].copy_from_slice(&salt.to_be_bytes());
            rec[24..28].copy_from_slice(&hi.to_be_bytes());
            buf.extend_from_slice(&rec);
        }
        assert_eq!(parse_license_records(&buf), Some(want.to_be_bytes()));
        // 只要任意一条不一致或长度不是 28 倍数，严格拒绝。
        let mut bad = buf.clone();
        bad[28 + 24] ^= 1;
        assert_eq!(parse_license_records(&bad), None);
        assert_eq!(parse_license_records(&buf[..27]), None);
    }
}

#[cfg(test)]
mod hard_tests {}
