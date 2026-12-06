//! 找名字时每个成员抽出的候选字串：按内容头前 64 字节认种类，只读出得了候选的成员，图、声音只读放文字的那几块；
//! 抽出来的按（封包大小、修改时间、成员在封包里的位置）缓存在本地缓存池，再找的时候不用再读。
//!
//! 缓存：`cache/engine/krkr/names/drawn/<封包大小>-<修改时间>.<VERSION>.bin`（十六进制），一个封包一个文件，附带源封包路径信封以便对应游戏删除时自动回收；成员按数据的位置找，
//! 大小和 Adler-32 也对上才用（内容变了就重新抽）。格式：`VNKD`、个数，每项是位置 u64、大小 u64、Adler-32 u32、
//! 是不是图层表 u8、以及三段字串表（字串、宏式子/调用链、拼接模板/后缀；每段个数 u32，各字串 UTF-8 长度 u32 + 内容），都是小端。

use std::collections::{BTreeSet, HashMap};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};

use crate::io::Reader;
use crate::xp3::{Archive, EntryFilter};

/// 一个成员里抽出的候选字串（和成员叫什么无关的部分）。`table`：它是图层表，图名要按表自己的名字再算
/// （名字认出来以后再读一次，[`super::table_names`]）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Drawn {
    pub strings: Vec<String>,
    pub table: bool,
    /// KAG 宏里用参数拼的式子与宏间调用链（[`super::macros`]）：调用处可能在别的剧本里，读完全部成员再代入。
    pub macros: Vec<String>,
    /// 跨文件拼接模板（`前缀\x1f后缀`）与脚本引号内短 `_后缀` 字面值（`\x1e_后缀`）。
    pub patterns: Vec<String>,
}

/// 读多少（按内容头认的种类）：脚本、表、文本读全部；TLG0 只读尾部附加块；PSB 只流式读头与字串表；
/// PNG 只读 `tEXt`、`zTXt`、`iTXt` 块；Ogg、Opus 只读到第二个包（注释包）为止；别的图、WAV、影片、字体不读。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    No,
    Tlg0,
    Psb,
    Png,
    Ogg,
    Whole,
}

pub fn how(head: &[u8]) -> How {
    use crate::images::Format;
    use crate::ops::Kind;
    match crate::ops::detect(head) {
        Kind::Tjs2 | Kind::DataPack | Kind::Text => How::Whole,
        Kind::Psb => How::Psb,
        // 未识别的二进制（.l2d ZIP、.moc3、字体、KTX、PE/DLL 等）若前 64 字节含 NUL 或已知二进制头，
        // `names::decodings` 必直接返回空，无需整文件解压与 Hxv4 解密后再丢弃。
        Kind::Other => {
            if head.is_empty()
                || head.contains(&0)
                || head.starts_with(b"PK\x03\x04")
                || head.starts_with(b"MOC3")
                || head.starts_with(b"OTTO")
                || head.starts_with(b"wOFF")
                || head.starts_with(b"wOF2")
                || head.starts_with(b"\xABKTX")
                || head.starts_with(b"MZ")
                || head.starts_with(b"RIFF")
            {
                How::No
            } else {
                How::Whole
            }
        }
        Kind::Image(Format::Png) => How::Png,
        Kind::Image(Format::Tlg) if head.starts_with(b"TLG0.0\0sds\x1a") => How::Tlg0,
        Kind::Ogg | Kind::Opus => How::Ogg,
        _ => How::No,
    }
}

/// Ogg 的注释最多读多少字节（封面图那样的大注释只看开头）。
const OGG_LIMIT: usize = 64 << 10;

/// 读满 `dst` 或遇 EOF 返回 `false`。
fn read_full(r: &mut impl std::io::Read, mut dst: &mut [u8]) -> std::io::Result<bool> {
    while !dst.is_empty() {
        match r.read(dst) {
            Ok(0) => return Ok(false),
            Ok(n) => dst = &mut dst[n..],
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

/// 抽一个成员的字串。读不出（Adler-32 不对等）是错。
pub fn draw(arc: &Archive, i: usize) -> Result<Drawn> {
    let filter = arc.entry_filter(i)?;
    // 未压缩成员一次预读 512 B（与 64 B 同处单个 4 KB 页），使绝大多数 OGG 语音单次读完无需二次取页与重复解密。
    let head_len = if arc.entry(i)?.packed() { 64 } else { 512 };
    let head = arc.peek_with(i, head_len, &filter)?;
    Ok(match how(&head) {
        How::No => Drawn::default(),
        How::Tlg0 => {
            let Some(len_bytes) = head.get(11..15).and_then(|b| <[u8; 4]>::try_from(b).ok()) else {
                return Ok(Drawn::default());
            };
            let tail_at = 15u64 + u64::from(u32::from_le_bytes(len_bytes));
            let size = arc.entry(i)?.size;
            if tail_at >= size {
                return Ok(Drawn::default());
            }
            let tail_len = usize::try_from(size - tail_at)?;
            let tail = if arc.entry(i)?.packed() {
                let mut r = arc.entry_reader(i, &filter)?;
                if r.skip(tail_at)? < tail_at {
                    return Ok(Drawn::default());
                }
                let mut buf = Vec::with_capacity(tail_len.min(1 << 20));
                r.read_to_end(&mut buf)?;
                buf
            } else {
                let mut whole = None;
                arc.peek_at_with(i, tail_at, tail_len, &filter, &mut whole)?
            };
            let strings = match crate::tlg::tags_from_chunks(&tail) {
                Ok(tags) => super::words(&tags.into_iter().flat_map(|(k, v)| [k, v]).collect::<Vec<_>>()),
                Err(_) => Vec::new(),
            };
            Drawn { strings, ..Drawn::default() }
        }
        How::Psb => {
            if head.starts_with(b"mzs\0") {
                return Ok(Drawn::default());
            }
            let size = arc.entry(i)?.size;
            let r = arc.entry_reader(i, &filter)?;
            let mut out = BTreeSet::new();
            if let Ok(list) = crate::psb::strings_only_from_reader(r, size) {
                for s in list {
                    super::embedded_files(&s, &mut out);
                    out.insert(s);
                }
            }
            Drawn { strings: out.into_iter().collect(), ..Drawn::default() }
        }
        How::Png => {
            let entry = arc.entry(i)?;
            let packed = entry.packed();
            let size = entry.size;
            let mut r = arc.entry_reader(i, &filter)?;
            if r.skip(8)? < 8 {
                return Ok(Drawn::default());
            }
            let mut buf = b"\x89PNG\r\n\x1a\n".to_vec();
            let mut hdr = [0u8; 8];
            let mut kw_probe = [0u8; 32];
            let mut first_idat_len: Option<u64> = None;
            loop {
                if !read_full(&mut r, &mut hdr)? {
                    break;
                }
                let [a, b, c, d, k0, k1, k2, k3] = hdr;
                let len = u64::from(u32::from_be_bytes([a, b, c, d]));
                let kind = [k0, k1, k2, k3];
                if matches!(&kind, b"tEXt" | b"zTXt" | b"iTXt") {
                    // 先窥视前 32 字节关键字，直接跳过大体积 Photoshop XMP / Raw profile 等无关元数据块，零缓冲零解压。
                    let probe_len = usize::try_from(len.min(kw_probe.len() as u64)).unwrap_or(0);
                    let probe = &mut kw_probe[..probe_len];
                    if !read_full(&mut r, probe)? {
                        break;
                    }
                    let rest_len = len - probe_len as u64;
                    if super::meta::is_noise_png_keyword(probe) {
                        let Some(skip_len) = rest_len.checked_add(4) else { break };
                        if r.skip(skip_len)? < skip_len {
                            break;
                        }
                        continue;
                    }
                    let cap = usize::try_from(rest_len.min(r.remaining()))?;
                    buf.extend_from_slice(&hdr);
                    buf.extend_from_slice(probe);
                    let start = buf.len();
                    buf.reserve(cap);
                    r.by_ref().take(rest_len).read_to_end(&mut buf)?;
                    let got = buf.len() - start;
                    buf.extend([0; 4]);
                    if (got as u64) < rest_len || r.skip(4)? < 4 {
                        break;
                    }
                } else {
                    if &kind == b"IEND" {
                        break;
                    }
                    // PNG 规范规定全部 IDAT 块必须连续排列（中间不可插入文本块）。对未压缩的大体积多 IDAT PNG，
                    // 遇到第二个 IDAT 时直接读取文件尾部并反向 CRC-32 校验至最后一个 IDAT：
                    // 校验成功即数学保证已收集全部 IDAT 后文本块，跳过中间数百个 8–16 KB IDAT 块，避免数万次冷盘随机缺页；
                    // 若尾窗未能校验到最后一个 IDAT（例如畸形文件或超大尾部块），则无缝退回顺序扫描，保持 100% 无损等价。
                    if &kind == b"IDAT" {
                        if let Some(idat_sz) = first_idat_len {
                            if !packed
                                && r.remaining() > (64 << 10)
                                && let Some(tail_chunks) = png_tail_text(arc, i, &filter, size, r.pos(), idat_sz)?
                            {
                                buf.extend_from_slice(&tail_chunks);
                                break;
                            }
                        } else {
                            first_idat_len = Some(len);
                        }
                    }
                    let Some(skip_len) = len.checked_add(4) else { break };
                    if r.skip(skip_len)? < skip_len {
                        break;
                    }
                }
            }
            Drawn { strings: super::words(&super::meta::png_text(&buf)), ..Drawn::default() }
        }
        How::Ogg => Drawn { strings: super::words(&super::meta::ogg_comments(&ogg_packets_with_head(arc, i, &head, &filter)?)), ..Drawn::default() },
        How::Whole => super::strings(&arc.read_with_filter(i, &filter)?),
    })
}

/// 读取未压缩多 `IDAT` PNG 的末尾窗口并从 `IEND` 反向做 CRC-32 块链校验，直到命中最后一个 `IDAT` 块。
/// 校验成功时返回全部非噪声的后置 `tEXt`/`zTXt`/`iTXt` 原始块字节（按原顺序）；
/// 未能确认完整尾链时返回 `None`，由调用方无缝退回顺序扫描。
fn png_tail_text(arc: &Archive, i: usize, filter: &EntryFilter, size: u64, cur_pos: u64, first_idat_len: u64) -> Result<Option<Vec<u8>>> {
    const IEND_CHUNK: &[u8; 12] = b"\x00\x00\x00\x00IEND\xae\x42\x60\x82";
    let min_last_idat = cur_pos.saturating_sub(8);
    let want = first_idat_len.saturating_add(16 << 10).clamp(16 << 10, 128 << 10);
    let max_span = size.saturating_sub(min_last_idat);
    let tail_len = usize::try_from(want.min(max_span)).unwrap_or(0);
    if tail_len < 24 {
        return Ok(None);
    }
    let tail_at = size - tail_len as u64;
    let mut whole = None;
    let tail = arc.peek_at_with(i, tail_at, tail_len, filter, &mut whole)?;
    if !tail.ends_with(IEND_CHUNK) {
        return Ok(None);
    }
    let mut end = tail.len() - IEND_CHUNK.len();
    let mut kept_rev: Vec<&[u8]> = Vec::new();
    let mut verified_idat = false;
    while end >= 12 {
        let mut matched = None;
        for p in (0..=end - 12).rev() {
            let Some(len_bytes) = tail.get(p..p + 4).and_then(|b| <[u8; 4]>::try_from(b).ok()) else {
                continue;
            };
            let len = u32::from_be_bytes(len_bytes) as usize;
            if p.checked_add(12).and_then(|v| v.checked_add(len)) != Some(end) {
                continue;
            }
            let Some(kind) = tail.get(p + 4..p + 8) else { continue };
            if !kind.iter().all(u8::is_ascii_alphabetic) {
                continue;
            }
            let Some(crc_bytes) = tail.get(end - 4..end).and_then(|b| <[u8; 4]>::try_from(b).ok()) else {
                continue;
            };
            let Some(checked_slice) = tail.get(p + 4..end - 4) else { continue };
            let mut crc = flate2::Crc::new();
            crc.update(checked_slice);
            if crc.sum() == u32::from_be_bytes(crc_bytes) {
                matched = Some((p, kind));
                break;
            }
        }
        let Some((p, kind)) = matched else { break };
        if kind == b"IDAT" {
            verified_idat = true;
            break;
        }
        if matches!(kind, b"tEXt" | b"zTXt" | b"iTXt")
            && let Some(body) = tail.get(p + 8..end - 4)
        {
            let probe = body.get(..body.len().min(32)).unwrap_or_default();
            if !super::meta::is_noise_png_keyword(probe)
                && let Some(raw) = tail.get(p..end)
            {
                kept_rev.push(raw);
            }
        }
        end = p;
    }
    if !verified_idat {
        return Ok(None);
    }
    let mut out = Vec::new();
    for chunk in kept_rev.into_iter().rev() {
        out.extend_from_slice(chunk);
    }
    Ok(Some(out))
}

/// 从已读取的前缀缓冲解析 Ogg 开头的两个包；返回 `(包数据, 是否已结束无需继续读)`。
fn ogg_packets_from_slice(buf: &[u8], eof: bool) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let (mut at, mut packets) = (0usize, 0usize);
    while packets < 2 && out.len() < OGG_LIMIT {
        let Some(h) = buf.get(at..at + 27) else {
            out.truncate(OGG_LIMIT);
            return (out, eof);
        };
        if !h.starts_with(b"OggS") {
            out.truncate(OGG_LIMIT);
            return (out, true);
        }
        let n = usize::from(h[26]);
        let Some(lacing) = buf.get(at + 27..at + 27 + n) else {
            out.truncate(OGG_LIMIT);
            return (out, eof);
        };
        let body: usize = lacing.iter().map(|&l| usize::from(l)).sum();
        let data_start = at + 27 + n;
        let data = match buf.get(data_start..data_start + body) {
            Some(d) => d,
            None if eof => buf.get(data_start..).unwrap_or_default(),
            None => {
                out.truncate(OGG_LIMIT);
                return (out, false);
            }
        };
        let mut pos = 0usize;
        for &l in lacing {
            let len = usize::from(l);
            out.extend_from_slice(data.get(pos..pos + len).unwrap_or_default());
            pos += len;
            if l < 255 {
                packets += 1;
                if packets == 2 {
                    break;
                }
            }
        }
        if data.len() < body {
            break;
        }
        at = data_start + body;
    }
    out.truncate(OGG_LIMIT);
    (out, true)
}

/// Ogg 开头的两个包（Vorbis 的识别包和注释包、Opus 的 `OpusHead` 和 `OpusTags`）连起来，页头去掉。
#[cfg(test)]
fn ogg_packets(arc: &Archive, i: usize, filter: &EntryFilter) -> Result<Vec<u8>> {
    ogg_packets_with_head(arc, i, &[], filter)
}

fn ogg_packets_with_head(arc: &Archive, i: usize, head: &[u8], filter: &EntryFilter) -> Result<Vec<u8>> {
    const INITIAL: usize = 4096;
    const EXTENDED: usize = OGG_LIMIT + 4096;
    let size = arc.entry(i)?.size;
    if head.len() >= 64 {
        let eof = (head.len() as u64) >= size;
        let (out, done) = ogg_packets_from_slice(head, eof);
        if done {
            return Ok(out);
        }
    }
    let buf = arc.peek_with(i, INITIAL, filter)?;
    let eof = buf.len() < INITIAL || (buf.len() as u64) >= size;
    let (out, done) = ogg_packets_from_slice(&buf, eof);
    if done {
        return Ok(out);
    }
    let buf = arc.peek_with(i, EXTENDED, filter)?;
    let eof = buf.len() < EXTENDED || (buf.len() as u64) >= size;
    let (out, done) = ogg_packets_from_slice(&buf, eof);
    if done {
        return Ok(out);
    }
    let mut r = arc.entry_reader(i, filter)?;
    let mut out = Vec::new();
    let mut packets = 0usize;
    let mut h = [0u8; 27];
    let mut lacing = [0u8; 255];
    while packets < 2 && out.len() < OGG_LIMIT {
        if !read_full(&mut r, &mut h)? || !h.starts_with(b"OggS") {
            break;
        }
        let n = usize::from(h[26]);
        let lac = &mut lacing[..n];
        if !read_full(&mut r, lac)? {
            break;
        }
        let body: usize = lac.iter().map(|&l| usize::from(l)).sum();
        let mut data = Vec::with_capacity(body);
        r.by_ref().take(body as u64).read_to_end(&mut data)?;
        let mut pos = 0usize;
        for &l in lac.iter() {
            let len = usize::from(l);
            out.extend_from_slice(data.get(pos..pos + len).unwrap_or_default());
            pos += len;
            if l < 255 {
                packets += 1;
                if packets == 2 {
                    break;
                }
            }
        }
        if data.len() < body {
            break;
        }
    }
    out.truncate(OGG_LIMIT);
    Ok(out)
}

/// 缓存的版本：抽法改了就提高，旧的不读。
const VERSION: u32 = 3;
const MAGIC: &[u8; 4] = b"VNKD";

/// 一个封包的缓存：成员数据的位置 → (大小, Adler-32, 抽出的)。
#[derive(Default)]
pub struct Memo {
    path: Option<PathBuf>,
    source: Option<PathBuf>,
    old: HashMap<u64, (u64, u32, Drawn)>,
    dirty: bool,
}

impl Memo {
    /// 读封包 `arc` 的缓存（`dir` 是缓存目录；None 时不读不写）。缓存文件坏了是错。
    pub fn load(arc: &Archive, dir: Option<&Path>) -> Result<Self> {
        let Some(dir) = dir else { return Ok(Self::default()) };
        let meta = std::fs::metadata(&arc.path).with_context(|| arc.path.display().to_string())?;
        let time = meta.modified()?.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = dir.join("drawn").join(format!("{:x}-{time:x}.{VERSION}.bin", meta.len()));
        let old = match std::fs::read(&path) {
            Ok(b) => parse(vnab_core::cache::unwrap_source(&b))
                .with_context(|| trf!("名字恢复的字串缓存 {} 已损坏：删掉它重来", "the string cache {} is damaged: delete it", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => return Err(anyhow::Error::from(e).context(path.display().to_string())),
        };
        Ok(Self { path: Some(path), source: Some(arc.path.clone()), old, dirty: false })
    }

    /// 缓存里这个成员抽出的（位置、大小、Adler-32 都对上才算）。
    pub fn get(&self, arc: &Archive, i: usize) -> Option<&Drawn> {
        let e = arc.entries.get(i)?;
        let (size, adler, d) = self.old.get(&arc.data_offset(i))?;
        (*size == e.size && *adler == e.adler).then_some(d)
    }

    pub fn put(&mut self, arc: &Archive, i: usize, d: Drawn) {
        let Some(e) = arc.entries.get(i) else { return };
        self.old.insert(arc.data_offset(i), (e.size, e.adler, d));
        self.dirty = true;
    }

    /// 有新的就写回（先写临时文件再换上）。
    pub fn save(&self) -> Result<()> {
        let Some(path) = self.path.as_ref().filter(|_| self.dirty) else { return Ok(()) };
        let mut keys: Vec<&u64> = self.old.keys().collect();
        keys.sort_unstable();
        let mut b = MAGIC.to_vec();
        b.extend(u32::try_from(keys.len())?.to_le_bytes());
        for k in keys {
            let (size, adler, d) = &self.old[k];
            b.extend(k.to_le_bytes());
            b.extend(size.to_le_bytes());
            b.extend(adler.to_le_bytes());
            b.push(u8::from(d.table));
            for list in [&d.strings, &d.macros, &d.patterns] {
                b.extend(u32::try_from(list.len())?.to_le_bytes());
                for s in list {
                    b.extend(u32::try_from(s.len())?.to_le_bytes());
                    b.extend(s.as_bytes());
                }
            }
        }
        let out = match &self.source {
            Some(src) => vnab_core::cache::wrap_source(src, &b),
            None => b,
        };
        vnab_kit::incremental::atomic_write(path, |tmp| crate::fsx::write(tmp, &out))
    }
}

fn parse(b: &[u8]) -> Result<HashMap<u64, (u64, u32, Drawn)>> {
    let mut r = Reader::new(b);
    ensure!(&r.array::<4>()? == MAGIC, "{}", tr!("名称缓存文件头无效", "invalid name cache magic"));
    let n = r.u32()?;
    let mut out = HashMap::new();
    for _ in 0..n {
        let (at, size, adler) = (r.u64()?, r.u64()?, r.u32()?);
        let table = match r.u8()? {
            0 => false,
            1 => true,
            x => bail!("table flag {x}"),
        };
        let mut lists = [Vec::new(), Vec::new(), Vec::new()];
        for list in &mut lists {
            for _ in 0..r.u32()? {
                let len = usize::try_from(r.u32()?)?;
                list.push(String::from_utf8(r.take(len)?.to_vec())?);
            }
        }
        let [strings, macros, patterns] = lists;
        out.insert(at, (size, adler, Drawn { strings, table, macros, patterns }));
    }
    ensure!(r.is_end(), "{}", tr!("名称缓存存在多余尾部字节", "trailing bytes in name cache"));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 缓存写了再读回来一样；大小、Adler-32 对不上的不用。
    #[test]
    fn memo_round_trip() {
        let t = crate::samples::TempDir::new("drawn");
        let probe = "a longer text so that it can be used to choose the filter of the archive ......".as_bytes();
        let path = t.0.join("a.xp3");
        crate::xp3::tests::create(&[("x.txt", b"\"bg01.png\"", false), ("p.txt", probe, true)], &crate::keys::Scheme::Plain, &path);
        let arc = Archive::open(&path, &[crate::keys::Found { scheme: crate::keys::Scheme::Plain, from: String::new() }]).unwrap();
        let mut m = Memo::load(&arc, Some(&t.0)).unwrap();
        assert!(m.get(&arc, 0).is_none());
        let d = draw(&arc, 0).unwrap();
        assert!(d.strings.contains(&"bg01.png".to_owned()) && !d.table, "{d:?}");
        m.put(&arc, 0, d.clone());
        m.save().unwrap();
        let m = Memo::load(&arc, Some(&t.0)).unwrap();
        assert_eq!(m.get(&arc, 0), Some(&d));
        let mut other = arc.clone();
        other.entries[0].adler ^= 1;
        assert!(m.get(&other, 0).is_none());
        std::fs::write(m.path.as_ref().unwrap(), b"VNKD\x05").unwrap();
        assert!(Memo::load(&arc, Some(&t.0)).is_err());
    }

    /// PNG 只取文字块（图像数据不读）；Ogg 取到注释包为止（页头去掉）。
    #[test]
    fn png_and_ogg_parts() {
        let chunk = |kind: &[u8], body: &[u8]| {
            let mut c = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
            c.extend(kind);
            c.extend(body);
            c.extend([0; 4]);
            c
        };
        let png =
            [b"\x89PNG\r\n\x1a\n".to_vec(), chunk(b"IHDR", &[0; 13]), chunk(b"IDAT", &[7; 300]), chunk(b"tEXt", b"k\0ev01.png"), chunk(b"IEND", b"")].concat();
        let page = |packets: &[&[u8]]| {
            let mut lacing = Vec::new();
            let mut data = Vec::new();
            for p in packets {
                let mut n = p.len();
                while n >= 255 {
                    lacing.push(255u8);
                    n -= 255;
                }
                lacing.push(u8::try_from(n).unwrap());
                data.extend(*p);
            }
            let mut h = b"OggS".to_vec();
            h.extend([0u8; 22]);
            h.push(u8::try_from(lacing.len()).unwrap());
            [h, lacing, data].concat()
        };
        let mut comment = b"\x03vorbis".to_vec();
        comment.extend(6u32.to_le_bytes());
        comment.extend(b"vendor");
        comment.extend(1u32.to_le_bytes());
        comment.extend(12u32.to_le_bytes());
        comment.extend(b"TITLE=se_001");
        let ogg = [page(&[b"\x01vorbis-id"]), page(&[&comment]), page(&[&[9u8; 400]])].concat();
        let t = crate::samples::TempDir::new("drawn-media");
        let path = t.0.join("m.xp3");
        let probe = "a longer text so that it can be used to choose the filter of the archive ......".as_bytes();
        crate::xp3::tests::create(&[("a.png", &png, false), ("b.ogg", &ogg, true), ("p.txt", probe, true)], &crate::keys::Scheme::Plain, &path);
        let arc = Archive::open(&path, &[crate::keys::Found { scheme: crate::keys::Scheme::Plain, from: String::new() }]).unwrap();
        assert!(draw(&arc, 0).unwrap().strings.contains(&"ev01.png".to_owned()));
        let filter = arc.entry_filter(1).unwrap();
        let packets = ogg_packets(&arc, 1, &filter).unwrap();
        assert!(packets.starts_with(b"\x01vorbis-id\x03vorbis") && !packets.contains(&9), "{packets:?}");
        assert!(draw(&arc, 1).unwrap().strings.contains(&"se_001".to_owned()));
    }

    /// TLG0 仅读尾部标签（无尾部零 extra 读）、PSB 仅流式读表跳过大像素块、压缩 PNG 与跨 4 KB 注释 OGG 在 Cxdec 过滤下正确提取。
    #[test]
    fn tlg0_psb_and_compressed_media_with_cxdec() {
        use std::sync::Arc;

        let make_tlg0 = |tags_chunk: &[u8]| {
            let img = crate::images::Image { width: 4, height: 4, rgba: vec![0xAA; 4 * 4 * 4] };
            let raw = crate::tlg::encode5(&img, 4).unwrap();
            let mut b = b"TLG0.0\0sds\x1a".to_vec();
            b.extend(u32::try_from(raw.len()).unwrap().to_le_bytes());
            b.extend(raw);
            b.extend_from_slice(tags_chunk);
            b
        };
        let tlg0_empty = make_tlg0(b"");
        let tag_body = b"4:NAME=15:bg_tlg0_tag.png,";
        let mut tlg0_tag_chunk = b"tags".to_vec();
        tlg0_tag_chunk.extend(u32::try_from(tag_body.len()).unwrap().to_le_bytes());
        tlg0_tag_chunk.extend(tag_body);
        let tlg0_tagged = make_tlg0(&tlg0_tag_chunk);

        let mut psb = crate::psb::Psb::new(
            3,
            crate::psb::Value::Dict(vec![("bg".into(), crate::psb::Value::str("psb_layer_bg.png")), ("pix".into(), crate::psb::Value::Res(0))]),
        );
        psb.shell = crate::psb::Shell::Mdf;
        psb.resources = vec![vec![0x5A; 256 << 10]];
        let psb_mdf = psb.build().unwrap();

        let chunk = |kind: &[u8], body: &[u8]| {
            let mut c = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
            c.extend(kind);
            c.extend(body);
            c.extend([0; 4]);
            c
        };
        let packed_png = [
            b"\x89PNG\r\n\x1a\n".to_vec(),
            chunk(b"IHDR", &[0; 13]),
            chunk(b"IDAT", &[0x33; 20_000]),
            chunk(b"tEXt", b"Title\0packed_png_ev.png"),
            chunk(b"IEND", b""),
        ]
        .concat();

        let page = |packets: &[&[u8]]| {
            let mut lacing = Vec::new();
            let mut data = Vec::new();
            for p in packets {
                let mut n = p.len();
                while n >= 255 {
                    lacing.push(255u8);
                    n -= 255;
                }
                lacing.push(u8::try_from(n).unwrap());
                data.extend(*p);
            }
            let mut h = b"OggS".to_vec();
            h.extend([0u8; 22]);
            h.push(u8::try_from(lacing.len()).unwrap());
            [h, lacing, data].concat()
        };
        // 第二个包超过 4096 字节，验证 `ogg_packets` 自动平滑升级到 EXTENDED 读取。
        let big_vendor = "v".repeat(5000);
        let mut long_comment = b"\x03vorbis".to_vec();
        long_comment.extend(u32::try_from(big_vendor.len()).unwrap().to_le_bytes());
        long_comment.extend(big_vendor.as_bytes());
        long_comment.extend(1u32.to_le_bytes());
        long_comment.extend(21u32.to_le_bytes());
        long_comment.extend(b"TITLE=long_ogg_se.ogg");
        let long_ogg = [page(&[b"\x01vorbis-id"]), page(&[&long_comment]), page(&[&[0xCCu8; 4096]])].concat();

        let (p, table) = crate::cxdec::tests::sample();
        let scheme = crate::keys::Scheme::Cxdec(Arc::new(crate::cxdec::Filter::classic(&p, &table).unwrap()));
        let probe = b"a longer text so that it can be used to choose the filter of the archive ......";
        let t = crate::samples::TempDir::new("drawn-opt");
        let path = t.0.join("opt.xp3");
        crate::xp3::tests::create(
            &[
                ("empty_raw.tlg", &tlg0_empty, false),
                ("empty_pack.tlg", &tlg0_empty, true),
                ("tag_raw.tlg", &tlg0_tagged, false),
                ("tag_pack.tlg", &tlg0_tagged, true),
                ("img_raw.pimg", &psb_mdf, false),
                ("img_pack.pimg", &psb_mdf, true),
                ("packed.png", &packed_png, true),
                ("long.ogg", &long_ogg, true),
                ("p.txt", probe, true),
            ],
            &scheme,
            &path,
        );
        let arc = Archive::open(&path, &[crate::keys::Found { scheme, from: String::new() }]).unwrap();
        assert_eq!(how(&arc.peek(0, 64).unwrap()), How::Tlg0);
        assert_eq!(how(&arc.peek(4, 64).unwrap()), How::Psb);
        assert!(draw(&arc, 0).unwrap().strings.is_empty());
        assert!(draw(&arc, 1).unwrap().strings.is_empty());
        assert!(draw(&arc, 2).unwrap().strings.contains(&"bg_tlg0_tag.png".to_owned()));
        assert!(draw(&arc, 3).unwrap().strings.contains(&"bg_tlg0_tag.png".to_owned()));
        assert!(draw(&arc, 4).unwrap().strings.contains(&"psb_layer_bg.png".to_owned()));
        assert!(draw(&arc, 5).unwrap().strings.contains(&"psb_layer_bg.png".to_owned()));
        assert!(draw(&arc, 6).unwrap().strings.contains(&"packed_png_ev.png".to_owned()));
        assert!(draw(&arc, 7).unwrap().strings.contains(&"long_ogg_se.ogg".to_owned()));
    }

    #[test]
    fn png_tail_fast_path_matches_full_scan() {
        use std::sync::Arc;

        let crc_chunk = |kind: &[u8; 4], body: &[u8]| {
            let mut c = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
            c.extend_from_slice(kind);
            c.extend_from_slice(body);
            let mut crc = flate2::Crc::new();
            crc.update(kind);
            crc.update(body);
            c.extend_from_slice(&crc.sum().to_be_bytes());
            c
        };
        // 超过 64 KB 且含 20 个 8 KB IDAT 的未压缩 PNG：同时带前置文本、后置文本与后置噪声 XMP。
        let mut parts = vec![b"\x89PNG\r\n\x1a\n".to_vec(), crc_chunk(b"IHDR", &[0; 13]), crc_chunk(b"tEXt", b"Title\0pre_idat_bg.png")];
        for n in 0u8..20 {
            parts.push(crc_chunk(b"IDAT", &vec![n.wrapping_mul(17); 8192]));
        }
        parts.push(crc_chunk(b"tEXt", b"Comment\0post_idat_ev.png"));
        parts.push(crc_chunk(b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0<x>noise_tail.png</x>"));
        parts.push(crc_chunk(b"IEND", b""));
        let multi_idat = parts.concat();

        // 无任何后置文本块的多 IDAT 大图（验证快速路径无误报）。
        let mut plain_parts = vec![b"\x89PNG\r\n\x1a\n".to_vec(), crc_chunk(b"IHDR", &[0; 13])];
        for n in 0u8..16 {
            plain_parts.push(crc_chunk(b"IDAT", &vec![n; 8192]));
        }
        plain_parts.push(crc_chunk(b"IEND", b""));
        let plain_multi = plain_parts.concat();

        // 尾部无标准 IEND（附加垃圾字节），验证自动退回顺序扫描且仍准确还原后置文本。
        let mut trailing_junk = multi_idat.clone();
        trailing_junk.extend_from_slice(b"EXTRA_BYTES");

        let (p, table) = crate::cxdec::tests::sample();
        let scheme = crate::keys::Scheme::Cxdec(Arc::new(crate::cxdec::Filter::classic(&p, &table).unwrap()));
        let probe = b"a longer text so that it can be used to choose the filter of the archive ......";
        let t = crate::samples::TempDir::new("drawn-png-tail");
        let path = t.0.join("png_tail.xp3");
        crate::xp3::tests::create(
            &[("multi.png", &multi_idat, false), ("plain.png", &plain_multi, false), ("junk.png", &trailing_junk, false), ("p.txt", probe, true)],
            &scheme,
            &path,
        );
        let arc = Archive::open(&path, &[crate::keys::Found { scheme, from: String::new() }]).unwrap();
        let d0 = draw(&arc, 0).unwrap();
        assert!(d0.strings.contains(&"pre_idat_bg.png".to_owned()), "{:?}", d0.strings);
        assert!(d0.strings.contains(&"post_idat_ev.png".to_owned()), "{:?}", d0.strings);
        assert!(!d0.strings.iter().any(|s| s.contains("noise_tail")), "{:?}", d0.strings);
        assert!(draw(&arc, 1).unwrap().strings.is_empty());
        let d2 = draw(&arc, 2).unwrap();
        assert!(d2.strings.contains(&"pre_idat_bg.png".to_owned()) && d2.strings.contains(&"post_idat_ev.png".to_owned()));
    }
}
