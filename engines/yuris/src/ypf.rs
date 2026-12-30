//! YPF 封包。
//!
//! ```text
//! 头 32 字节：'YPF\0'  u32 版本  u32 项数  u32 索引末（含这 32 字节）  16 字节保留
//! 项：u32 名字哈希  u8 长度（!表[长度]）  名字（逐字节异或）  u8 类型  u8 压缩  u32 原长  u32 存长
//!     u32/u64 位置  u32 数据校验
//! 数据：存下来的字节，后面可以跟一个修复块：u32 块长  u32 块数  u16[块数] 各块校验  块长字节的异或奇偶
//! ```
//!
//! 依据：555 版 exe 0x464010（读索引）、0x440664（按名字找）、0x40BD04（读成员）、0x40C1BC（校验与修复块）、
//! 0x468A6C（长度换位表）；494 版 exe 0x45EC64、0x40D820、0x43F0C8、0x43F514、0x46327C；
//! 482 版 exe 0x45D000、0x40D82C、0x43E080、0x43E4CC、0x461528。
//!
//! 索引的布局（长度换位表、位置宽度、哈希种类、名字异或值）是引擎编译时定的，按版本号查（[`Layout::of`]）；没有核实过的版本报错。
//! 名字的哈希逐个核对，对不上就报错。读写无损：没改动的成员（连同修复块、成员之间的空隙）原样搬，全都没改时写出来逐字节相同。

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use memmap2::Mmap;
use rayon::prelude::*;
use vnab_core::cache::{self, Stamp};
use vnab_core::encoding::{self, Codepage};

use crate::io::{Reader, adler32, crc32, murmur2, u32_at};

const MAGIC: &[u8; 4] = b"YPF\0";
const HEADER: usize = 32;
const CACHE_NS: cache::Scope<'static> = cache::Scope::engine("yuris", cache::kind::INDEX);
const CACHE_MAGIC: &[u8; 6] = b"YRYPF1";
const CACHE_VER: u32 = 1;
/// 引擎拒绝更老的版本（0x4646C4：版本 < 234 报错 104120）。
pub const MIN_VERSION: u32 = 0xEA;
/// EUPHORIA HD's separate replacement CG archive, verified against the actual package.
pub(crate) const PATCH_VERSION: u32 = 0x122;
/// 修复块的块长（0x40C1BC 写死的循环步长）。
const REPAIR_BLOCK: usize = 1024;

/// 名字长度的换位表。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Swaps {
    /// 455、462、474、482、494 版 exe（474：0x45B6F4）。
    Middle,
    /// 554、555 版 exe（0x468A6C）。
    Late,
}

impl Swaps {
    /// 给人看的名字：用这张表的 exe 版本。
    pub fn label(self) -> &'static str {
        match self {
            Swaps::Middle => tr!("455–494 版", "versions 455–494"),
            Swaps::Late => tr!("554–555 版", "versions 554–555"),
        }
    }

    pub fn pairs(self) -> &'static [(u8, u8)] {
        match self {
            Swaps::Middle => &[(3, 72), (6, 53), (9, 11), (12, 16), (13, 19), (17, 25), (21, 27), (28, 30), (32, 35), (38, 41), (44, 47), (46, 50)],
            Swaps::Late => &[(3, 10), (6, 53), (9, 11), (12, 16), (13, 19), (17, 24), (21, 27), (28, 30), (32, 35), (38, 41), (44, 47), (46, 20)],
        }
    }

    /// 换位（自反）。
    fn swap(self, v: u8) -> u8 {
        self.pairs()
            .iter()
            .find_map(|&(a, b)| match v {
                _ if v == a => Some(b),
                _ if v == b => Some(a),
                _ => None,
            })
            .unwrap_or(v)
    }
}

/// 名字哈希与数据校验用的算法。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checks {
    /// 名字、数据都是 MurmurHash2（种子 0）。
    Murmur,
    /// 名字 CRC32，数据 Adler-32。
    Crc,
}

impl Checks {
    /// 给人看的名字。
    pub fn label(self) -> &'static str {
        match self {
            Checks::Murmur => "MurmurHash2",
            Checks::Crc => tr!("名字 CRC32，数据 Adler-32", "names CRC32, data Adler-32"),
        }
    }

    /// 控制台概览用的简短算法名。
    pub fn short_label(self) -> &'static str {
        match self {
            Checks::Murmur => "MurmurHash2",
            Checks::Crc => "CRC32 / Adler-32",
        }
    }

    fn name(self, b: &[u8]) -> u32 {
        match self {
            Checks::Murmur => murmur2(b),
            Checks::Crc => crc32(b),
        }
    }

    fn data(self, b: &[u8]) -> u32 {
        match self {
            Checks::Murmur => murmur2(b),
            Checks::Crc => adler32(b),
        }
    }
}

/// 索引的布局。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub swaps: Swaps,
    /// 位置字段是 u64（否则 u32）。
    pub wide: bool,
    pub checks: Checks,
    /// 名字每个字节异或的值（引擎写成取反再异或）。
    pub key: u8,
}

impl Layout {
    /// 各版本 exe 的读法：0x1C7（读索引的步长 18）、0x1CE、0x1E2（0x45D000）、0x1EE（0x45EC64）、0x1F4（0x464010）。
    /// 474（0x1DA，读索引 0x4576AC、读成员 0x459FB4）与 455/462 同布局。
    pub fn of(version: u32) -> Result<Self> {
        Ok(match version {
            PATCH_VERSION | 0x1C7 | 0x1CE | 0x1DA => Self { swaps: Swaps::Middle, wide: false, checks: Checks::Crc, key: 0xFF },
            0x1E2 | 0x1EE => Self { swaps: Swaps::Middle, wide: true, checks: Checks::Murmur, key: 0xFF },
            0x1F4 => Self { swaps: Swaps::Late, wide: true, checks: Checks::Murmur, key: 0xFF ^ 0x36 },
            _ => bail!(
                "{}",
                trf!(
                    "YPF 版本 0x{version:X} 的索引布局没有核实过，不支持（支持 0x122、0x1C7、0x1CE、0x1DA、0x1E2、0x1EE、0x1F4）",
                    "the index layout of YPF version 0x{version:X} has not been verified and is not supported (supported: 0x122, 0x1C7, 0x1CE, 0x1DA, 0x1E2, 0x1EE, 0x1F4)"
                )
            ),
        })
    }
}

/// 成员的压缩算法（引擎编译时选定，整个游戏一种）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Zlib,
    /// 裸 Snappy 块（YSSnp_Uncompress）。
    Snappy,
}

impl Codec {
    /// 给人看的名字。
    pub fn label(self) -> &'static str {
        match self {
            Codec::Zlib => "zlib",
            Codec::Snappy => "Snappy",
        }
    }
}

/// 一个成员。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// 名字的原字节（解开异或后；目录用 `\`）。
    pub name: Vec<u8>,
    /// 解码后的 CP932 路径（打开或加载缓存时计算一次）。
    path: String,
    pub hash: u32,
    /// 引擎按扩展名编的类型（[`kind_of`]）。
    pub kind: u8,
    pub packed: bool,
    pub size: u32,
    pub stored: u32,
    pub offset: u64,
    pub check: u32,
}

impl Entry {
    /// 名字（CP932；只作显示和匹配，原字节在 `name`）。
    pub fn path(&self) -> &str {
        &self.path
    }

    /// 成员压缩算法标签（`zlib` / `Snappy` / `未知` / `无`）。
    pub fn compression_label(&self, codec: Option<Codec>, version: u32) -> &'static str {
        if !self.packed || self.size == 0 {
            return tr!("无", "None");
        }
        match codec {
            Some(c) => c.label(),
            None if version < 0x1F4 => "zlib",
            None => tr!("未知", "Unknown"),
        }
    }
}

/// 索引。
#[derive(Debug, Clone)]
pub struct Index {
    pub version: u32,
    pub reserved: [u8; 16],
    pub layout: Layout,
    pub entries: Vec<Entry>,
    /// 规范化成员名 → 首个匹配的成员序号（O(1) 查找）。
    by_name: HashMap<String, usize>,
}

impl PartialEq for Index {
    fn eq(&self, other: &Self) -> bool {
        self.version == other.version && self.reserved == other.reserved && self.layout == other.layout && self.entries == other.entries
    }
}

impl Eq for Index {}

/// 开头是不是 YPF 的签名（引擎只看这 4 个字节：0x4646C4）。
pub fn is_ypf(head: &[u8]) -> bool {
    head.get(..4) == Some(MAGIC)
}

impl Index {
    /// 解析 `head`（至少到索引末）；`len` 是整个文件的长度。
    pub fn parse(head: &[u8], len: u64) -> Result<Self> {
        ensure!(is_ypf(head), "{}", tr!("不是 YPF 封包", "not a YPF archive"));
        let mut r = Reader::new(head);
        r.take(4)?;
        let (version, count, end) = (r.u32()?, r.size()?, r.size()?);
        ensure!(version >= MIN_VERSION, "{}", trf!("YPF 版本 0x{version:X} 太老，引擎也不认", "YPF version 0x{version:X} is too old for the engine"));
        let layout = Layout::of(version)?;
        let mut reserved = [0u8; 16];
        reserved.copy_from_slice(r.take(16)?);
        ensure!(end >= HEADER, "{}", tr!("索引末的位置不对", "bad index end"));
        let index = r.take(end - HEADER)?;
        let mut r = Reader::new(index);
        let mut entries = Vec::with_capacity(count.min(index.len() / 23));
        let mut by_name = HashMap::with_capacity(count.min(index.len() / 23));
        for n in 0..count {
            let hash = r.u32()?;
            let size = layout.swaps.swap(!r.u8()?);
            let name: Vec<u8> = r.take(usize::from(size))?.iter().map(|b| b ^ layout.key).collect();
            let (kind, packed, size, stored) = (r.u8()?, r.u8()?, r.u32()?, r.u32()?);
            let offset = if layout.wide { r.u64()? } else { u64::from(r.u32()?) };
            let path = encoding::decode(&name, Codepage::Cp932);
            let e = Entry { name, path, hash, kind, packed: packed == 1, size, stored, offset, check: r.u32()? };
            ensure!(
                layout.checks.name(&e.name) == e.hash,
                "{}",
                trf!("第 {n} 个成员的名字和哈希不匹配（版本 0x{version:X}）", "the name of member {n} does not match its hash (version 0x{version:X})")
            );
            ensure!(packed <= 1 && (e.packed || size == stored), "{}", trf!("成员 {} 的压缩标志不对", "bad compression flag of member {}", e.path()));
            ensure!(
                offset >= end as u64 && offset.checked_add(u64::from(stored)).is_some_and(|x| x <= len),
                "{}",
                trf!("成员 {} 的数据不在封包里", "the data of member {} is outside the archive", e.path())
            );
            by_name.entry(normal(e.path())).or_insert(n);
            entries.push(e);
        }
        ensure!(r.remaining() == 0, "{}", tr!("索引没有正好读完", "the index is not read exactly"));
        Ok(Index { version, reserved, layout, entries, by_name })
    }

    /// 写回头和索引。
    pub fn build(&self) -> Result<Vec<u8>> {
        let mut body = Vec::new();
        for e in &self.entries {
            let len = u8::try_from(e.name.len()).ok().with_context(|| trf!("成员名 {} 太长", "member name {} is too long", e.path()))?;
            body.extend(e.hash.to_le_bytes());
            body.push(!self.layout.swaps.swap(len));
            body.extend(e.name.iter().map(|b| b ^ self.layout.key));
            body.extend([e.kind, u8::from(e.packed)]);
            body.extend(e.size.to_le_bytes());
            body.extend(e.stored.to_le_bytes());
            if self.layout.wide {
                body.extend(e.offset.to_le_bytes());
            } else {
                let at = u32::try_from(e.offset).ok();
                let at = at.context(tr!("封包超过 4 GB，这个版本的位置字段只有 32 位", "the archive exceeds 4 GB but this version has 32-bit offsets"))?;
                body.extend(at.to_le_bytes());
            }
            body.extend(e.check.to_le_bytes());
        }
        let mut out = MAGIC.to_vec();
        out.extend(self.version.to_le_bytes());
        out.extend(u32::try_from(self.entries.len())?.to_le_bytes());
        let index_end = HEADER.checked_add(body.len()).and_then(|n| u32::try_from(n).ok()).context(tr!("索引太大", "index is too large"))?;
        out.extend(index_end.to_le_bytes());
        out.extend(self.reserved);
        out.extend(body);
        Ok(out)
    }

    /// 按名字找（不分大小写，`/` 与 `\` 一样）。
    pub fn find(&self, name: &str) -> Option<usize> {
        self.by_name.get(&normal(name)).copied()
    }
}

/// 比较用的成员名：小写、`\`。
pub fn normal(name: &str) -> String {
    name.replace('/', "\\").to_ascii_lowercase()
}

/// 数据后面的修复块（0x40C1BC）：块长、块数、各块 CRC32 的低 16 位、全部块的异或奇偶。
pub fn repair_block(stored: &[u8]) -> Vec<u8> {
    let blocks = stored.len().div_ceil(REPAIR_BLOCK);
    let cap = blocks.checked_mul(2).and_then(|n| n.checked_add(8 + REPAIR_BLOCK)).unwrap_or(0);
    let mut out = Vec::with_capacity(cap);
    out.extend((REPAIR_BLOCK as u32).to_le_bytes());
    out.extend((blocks as u32).to_le_bytes());
    let mut parity = [0u8; REPAIR_BLOCK];
    for b in stored.chunks(REPAIR_BLOCK) {
        out.extend((crc32(b) as u16).to_le_bytes());
        parity.iter_mut().zip(b).for_each(|(p, v)| *p ^= v);
    }
    out.extend(parity);
    out
}

/// 数据后面的是不是修复块（看块长、块数和总长）。
fn is_repair(tail: &[u8], stored: usize) -> bool {
    let blocks = stored.div_ceil(REPAIR_BLOCK);
    let want = blocks.checked_mul(2).and_then(|n| n.checked_add(8 + REPAIR_BLOCK));
    u32_at(tail, 0) == Some(REPAIR_BLOCK as u32) && u32_at(tail, 4) == u32::try_from(blocks).ok() && want == Some(tail.len())
}

/// 照引擎的做法（0x40C1BC）用修复块修：校验不对的块里，奇偶和实际不同的字节按其他各块算出来。没有修复块的是 None。
fn repaired(stored: &[u8], tail: &[u8]) -> Option<Vec<u8>> {
    if !is_repair(tail, stored.len()) {
        return None;
    }
    let sums = tail.get(8..)?;
    let want = sums.get(sums.len().checked_sub(REPAIR_BLOCK)?..)?;
    let mut actual = [0u8; REPAIR_BLOCK];
    for b in stored.chunks(REPAIR_BLOCK) {
        actual.iter_mut().zip(b).for_each(|(p, v)| *p ^= v);
    }
    let mut out = stored.to_vec();
    for (b, sum) in out.chunks_mut(REPAIR_BLOCK).zip(sums.as_chunks::<2>().0) {
        if crc32(b) as u16 != u16::from_le_bytes(*sum) {
            b.iter_mut().zip(want.iter().zip(&actual)).for_each(|(v, (w, a))| *v ^= w ^ a);
        }
    }
    Some(out)
}

/// 裸 Snappy 块前缀解码：仅解码字面量与回溯拷贝直到凑齐 `want` 字节（避免为读取文件头而全量解压大成员）。
pub(crate) fn snappy_head(src: &[u8], expected_size: usize, want: usize) -> Option<Vec<u8>> {
    let mut i = 0usize;
    let mut shift = 0u32;
    let mut total = 0u32;
    loop {
        let &b = src.get(i)?;
        i += 1;
        if shift == 28 && (b & 0xF0) != 0 {
            return None;
        }
        total |= u32::from(b & 0x7F) << shift;
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift >= 35 {
            return None;
        }
    }
    let total = total as usize;
    if total != expected_size {
        return None;
    }
    let target = want.min(total);
    let mut out = Vec::with_capacity(target);
    while out.len() < target {
        let &tag = src.get(i)?;
        i += 1;
        match tag & 0b11 {
            0 => {
                let code = (tag >> 2) as usize;
                let len = if code < 60 {
                    code + 1
                } else {
                    let nbytes = code - 59;
                    let raw = src.get(i..i.checked_add(nbytes)?)?;
                    i += nbytes;
                    let mut v = 0usize;
                    for (k, &b) in raw.iter().enumerate() {
                        v |= (b as usize) << (k * 8);
                    }
                    v.checked_add(1)?
                };
                if out.len().checked_add(len)? > total {
                    return None;
                }
                let chunk = src.get(i..i.checked_add(len)?)?;
                i += len;
                let take = len.min(target - out.len());
                out.extend_from_slice(chunk.get(..take)?);
            }
            kind => {
                let (len, offset) = match kind {
                    1 => {
                        let len = (((tag >> 2) & 0b111) as usize) + 4;
                        let &lo = src.get(i)?;
                        i += 1;
                        let offset = (((tag as usize) & 0xE0) << 3) | (lo as usize);
                        (len, offset)
                    }
                    2 => {
                        let len = ((tag >> 2) as usize) + 1;
                        let raw: [u8; 2] = src.get(i..i.checked_add(2)?)?.try_into().ok()?;
                        i += 2;
                        (len, usize::from(u16::from_le_bytes(raw)))
                    }
                    _ => {
                        let len = ((tag >> 2) as usize) + 1;
                        let raw: [u8; 4] = src.get(i..i.checked_add(4)?)?.try_into().ok()?;
                        i += 4;
                        (len, usize::try_from(u32::from_le_bytes(raw)).ok()?)
                    }
                };
                if offset == 0 || offset > out.len() || out.len().checked_add(len)? > total {
                    return None;
                }
                let take = len.min(target - out.len());
                let start = out.len() - offset;
                for from in start..start.checked_add(take)? {
                    let b = *out.get(from)?;
                    out.push(b);
                }
            }
        }
    }
    Some(out)
}

pub(crate) fn inflate(stored: &[u8], size: usize, codec: Codec) -> Result<Vec<u8>> {
    let out = match codec {
        Codec::Zlib => {
            let mut out = Vec::with_capacity(size);
            let limit = (size as u64).checked_add(1).context(tr!("成员太大", "member is too large"))?;
            let mut z = flate2::read::ZlibDecoder::new(stored).take(limit);
            z.read_to_end(&mut out).context(tr!("zlib 解压失败", "zlib decompression failed"))?;
            out
        }
        Codec::Snappy => {
            ensure!(snap::raw::decompress_len(stored).ok() == Some(size), "{}", tr!("Snappy 长度不对", "bad Snappy length"));
            snap::raw::Decoder::new().decompress_vec(stored).context(tr!("Snappy 解压失败", "Snappy decompression failed"))?
        }
    };
    ensure!(
        out.len() == size,
        "{}",
        if vnab_core::i18n::zh() {
            format!("解压出 {} 字节，应当是 {size}", out.len())
        } else {
            format!("decompressed to {}, expected {size}", vnab_core::log::items(out.len(), "", "bytes"))
        }
    );
    Ok(out)
}

pub(crate) fn deflate_with(raw: &[u8], codec: Codec, level: flate2::Compression) -> Result<Vec<u8>> {
    match codec {
        Codec::Zlib => {
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), level);
            e.write_all(raw)?;
            Ok(e.finish()?)
        }
        Codec::Snappy => snap::raw::Encoder::new().compress_vec(raw).context(tr!("Snappy 压缩失败", "Snappy compression failed")),
    }
}

pub(crate) fn deflate(raw: &[u8], codec: Codec) -> Result<Vec<u8>> {
    deflate_with(raw, codec, flate2::Compression::default())
}

/// 压缩算法：只有 0x1F4 版的引擎带 Snappy（0x40BD04 的 `byte_83400C`，编译选项，整个游戏一种），更早的只有 zlib。
/// 封包里没写用的哪种：看数据完好（校验匹配）的第一个压缩成员，zlib 的数据自带 Adler-32，解得开就一定是 zlib。
/// 同时返回用于探明的压缩成员下标（供本地缓存复检）。
fn codec_of_with_probe(index: &Index, map: &[u8]) -> Result<(Option<Codec>, Option<usize>)> {
    let mut packed: Vec<(usize, &Entry)> = index.entries.iter().enumerate().filter(|(_, e)| e.packed && e.size > 0).collect();
    packed.sort_by_key(|(_, e)| e.stored);
    if packed.is_empty() {
        return Ok((None, None));
    }
    if index.version < 0x1F4 {
        return Ok((Some(Codec::Zlib), None));
    }
    for (idx, e) in packed {
        let start = usize::try_from(e.offset)?;
        let Some(end) = start.checked_add(e.stored as usize) else { continue };
        let Some(s) = map.get(start..end) else { continue };
        if index.layout.checks.data(s) != e.check {
            continue;
        }
        for c in [Codec::Zlib, Codec::Snappy] {
            if inflate(s, e.size as usize, c).is_ok() {
                return Ok((Some(c), Some(idx)));
            }
        }
        bail!("{}", trf!("成员 {} 既不是 zlib 也不是 Snappy", "member {} is neither zlib nor Snappy", e.path()));
    }
    bail!("{}", tr!("压缩成员的校验全都不对", "no compressed member passes its check"))
}

fn cache_key(path: &Path, map: &[u8]) -> Option<String> {
    if !is_ypf(map) {
        return None;
    }
    let end = u32_at(map, 12)? as usize;
    let head = map.get(..end)?;
    let mut s = Stamp::for_scope(CACHE_NS, CACHE_VER);
    s.file(path);
    s.u64(map.len() as u64);
    s.u64(u64::from(crc32(head)));
    if map.len() <= 65_536 {
        s.u64(u64::from(crc32(map)));
    }
    Some(s.finish_hex())
}

fn encode_cache(index: &Index, codec: Option<Codec>, probe: Option<usize>) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(64 + index.entries.len() * 48);
    out.extend(index.version.to_le_bytes());
    out.extend(index.reserved);
    let c = match codec {
        None => 0u8,
        Some(Codec::Zlib) => 1,
        Some(Codec::Snappy) => 2,
    };
    out.push(c);
    out.extend(probe.and_then(|i| u32::try_from(i).ok()).unwrap_or(u32::MAX).to_le_bytes());
    out.extend(u32::try_from(index.entries.len()).ok()?.to_le_bytes());
    for e in &index.entries {
        out.push(u8::try_from(e.name.len()).ok()?);
        out.extend(&e.name);
        out.extend(e.hash.to_le_bytes());
        out.push(e.kind);
        out.push(u8::from(e.packed));
        out.extend(e.size.to_le_bytes());
        out.extend(e.stored.to_le_bytes());
        out.extend(e.offset.to_le_bytes());
        out.extend(e.check.to_le_bytes());
    }
    Some(out)
}

fn decode_cache(buf: &[u8], file_len: u64, map: &[u8]) -> Option<(Index, Option<Codec>)> {
    let mut r = Reader::new(buf);
    let version = r.u32().ok()?;
    let layout = Layout::of(version).ok()?;
    let mut reserved = [0u8; 16];
    reserved.copy_from_slice(r.take(16).ok()?);
    let codec = match r.u8().ok()? {
        0 => None,
        1 => Some(Codec::Zlib),
        2 => Some(Codec::Snappy),
        _ => return None,
    };
    let probe_raw = r.u32().ok()?;
    let probe = (probe_raw != u32::MAX).then_some(probe_raw as usize);
    let count = r.size().ok()?;
    let mut entries = Vec::with_capacity(count.min(buf.len() / 24));
    let mut by_name = HashMap::with_capacity(count.min(buf.len() / 24));
    for n in 0..count {
        let name_len = usize::from(r.u8().ok()?);
        let name = r.take(name_len).ok()?.to_vec();
        let hash = r.u32().ok()?;
        let kind = r.u8().ok()?;
        let packed = r.u8().ok()? == 1;
        let (size, stored, offset, check) = (r.u32().ok()?, r.u32().ok()?, r.u64().ok()?, r.u32().ok()?);
        if offset.checked_add(u64::from(stored)).is_none_or(|end| end > file_len) {
            return None;
        }
        let path = encoding::decode(&name, Codepage::Cp932);
        let e = Entry { name, path, hash, kind, packed, size, stored, offset, check };
        by_name.entry(normal(e.path())).or_insert(n);
        entries.push(e);
    }
    if r.remaining() != 0 {
        return None;
    }
    if let Some(idx) = probe {
        let e = entries.get(idx)?;
        let start = usize::try_from(e.offset).ok()?;
        let end = start.checked_add(e.stored as usize)?;
        let slice = map.get(start..end)?;
        if layout.checks.data(slice) != e.check {
            return None;
        }
    }
    Some((Index { version, reserved, layout, entries, by_name }, codec))
}

/// 封包成员修改集合：替换已有成员、新增成员、删除已有成员。
#[derive(Debug, Default, Clone)]
pub struct Mutation {
    /// 替换已有成员：原序号 → 新解压字节。
    pub replace: BTreeMap<usize, Vec<u8>>,
    /// 新增成员：(CP932 路径, 解压字节, 是否压缩；None 自动按封包压缩能力)。
    pub add: Vec<(String, Vec<u8>, Option<bool>)>,
    /// 删除的已有成员序号。
    pub delete: HashSet<usize>,
}

/// 打开的封包（内存映射，列表只读索引）。
pub struct Archive {
    pub path: PathBuf,
    pub index: Index,
    /// 没有压缩成员的是 None。
    pub codec: Option<Codec>,
    /// 所有成员起点升序表（供 `tail(i)` O(log N) 二分查找）。
    starts: Vec<u64>,
    map: Mmap,
}

/// 写好待落盘的临时封包：未提交前丢弃会自动删除 `.tmp`，避免中途失败残留临时文件。
pub struct StagedRepack {
    tmp: PathBuf,
    out: PathBuf,
    committed: bool,
}

impl StagedRepack {
    /// 把已写完的临时封包原子替换到目标路径。
    pub fn commit(mut self) -> Result<()> {
        crate::fsx::check_writable(&self.out)?;
        std::fs::rename(&self.tmp, &self.out).with_context(|| trf!("无法写入 {}", "cannot write {}", self.out.display()))?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for StagedRepack {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

struct PreparedChange {
    data: Vec<u8>,
    size: u32,
    stored: u32,
    check: u32,
    tail: Vec<u8>,
}

fn sorted_starts(index: &Index) -> Vec<u64> {
    let mut starts: Vec<u64> = index.entries.iter().map(|e| e.offset).collect();
    starts.sort_unstable();
    starts
}

impl Archive {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| trf!("无法读取 {}", "cannot read {}", path.display()))?;
        // SAFETY: read-only mapping; archive files belong to the game directory and are never modified.
        let map = unsafe { Mmap::map(&file) }.with_context(|| trf!("无法读取 {}", "cannot read {}", path.display()))?;
        let key = cache_key(path, &map);
        if let Some(k) = &key
            && let Some(raw) = cache::read_bytes(CACHE_NS, k, CACHE_MAGIC)
            && let Some((index, codec)) = decode_cache(&raw, map.len() as u64, &map)
        {
            let starts = sorted_starts(&index);
            return Ok(Self { path: path.to_path_buf(), index, codec, starts, map });
        }
        let index = Index::parse(&map, map.len() as u64).with_context(|| path.display().to_string())?;
        let (codec, probe) = codec_of_with_probe(&index, &map).with_context(|| path.display().to_string())?;
        if let Some(k) = &key
            && let Some(payload) = encode_cache(&index, codec, probe)
        {
            let _ = cache::write_bytes_for(CACHE_NS, k, CACHE_MAGIC, &payload, path);
        }
        let starts = sorted_starts(&index);
        Ok(Self { path: path.to_path_buf(), index, codec, starts, map })
    }

    /// 封包名（文件名）。
    pub fn name(&self) -> String {
        crate::game::file_name(&self.path)
    }

    pub fn len(&self) -> u64 {
        self.map.len() as u64
    }

    pub fn is_empty(&self) -> bool {
        self.index.entries.is_empty()
    }

    pub fn entry(&self, i: usize) -> Result<&Entry> {
        self.index.entries.get(i).context(tr!("成员序号越界", "member index out of range"))
    }

    /// 存下来的字节。
    pub fn stored(&self, i: usize) -> Result<&[u8]> {
        let e = self.entry(i)?;
        let start = usize::try_from(e.offset)?;
        let end = start.checked_add(e.stored as usize).with_context(|| trf!("{} 的数据超出了封包", "data of {} runs past the archive", e.path()))?;
        self.map.get(start..end).with_context(|| trf!("{} 的数据超出了封包", "data of {} runs past the archive", e.path()))
    }

    /// 解压后的内容与原始存储数据的校验结果（单次哈希校验，避免预览路径重复哈希）。
    pub fn read_checked(&self, i: usize) -> Result<(Vec<u8>, bool)> {
        let e = self.entry(i)?;
        let s = self.stored(i)?;
        let fixed = || -> Result<Vec<u8>> {
            let f = repaired(s, self.tail(i)?).filter(|f| self.index.layout.checks.data(f) == e.check);
            f.with_context(|| trf!("{} 的数据已损坏（校验不对，修复块也修不好）", "the data of {} is damaged (bad check, and it cannot be repaired)", e.path()))
        };
        if !e.packed {
            let ok = self.verify(i)?;
            return Ok((if ok { s.to_vec() } else { fixed()? }, ok));
        }
        if e.size == 0 && e.stored == 0 {
            let ok = self.verify(i)?;
            return Ok((Vec::new(), ok));
        }
        let codec = self.codec.context(tr!("封包里没有压缩成员", "the archive has no compressed member"))?;
        let ok = self.verify(i)?;
        let data: Cow<'_, [u8]> = if ok { Cow::Borrowed(s) } else { Cow::Owned(fixed()?) };
        let out = match inflate(&data, e.size as usize, codec) {
            Err(_) if ok => inflate(&fixed()?, e.size as usize, codec),
            r => r,
        }
        .with_context(|| e.path().to_owned())?;
        Ok((out, ok))
    }

    /// 解压后的内容。对全部成员（含 Snappy / zlib 压缩成员）核对索引校验；校验不匹配或解压失败时尝试用修复块恢复，修不好报错。
    pub fn read(&self, i: usize) -> Result<Vec<u8>> {
        Ok(self.read_checked(i)?.0)
    }

    /// 内容的开头一段（没压缩的不读整个；zlib / Snappy 压缩的流式只解开头 `n` 字节，失败时再走完整修复读取）。
    pub fn head(&self, i: usize, n: usize) -> Result<Vec<u8>> {
        let e = self.entry(i)?;
        if !e.packed {
            let s = self.stored(i)?;
            return Ok(s.get(..n.min(s.len())).unwrap_or_default().to_vec());
        }
        let want = n.min(e.size as usize);
        if want == 0 {
            return Ok(Vec::new());
        }
        match self.codec {
            Some(Codec::Zlib) => {
                let s = self.stored(i)?;
                let mut out = Vec::with_capacity(want);
                if flate2::read::ZlibDecoder::new(s).take(want as u64).read_to_end(&mut out).is_ok() && out.len() == want {
                    return Ok(out);
                }
            }
            Some(Codec::Snappy) => {
                let s = self.stored(i)?;
                if let Some(out) = snappy_head(s, e.size as usize, want) {
                    return Ok(out);
                }
            }
            None => {}
        }
        let mut v = self.read(i)?;
        v.truncate(n);
        Ok(v)
    }

    /// 存下来的数据与索引里的校验对不对。
    pub fn verify(&self, i: usize) -> Result<bool> {
        Ok(self.index.layout.checks.data(self.stored(i)?) == self.entry(i)?.check)
    }

    /// 成员数据后面、到下一个成员（或文件末）之前的字节（基于预排偏移表 O(log N) 二分查找）。
    pub fn tail(&self, i: usize) -> Result<&[u8]> {
        let e = self.entry(i)?;
        let end = e.offset.checked_add(u64::from(e.stored)).context(tr!("成员范围不对", "bad member range"))?;
        let next = self.starts.get(self.starts.partition_point(|&s| s < end)).copied().unwrap_or(self.len());
        self.map.get(usize::try_from(end)?..usize::try_from(next)?).context(tr!("成员范围不对", "bad member range"))
    }

    /// 并行预压缩需要替换的成员（含校验和修复块），写盘阶段零 CPU 压缩停顿。
    fn prepare_changes(&self, changes: &BTreeMap<usize, Vec<u8>>) -> Result<HashMap<usize, PreparedChange>> {
        let jobs: Vec<(usize, &Vec<u8>)> = changes.iter().map(|(&i, b)| (i, b)).collect();
        jobs.into_par_iter()
            .map(|(i, new)| {
                let e = self.entry(i)?;
                let data = match (e.packed, self.codec) {
                    (false, _) => new.clone(),
                    (true, Some(c)) => deflate(new, c)?,
                    (true, None) => bail!(
                        "{}",
                        trf!("定不下 {} 的压缩算法（封包里没有别的压缩成员）", "cannot tell the codec of {} (no other compressed member)", e.path())
                    ),
                };
                let size = u32::try_from(new.len()).with_context(|| trf!("{} 太大", "{} is too large", e.path()))?;
                let stored = u32::try_from(data.len())?;
                let check = self.index.layout.checks.data(&data);
                let t = self.tail(i)?;
                let tail = if t.is_empty() || t == [0; 4] {
                    t.to_vec()
                } else if is_repair(t, e.stored as usize) {
                    repair_block(&data)
                } else {
                    bail!("{}", trf!("{} 的数据后存在无法识别的内容，无法替换", "unknown bytes follow the data of {}; it cannot be replaced", e.path()));
                };
                Ok((i, PreparedChange { data, size, stored, check, tail }))
            })
            .collect()
    }

    /// 把换过成员的封包先写到同目录临时文件，返回待提交句柄；中途出错自动清理临时文件。
    pub fn stage_repack(&self, changes: &BTreeMap<usize, Vec<u8>>, out: &Path) -> Result<StagedRepack> {
        crate::fsx::check_writable(out)?;
        let prepared = self.prepare_changes(changes)?;
        let mut order: Vec<usize> = (0..self.index.entries.len()).collect();
        order.sort_by_key(|&i| self.index.entries.get(i).map_or(0, |e| e.offset));
        // 索引长度只取决于名字，不变；先写占位，最后回填。
        let head_len = self.index.build()?.len() as u64;
        let first = order.first().and_then(|&i| self.index.entries.get(i)).map_or(self.len(), |e| e.offset);
        let gap = self.map.get(usize::try_from(head_len)?..usize::try_from(first)?).context(tr!("索引和数据重叠了", "index overlaps the data"))?;
        let tmp = PathBuf::from(format!("{}.tmp", out.display()));
        let mut w = std::io::BufWriter::with_capacity(4 << 20, crate::fsx::create(&tmp)?);
        let staged = StagedRepack { tmp, out: out.to_path_buf(), committed: false };
        w.write_all(&vec![0u8; usize::try_from(head_len)?])?;
        w.write_all(gap)?;
        let mut at = first;
        let mut index = self.index.clone();
        // 两个成员可以指向同一段数据：同一段只写一次。
        let mut moved: BTreeMap<(u64, u32), u64> = BTreeMap::new();
        for &i in &order {
            let e = self.entry(i)?;
            let slot = index.entries.get_mut(i).context(tr!("成员序号越界", "member index out of range"))?;
            if let Some(prep) = prepared.get(&i) {
                slot.size = prep.size;
                slot.stored = prep.stored;
                slot.check = prep.check;
                slot.offset = at;
                w.write_all(&prep.data)?;
                at = at.checked_add(prep.data.len() as u64).context(tr!("封包太大", "archive is too large"))?;
                w.write_all(&prep.tail)?;
                at = at.checked_add(prep.tail.len() as u64).context(tr!("封包太大", "archive is too large"))?;
            } else if let Some(&done) = moved.get(&(e.offset, e.stored)) {
                slot.offset = done;
            } else {
                moved.insert((e.offset, e.stored), at);
                slot.offset = at;
                let (s, t) = (self.stored(i)?, self.tail(i)?);
                w.write_all(s)?;
                w.write_all(t)?;
                let add = (s.len() as u64).checked_add(t.len() as u64).context(tr!("封包太大", "archive is too large"))?;
                at = at.checked_add(add).context(tr!("封包太大", "archive is too large"))?;
            }
        }
        w.flush()?;
        let mut f = w.into_inner().map_err(|e| e.into_error())?;
        f.seek(std::io::SeekFrom::Start(0))?;
        f.write_all(&index.build()?)?;
        drop(f);
        Ok(staged)
    }

    /// 写一个换过成员的封包：`changes` 里的成员用新内容（压缩与否照原来，原来带修复块的重新算），其余原样搬。
    pub fn repack(&self, changes: &BTreeMap<usize, Vec<u8>>, out: &Path) -> Result<()> {
        self.stage_repack(changes, out)?.commit()
    }

    /// 暂存带增删改成员的封包重建（无增删时直接走 [`Self::stage_repack`] 保留原空隙与精确索引布局）。
    pub fn stage_mutate(&self, ops: &Mutation, out: &Path) -> Result<StagedRepack> {
        if ops.add.is_empty() && ops.delete.is_empty() {
            return self.stage_repack(&ops.replace, out);
        }
        crate::fsx::check_writable(out)?;
        for &i in &ops.delete {
            self.entry(i)?;
            ensure!(!ops.replace.contains_key(&i), "{}", tr!("不能同时替换和删除同一个成员", "cannot both replace and delete the same member"));
        }
        let mut has_repair = false;
        let mut has_zero_tail = false;
        for (i, e) in self.index.entries.iter().enumerate() {
            if let Ok(t) = self.tail(i) {
                if is_repair(t, e.stored as usize) {
                    has_repair = true;
                } else if t == [0; 4] {
                    has_zero_tail = true;
                }
            }
        }
        let mut kept_entries: Vec<(Option<usize>, Entry)> = Vec::new();
        let mut seen_names: HashSet<String> = HashSet::new();
        for (i, e) in self.index.entries.iter().enumerate() {
            if ops.delete.contains(&i) {
                continue;
            }
            seen_names.insert(normal(e.path()));
            kept_entries.push((Some(i), e.clone()));
        }
        // 先串行校验新增成员名唯一性与 CP932 编码，再并行压缩载荷与修复块。
        let mut add_meta: Vec<(String, Vec<u8>, bool, &Vec<u8>)> = Vec::with_capacity(ops.add.len());
        for (raw_name, raw_bytes, packed_opt) in &ops.add {
            let clean = raw_name.replace('/', "\\");
            let clean = clean.trim_matches('\\').to_owned();
            ensure!(!clean.is_empty(), "{}", tr!("成员名不能为空", "member name cannot be empty"));
            let norm = normal(&clean);
            ensure!(seen_names.insert(norm), "{}", trf!("封包里已经有成员 {clean}", "the archive already has member {clean}"));
            let name_bytes = encoding::encode(&clean, Codepage::Cp932)
                .with_context(|| trf!("成员名 {clean} 不能用 CP932 编码", "member name {clean} cannot be encoded in CP932"))?;
            ensure!(u8::try_from(name_bytes.len()).is_ok(), "{}", trf!("成员名 {clean} 太长", "member name {clean} is too long"));
            let packed = packed_opt.unwrap_or(self.codec.is_some());
            add_meta.push((clean, name_bytes, packed, raw_bytes));
        }
        let prepared_replaces = self.prepare_changes(&ops.replace)?;
        let prepared_adds: Vec<(Entry, Vec<u8>, Vec<u8>)> = add_meta
            .into_par_iter()
            .map(|(clean, name_bytes, packed, raw_bytes)| {
                let data = if packed {
                    let codec = match self.codec {
                        Some(c) => c,
                        None if self.index.version < 0x1F4 => Codec::Zlib,
                        None => bail!(
                            "{}",
                            trf!(
                                "无法确定新增成员 {clean} 的压缩算法（0x{:X} 版封包内没有已有压缩成员）",
                                "cannot determine compression codec for new member {clean} (version 0x{:X} archive has no existing compressed members)",
                                self.index.version
                            )
                        ),
                    };
                    deflate(raw_bytes, codec)?
                } else {
                    raw_bytes.clone()
                };
                let tail = if has_repair {
                    repair_block(&data)
                } else if has_zero_tail {
                    vec![0u8; 4]
                } else {
                    Vec::new()
                };
                let entry = Entry {
                    hash: self.index.layout.checks.name(&name_bytes),
                    name: name_bytes,
                    kind: kind_of(&clean),
                    path: clean.clone(),
                    packed,
                    size: u32::try_from(raw_bytes.len()).with_context(|| trf!("{clean} 太大", "{clean} is too large"))?,
                    stored: u32::try_from(data.len())?,
                    offset: 0,
                    check: self.index.layout.checks.data(&data),
                };
                Ok((entry, data, tail))
            })
            .collect::<Result<_>>()?;
        let mut new_entries: Vec<Entry> = kept_entries.iter().map(|(_, e)| e.clone()).collect();
        new_entries.extend(prepared_adds.iter().map(|(e, _, _)| e.clone()));
        let mut by_name = HashMap::with_capacity(new_entries.len());
        for (n, e) in new_entries.iter().enumerate() {
            by_name.entry(normal(e.path())).or_insert(n);
        }
        let mut new_index = Index { version: self.index.version, reserved: self.index.reserved, layout: self.index.layout, entries: new_entries, by_name };
        let head_len = new_index.build()?.len() as u64;
        let tmp = PathBuf::from(format!("{}.tmp", out.display()));
        let mut w = std::io::BufWriter::with_capacity(4 << 20, crate::fsx::create(&tmp)?);
        let staged = StagedRepack { tmp, out: out.to_path_buf(), committed: false };
        w.write_all(&vec![0u8; usize::try_from(head_len)?])?;
        let mut at = head_len;
        let mut moved: BTreeMap<(u64, u32), u64> = BTreeMap::new();
        for (new_pos, (orig_idx, _)) in kept_entries.iter().enumerate() {
            let Some(i) = *orig_idx else { continue };
            let e = self.entry(i)?;
            let slot = new_index.entries.get_mut(new_pos).context(tr!("成员序号越界", "member index out of range"))?;
            if let Some(prep) = prepared_replaces.get(&i) {
                slot.size = prep.size;
                slot.stored = prep.stored;
                slot.check = prep.check;
                slot.offset = at;
                w.write_all(&prep.data)?;
                at = at.checked_add(prep.data.len() as u64).context(tr!("封包太大", "archive is too large"))?;
                w.write_all(&prep.tail)?;
                at = at.checked_add(prep.tail.len() as u64).context(tr!("封包太大", "archive is too large"))?;
            } else if let Some(&done) = moved.get(&(e.offset, e.stored)) {
                slot.offset = done;
            } else {
                moved.insert((e.offset, e.stored), at);
                slot.offset = at;
                let (s, t) = (self.stored(i)?, self.tail(i)?);
                w.write_all(s)?;
                w.write_all(t)?;
                let add_len = (s.len() as u64).checked_add(t.len() as u64).context(tr!("封包太大", "archive is too large"))?;
                at = at.checked_add(add_len).context(tr!("封包太大", "archive is too large"))?;
            }
        }
        let add_base = kept_entries.len();
        for (offset_idx, (_, data, tail)) in prepared_adds.into_iter().enumerate() {
            let slot = new_index.entries.get_mut(add_base + offset_idx).context(tr!("成员序号越界", "member index out of range"))?;
            slot.offset = at;
            w.write_all(&data)?;
            at = at.checked_add(data.len() as u64).context(tr!("封包太大", "archive is too large"))?;
            if !tail.is_empty() {
                w.write_all(&tail)?;
                at = at.checked_add(tail.len() as u64).context(tr!("封包太大", "archive is too large"))?;
            }
        }
        w.flush()?;
        let mut f = w.into_inner().map_err(|e| e.into_error())?;
        f.seek(std::io::SeekFrom::Start(0))?;
        let final_head = new_index.build()?;
        ensure!(final_head.len() as u64 == head_len, "{}", tr!("索引头长度不一致", "index header length mismatch"));
        f.write_all(&final_head)?;
        drop(f);
        Ok(staged)
    }

    /// 执行增删改并原子替换目标封包。
    pub fn mutate(&self, ops: &Mutation, out: &Path) -> Result<()> {
        self.stage_mutate(ops, out)?.commit()
    }
}

/// 引擎按扩展名编的成员类型（0x440A28）。
pub fn kind_of(name: &str) -> u8 {
    match crate::game::ext_of(name).as_str() {
        "bmp" => 1,
        "png" => 2,
        "jpg" => 3,
        "gif" => 4,
        "wav" => 5,
        "ogg" => 6,
        "psd" => 7,
        "ycg" => 8,
        "psb" => 9,
        "webp" => 10,
        _ => 0,
    }
}

/// 新建一个封包：(名字, 内容, 压缩)。
pub fn create(files: &[(String, Vec<u8>, bool)], version: u32, repair: bool, out: &Path) -> Result<()> {
    create_with(files, version, Codec::Zlib, repair, out)
}

/// 新建一个指定压缩算法的封包：(名字, 内容, 压缩)。
pub(crate) fn create_with(files: &[(String, Vec<u8>, bool)], version: u32, codec: Codec, repair: bool, out: &Path) -> Result<()> {
    let layout = Layout::of(version)?;
    let mut index = Index { version, reserved: [0; 16], layout, entries: Vec::new(), by_name: HashMap::new() };
    let mut data = Vec::new();
    for (n, (name, raw, packed)) in files.iter().enumerate() {
        let bytes = encoding::encode(name, Codepage::Cp932)?;
        let path = encoding::decode(&bytes, Codepage::Cp932);
        let body = if *packed { deflate(raw, codec)? } else { raw.clone() };
        index.by_name.entry(normal(&path)).or_insert(n);
        index.entries.push(Entry {
            hash: layout.checks.name(&bytes),
            name: bytes,
            path,
            kind: kind_of(name),
            packed: *packed,
            size: u32::try_from(raw.len())?,
            stored: u32::try_from(body.len())?,
            offset: data.len() as u64,
            check: layout.checks.data(&body),
        });
        data.extend_from_slice(&body);
        if repair {
            data.extend(repair_block(&body));
        }
    }
    let base = index.build()?.len() as u64;
    for e in &mut index.entries {
        e.offset = e.offset.checked_add(base).context(tr!("封包太大", "archive is too large"))?;
    }
    let mut bytes = index.build()?;
    bytes.extend(data);
    crate::fsx::write(out, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> Vec<(String, Vec<u8>, bool)> {
        vec![
            ("ysbin\\yscfg.ybn".to_owned(), vec![7; 3000], true),
            ("cg\\立ち絵.png".to_owned(), (0..5000u32).map(|i| (i * 7) as u8).collect(), false),
            ("se\\a.ogg".to_owned(), b"OggS".to_vec(), false),
        ]
    }

    #[test]
    fn layouts_round_trip() {
        let t = crate::samples::TempDir::new("ypf");
        for version in [PATCH_VERSION, 0x1C7, 0x1CE, 0x1DA, 0x1E2, 0x1EE, 0x1F4] {
            for repair in [false, true] {
                let p = t.0.join(format!("{version}{repair}.ypf"));
                create(&files(), version, repair, &p).unwrap();
                let a = Archive::open(&p).unwrap();
                assert_eq!((a.index.layout, a.codec), (Layout::of(version).unwrap(), Some(Codec::Zlib)));
                for (i, (name, raw, _)) in files().iter().enumerate() {
                    assert_eq!(a.entry(i).unwrap().path(), *name);
                    assert_eq!(a.read(i).unwrap(), *raw);
                    assert!(a.verify(i).unwrap());
                    assert_eq!(a.tail(i).unwrap().is_empty(), !repair);
                }
                assert_eq!(a.index.find("SE/A.OGG"), Some(2));
                // 没改：逐字节相同。
                let q = t.0.join("same.ypf");
                a.repack(&BTreeMap::new(), &q).unwrap();
                assert_eq!(std::fs::read(&q).unwrap(), std::fs::read(&p).unwrap());
                // 换一个：其余不变，修复块跟着新数据算。
                let q = t.0.join("new.ypf");
                a.repack(&BTreeMap::from([(1, b"new data".to_vec())]), &q).unwrap();
                let b = Archive::open(&q).unwrap();
                assert_eq!(b.read(1).unwrap(), b"new data");
                assert_eq!(b.read(2).unwrap(), b"OggS");
                assert!((0..3).all(|i| b.verify(i).unwrap()));
                assert_eq!(b.tail(1).unwrap().len(), if repair { 8 + 2 + 1024 } else { 0 });
            }
        }
    }

    /// 数据坏了：有修复块的照引擎的办法修，没有的报错；不认识的尾巴不许换。
    #[test]
    fn damaged_data_is_repaired_or_refused() {
        let t = crate::samples::TempDir::new("ypf-repair");
        let mut many = files();
        many.push(("ok.txt".into(), vec![1; 100], true));
        for repair in [true, false] {
            let p = t.0.join(format!("{repair}.ypf"));
            create(&many, 0x1F4, repair, &p).unwrap();
            let mut b = std::fs::read(&p).unwrap();
            let a = Archive::open(&p).unwrap();
            let at: Vec<usize> = (0..2).map(|i| a.entry(i).unwrap().offset as usize).collect();
            drop(a);
            // 压缩的、没压缩的各坏一块。
            b[at[0] + 4..at[0] + 10].fill(0x55);
            b[at[1] + 2000..at[1] + 2040].fill(0xAA);
            std::fs::write(&p, &b).unwrap();
            let a = Archive::open(&p).unwrap();
            for (i, f) in many.iter().enumerate() {
                assert_eq!(a.read(i).ok(), (repair || i > 1).then(|| f.1.clone()), "{i}");
            }
        }
        // 压缩成员全坏了：连压缩算法都定不下来。
        let p = t.0.join("all.ypf");
        create(&files(), 0x1F4, true, &p).unwrap();
        let mut b = std::fs::read(&p).unwrap();
        let at = Archive::open(&p).unwrap().entry(0).unwrap().offset as usize;
        b[at + 4] ^= 0x55;
        std::fs::write(&p, &b).unwrap();
        assert!(Archive::open(&p).is_err());
        // 不认识的尾巴：中途失败不留 `.ypf.tmp` 临时文件。
        let p = t.0.join("tail.ypf");
        create(&files(), 0x1F4, false, &p).unwrap();
        let mut b = std::fs::read(&p).unwrap();
        b.extend(b"what");
        std::fs::write(&p, &b).unwrap();
        let a = Archive::open(&p).unwrap();
        let out_q = t.0.join("q.ypf");
        assert!(a.repack(&BTreeMap::from([(2, b"x".to_vec())]), &out_q).is_err());
        assert!(!PathBuf::from(format!("{}.tmp", out_q.display())).exists(), "失败不应残留临时文件");
        a.repack(&BTreeMap::from([(1, b"x".to_vec())]), &out_q).unwrap();

        // Snappy 压缩成员损坏：校验失败时走修复块恢复，无修复块时报错（不静默解出脏数据）。
        let mut snp_files = vec![
            ("ysbin\\a.ybn".to_owned(), (0..4096u32).map(|i| (i * 13) as u8).collect::<Vec<u8>>(), true),
            ("ysbin\\ok.ybn".to_owned(), (0..2048u32).map(|i| (i * 7) as u8).collect::<Vec<u8>>(), true),
        ];
        for repair in [true, false] {
            let sp = t.0.join(format!("snappy-{repair}.ypf"));
            create_with(&snp_files, 0x1F4, Codec::Snappy, repair, &sp).unwrap();
            let mut sb = std::fs::read(&sp).unwrap();
            let sa = Archive::open(&sp).unwrap();
            assert_eq!(sa.codec, Some(Codec::Snappy));
            let off = sa.entry(0).unwrap().offset as usize;
            drop(sa);
            // 破坏 Snappy 成员的数据字节（保持块内单处损坏，便于修复块恢复）。
            sb[off + 10] ^= 0xFF;
            std::fs::write(&sp, &sb).unwrap();
            let sa = Archive::open(&sp).unwrap();
            assert_eq!(sa.read(0).ok(), repair.then(|| snp_files[0].1.clone()), "snappy repair={repair}");
            assert_eq!(sa.read(1).unwrap(), snp_files[1].1);
        }
        // Zlib 流式读头返回准确前缀。
        snp_files[0].1.truncate(3000);
        let zp = t.0.join("head.ypf");
        create(&snp_files, 0x1F4, false, &zp).unwrap();
        let za = Archive::open(&zp).unwrap();
        assert_eq!(za.head(0, 32).unwrap(), snp_files[0].1[..32]);
        assert_eq!(za.head(0, 0).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn broken_indexes_are_refused() {
        let t = crate::samples::TempDir::new("ypf-bad");
        let p = t.0.join("a.ypf");
        create(&files(), 0x1F4, false, &p).unwrap();
        let good = std::fs::read(&p).unwrap();
        let len = good.len() as u64;
        // 版本、项数、索引末、哈希、名字长度、名字。
        for at in [4, 8, 12, 32, 36, 40] {
            let mut b = good.clone();
            b[at] ^= 1;
            assert!(Index::parse(&b, len).is_err(), "{at}");
        }
        assert!(Index::parse(&good, len - 10).is_err());
        assert!(!is_ypf(b"OCHK\0\0\0\0") && Layout::of(0x12C).is_err());
        assert!(create(&files(), 0x12C, false, &p).is_err());
    }

    #[test]
    fn mutate_add_delete_and_cache_roundtrip() {
        let t = crate::samples::TempDir::new("ypf-mutate");
        for repair in [false, true] {
            let src = t.0.join(format!("src_{repair}.ypf"));
            create(&files(), 0x1F4, repair, &src).unwrap();
            let a = Archive::open(&src).unwrap();
            // 二次打开命中缓存且内容完全一致。
            let a2 = Archive::open(&src).unwrap();
            assert_eq!(a2.index, a.index);
            assert_eq!(a2.codec, a.codec);
            let out = t.0.join(format!("mut_{repair}.ypf"));
            let ops = Mutation {
                replace: BTreeMap::from([(0, b"replaced-cfg".to_vec())]),
                add: vec![("cg\\新規.png".into(), b"added-png-bytes".to_vec(), None)],
                delete: HashSet::from([2]),
            };
            a.mutate(&ops, &out).unwrap();
            let b = Archive::open(&out).unwrap();
            assert_eq!(b.index.entries.len(), 3);
            assert_eq!(b.read(b.index.find("ysbin\\yscfg.ybn").unwrap()).unwrap(), b"replaced-cfg");
            assert_eq!(b.read(b.index.find("cg\\新規.png").unwrap()).unwrap(), b"added-png-bytes");
            assert!(b.index.find("se\\a.ogg").is_none());
            assert!((0..b.index.entries.len()).all(|i| b.verify(i).unwrap()));
            // 非 CP932 字符与重名均被严格拒绝。
            let bad_cp = Mutation { add: vec![("cg\\简体字测试.png".into(), b"x".to_vec(), None)], ..Mutation::default() };
            assert!(a.mutate(&bad_cp, &out).is_err());
            let dup = Mutation { add: vec![("ysbin\\YSCFG.YBN".into(), b"x".to_vec(), None)], ..Mutation::default() };
            assert!(a.mutate(&dup, &out).is_err());
        }
    }

    #[test]
    fn snappy_prefix_decoder_handles_all_tag_kinds_and_rle() {
        let mut encoder = snap::raw::Encoder::new();
        // 1. 压缩真实复杂数据（含短/长字面量、重叠 RLE、1-byte 与 2-byte 拷贝），核对任意前缀长度。
        let mut payload = Vec::new();
        payload.extend_from_slice(b"HEADER_MAGIC_1234567890");
        payload.extend(std::iter::repeat_n(b'A', 200)); // RLE 游程（offset=1）
        for k in 0..80u8 {
            payload.extend_from_slice(&[k, k.wrapping_mul(3), 0x5A]); // 3 字节交替/变化序列
        }
        payload.extend_from_slice(&[0xAB, 0xCD].repeat(150)); // 重叠 RLE 拷贝（offset=2）
        payload.extend((0..4000u32).map(|i| (i.wrapping_mul(31) ^ (i >> 3)) as u8)); // 长字面量
        let mid_copy: Vec<u8> = payload[10..120].to_vec();
        payload.extend_from_slice(&mid_copy); // 2 字节偏移拷贝
        let compressed = encoder.compress_vec(&payload).unwrap();
        for want in [0, 1, 16, 23, 24, 64, 150, 223, 512, 1024, 4500, payload.len(), payload.len() + 100] {
            let got = snappy_head(&compressed, payload.len(), want).unwrap();
            assert_eq!(got, payload[..want.min(payload.len())], "want={want}");
        }

        // 2. 手工构造裸 Snappy 流覆盖：短字面量、1-byte copy、2-byte copy、4-byte copy、重叠 RLE 拷贝与半途截断。
        let mut raw = Vec::new();
        // varint 解压后长度 uncompressed_len = 24
        raw.push(24);
        // 字面量 len=4："ABCD" -> tag = ((4 - 1) << 2) | 0 = 12
        raw.push(3 << 2);
        raw.extend_from_slice(b"ABCD");
        // 1 字节偏移拷贝（tag & 3 == 1）：重叠 RLE offset=2, len=6 -> "CDCDCD"
        // len-4 = 2 -> 位 4..2 = 010 (8)，offset 高位 = 0 -> tag = (2 << 2) | 1 = 9，低位 = 2
        raw.push((2 << 2) | 1);
        raw.push(2);
        // 2 字节偏移拷贝（tag & 3 == 2）：offset=10, len=4 -> "ABCD"
        raw.push((3 << 2) | 2);
        raw.extend_from_slice(&10u16.to_le_bytes());
        // 4 字节偏移拷贝（tag & 3 == 3）：offset=14, len=10 -> "ABCDCDCDCD"
        raw.push((9 << 2) | 3);
        raw.extend_from_slice(&14u32.to_le_bytes());
        let expected = b"ABCDCDCDCDABCDABCDCDCDCD";
        assert_eq!(snap::raw::Decoder::new().decompress_vec(&raw).unwrap(), expected);
        for want in 0..=expected.len() {
            assert_eq!(snappy_head(&raw, expected.len(), want).unwrap(), &expected[..want], "manual want={want}");
        }

        // 3. 异常/越界/截断输入安全返回 None，不 panic。
        assert!(snappy_head(&[], 0, 1).is_none());
        assert!(snappy_head(&raw, expected.len() + 1, 4).is_none());
        assert!(snappy_head(&raw[..3], expected.len(), 10).is_none());
        // offset = 0 非法
        let bad_off = [8u8, 0, b'x', 1, 0];
        assert!(snappy_head(&bad_off, 8, 8).is_none());

        // 4. Snappy 封包经 Archive::head 只解前缀并保持与全量 read 一致。
        let t = crate::samples::TempDir::new("ypf-snappy-head");
        let sp = t.0.join("snappy_head.ypf");
        create_with(&[("a.bin".into(), payload.clone(), true)], 0x1F4, Codec::Snappy, false, &sp).unwrap();
        let a = Archive::open(&sp).unwrap();
        assert_eq!(a.codec, Some(Codec::Snappy));
        assert_eq!(a.head(0, 64).unwrap(), payload[..64]);
        assert_eq!(a.head(0, 512).unwrap(), payload[..512]);
        assert_eq!(a.head(0, 0).unwrap(), Vec::<u8>::new());
    }
}
