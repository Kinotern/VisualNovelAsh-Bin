//! LINK3 / LINK4 / LINK5 / LINK6 封包。
//!
//! ```text
//! LINK3     "LINK3" name[3]
//! LINK4/5   "LINKn" name[3] u16 flags
//! LINK6     "LINK6" u16 flags u8 name_len name[name_len]
//! 条目      u32 chunk_size（含本字段）, u16 flags, u16 年, u8 月日时分秒,
//!           LINK6：u16 名字字节数 + UTF-16LE 名字
//!           其他：u8 名字字节数 + 2 字节保留 + CP932 名字
//!           载荷（直到 chunk 末尾）
//! 结尾      u32 0，之后可能还有原样保留的尾随字节
//! ```
//!
//! 条目 flags：1 = LZSS，2 = BMR，4 = 图片像素与 params 密钥异或（见 [`crate::keyed`]）。
//! LINK3 的 flags 只有“非零即 BMR”一种含义。

use std::ops::Deref;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::compress::{bmr, lzss};
use crate::io::{Reader, Writer};
use crate::keyed;

/// 只读内存映射的封包文件（0 字节文件安全视为空切片，避免 Windows `Mmap::map` 对空文件报错）。
pub struct MappedFile(Option<memmap2::Mmap>);

impl Deref for MappedFile {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.0.as_deref().unwrap_or(&[])
    }
}

/// 只读映射封包文件。
pub fn map(path: &Path) -> Result<MappedFile> {
    let file = std::fs::File::open(path).with_context(|| trf!("无法打开 {}", "Cannot open {}", path.display()))?;
    if file.metadata().with_context(|| trf!("无法读取 {}", "Cannot read {}", path.display()))?.len() == 0 {
        return Ok(MappedFile(None));
    }
    // SAFETY: read-only mapping; callers release the mapping before overwriting or replacing the underlying file.
    let mapped = unsafe { memmap2::Mmap::map(&file) }.with_context(|| trf!("映射 {} 失败", "Cannot map {}", path.display()))?;
    Ok(MappedFile(Some(mapped)))
}

/// 快速检查磁盘上的文件是否为完整的 LINK 封包（映射校验，不整包读入堆内存）。
pub fn is_valid_archive(path: &Path) -> bool {
    map(path).ok().is_some_and(|m| Archive::parse(&m).is_ok())
}

/// 载荷文件头是否为 OGG 或 RIFF WAVE。
pub fn is_audio_payload(p: &[u8]) -> bool {
    (p.starts_with(b"OggS") && !vnab_core::media::is_ogg_video(p)) || (p.starts_with(b"RIFF") && p.get(8..12) == Some(b"WAVE"))
}

pub const FLAG_LZSS: u16 = 1;
pub const FLAG_BMR: u16 = 2;
pub const FLAG_KEYED: u16 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Timestamp {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl std::fmt::Display for Timestamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:04}-{:02}-{:02} {:02}:{:02}:{:02}", self.year, self.month, self.day, self.hour, self.minute, self.second)
    }
}

impl std::str::FromStr for Timestamp {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let n: Vec<u16> = s
            .split(['-', ' ', ':'])
            .filter(|p| !p.is_empty())
            .map(str::parse::<u16>)
            .collect::<Result<_, _>>()
            .with_context(|| trf!("时间“{s}”格式不对", "malformed time \"{s}\""))?;
        let [year, month, day, hour, minute, second] = n[..] else {
            bail!("{}", trf!("时间“{s}”应写成 年-月-日 时:分:秒", "time \"{s}\" should be written as year-month-day hour:minute:second"))
        };
        let b = |v: u16| u8::try_from(v).with_context(|| trf!("时间“{s}”的字段超出范围", "a field of time \"{s}\" is out of range"));
        Ok(Self { year, month: b(month)?, day: b(day)?, hour: b(hour)?, minute: b(minute)?, second: b(second)? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// 用 `\` 分隔目录的名字。
    pub name: String,
    /// 名字的原始字节（含可能的 NUL 与填充），用于逐字节回封。
    pub name_raw: Vec<u8>,
    /// LINK3/4/5 名字长度后面的 2 个保留字节。
    pub reserved: [u8; 2],
    pub flags: u16,
    pub time: Timestamp,
    /// 载荷在封包中的绝对偏移与长度。
    pub offset: usize,
    pub len: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Archive {
    /// 3、4、5 或 6。
    pub version: u8,
    pub flags: u16,
    /// 头部里的名字原始字节（LINK3/4/5 固定 3 字节）。
    pub name_raw: Vec<u8>,
    pub entries: Vec<Entry>,
    /// 结尾 `u32 0` 之后的字节。
    pub trailing: Vec<u8>,
    /// 文件不完整（被截断）时，条目表在这个偏移处断掉；`entries` 只有它之前完整的条目。
    /// 只有 [`Archive::parse_partial`] 会给出；[`Archive::parse`] 遇到这种文件直接报错。
    pub truncated: Option<usize>,
}

impl Archive {
    /// 解析完整的封包；文件被截断时报错（回封要用完整的封包当模板）。
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        Self::parse_with(bytes, false)
    }

    /// 统计封包内实际使用的压缩算法（`LZSS` / `BMR` / `LZSS/BMR` / `无`）。
    #[must_use]
    pub fn compression_summary(&self) -> String {
        let has_lzss = self.entries.iter().any(|e| e.is_lzss(self.version));
        let has_bmr = self.entries.iter().any(|e| e.is_bmr(self.version));
        match (has_lzss, has_bmr) {
            (true, true) => "LZSS/BMR".to_owned(),
            (true, false) => "LZSS".to_owned(),
            (false, true) => "BMR".to_owned(),
            (false, false) => tr!("无", "None").to_owned(),
        }
    }

    /// 只读用：文件被截断时照样打开，列出断掉之前完整的条目，[`Archive::truncated`] 记下断在哪里。
    /// 引擎读条目表时也是走到哪读到哪，断掉之后的成员读不到。文件头都不对时照样报错。
    pub fn parse_partial(bytes: &[u8]) -> Result<Self> {
        Self::parse_with(bytes, true)
    }

    fn parse_with(bytes: &[u8], partial: bool) -> Result<Self> {
        let mut r = Reader::new(bytes);
        let version = match r.take(5).context(tr!("文件太短，不是 LINK 封包", "file too short, not a LINK archive"))? {
            b"LINK3" => 3,
            b"LINK4" => 4,
            b"LINK5" => 5,
            b"LINK6" => 6,
            _ => bail!("{}", tr!("不是 LINK 封包（文件头不是 LINK3～LINK6）", "not a LINK archive (header is not LINK3–LINK6)")),
        };
        let (flags, name_raw) = if version == 6 {
            let flags = r.u16()?;
            let n = usize::from(r.u8()?);
            (flags, r.take(n)?.to_vec())
        } else {
            let name = r.take(3)?.to_vec();
            (if version == 3 { 0 } else { r.u16()? }, name)
        };
        let mut entries = Vec::new();
        loop {
            let start = r.pos();
            let entry = (|| -> Result<Option<Entry>> {
                let size =
                    r.u32().context(tr!("封包在条目表中途结束（缺少结尾的 0）", "archive ends in the middle of the entry table (missing terminating 0)"))?
                        as usize;
                if size == 0 {
                    return Ok(None);
                }
                let end = start
                    .checked_add(size)
                    .filter(|&e| e <= bytes.len() && size >= 4)
                    .with_context(|| trf!("0x{start:X} 处的条目大小 {size} 越界", "entry size {size} at 0x{start:X} is out of bounds"))?;
                let flags = r.u16()?;
                let time = Timestamp { year: r.u16()?, month: r.u8()?, day: r.u8()?, hour: r.u8()?, minute: r.u8()?, second: r.u8()? };
                let (name_raw, reserved, name) = if version == 6 {
                    let n = usize::from(r.u16()?);
                    let raw = r.take(n)?.to_vec();
                    let name = utf16_name(&raw).with_context(|| trf!("0x{start:X} 处的条目名", "entry name at 0x{start:X}"))?;
                    (raw, [0; 2], name)
                } else {
                    let n = usize::from(r.u8()?);
                    let reserved = [r.u8()?, r.u8()?];
                    let raw = r.take(n)?.to_vec();
                    let name = sjis_name(&raw);
                    (raw, reserved, name)
                };
                if r.pos() > end {
                    bail!("{}", trf!("0x{start:X} 处的条目头超出了条目大小", "entry header at 0x{start:X} exceeds the entry size"));
                }
                let e = Entry { name, name_raw, reserved, flags, time, offset: r.pos(), len: end - r.pos() };
                r.seek(end)?;
                Ok(Some(e))
            })();
            match entry {
                Ok(Some(e)) => entries.push(e),
                Ok(None) => break,
                // 条目越过文件末尾：文件被截断了。只读时留下前面完整的条目；大小字段不合格式（数据坏了）的照样报错。
                Err(_) if partial && Self::cut_off(bytes, start, version) => {
                    return Ok(Self { version, flags, name_raw, entries, trailing: Vec::new(), truncated: Some(start) });
                }
                Err(e) => return Err(e),
            }
        }
        Ok(Self { version, flags, name_raw, entries, trailing: r.rest().to_vec(), truncated: None })
    }

    /// `start` 处的条目是被文件末尾截断的（而不是数据坏了）：连大小字段都读不全，或者条目大小装得下条目头、但超出了文件末尾。
    /// 条目头最短是大小 4 + flags 2 + 时间 7 + 名字长度（LINK6 两字节；其他一字节加 2 个保留字节）。
    fn cut_off(bytes: &[u8], start: usize, version: u8) -> bool {
        match bytes.get(start..start + 4) {
            None => true,
            Some(b) => {
                let size = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
                let head = 4 + 2 + 7 + if version == 6 { 2 } else { 3 };
                size >= head && start.saturating_add(size) > bytes.len()
            }
        }
    }

    /// 流式检查封包是否全部为音频成员（OGG / WAV）：解析完文件头后逐条检查载荷开头，
    /// 遇到首个非音频条目即返回 `Ok(false)`（对大型图片 / 脚本封包只触碰约一百字节）。
    pub fn is_audio_bytes(bytes: &[u8]) -> Result<bool> {
        let mut r = Reader::new(bytes);
        let version = match r.take(5).context(tr!("文件太短，不是 LINK 封包", "file too short, not a LINK archive"))? {
            b"LINK3" => 3,
            b"LINK4" => 4,
            b"LINK5" => 5,
            b"LINK6" => 6,
            _ => bail!("{}", tr!("不是 LINK 封包（文件头不是 LINK3～LINK6）", "not a LINK archive (header is not LINK3–LINK6)")),
        };
        if version == 6 {
            let _flags = r.u16()?;
            let n = usize::from(r.u8()?);
            let _ = r.take(n)?;
        } else {
            let _ = r.take(3)?;
            if version != 3 {
                let _flags = r.u16()?;
            }
        }
        let mut count = 0usize;
        loop {
            let start = r.pos();
            let step = (|| -> Result<Option<(usize, usize)>> {
                let size =
                    r.u32().context(tr!("封包在条目表中途结束（缺少结尾的 0）", "archive ends in the middle of the entry table (missing terminating 0)"))?
                        as usize;
                if size == 0 {
                    return Ok(None);
                }
                let end = start
                    .checked_add(size)
                    .filter(|&e| e <= bytes.len() && size >= 4)
                    .with_context(|| trf!("0x{start:X} 处的条目大小 {size} 越界", "entry size {size} at 0x{start:X} is out of bounds"))?;
                let _ = r.take(9)?;
                if version == 6 {
                    let n = usize::from(r.u16()?);
                    let _ = r.take(n)?;
                } else {
                    let n = usize::from(r.u8()?);
                    let _ = r.take(2 + n)?;
                }
                if r.pos() > end {
                    bail!("{}", trf!("0x{start:X} 处的条目头超出了条目大小", "entry header at 0x{start:X} exceeds the entry size"));
                }
                let payload_start = r.pos();
                r.seek(end)?;
                Ok(Some((payload_start, end)))
            })();
            match step {
                Ok(Some((payload_start, end))) => {
                    if !is_audio_payload(&bytes[payload_start..end]) {
                        return Ok(false);
                    }
                    count += 1;
                }
                Ok(None) => break,
                Err(_) if Self::cut_off(bytes, start, version) => break,
                Err(e) => return Err(e),
            }
        }
        Ok(count > 0)
    }

    /// 流式写入封包到 `out`；`payloads[i]` 是第 i 个条目（已编码）的载荷，可直接借用映射切片避免整包驻留内存。
    pub fn write_to<W: std::io::Write, P: AsRef<[u8]>>(&self, out: &mut W, payloads: &[P]) -> Result<()> {
        if !(3..=6).contains(&self.version) {
            bail!("{}", trf!("不支持 LINK{}（只有 LINK3～LINK6）", "LINK{} is not supported (only LINK3–LINK6)", self.version));
        }
        let mut head = Writer { buf: Vec::with_capacity(64 + self.name_raw.len()) };
        head.bytes(format!("LINK{}", self.version).as_bytes());
        if self.version == 6 {
            head.u16(self.flags);
            head.len_u8(self.name_raw.len(), tr!("封包名字长度", "archive name length"))?;
            head.bytes(&self.name_raw);
        } else {
            if self.name_raw.len() != 3 {
                bail!("{}", trf!("LINK{} 的头部名字必须正好 3 字节", "the LINK{} header name must be exactly 3 bytes", self.version));
            }
            head.bytes(&self.name_raw);
            if self.version != 3 {
                head.u16(self.flags);
            }
        }
        out.write_all(&head.finish())?;
        let mut entry_head = Writer { buf: Vec::with_capacity(128) };
        for (entry, payload) in self.entries.iter().zip(payloads) {
            let payload = payload.as_ref();
            let head_len = 4 + 2 + 7 + if self.version == 6 { 2 } else { 3 } + entry.name_raw.len();
            entry_head.buf.clear();
            entry_head.len_u32(head_len + payload.len(), &trf!("条目“{}”的大小", "size of entry \"{}\"", entry.name))?;
            entry_head.u16(entry.flags);
            let t = entry.time;
            entry_head.u16(t.year);
            entry_head.bytes(&[t.month, t.day, t.hour, t.minute, t.second]);
            if self.version == 6 {
                entry_head.len_u16(entry.name_raw.len(), tr!("条目名字长度", "entry name length"))?;
            } else {
                entry_head.len_u8(entry.name_raw.len(), tr!("条目名字长度", "entry name length"))?;
                entry_head.bytes(&entry.reserved);
            }
            entry_head.bytes(&entry.name_raw);
            out.write_all(&entry_head.buf)?;
            out.write_all(payload)?;
        }
        out.write_all(&0u32.to_le_bytes())?;
        if !self.trailing.is_empty() {
            out.write_all(&self.trailing)?;
        }
        Ok(())
    }

    /// 生成封包；`payloads[i]` 是第 i 个条目（已编码）的载荷。
    pub fn build(&self, payloads: &[&[u8]]) -> Result<Vec<u8>> {
        let total: usize = payloads.iter().map(|p| p.len() + 64).sum();
        let mut buf = Vec::with_capacity(total + 64);
        self.write_to(&mut buf, payloads)?;
        Ok(buf)
    }

    pub fn payload<'a>(&self, bytes: &'a [u8], entry: &Entry) -> &'a [u8] {
        &bytes[entry.offset..entry.offset + entry.len]
    }

    /// 给新名字生成原始字节：LINK6 为不带结尾 NUL 的 UTF-16LE（与 BB 01～18 一致），其他为 CP932 加 NUL。
    pub fn encode_name(&self, name: &str) -> Result<Vec<u8>> {
        if self.version == 6 {
            Ok(crate::io::utf16_bytes(name))
        } else {
            let mut raw = crate::text::encode(name, crate::text::Codepage::Cp932).with_context(|| trf!("名字“{name}”", "name \"{name}\""))?;
            raw.push(0);
            Ok(raw)
        }
    }
}

impl Entry {
    /// 按 flags 解码载荷。flag 4 需要 params 密钥。
    pub fn decode(&self, payload: &[u8], version: u8, key: Option<&[u8]>) -> Result<Vec<u8>> {
        let mut data = if self.is_lzss(version) {
            lzss::decode(payload).with_context(|| trf!("“{}”LZSS 解压失败", "LZSS decompression of \"{}\" failed", self.name))?
        } else if self.is_bmr(version) {
            bmr::decode(payload).with_context(|| trf!("“{}”BMR 解压失败", "BMR decompression of \"{}\" failed", self.name))?
        } else {
            payload.to_vec()
        };
        if self.is_keyed(version) {
            let key =
                key.with_context(|| trf!("“{}”是加密条目，需要 params.dat 里的密钥", "\"{}\" is encrypted and needs the key from params.dat", self.name))?;
            keyed::apply(&mut data, key, version).with_context(|| trf!("“{}”解密失败", "decryption of \"{}\" failed", self.name))?;
        }
        Ok(data)
    }

    /// 与 [`Entry::decode`] 相反：按 flags 重新加密、压缩。
    pub fn encode(&self, plain: &[u8], version: u8, key: Option<&[u8]>) -> Result<Vec<u8>> {
        let mut data = plain.to_vec();
        if self.is_keyed(version) {
            let key =
                key.with_context(|| trf!("“{}”需要重新加密，但没有 params.dat 密钥", "\"{}\" needs re-encryption, but there is no params.dat key", self.name))?;
            keyed::apply(&mut data, key, version).with_context(|| trf!("“{}”加密失败", "encryption of \"{}\" failed", self.name))?;
        }
        Ok(if self.is_lzss(version) {
            lzss::encode(&data)
        } else if self.is_bmr(version) {
            bmr::encode(&data)
        } else {
            data
        })
    }

    pub fn is_lzss(&self, version: u8) -> bool {
        version != 3 && self.flags & FLAG_LZSS != 0
    }

    pub fn is_bmr(&self, version: u8) -> bool {
        if version == 3 { self.flags != 0 } else { self.flags & FLAG_LZSS == 0 && self.flags & FLAG_BMR != 0 }
    }

    pub fn is_keyed(&self, version: u8) -> bool {
        version != 3 && self.flags & FLAG_KEYED != 0
    }

    /// 控制台显示的压缩算法名称（`LZSS` / `BMR` / `无`）。
    #[must_use]
    pub fn compression_label(&self, version: u8) -> &'static str {
        if self.is_lzss(version) {
            "LZSS"
        } else if self.is_bmr(version) {
            "BMR"
        } else {
            tr!("无", "None")
        }
    }

    /// 控制台显示的加密方式名称（`XOR` / `无`）。
    #[must_use]
    pub fn encryption_label(&self, version: u8) -> &'static str {
        if self.is_keyed(version) { "XOR" } else { tr!("无", "None") }
    }

    /// 作为相对路径使用的名字（`\` → `/`）。
    pub fn path(&self) -> String {
        self.name.replace('\\', "/")
    }

    /// 按回封选项调整后的 flags：不压缩时去掉压缩标志（不压缩存储），不加密时去掉图片加密标志。
    /// 引擎按 flags 决定读取时是否解压、解密，所以去掉标志的条目照样能读。
    pub fn flags_with(&self, version: u8, opts: PackOptions) -> u16 {
        let mut f = self.flags;
        if !opts.compress {
            f = if version == 3 { 0 } else { f & !(FLAG_LZSS | FLAG_BMR) };
        }
        if !opts.encrypt && version != 3 {
            f &= !FLAG_KEYED;
        }
        f
    }
}

/// 回封选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackOptions {
    /// 原来压缩的条目重新压缩；否则不压缩存储（封包变大，读得更快）。
    pub compress: bool,
    /// 原来加密的图片重新加密；否则不加密存放。
    pub encrypt: bool,
}

impl Default for PackOptions {
    fn default() -> Self {
        Self { compress: true, encrypt: true }
    }
}

fn until_nul(bytes: &[u8]) -> &[u8] {
    bytes.split(|&b| b == 0).next().unwrap_or_default()
}

/// CP932 名字（无损：解不出的字节写成 `{\xHH}`，两个不同的名字不会变成同一个）。
fn sjis_name(bytes: &[u8]) -> String {
    crate::text::decode(until_nul(bytes), crate::text::Codepage::Cp932)
}

/// UTF-16LE 名字；长度是奇数、或有不成对的代理项时报错（解不出唯一的名字）。
fn utf16_name(bytes: &[u8]) -> Result<String> {
    let (units, rest) = bytes.as_chunks::<2>();
    if !rest.is_empty() {
        bail!("{}", trf!("UTF-16 名字的字节数 {} 是奇数", "the UTF-16 name has an odd byte count {}", bytes.len()));
    }
    let units: Vec<u16> = units.iter().map(|c| u16::from_le_bytes(*c)).take_while(|&u| u != 0).collect();
    String::from_utf16(&units)
        .map_err(|_| anyhow::anyhow!("{}", trf!("名字不是合法的 UTF-16（{}）", "the name is not valid UTF-16 ({})", crate::io::hex(bytes))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> (Archive, Vec<u8>) {
        let mut arc = Archive { version: 6, flags: 0, name_raw: b"x".to_vec(), entries: Vec::new(), trailing: Vec::new(), truncated: None };
        for n in ["a.txt", "b.txt", "c.txt"] {
            arc.entries.push(Entry {
                name: n.into(),
                name_raw: arc.encode_name(n).unwrap(),
                reserved: [0; 2],
                flags: 0,
                time: Timestamp::default(),
                offset: 0,
                len: 0,
            });
        }
        let bytes = arc.build(&[b"aaaa", b"bbbbbbbb", b"cccccccccccc"]).unwrap();
        (Archive::parse(&bytes).unwrap(), bytes)
    }

    /// 名字：LINK6 的坏 UTF-16 报错；CP932 的坏字节无损转义，编回去还是原字节。
    #[test]
    fn names_are_lossless() {
        assert!(utf16_name(b"a\0b").is_err());
        assert!(utf16_name(&[0x00, 0xD8, b'a', 0]).is_err());
        assert_eq!(utf16_name(b"a\0b\0\0\0").unwrap(), "ab");
        let name = sjis_name(b"a\xff.bmp\0");
        assert_eq!(name, "a{\\xFF}.bmp");
        let arc = Archive { version: 5, flags: 0, name_raw: b"abc".to_vec(), entries: Vec::new(), trailing: Vec::new(), truncated: None };
        assert_eq!(arc.encode_name(&name).unwrap(), b"a\xff.bmp\0");
    }

    /// 被截断的封包：完整解析报错；只读解析留下前面完整的成员，照样能读。数据坏了（大小字段不合理）照样报错。
    #[test]
    fn truncated_archive_keeps_complete_members() {
        let (full, bytes) = sample();
        assert_eq!(full.entries.len(), 3);
        assert!(full.truncated.is_none());
        let cut = &bytes[..full.entries[2].offset + 3];
        assert!(Archive::parse(cut).is_err());
        let part = Archive::parse_partial(cut).unwrap();
        assert_eq!(part.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["a.txt", "b.txt"]);
        assert!(part.truncated.is_some());
        assert_eq!(part.payload(cut, &part.entries[1]), b"bbbbbbbb");
        // 正好断在条目边界（连结尾的 0 都没有）。
        let at = full.entries[1].offset + full.entries[1].len;
        assert_eq!(Archive::parse_partial(&bytes[..at]).unwrap().entries.len(), 2);
        // 大小字段是 1（解错了 / 坏了）不算截断。
        let mut bad = bytes[..at].to_vec();
        bad.extend(1u32.to_le_bytes());
        assert!(Archive::parse_partial(&bad).is_err());
    }

    #[test]
    fn write_to_and_streaming_is_audio() {
        use std::borrow::Cow;
        let (full, bytes) = sample();
        let payloads: Vec<Cow<'_, [u8]>> = full.entries.iter().map(|e| Cow::Borrowed(full.payload(&bytes, e))).collect();
        let mut streamed = Vec::new();
        full.write_to(&mut streamed, &payloads).unwrap();
        assert_eq!(streamed, bytes);
        assert!(!Archive::is_audio_bytes(&bytes).unwrap());

        let mut audio = Archive { version: 6, flags: 0, name_raw: b"a".to_vec(), entries: Vec::new(), trailing: Vec::new(), truncated: None };
        for n in ["1.ogg", "2.wav"] {
            audio.entries.push(Entry {
                name: n.into(),
                name_raw: audio.encode_name(n).unwrap(),
                reserved: [0; 2],
                flags: 0,
                time: Timestamp::default(),
                offset: 0,
                len: 0,
            });
        }
        let ab = audio.build(&[b"OggS....", b"RIFF\x00\x00\x00\x00WAVE"]).unwrap();
        assert!(Archive::is_audio_bytes(&ab).unwrap());
        let mixed = audio.build(&[b"OggS....", b"BM......"]).unwrap();
        assert!(!Archive::is_audio_bytes(&mixed).unwrap());
        assert!(Archive::is_audio_bytes(b"NOPE").is_err());
    }
}
