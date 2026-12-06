//! 只读的 ZIP（APPNOTE）：中央目录、存储和 Deflate。
//!
//! 结尾记录按“注释长度正好到文件尾”认；ZIP64、分卷、加密、名字编码没写明又不是 ASCII 的都报错；
//! 读出来的内容核对长度和 CRC-32。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read as _;

use anyhow::{Context, Result, bail, ensure};

/// 一个文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    stored: u64,
    method: u16,
    crc: u32,
    /// 本地文件头的位置。
    at: usize,
}

/// 打开的 ZIP（内容由调用方保管）。
#[derive(Debug, Clone, Default)]
pub struct Zip {
    pub entries: Vec<Entry>,
    index: HashMap<String, usize>,
}

fn u16_at(b: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_le_bytes(*b.get(at..)?.first_chunk()?)))
}

fn u32_at(b: &[u8], at: usize) -> Option<usize> {
    usize::try_from(u32::from_le_bytes(*b.get(at..)?.first_chunk()?)).ok()
}

pub fn is_zip(head: &[u8]) -> bool {
    head.starts_with(b"PK\x03\x04")
}

/// 通用标志里认得的位：1、2（压缩选项）、3（长度写在数据后面，中央目录里有）、11（名字是 UTF-8）。
const KNOWN_FLAGS: usize = 0b0000_1000_0000_1110;

/// 核对 ZIP 条目路径：拒绝空名、NUL、前导 `/`、`..` 段或盘符前缀。
fn check_name(name: &str) -> Result<()> {
    ensure!(!name.contains('\0'), "ZIP: entry name {name:?} contains NUL");
    ensure!(!name.starts_with('/'), "ZIP: entry name {name:?} must not start with '/'");
    let trimmed = name.strip_suffix('/').unwrap_or(name);
    ensure!(!trimmed.is_empty(), "ZIP: empty entry name");
    let bytes = trimmed.as_bytes();
    ensure!(!(bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'), "ZIP: entry name {name:?} has a drive prefix");
    for seg in trimmed.split('/') {
        ensure!(seg != ".." && !seg.is_empty(), "ZIP: entry name {name:?} has an invalid path segment");
    }
    Ok(())
}

impl Zip {
    pub fn parse(b: &[u8]) -> Result<Self> {
        Self::parse_tail(b, b.len())
    }

    /// 仅从末尾字节段（须包含中央目录与结尾记录）解析 ZIP 目录；`total_len` 为原 ZIP 总字节数。
    pub fn parse_tail(tail: &[u8], total_len: usize) -> Result<Self> {
        ensure!(tail.len() <= total_len, "ZIP: tail exceeds archive length");
        let base = total_len - tail.len();
        // 结尾记录：签名 + 18 字节 + 注释，注释正好到文件尾。
        let from = tail.len().saturating_sub(22 + 0xFFFF);
        let end = (from..tail.len().saturating_sub(21))
            .rev()
            .find(|&at| tail.get(at..at + 4) == Some(b"PK\x05\x06") && u16_at(tail, at + 20).is_some_and(|n| at + 22 + n == tail.len()))
            .context("ZIP: no end record")?;
        let get16 = |k: usize| u16_at(tail, end + k).context("ZIP: truncated");
        let get32 = |k: usize| u32_at(tail, end + k).context("ZIP: truncated");
        let (disk, cd_disk, here, count) = (get16(4)?, get16(6)?, get16(8)?, get16(10)?);
        let (cd_size, cd_abs) = (get32(12)?, get32(16)?);
        let end_abs = base + end;
        ensure!(count != 0xFFFF && cd_abs != 0xFFFF_FFFF && cd_size != 0xFFFF_FFFF, "ZIP: ZIP64 is not supported");
        ensure!(disk == 0 && cd_disk == 0 && here == count, "ZIP: multi-volume archives are not supported");
        ensure!(cd_abs.checked_add(cd_size).is_some_and(|stop| stop <= end_abs), "ZIP: the central directory runs past the end record");
        ensure!(cd_abs >= base, "ZIP: central directory starts before tail");
        let mut at = cd_abs - base;
        let mut entries: Vec<Entry> = Vec::with_capacity(count);
        let mut index: HashMap<String, usize> = HashMap::with_capacity(count);
        for i in 0..count {
            let h = tail.get(at..).unwrap_or_default();
            ensure!(h.starts_with(b"PK\x01\x02"), "ZIP: directory entry {i} at byte {} is not one", base + at);
            let get16 = |k: usize| u16_at(h, k).context("ZIP: truncated");
            let get32 = |k: usize| u32_at(h, k).context("ZIP: truncated");
            let (flags, name, extra, comment) = (get16(8)?, get16(28)?, get16(30)?, get16(32)?);
            let raw = h.get(46..46 + name).context("ZIP: truncated")?;
            ensure!(flags & !KNOWN_FLAGS == 0, "ZIP: {} has flags 0x{flags:04X} (encrypted or not understood)", String::from_utf8_lossy(raw));
            ensure!(get16(34)? == 0, "ZIP: {} is on another disk", String::from_utf8_lossy(raw));
            // 名字：标着 UTF-8 的按 UTF-8；没标的规范上是 CP437，这里只接受 ASCII（两者一样的部分）。
            let name_text = if flags & (1 << 11) != 0 {
                std::str::from_utf8(raw).ok().with_context(|| format!("ZIP: {} is marked UTF-8 but is not", String::from_utf8_lossy(raw)))?.to_owned()
            } else {
                ensure!(raw.is_ascii(), "ZIP: the name {} is not ASCII and its encoding is not given", String::from_utf8_lossy(raw));
                std::str::from_utf8(raw).ok().context("ZIP: invalid ASCII entry name")?.to_owned()
            };
            let (stored, size, local_at) = (get32(20)?, get32(24)?, get32(42)?);
            ensure!(stored != 0xFFFF_FFFF && size != 0xFFFF_FFFF && local_at != 0xFFFF_FFFF, "ZIP: {name_text}: ZIP64 is not supported");
            let norm = if name_text.contains('\\') { name_text.replace('\\', "/") } else { name_text };
            check_name(&norm)?;
            let e = Entry { name: norm, size: size as u64, stored: stored as u64, method: get16(10)? as u16, crc: get32(16)? as u32, at: local_at };
            if !e.name.ends_with('/') {
                // 找文件不分大小写：只差大小写的两个名字无法区分。
                let key = e.name.to_lowercase();
                ensure!(!index.contains_key(&key), "ZIP: {} is in the archive twice", e.name);
                index.insert(key, entries.len());
                entries.push(e);
            }
            at += 46 + name + extra + comment;
        }
        Ok(Self { entries, index })
    }

    /// 按名字找（不分大小写、统一 `/`），O(1) 哈希查找。
    pub fn find(&self, name: &str) -> Option<&Entry> {
        let idx = if name.bytes().all(|b| b.is_ascii() && b != b'\\' && !b.is_ascii_uppercase()) {
            self.index.get(name).copied()
        } else {
            let key = name.replace('\\', "/").to_lowercase();
            self.index.get(&key).copied()
        };
        idx.and_then(|i| self.entries.get(i))
    }

    /// 是否包含指定名字的条目（不分大小写、统一 `/`）。
    pub fn has(&self, name: &str) -> bool {
        self.find(name).is_some()
    }

    pub fn read(&self, b: &[u8], e: &Entry) -> Result<Vec<u8>> {
        let h = b.get(e.at..).unwrap_or_default();
        ensure!(h.starts_with(b"PK\x03\x04"), "ZIP: bad header of {}", e.name);
        let skip = 30 + u16_at(h, 26).context("ZIP: truncated")? + u16_at(h, 28).context("ZIP: truncated")?;
        let data = h.get(skip..).and_then(|d| d.get(..usize::try_from(e.stored).ok()?)).context("ZIP: truncated")?;
        let out = match e.method {
            0 => {
                ensure!(e.stored == e.size, "ZIP: {} is stored but its sizes differ ({} / {})", e.name, e.stored, e.size);
                data.to_vec()
            }
            8 => {
                // 按未压缩大小预分配（额外留 64 字节避免 read_to_end 探 EOF 时二次扩容），同时按 Deflate 理论最大压缩比封顶防畸形头 OOM。
                let cap = usize::try_from(e.size).unwrap_or(0).min(data.len().saturating_mul(1032).max(4096)).min(128 * 1024 * 1024);
                let mut out = Vec::new();
                if cap > 0 {
                    let _ = out.try_reserve_exact(cap.saturating_add(64));
                }
                flate2::read::DeflateDecoder::new(data).take(e.size + 1).read_to_end(&mut out)?;
                ensure!(out.len() as u64 == e.size, "ZIP: wrong size of {}", e.name);
                out
            }
            m => bail!("ZIP: method {m} of {}", e.name),
        };
        let mut crc = flate2::Crc::new();
        crc.update(&out);
        ensure!(crc.sum() == e.crc, "ZIP: CRC of {} is 0x{:08X}, the directory says 0x{:08X}", e.name, crc.sum(), e.crc);
        Ok(out)
    }
}

/// 一项在文件里的样子：本地头 + 数据 + 数据描述符（标志位 3），各段的位置。
struct Piece {
    /// 中央目录记录（原样）。
    record: Vec<u8>,
    name: String,
    /// 本地头起点、数据起点、数据描述符起点、结束。
    head: usize,
    data: usize,
    desc: usize,
    end: usize,
}

fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// 换掉几个文件的内容，别的逐字节照旧（本地头、数据、数据描述符、中央目录、结尾记录、各项的次序都不动）。
/// 换掉的按原来的方式（存储 / Deflate）重新写，CRC、长度、各项的位置跟着改。
/// 要求本地各项从头起依次紧挨着、按中央目录的次序，中央目录紧接在后、结尾记录在最后；不是这样的报错。
/// `changes` 的名字要在包里（不分大小写），不在的报错。
pub fn rebuild(b: &[u8], changes: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u8>> {
    rebuild_with_ops(b, changes, &BTreeMap::new(), &BTreeSet::new())
}

/// 在保留未改动条目逐字节不变的前提下，对 ZIP 执行替换（`replace`）、新增（`add`）与删除（`remove`）。
///
/// * `replace`：条目须存在于原包中（不分大小写）且不能同时出现在 `remove` 中；按原压缩方式写回；
/// * `remove`：条目须存在于原包中（不分大小写），输出时跳过其本地记录与中央目录记录；
/// * `add`：条目路径须合法且不与保留条目重名（不分大小写），按最优 Store/Deflate 编码追加在末尾。
pub fn rebuild_with_ops(b: &[u8], replace: &BTreeMap<String, Vec<u8>>, add: &BTreeMap<String, Vec<u8>>, remove: &BTreeSet<String>) -> Result<Vec<u8>> {
    use std::io::Write as _;
    let parsed = Zip::parse(b)?;
    let from = b.len().saturating_sub(22 + 0xFFFF);
    let end = (from..b.len().saturating_sub(21))
        .rev()
        .find(|&at| b.get(at..at + 4) == Some(b"PK\x05\x06") && u16_at(b, at + 20).is_some_and(|n| at + 22 + n == b.len()))
        .context("ZIP: no end record")?;
    let count = u16_at(b, end + 10).context("ZIP: truncated")?;
    let (cd_size, cd) = (u32_at(b, end + 12).context("ZIP: truncated")?, u32_at(b, end + 16).context("ZIP: truncated")?);
    ensure!(cd + cd_size == end, "ZIP: the central directory does not end at the end record");
    let mut pieces = Vec::with_capacity(count);
    let (mut at, mut next) = (cd, 0);
    for i in 0..count {
        let h = b.get(at..).unwrap_or_default();
        ensure!(h.starts_with(b"PK\x01\x02"), "ZIP: directory entry {i} is not one");
        let g16 = |k: usize| u16_at(h, k).context("ZIP: truncated");
        let g32 = |k: usize| u32_at(h, k).context("ZIP: truncated");
        let len = 46 + g16(28)? + g16(30)? + g16(32)?;
        let record = h.get(..len).context("ZIP: truncated")?.to_vec();
        let name = String::from_utf8_lossy(&h[46..46 + g16(28)?]).replace('\\', "/");
        let (flags, crc, stored, size, head) = (g16(8)?, g32(16)?, g32(20)?, g32(24)?, g32(42)?);
        ensure!(head == next, "ZIP: {name} is not right after the previous entry");
        let l = b.get(head..).unwrap_or_default();
        ensure!(l.starts_with(b"PK\x03\x04"), "ZIP: bad local header of {name}");
        let data = head + 30 + u16_at(l, 26).context("ZIP: truncated")? + u16_at(l, 28).context("ZIP: truncated")?;
        let desc = data + stored;
        let mut stop = desc;
        if flags & 8 != 0 {
            // 数据描述符：有签名的 16 字节，没有的 12 字节；CRC 与压缩/未压缩长度都要与目录一致。
            let at32 = |k: usize| u32_at(b, k);
            stop = if b.get(desc..desc + 4) == Some(b"PK\x07\x08")
                && at32(desc + 4) == Some(crc)
                && at32(desc + 8) == Some(stored)
                && at32(desc + 12) == Some(size)
            {
                desc + 16
            } else if at32(desc) == Some(crc) && at32(desc + 4) == Some(stored) && at32(desc + 8) == Some(size) {
                desc + 12
            } else {
                bail!("ZIP: the data descriptor of {name} does not match the directory")
            };
        }
        ensure!(stop <= cd, "ZIP: {name} runs into the central directory");
        next = stop;
        pieces.push(Piece { record, name, head, data, desc, end: stop });
        at += len;
    }
    ensure!(next == cd, "ZIP: there are bytes between the last entry and the central directory");

    let norm_replace: Vec<(String, &Vec<u8>)> = replace.iter().map(|(k, v)| (k.replace('\\', "/"), v)).collect();
    let norm_remove: Vec<String> = remove.iter().map(|k| k.replace('\\', "/")).collect();
    let norm_add: Vec<(String, &Vec<u8>)> = add.iter().map(|(k, v)| (k.replace('\\', "/"), v)).collect();

    for (i, name) in norm_remove.iter().enumerate() {
        ensure!(pieces.iter().any(|p| !p.name.ends_with('/') && p.name.eq_ignore_ascii_case(name)), "ZIP: {name} is not in the package");
        ensure!(!norm_remove[..i].iter().any(|prev| prev.eq_ignore_ascii_case(name)), "ZIP: duplicate remove for {name}");
    }
    for (i, (name, _)) in norm_replace.iter().enumerate() {
        ensure!(pieces.iter().any(|p| !p.name.ends_with('/') && p.name.eq_ignore_ascii_case(name)), "ZIP: {name} is not in the package");
        ensure!(!norm_replace[..i].iter().any(|(prev, _)| prev.eq_ignore_ascii_case(name)), "ZIP: duplicate change for {name}");
        ensure!(!norm_remove.iter().any(|r| r.eq_ignore_ascii_case(name)), "ZIP: {name} cannot be both replaced and removed");
    }
    for (i, (name, _)) in norm_add.iter().enumerate() {
        ensure!(!name.ends_with('/'), "ZIP: cannot add directory entry {name:?}");
        check_name(name)?;
        ensure!(!norm_add[..i].iter().any(|(prev, _)| prev.eq_ignore_ascii_case(name)), "ZIP: duplicate add for {name}");
        let kept_conflict = pieces
            .iter()
            .filter(|p| !p.name.ends_with('/') && !norm_remove.iter().any(|r| r.eq_ignore_ascii_case(&p.name)))
            .any(|p| p.name.eq_ignore_ascii_case(name));
        ensure!(!kept_conflict, "ZIP: {name} already exists in the package");
    }

    let mut out = Vec::with_capacity(b.len());
    let mut dir = Vec::with_capacity(cd_size);
    let mut final_count: usize = 0;

    for p in &pieces {
        if !p.name.ends_with('/') && norm_remove.iter().any(|r| r.eq_ignore_ascii_case(&p.name)) {
            continue;
        }
        let at = u32::try_from(out.len()).context("ZIP: larger than 4 GB")?;
        let mut record = p.record.clone();
        put32(&mut record, 42, at);
        let change = if p.name.ends_with('/') {
            None
        } else {
            match norm_replace.iter().find(|(n, _)| n.eq_ignore_ascii_case(&p.name)) {
                Some((_, new)) => {
                    let e = parsed.find(&p.name).with_context(|| format!("ZIP: {}", p.name))?;
                    if parsed.read(b, e)? == **new { None } else { Some(*new) }
                }
                None => None,
            }
        };
        match change {
            None => out.extend(&b[p.head..p.end]),
            Some(new) => {
                let flags = u16_at(&record, 8).context("ZIP: truncated")?;
                let method = u16_at(&record, 10).context("ZIP: truncated")?;
                let body = match method {
                    0 => new.clone(),
                    8 => {
                        let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
                        e.write_all(new)?;
                        e.finish()?
                    }
                    m => bail!("ZIP: method {m} of {}", p.name),
                };
                let mut crc = flate2::Crc::new();
                crc.update(new);
                let (crc, stored, size) = (crc.sum(), u32::try_from(body.len())?, u32::try_from(new.len())?);
                let mut head = b[p.head..p.data].to_vec();
                let local_zero = head[14..26].iter().all(|x| *x == 0);
                // 带数据描述符（标志位 3）且本地头全 0 的（含 0 字节文件）保持 0，避免误写本地头。
                if flags & 8 != 0 && local_zero {
                    // 照旧保持 0。
                } else {
                    ensure!(
                        u32_at(&head, 14) == u32_at(&p.record, 16) && u32_at(&head, 18) == u32_at(&p.record, 20) && u32_at(&head, 22) == u32_at(&p.record, 24),
                        "ZIP: the local header of {} does not match the directory",
                        p.name
                    );
                    put32(&mut head, 14, crc);
                    put32(&mut head, 18, stored);
                    put32(&mut head, 22, size);
                }
                out.extend(head);
                out.extend(&body);
                let mut desc = b[p.desc..p.end].to_vec();
                if !desc.is_empty() {
                    let k = if desc.starts_with(b"PK\x07\x08") && desc.len() == 16 { 4 } else { 0 };
                    put32(&mut desc, k, crc);
                    put32(&mut desc, k + 4, stored);
                    put32(&mut desc, k + 8, size);
                }
                out.extend(desc);
                put32(&mut record, 16, crc);
                put32(&mut record, 20, stored);
                put32(&mut record, 24, size);
            }
        }
        dir.extend(record);
        final_count += 1;
    }

    for (name, new) in &norm_add {
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len()).context("ZIP: entry name is too long")?;
        let flags: u16 = if name.is_ascii() { 0 } else { 1 << 11 };
        let (method, body): (u16, Vec<u8>) = if new.is_empty() {
            (0, Vec::new())
        } else {
            let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
            e.write_all(new)?;
            let deflated = e.finish()?;
            if deflated.len() < new.len() { (8, deflated) } else { (0, (*new).clone()) }
        };
        let mut crc = flate2::Crc::new();
        crc.update(new);
        let crc = crc.sum();
        let stored = u32::try_from(body.len()).context("ZIP: entry larger than 4 GB")?;
        let size = u32::try_from(new.len()).context("ZIP: entry larger than 4 GB")?;
        let local_at = u32::try_from(out.len()).context("ZIP: larger than 4 GB")?;

        let mut common = Vec::with_capacity(26);
        for v in [20u16, flags, method, 0, 0] {
            common.extend_from_slice(&v.to_le_bytes());
        }
        for v in [crc, stored, size] {
            common.extend_from_slice(&v.to_le_bytes());
        }
        common.extend_from_slice(&name_len.to_le_bytes());
        common.extend_from_slice(&0u16.to_le_bytes());

        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&common);
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&body);

        dir.extend_from_slice(b"PK\x01\x02\x14\x00");
        dir.extend_from_slice(&common);
        dir.extend_from_slice(&[0u8; 10]); // 注释长(2)、磁盘号(2)、内部属性(2)、外部属性(4)
        dir.extend_from_slice(&local_at.to_le_bytes());
        dir.extend_from_slice(name_bytes);
        final_count += 1;
    }

    let cd_at = u32::try_from(out.len()).context("ZIP: larger than 4 GB")?;
    let cd_size_new = u32::try_from(dir.len()).context("ZIP: larger than 4 GB")?;
    let final_count_u16 = u16::try_from(final_count).context("ZIP: too many entries")?;
    ensure!(final_count_u16 != 0xFFFF && cd_at != 0xFFFF_FFFF && cd_size_new != 0xFFFF_FFFF, "ZIP: ZIP64 is not supported");
    out.extend(&dir);
    let mut tail = b[end..].to_vec();
    put16(&mut tail, 8, final_count_u16);
    put16(&mut tail, 10, final_count_u16);
    put32(&mut tail, 12, cd_size_new);
    put32(&mut tail, 16, cd_at);
    out.extend(tail);
    Ok(out)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::Write as _;

    /// 造一个 ZIP：（名字、内容、压不压）。
    pub fn build(files: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let (mut out, mut dir) = (Vec::new(), Vec::new());
        for (name, data, pack) in files {
            let body = if *pack {
                let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(data).unwrap();
                e.finish().unwrap()
            } else {
                data.to_vec()
            };
            let at = out.len() as u32;
            let mut common = Vec::new();
            for v in [20u16, 0, if *pack { 8 } else { 0 }, 0, 0] {
                common.extend(v.to_le_bytes());
            }
            let mut crc = flate2::Crc::new();
            crc.update(data);
            for v in [crc.sum(), body.len() as u32, data.len() as u32] {
                common.extend(v.to_le_bytes());
            }
            common.extend((name.len() as u16).to_le_bytes());
            common.extend(0u16.to_le_bytes());
            out.extend(b"PK\x03\x04");
            out.extend(&common);
            out.extend(name.as_bytes());
            out.extend(&body);
            dir.extend(b"PK\x01\x02\x14\0");
            dir.extend(&common);
            dir.extend([0u8; 10]);
            dir.extend(at.to_le_bytes());
            dir.extend(name.as_bytes());
        }
        let at = out.len() as u32;
        out.extend(&dir);
        out.extend(b"PK\x05\x06\0\0\0\0");
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((dir.len() as u32).to_le_bytes());
        out.extend(at.to_le_bytes());
        out.extend([0, 0]);
        out
    }

    #[test]
    fn stored_and_deflated() {
        let b = build(&[("a/b.txt", b"hello", false), ("c.bin", &[7; 1000], true)]);
        assert!(is_zip(&b));
        let z = Zip::parse(&b).unwrap();
        assert_eq!(z.entries.len(), 2);
        assert_eq!(z.read(&b, z.find("A\\B.TXT").unwrap()).unwrap(), b"hello");
        assert_eq!(z.read(&b, z.find("c.bin").unwrap()).unwrap(), [7; 1000]);
        assert!(z.has("a/b.txt") && z.has("A\\B.TXT") && !z.has("d"));
        assert!(z.find("d").is_none());
        // 仅用末尾（含中央目录 + 结尾记录）即可解析出相同的条目表与哈希索引。
        let cd_pos = b.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        let z_tail = Zip::parse_tail(&b[cd_pos..], b.len()).unwrap();
        assert_eq!(z_tail.entries, z.entries);
        assert!(z_tail.has("A\\B.TXT") && z_tail.has("c.bin"));
        assert!(Zip::parse_tail(&b[cd_pos + 1..], b.len()).is_err());
        // 不改：逐字节一样；改一个：别的照旧，读得出新内容。
        let none = std::collections::BTreeMap::new();
        assert_eq!(rebuild(&b, &none).unwrap(), b);
        let one = std::collections::BTreeMap::from([("A/B.txt".to_owned(), b"changed!".to_vec())]);
        let x = rebuild(&b, &one).unwrap();
        let zx = Zip::parse(&x).unwrap();
        assert_eq!(zx.read(&x, zx.find("a/b.txt").unwrap()).unwrap(), b"changed!");
        assert_eq!(zx.read(&x, zx.find("c.bin").unwrap()).unwrap(), [7; 1000]);
        let both = std::collections::BTreeMap::from([("c.bin".to_owned(), vec![9; 500])]);
        let y = rebuild(&x, &both).unwrap();
        let zy = Zip::parse(&y).unwrap();
        assert_eq!(zy.read(&y, zy.find("c.bin").unwrap()).unwrap(), [9; 500]);
        assert!(rebuild(&b, &std::collections::BTreeMap::from([("nope".to_owned(), Vec::new())])).is_err());
        for n in 0..b.len() {
            if let Ok(z) = Zip::parse(&b[..n]) {
                z.entries.iter().for_each(|e| drop(z.read(&b[..n], e)));
            }
        }
    }
}

#[cfg(test)]
mod errors {
    use super::tests::build;
    use super::*;

    #[test]
    fn damaged_archives() {
        let b = build(&[("a.txt", b"hello", false)]);
        // 内容被改：CRC 对不上。
        let mut x = b.clone();
        let at = x.windows(5).position(|w| w == b"hello").unwrap();
        x[at] = b'j';
        let z = Zip::parse(&x).unwrap();
        assert!(format!("{:#}", z.read(&x, &z.entries[0]).unwrap_err()).contains("CRC"));
        // 加密位。
        let mut x = b.clone();
        let cd = x.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        x[cd + 8] = 1;
        assert!(Zip::parse(&x).is_err());
        // 结尾记录后面多出东西（注释长度对不上）。
        let mut x = b.clone();
        x.push(0);
        assert!(Zip::parse(&x).is_err());
        // 没标 UTF-8 的非 ASCII 名字；只差大小写的两个名字。
        assert!(Zip::parse(&build(&[("é.txt", b"x", false)])).is_err());
        assert!(Zip::parse(&build(&[("A.txt", b"x", false), ("a.TXT", b"y", false)])).is_err());
        // ZIP64 的标记值。
        let mut x = b.clone();
        let end = x.len() - 22;
        x[end + 10..end + 12].copy_from_slice(&[0xFF, 0xFF]);
        assert!(Zip::parse(&x).is_err());
        // 路径遍历与非法条目名：空名、NUL、前导 /、.. 段、盘符前缀全部拒绝。
        for bad_name in ["", "/", "/etc/passwd", "../a.txt", "a/../b.txt", "C:a.txt", "C:/a.txt", "a\0b.txt"] {
            assert!(Zip::parse(&build(&[(bad_name, b"x", false)])).is_err(), "{bad_name:?}");
        }
    }

    #[test]
    fn rebuild_handles_zero_byte_data_descriptor_and_dirs_and_backslashes() {
        // 造一个含目录项和 0 字节带数据描述符（flags bit 3）条目的 ZIP。
        let mut out = Vec::new();
        let mut dir = Vec::new();
        // 1) 目录项 "sub/"
        {
            let name = b"sub/";
            let at = out.len() as u32;
            let mut common = Vec::new();
            for v in [20u16, 0, 0, 0, 0] {
                common.extend(v.to_le_bytes());
            }
            for v in [0u32, 0, 0] {
                common.extend(v.to_le_bytes());
            }
            common.extend((name.len() as u16).to_le_bytes());
            common.extend(0u16.to_le_bytes());
            out.extend(b"PK\x03\x04");
            out.extend(&common);
            out.extend(name);
            dir.extend(b"PK\x01\x02\x14\0");
            dir.extend(&common);
            dir.extend([0u8; 10]);
            dir.extend(at.to_le_bytes());
            dir.extend(name);
        }
        // 2) 0 字节存储文件 "sub/empty.txt"，flags = 8（带数据描述符，本地头三项为 0）。
        let local_at = out.len();
        {
            let name = b"sub/empty.txt";
            let mut common = Vec::new();
            for v in [20u16, 8, 0, 0, 0] {
                common.extend(v.to_le_bytes());
            }
            for v in [0u32, 0, 0] {
                common.extend(v.to_le_bytes());
            }
            common.extend((name.len() as u16).to_le_bytes());
            common.extend(0u16.to_le_bytes());
            out.extend(b"PK\x03\x04");
            out.extend(&common);
            out.extend(name);
            // 16 字节带签名的数据描述符（全 0）
            out.extend(b"PK\x07\x08");
            out.extend([0u8; 12]);
            dir.extend(b"PK\x01\x02\x14\0");
            dir.extend(&common);
            dir.extend([0u8; 10]);
            dir.extend((local_at as u32).to_le_bytes());
            dir.extend(name);
        }
        let cd_at = out.len() as u32;
        out.extend(&dir);
        out.extend(b"PK\x05\x06\0\0\0\0");
        out.extend(2u16.to_le_bytes());
        out.extend(2u16.to_le_bytes());
        out.extend((dir.len() as u32).to_le_bytes());
        out.extend(cd_at.to_le_bytes());
        out.extend([0, 0]);

        // 用反斜杠键替换 0 字节文件：本地头 [14..26] 必须仍保持 0（不误覆写），数据描述符与目录同步更新。
        let changes = std::collections::BTreeMap::from([("sub\\empty.txt".to_owned(), b"now-non-empty".to_vec())]);
        let rebuilt = rebuild(&out, &changes).unwrap();
        assert_eq!(&rebuilt[local_at + 14..local_at + 26], &[0u8; 12]);
        let z = Zip::parse(&rebuilt).unwrap();
        assert_eq!(z.read(&rebuilt, z.find("sub/empty.txt").unwrap()).unwrap(), b"now-non-empty");
        // 目录项不能作为修改目标。
        let bad_dir = std::collections::BTreeMap::from([("sub/".to_owned(), b"x".to_vec())]);
        assert!(rebuild(&out, &bad_dir).is_err());
    }

    #[test]
    fn rebuild_with_ops_add_delete_replace_roundtrip() {
        let orig = build(&[("keep.bin", &[3; 128], true), ("edit.txt", b"old", false), ("drop.txt", b"bye", false)]);
        let z0 = Zip::parse(&orig).unwrap();
        let keep_orig_raw = &orig[z0.find("keep.bin").unwrap().at..z0.find("edit.txt").unwrap().at];

        let replace = BTreeMap::from([("EDIT.TXT".to_owned(), b"new-content".to_vec())]);
        let add = BTreeMap::from([
            ("added/sub.txt".to_owned(), b"hello added world hello added world".to_vec()),
            ("日本語/表情.txt".to_owned(), b"utf8-name".to_vec()),
            ("empty.bin".to_owned(), Vec::new()),
        ]);
        let remove = BTreeSet::from(["drop.txt".to_owned()]);

        let next = rebuild_with_ops(&orig, &replace, &add, &remove).unwrap();
        let z1 = Zip::parse(&next).unwrap();
        let names: Vec<&str> = z1.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["keep.bin", "edit.txt", "added/sub.txt", "empty.bin", "日本語/表情.txt"]);
        assert_eq!(z1.read(&next, z1.find("keep.bin").unwrap()).unwrap(), vec![3; 128]);
        assert_eq!(z1.read(&next, z1.find("edit.txt").unwrap()).unwrap(), b"new-content");
        assert_eq!(z1.read(&next, z1.find("added/sub.txt").unwrap()).unwrap(), b"hello added world hello added world");
        assert_eq!(z1.read(&next, z1.find("日本語/表情.txt").unwrap()).unwrap(), b"utf8-name");
        assert_eq!(z1.read(&next, z1.find("empty.bin").unwrap()).unwrap(), b"");
        assert!(z1.find("drop.txt").is_none());
        // 未改动成员的原始字节必须逐字节保持不变。
        let keep_next_raw = &next[z1.find("keep.bin").unwrap().at..z1.find("edit.txt").unwrap().at];
        assert_eq!(keep_next_raw, keep_orig_raw);

        // 异常场景：替换与删除冲突、新增已存在成员、删除不存在成员、非法路径。
        assert!(rebuild_with_ops(&orig, &replace, &BTreeMap::new(), &BTreeSet::from(["edit.txt".into()])).is_err());
        assert!(rebuild_with_ops(&orig, &BTreeMap::new(), &BTreeMap::from([("KEEP.BIN".into(), b"x".to_vec())]), &BTreeSet::new()).is_err());
        assert!(rebuild_with_ops(&orig, &BTreeMap::new(), &BTreeMap::new(), &BTreeSet::from(["missing.txt".into()])).is_err());
        assert!(rebuild_with_ops(&orig, &BTreeMap::new(), &BTreeMap::from([("../bad.txt".into(), b"x".to_vec())]), &BTreeSet::new()).is_err());
    }
}
