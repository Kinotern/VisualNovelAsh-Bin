//! INT 封包（文件头 `KIF\0`）：CatSystem2 的资源包。
//!
//! ```text
//! "KIF\0"  u32 行数
//! 索引行[行数]：名字[64]（以 0 结尾、0 填充）  u32 偏移  u32 长度
//! 成员数据：每个成员前有一份 72 字节的索引行副本（见下），最后一个成员结束于文件尾
//! ```
//!
//! 加密封包（第 0 行名字是 `__key__.dat`）：
//! - 第 0 行的长度字段是种子；早期 MT19937（69069 初始化）的第一个输出字按小端作 4 字节 Blowfish 密钥。
//!   第 0 行的偏移字段读者不用。
//! - 其余行的定位字段：偏移字段先加上行号（模 2³²），再把 8 字节按两个小端字做 Blowfish 解密，得到偏移、长度。
//! - 成员数据按整 8 字节块解密，末尾不足 8 字节的部分是明文。
//! - 名字用“名字密钥 + 行号”重新初始化 MT，首字四个字节之和（取低 8 位）作起点，在 52 个字母
//!   `zyx…aZYX…A` 上逐字节轮换（第 i 个字节再多转 i 位）；非字母字节不变。名字密钥由 exe 资源里的
//!   `V_CODE2` 算出（见 [`key_from_exe`]）。
//! - 每个成员前的 72 字节是“上一行”的原样副本（第一个成员前是第 0 行）。明文封包则是成员自己那一行。
//!
//! 引擎读索引按固定的 72 字节一行（原版 cs2.exe `0x4BAC60`）。明文封包还试 32 字节名字（老版本的写法），按索引核对，
//! 唯一对得上才认（见 [`Archive::parse`]）。加密封包要有名字密钥
//! （exe 资源、按内容签名反推、或 `--name-key`，见 [`game_key`]）；索引写的成员超出文件末尾（封包不完整）打不开。
//! 重封时索引行、名字字段、间隔都照原文件复制，只有位置变了的行重新加密，所以不改时逐字节相同。

use std::collections::{BTreeMap, HashSet};
use std::io::Write;

use anyhow::{Context, Result, bail, ensure};
use blowfish::BlowfishLE;
use blowfish::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};

use crate::text::{self, Codepage};

mod key;
pub use key::{
    ExeKeys, KeySource, data_key, exe_keys, exe_version, find_key, game_exes, game_key, game_key_source, game_keys, key_from_exe, key_from_vcode, map_all,
    set_game_key, verify_key,
};

const HEADER: usize = 8;
/// 索引里名字字段的宽度，和一行的长度。
const NAME_LEN: usize = 64;
const STRIDE: usize = NAME_LEN + 8;
const KEY_MARKER: &[u8] = b"__key__.dat";
const NAME_ALPHABET: &[u8; 52] = b"zyxwvutsrqponmlkjihgfedcbaZYXWVUTSRQPONMLKJIHGFEDCBA";
/// 字节 → 在 `NAME_ALPHABET` 中的下标（不在表内为 255），O(1) 查表替代逐字符线性扫描。
const NAME_POS: [u8; 256] = {
    let mut t = [255u8; 256];
    let mut i = 0;
    while i < NAME_ALPHABET.len() {
        t[NAME_ALPHABET[i] as usize] = i as u8;
        i += 1;
    }
    t
};

/// 文件名密钥（GARbro 里的 `KeyData.Key`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NameKey(pub u32);

/// 新建封包的索引布局。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// 明文。
    Plain,
    /// 加密；`seed` 决定数据密钥，名字密钥由 `build` 的 `key` 给出。
    Encrypted { seed: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// 名字（CP932 无损解码，子目录用 `\`）。
    pub name: String,
    /// 索引里的名字字段（到第一个 0 为止；加密封包是密文）。
    pub raw_name: Vec<u8>,
    pub offset: u64,
    pub size: u32,
}

#[derive(Clone)]
pub struct Archive {
    pub entries: Vec<Entry>,
    /// 加密封包的种子（第 0 行的长度字段）；明文封包为 `None`。
    pub seed: Option<u32>,
    /// 解名字用的密钥（解析时给的；明文封包为 `None`）。
    pub key: Option<NameKey>,
    /// 索引里名字字段的宽度：64（引擎读的 72 字节一行），或明文封包试出来的 32（见 [`Archive::parse`]）。
    pub name_len: usize,
    cipher: Option<BlowfishLE>,
}

pub fn is_int(bytes: &[u8]) -> bool {
    bytes.len() >= HEADER && bytes.starts_with(b"KIF\0")
}

/// 第 0 行是否带 `__key__.dat` 加密标记（只需前 72 字节）。
pub fn is_encrypted(bytes: &[u8]) -> bool {
    marked_encrypted(bytes)
}

/// 第 0 行是 `__key__.dat`（成员名加密的封包）。只看这一行，索引别处坏了的到打开时再报错。
fn marked_encrypted(bytes: &[u8]) -> bool {
    is_int(bytes) && bytes[4..8] != [0; 4] && bytes.get(HEADER..HEADER + NAME_LEN).is_some_and(|r| cstr(r).eq_ignore_ascii_case(KEY_MARKER))
}

impl Archive {
    /// 只解析索引；`bytes` 可以是 mmap。加密封包要有名字密钥。名字宽度见 [`Self::index`]。
    pub fn parse(bytes: &[u8], key: Option<NameKey>) -> Result<Self> {
        Self::index(bytes, key, false)
    }

    /// 解析索引但不解名字（`name` 是密文名）：反推名字密钥用。
    fn sealed(bytes: &[u8]) -> Result<Self> {
        Self::index(bytes, None, true)
    }

    /// 名字宽度：引擎读索引按 72 字节一行（64 字节名字，原版 cs2.exe `0x4BAC60`）。成员名加密的封包只有这一种；
    /// 明文封包还试一下 32 字节名字（老版本的写法）：两种都按索引逐行核对（名字不空、每个成员都在索引之后的数据区里），
    /// 恰好一种匹配才认，两种都匹配报错。
    fn index(bytes: &[u8], key: Option<NameKey>, sealed: bool) -> Result<Self> {
        ensure!(is_int(bytes), tr!("不是 INT 封包（文件头应为 KIF\\0）", "not an INT archive (expected KIF\\0 header)"));
        if marked_encrypted(bytes) {
            return Self::rows(bytes, key, sealed, NAME_LEN);
        }
        match (Self::rows(bytes, None, sealed, NAME_LEN), Self::rows(bytes, None, sealed, 32)) {
            (Ok(a), Err(_)) | (Err(_), Ok(a)) => Ok(a),
            (Err(wide), Err(narrow)) => Err(wide).with_context(|| trf!("按 32 字节名字也不对：{narrow:#}", "32-byte names do not fit either: {narrow:#}")),
            (Ok(_), Ok(_)) => bail!(
                "{}",
                tr!("INT 索引按 64 字节名字、32 字节名字都匹配，无法区分类型", "the INT index fits both 64-byte and 32-byte names; cannot tell which")
            ),
        }
    }

    fn rows(bytes: &[u8], key: Option<NameKey>, sealed: bool, name_len: usize) -> Result<Self> {
        let stride = name_len + 8;
        let count = u32_at(bytes, 4)? as usize;
        let end = count.checked_mul(stride).and_then(|n| n.checked_add(HEADER)).filter(|&e| e <= bytes.len());
        let end = end.with_context(|| {
            tr!(
                format!("INT 索引超出文件（{count} 行，每行 {stride} 字节）：封包不完整，或不是这个引擎的格式"),
                format!(
                    "INT index exceeds the file ({count} {} of {stride} {}): truncated, or not this engine's format",
                    vnab_core::log::noun(count, "rows"),
                    vnab_core::log::noun(stride, "bytes")
                )
            )
        })?;
        // 引擎按不分大小写比较第 0 行的名字（`_stricmp`）。
        let encrypted = name_len == NAME_LEN && count > 0 && cstr(&bytes[HEADER..HEADER + NAME_LEN]).eq_ignore_ascii_case(KEY_MARKER);
        let seed = if encrypted { Some(u32_at(bytes, HEADER + NAME_LEN + 4)?) } else { None };
        let key = match seed {
            None => None,
            Some(_) if sealed => None,
            Some(_) => Some(key.context(tr!(
                "封包的成员名是加密的，需要文件名密钥（没有指定游戏目录时用 --name-key 指定）",
                "the member names are encrypted and need the name key (pass --name-key when no game directory is given)"
            ))?),
        };
        let first = usize::from(encrypted);
        let mut archive = Self { entries: Vec::with_capacity(count - first), seed, key, name_len, cipher: seed.map(file_cipher).transpose()? };
        for row in first..count {
            let at = HEADER + row * stride;
            let raw_name = cstr(&bytes[at..at + name_len]).to_vec();
            ensure!(!raw_name.is_empty(), trf!("INT 索引第 {row} 行名字为空", "INT row {row} has an empty name"));
            let mut name = raw_name.clone();
            if let Some(NameKey(k)) = key {
                decipher_name(&mut name, name_shift(key::first_mt(k.wrapping_add(row as u32))));
            }
            let (offset, size) = decode_location(&bytes[at + name_len..at + stride], row, archive.cipher.as_ref())?;
            let offset = u64::from(offset);
            ensure!(
                offset >= end as u64 && offset + u64::from(size) <= bytes.len() as u64,
                tr!(
                    format!("INT 索引第 {row} 行超出数据区（偏移 {offset:#x}，长度 {size}，文件 {} 字节）：封包不完整或索引已损坏", bytes.len()),
                    format!(
                        "INT row {row} is outside the data area (offset {offset:#x}, size {size}, file of {} {}): truncated archive or damaged index",
                        bytes.len(),
                        vnab_core::log::noun(bytes.len(), "bytes")
                    )
                )
            );
            archive.entries.push(Entry { name: text::decode(&name, Codepage::Cp932), raw_name, offset, size });
        }
        Ok(archive)
    }

    pub fn encrypted(&self) -> bool {
        self.seed.is_some()
    }

    /// 第 `index` 个成员在索引里的行号（加密封包从 1 起，因为第 0 行是 `__key__.dat`）。
    pub fn row(&self, index: usize) -> usize {
        index + usize::from(self.encrypted())
    }

    /// 读出并解密一个成员。
    pub fn read(&self, bytes: &[u8], index: usize) -> Result<Vec<u8>> {
        let entry = self.entries.get(index).with_context(|| trf!("没有第 {index} 个成员", "no member #{index}"))?;
        let mut data = member_bytes(bytes, entry)?.to_vec();
        if let Some(cipher) = &self.cipher {
            decipher(cipher, &mut data);
        }
        Ok(data)
    }

    /// 只读一个成员的一段：从成员内第 `pos` 字节起解密到 `buf`，返回读到的字节数（到成员末尾为止）。
    /// 加密按 8 字节块独立进行，所以可以从任意位置读，影片之类的大成员不必整个读进内存。
    pub fn read_at(&self, bytes: &[u8], index: usize, pos: u64, buf: &mut [u8]) -> Result<usize> {
        let entry = self.entries.get(index).with_context(|| trf!("没有第 {index} 个成员", "no member #{index}"))?;
        let data = member_bytes(bytes, entry)?;
        let Ok(pos) = usize::try_from(pos) else { return Ok(0) };
        if pos >= data.len() {
            return Ok(0);
        }
        let n = buf.len().min(data.len() - pos);
        let Some(cipher) = &self.cipher else {
            buf[..n].copy_from_slice(&data[pos..pos + n]);
            return Ok(n);
        };
        // 取覆盖 [pos, pos+n) 的整块解密；最后不足 8 字节的尾巴是明文，原样拷。
        let whole = data.len() / 8 * 8;
        let (from, to) = (pos / 8 * 8, ((pos + n).div_ceil(8) * 8).min(data.len()));
        let mut tmp = data[from..to].to_vec();
        let enc_end = whole.min(to).saturating_sub(from);
        decipher(cipher, &mut tmp[..enc_end]);
        buf[..n].copy_from_slice(&tmp[pos - from..pos - from + n]);
        Ok(n)
    }

    /// 重封：`replace` 按成员下标给新内容（明文）。不替换任何成员时与原文件逐字节相同。
    pub fn rebuild(&self, bytes: &[u8], replace: &BTreeMap<usize, Vec<u8>>) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(bytes.len());
        self.rebuild_to(bytes, replace, &mut out)?;
        Ok(out)
    }

    /// 同 [`rebuild`](Self::rebuild)，直接写到 `out`（大封包不必整份留在内存）。
    pub fn rebuild_to(&self, bytes: &[u8], replace: &BTreeMap<usize, Vec<u8>>, out: &mut impl Write) -> Result<()> {
        if let Some(&bad) = replace.keys().find(|&&i| i >= self.entries.len()) {
            bail!("{}", trf!("没有第 {bad} 个成员", "no member #{bad}"));
        }
        let stride = self.name_len + 8;
        let table_end = HEADER + self.row(self.entries.len()) * stride;
        let orig = bytes.get(..table_end).context(tr!("INT 索引不完整", "truncated INT index"))?;
        let mut table = orig.to_vec();

        // 数据按物理顺序排，成员之间原有的间隔（索引行副本等）保持原长度。
        let mut order: Vec<usize> = (0..self.entries.len()).collect();
        order.sort_by_key(|&i| (self.entries[i].offset, self.entries[i].size));
        let (mut old_end, mut new_end) = (table_end as u64, table_end as u64);
        for &i in &order {
            let entry = &self.entries[i];
            let gap = entry
                .offset
                .checked_sub(old_end)
                .with_context(|| trf!("成员 {} 与前一个成员的数据重叠，无法重封", "member {} overlaps the previous one; cannot rebuild", entry.name))?;
            let offset = new_end + gap;
            let size = match replace.get(&i) {
                Some(data) => u32::try_from(data.len()).ok().with_context(|| trf!("成员 {} 超过 4 GB", "member {} exceeds 4 GB", entry.name))?,
                None => entry.size,
            };
            if (offset, size) != (entry.offset, entry.size) {
                let offset = u32::try_from(offset).ok().context(tr!("INT 超过 4 GB", "INT exceeds 4 GB"))?;
                let row = self.row(i);
                let at = HEADER + row * stride + self.name_len;
                table[at..at + 8].copy_from_slice(&encode_location(offset, size, row, self.cipher.as_ref())?);
            }
            old_end = entry.offset + u64::from(entry.size);
            new_end = offset + u64::from(size);
        }

        let row_of = |r: usize| HEADER + r * stride..HEADER + (r + 1) * stride;
        // 间隔开头可能是上一行的副本（加密），结尾可能是本行的副本（明文）：与原行相同就换成新行。
        let write_gap = |out: &mut dyn Write, gap: &[u8], head: Option<usize>, tail: Option<usize>| -> std::io::Result<()> {
            let (mut start, mut end) = (0, gap.len());
            let head = head.filter(|&r| gap.len() >= stride && gap[..stride] == orig[row_of(r)]);
            if head.is_some() {
                start = stride;
            }
            let tail = tail.filter(|&r| end - start >= stride && gap[end - stride..] == orig[row_of(r)]);
            if tail.is_some() {
                end -= stride;
            }
            if let Some(r) = head {
                out.write_all(&table[row_of(r)])?;
            }
            out.write_all(&gap[start..end])?;
            if let Some(r) = tail {
                out.write_all(&table[row_of(r)])?;
            }
            Ok(())
        };

        out.write_all(&table)?;
        let mut pos = table_end;
        let mut prev = self.encrypted().then_some(0);
        for &i in &order {
            let entry = &self.entries[i];
            let start = entry.offset as usize;
            write_gap(out, &bytes[pos..start], prev, Some(self.row(i)))?;
            match replace.get(&i) {
                Some(data) => {
                    let mut data = data.clone();
                    if let Some(cipher) = &self.cipher {
                        encipher(cipher, &mut data);
                    }
                    out.write_all(&data)?;
                }
                None => out.write_all(member_bytes(bytes, entry)?)?,
            }
            pos = start + entry.size as usize;
            prev = Some(self.row(i));
        }
        write_gap(out, &bytes[pos..], prev, None)?;
        Ok(())
    }

    /// 新建封包。名字里的 `/` 换成 `\`；加密布局必须给名字密钥。
    pub fn build(members: &[(String, Vec<u8>)], layout: Layout, key: Option<NameKey>) -> Result<Vec<u8>> {
        let seed = match layout {
            Layout::Plain => None,
            Layout::Encrypted { seed } => Some(seed),
        };
        let cipher = seed.map(file_cipher).transpose()?;
        let sources: Vec<MemberSource<'_>> = members.iter().map(|(name, data)| MemberSource::Plain { name, data }).collect();
        let cap: usize = HEADER + (members.len() + 2) * STRIDE + members.iter().map(|(_, d)| d.len() + STRIDE).sum::<usize>();
        let mut out = Vec::with_capacity(cap);
        Self::write_int_to(seed, key, cipher.as_ref(), &[], &sources, &mut out)?;
        Ok(out)
    }

    /// 序列化封包索引元数据到字节，用于本地缓存池（`cache/engine/cs/index`）。
    pub fn to_cache_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(18 + self.entries.len() * 48);
        out.push(u8::from(self.seed.is_some()));
        out.extend(self.seed.unwrap_or(0).to_le_bytes());
        out.push(u8::from(self.key.is_some()));
        out.extend(self.key.map_or(0, |k| k.0).to_le_bytes());
        out.extend((self.name_len as u32).to_le_bytes());
        out.extend((self.entries.len() as u32).to_le_bytes());
        for e in &self.entries {
            let nb = e.name.as_bytes();
            out.extend((nb.len() as u32).to_le_bytes());
            out.extend_from_slice(nb);
            out.extend((e.raw_name.len() as u32).to_le_bytes());
            out.extend_from_slice(&e.raw_name);
            out.extend(e.offset.to_le_bytes());
            out.extend(e.size.to_le_bytes());
        }
        out
    }

    /// 从缓存字节恢复索引元数据，并校验所有成员偏移均在 `file_len` 范围内。
    pub fn from_cache_bytes(raw: &[u8], file_len: usize) -> Option<Self> {
        let mut pos = 0usize;
        let take = |pos: &mut usize, n: usize| -> Option<&[u8]> {
            let end = pos.checked_add(n)?;
            let slice = raw.get(*pos..end)?;
            *pos = end;
            Some(slice)
        };
        let has_seed = *take(&mut pos, 1)?.first()?;
        let seed_v = u32::from_le_bytes(take(&mut pos, 4)?.try_into().ok()?);
        let seed = (has_seed != 0).then_some(seed_v);
        let has_key = *take(&mut pos, 1)?.first()?;
        let key_v = u32::from_le_bytes(take(&mut pos, 4)?.try_into().ok()?);
        let key = (has_key != 0).then_some(NameKey(key_v));
        let name_len = u32::from_le_bytes(take(&mut pos, 4)?.try_into().ok()?) as usize;
        let count = u32::from_le_bytes(take(&mut pos, 4)?.try_into().ok()?) as usize;
        let cipher = seed.map(file_cipher).transpose().ok()?;
        let mut entries = Vec::with_capacity(count.min(1 << 20));
        for _ in 0..count {
            let nlen = u32::from_le_bytes(take(&mut pos, 4)?.try_into().ok()?) as usize;
            let name = std::str::from_utf8(take(&mut pos, nlen)?).ok()?.to_owned();
            let rlen = u32::from_le_bytes(take(&mut pos, 4)?.try_into().ok()?) as usize;
            let raw_name = take(&mut pos, rlen)?.to_vec();
            let offset = u64::from_le_bytes(take(&mut pos, 8)?.try_into().ok()?);
            let size = u32::from_le_bytes(take(&mut pos, 4)?.try_into().ok()?);
            if offset.checked_add(u64::from(size))? > file_len as u64 {
                return None;
            }
            entries.push(Entry { name, raw_name, offset, size });
        }
        if pos != raw.len() {
            return None;
        }
        Some(Self { entries, seed, key, name_len, cipher })
    }

    /// 流式添加或覆盖一个成员并直接写到 `out`：未改动成员直接原样拷贝原始加密字节，
    /// 仅对新增/覆盖成员做 Blowfish 加密，大封包不必整份解压或留在内存。
    pub fn add_member_to(&self, bytes: &[u8], name: &str, data: &[u8], out: &mut impl Write) -> Result<()> {
        let target = name.replace('/', "\\");
        let mut sources = Vec::with_capacity(self.entries.len() + 1);
        let mut replaced = false;
        for e in &self.entries {
            if e.name.replace('/', "\\").eq_ignore_ascii_case(&target) {
                sources.push(MemberSource::Plain { name: &e.name, data });
                replaced = true;
            } else {
                sources.push(MemberSource::Raw { name: &e.name, entry: e });
            }
        }
        if !replaced {
            sources.push(MemberSource::Plain { name: &target, data });
        }
        self.write_sources_to(bytes, &sources, out)
    }

    /// 添加或覆盖一个成员并重建封包（保留原加密布局与密钥）。
    pub fn add_member(&self, bytes: &[u8], name: &str, data: Vec<u8>) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(bytes.len().saturating_add(data.len()).saturating_add(STRIDE * 2));
        self.add_member_to(bytes, name, &data, &mut out)?;
        Ok(out)
    }

    /// 流式删除指定下标的成员并直接写到 `out`：保留其余成员的原始加密字节，只重算索引与行副本。
    pub fn delete_member_to(&self, bytes: &[u8], index: usize, out: &mut impl Write) -> Result<()> {
        ensure!(index < self.entries.len(), "{}", trf!("没有第 {index} 个成员", "no member #{index}"));
        let mut sources = Vec::with_capacity(self.entries.len().saturating_sub(1));
        for (i, e) in self.entries.iter().enumerate() {
            if i != index {
                sources.push(MemberSource::Raw { name: &e.name, entry: e });
            }
        }
        self.write_sources_to(bytes, &sources, out)
    }

    /// 删除指定下标的成员并重建封包（保留原加密布局与密钥）。
    pub fn delete_member(&self, bytes: &[u8], index: usize) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(bytes.len());
        self.delete_member_to(bytes, index, &mut out)?;
        Ok(out)
    }

    /// 流式替换指定下标的成员并直接写到 `out`（未改动成员原样拷贝原始字节）。
    pub fn replace_member_to(&self, bytes: &[u8], index: usize, data: &[u8], out: &mut impl Write) -> Result<()> {
        ensure!(index < self.entries.len(), "{}", trf!("没有第 {index} 个成员", "no member #{index}"));
        let mut sources = Vec::with_capacity(self.entries.len());
        for (i, e) in self.entries.iter().enumerate() {
            if i == index {
                sources.push(MemberSource::Plain { name: &e.name, data });
            } else {
                sources.push(MemberSource::Raw { name: &e.name, entry: e });
            }
        }
        self.write_sources_to(bytes, &sources, out)
    }

    /// 替换指定下标的成员并重建封包（保留原加密布局与密钥）。
    #[cfg(test)]
    pub fn replace_member(&self, bytes: &[u8], index: usize, data: &[u8]) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(bytes.len());
        self.replace_member_to(bytes, index, data, &mut out)?;
        Ok(out)
    }

    /// 按成员来源列表流式写出完整 INT 封包：未改动成员直接拷贝原封包中已加密字节切片，新增/改动成员分块加密写出。
    fn write_sources_to(&self, bytes: &[u8], sources: &[MemberSource<'_>], out: &mut impl Write) -> Result<()> {
        Self::write_int_to(self.seed, self.key, self.cipher.as_ref(), bytes, sources, out)
    }

    fn write_int_to(
        seed: Option<u32>, key: Option<NameKey>, cipher: Option<&BlowfishLE>, bytes: &[u8], sources: &[MemberSource<'_>], out: &mut impl Write,
    ) -> Result<()> {
        let name_key = match seed {
            Some(_) => Some(key.context(tr!("加密封包需要名字密钥", "an encrypted archive needs a name key"))?),
            None => None,
        };
        let first = usize::from(seed.is_some());
        let count = sources.len() + first;
        let table_end = HEADER + count * STRIDE;
        let mut table = vec![0u8; table_end];
        table[..4].copy_from_slice(b"KIF\0");
        table[4..8].copy_from_slice(&u32::try_from(count).ok().context(tr!("成员太多", "too many members"))?.to_le_bytes());
        if let Some(seed) = seed {
            let row = &mut table[HEADER..HEADER + STRIDE];
            row[..KEY_MARKER.len()].copy_from_slice(KEY_MARKER);
            row[64..68].copy_from_slice(&key::first_mt(seed).max(1).to_le_bytes());
            row[68..72].copy_from_slice(&seed.to_le_bytes());
        }

        let mut seen = HashSet::with_capacity(sources.len());
        let mut offset = table_end as u64;
        for (i, src) in sources.iter().enumerate() {
            let row = i + first;
            let name = src.name().replace('/', "\\");
            ensure!(!name.is_empty(), tr!("成员名为空", "empty member name"));
            ensure!(!name.eq_ignore_ascii_case("__key__.dat"), trf!("成员名 {name} 是保留名", "member name {name} is reserved"));
            ensure!(seen.insert(name.to_lowercase()), trf!("成员名重复：{name}", "duplicate member name: {name}"));
            let mut raw = text::encode(&name, Codepage::Cp932)?;
            ensure!(raw.len() < NAME_LEN && !raw.contains(&0), trf!("成员名 {name} 超过 {} 字节", "member name {name} exceeds {} bytes", NAME_LEN - 1));
            if let Some(NameKey(k)) = name_key {
                encipher_name(&mut raw, name_shift(key::first_mt(k.wrapping_add(row as u32))));
            }
            let size = match src {
                MemberSource::Raw { entry, .. } => {
                    // 提前校验原封包切片范围，避免写了一半才出错。
                    let _ = member_bytes(bytes, entry)?;
                    entry.size
                }
                MemberSource::Plain { data, .. } => {
                    u32::try_from(data.len()).ok().with_context(|| trf!("成员 {name} 超过 4 GB", "member {name} exceeds 4 GB"))?
                }
            };
            offset += STRIDE as u64;
            let off = u32::try_from(offset).ok().context(tr!("INT 超过 4 GB", "INT exceeds 4 GB"))?;
            let at = HEADER + row * STRIDE;
            table[at..at + raw.len()].copy_from_slice(&raw);
            table[at + NAME_LEN..at + STRIDE].copy_from_slice(&encode_location(off, size, row, cipher)?);
            offset += u64::from(size);
        }

        out.write_all(&table)?;
        // 分块加密缓冲（必须是 8 的倍数，使整块边界与整份加密一致，尾部不足 8 字节保持明文）。
        const CHUNK: usize = 64 * 1024;
        let mut enc_buf = Vec::new();
        for (i, src) in sources.iter().enumerate() {
            let echo = if seed.is_some() { i } else { i + first };
            out.write_all(&table[HEADER + echo * STRIDE..][..STRIDE])?;
            match src {
                MemberSource::Raw { entry, .. } => {
                    out.write_all(member_bytes(bytes, entry)?)?;
                }
                MemberSource::Plain { data, .. } => {
                    if let Some(c) = cipher {
                        for chunk in data.chunks(CHUNK) {
                            enc_buf.clear();
                            enc_buf.extend_from_slice(chunk);
                            encipher(c, &mut enc_buf);
                            out.write_all(&enc_buf)?;
                        }
                    } else {
                        out.write_all(data)?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// 流式重建封包时的成员数据来源。
enum MemberSource<'a> {
    /// 原封包中未改动的成员（加密封包中已是密文，直接原样拷贝）。
    Raw { name: &'a str, entry: &'a Entry },
    /// 新增或替换的明文数据（加密封包写出时按块加密）。
    Plain { name: &'a str, data: &'a [u8] },
}

impl<'a> MemberSource<'a> {
    fn name(&self) -> &'a str {
        match self {
            MemberSource::Raw { name, .. } | MemberSource::Plain { name, .. } => name,
        }
    }
}

/// 成员开头至多 16 字节（已解密），认内容签名用。
fn member_head(bytes: &[u8], entry: &Entry, cipher: Option<&BlowfishLE>) -> Result<Vec<u8>> {
    let mut head = member_bytes(bytes, entry)?[..(entry.size as usize).min(16)].to_vec();
    if let Some(cipher) = cipher {
        decipher(cipher, &mut head);
    }
    Ok(head)
}

fn member_bytes<'a>(bytes: &'a [u8], entry: &Entry) -> Result<&'a [u8]> {
    let start = entry.offset as usize;
    bytes.get(start..start + entry.size as usize).with_context(|| trf!("成员 {} 超出文件范围", "member {} is outside the file", entry.name))
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    crate::io::u32_at(bytes, at).context(tr!("INT 索引不完整", "truncated INT index"))
}

fn cstr(bytes: &[u8]) -> &[u8] {
    bytes.split(|&b| b == 0).next().unwrap_or_default()
}

fn file_cipher(seed: u32) -> Result<BlowfishLE> {
    BlowfishLE::new_from_slice(&key::first_mt(seed).to_le_bytes()).map_err(|e| anyhow::anyhow!("Blowfish: {e}"))
}

/// 整 8 字节块解密，尾部不足一块的保持原样。
fn decipher(cipher: &BlowfishLE, data: &mut [u8]) {
    for block in data.as_chunks_mut::<8>().0 {
        cipher.decrypt_block(block.into());
    }
}

fn encipher(cipher: &BlowfishLE, data: &mut [u8]) {
    for block in data.as_chunks_mut::<8>().0 {
        cipher.encrypt_block(block.into());
    }
}

fn decode_location(field: &[u8], row: usize, cipher: Option<&BlowfishLE>) -> Result<(u32, u32)> {
    let mut loc = <[u8; 8]>::try_from(field)?;
    if let Some(cipher) = cipher {
        let adjusted = u32_at(&loc, 0)?.wrapping_add(row as u32);
        loc[..4].copy_from_slice(&adjusted.to_le_bytes());
        cipher.decrypt_block((&mut loc).into());
    }
    Ok((u32_at(&loc, 0)?, u32_at(&loc, 4)?))
}

fn encode_location(offset: u32, size: u32, row: usize, cipher: Option<&BlowfishLE>) -> Result<[u8; 8]> {
    let mut loc = [0u8; 8];
    loc[..4].copy_from_slice(&offset.to_le_bytes());
    loc[4..].copy_from_slice(&size.to_le_bytes());
    if let Some(cipher) = cipher {
        cipher.encrypt_block((&mut loc).into());
        let adjusted = u32_at(&loc, 0)?.wrapping_sub(row as u32);
        loc[..4].copy_from_slice(&adjusted.to_le_bytes());
    }
    Ok(loc)
}

/// 名字轮换的起点：MT 首字四个字节之和的低 8 位。
fn name_shift(word: u32) -> usize {
    word.to_le_bytes().iter().fold(0u8, |sum, &b| sum.wrapping_add(b)) as usize
}

fn encipher_name(name: &mut [u8], shift: usize) {
    for (i, byte) in name.iter_mut().enumerate() {
        let j = usize::from(NAME_POS[usize::from(*byte)]);
        if j < 52 {
            *byte = NAME_ALPHABET[(51 - j + shift + i) % 52];
        }
    }
}

fn decipher_name(name: &mut [u8], shift: usize) {
    decipher_name_at(name, shift, 0);
}

/// `start` 是 `name[0]` 在完整名字里的位置（只解后缀时用）。
fn decipher_name_at(name: &mut [u8], shift: usize, start: usize) {
    for (i, byte) in name.iter_mut().enumerate() {
        let j = usize::from(NAME_POS[usize::from(*byte)]);
        if j < 52 {
            let k = (j + 52 - (shift + start + i) % 52) % 52;
            *byte = NAME_ALPHABET[51 - k];
        }
    }
}

#[cfg(test)]
mod tests;
