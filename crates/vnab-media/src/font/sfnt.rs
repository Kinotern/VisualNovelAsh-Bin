//! sfnt 容器（OpenType / TrueType 的表目录、TTC 集合头）：严格读取，越界、表重叠到头部之外一律报错；
//! 以及把若干表写成一个独立的 sfnt（显示时用，见 [`super::Face::display_font`]）。

use anyhow::{Result, bail, ensure};

/// 大端读取，越界报错（不截断、不补零）。
#[derive(Debug, Clone, Copy)]
pub struct Rd<'a> {
    pub b: &'a [u8],
    pub at: usize,
    /// 报错时说是哪一段（“表目录”“WOFF2 头”……）。
    pub what: &'static str,
}

impl<'a> Rd<'a> {
    pub fn new(b: &'a [u8], what: &'static str) -> Self {
        Self { b, at: 0, what }
    }

    pub fn at(b: &'a [u8], at: usize, what: &'static str) -> Self {
        Self { b, at, what }
    }

    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.b.len());
        let Some(end) = end else {
            let (what, at, left) = (self.what, self.at, self.b.len().saturating_sub(self.at));
            bail!(trf!("{what}被截断：偏移 0x{at:X} 处要 {n} 字节，只剩 {left} 字节", "{what} is truncated: {n} bytes wanted at offset 0x{at:X}, {left} left"))
        };
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    pub fn u16(&mut self) -> Result<u16> {
        let b = self.bytes(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    pub fn i16(&mut self) -> Result<i16> {
        Ok(self.u16()?.cast_signed())
    }

    pub fn u32(&mut self) -> Result<u32> {
        let b = self.bytes(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn i64(&mut self) -> Result<i64> {
        let b = self.bytes(8)?;
        Ok(i64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }

    pub fn tag(&mut self) -> Result<[u8; 4]> {
        let b = self.bytes(4)?;
        Ok([b[0], b[1], b[2], b[3]])
    }
}

/// 表名（4 字节标签）写成文字：可打印 ASCII 照写（尾部空格保留成空格），别的写十六进制。
#[must_use]
pub fn tag_text(t: [u8; 4]) -> String {
    if t.iter().all(|c| (0x20..0x7F).contains(c)) { t.iter().map(|&c| char::from(c)).collect() } else { format!("0x{:08X}", u32::from_be_bytes(t)) }
}

/// OpenType 的表校验和：按 4 字节大端相加（末尾补零到 4 字节）。
#[must_use]
pub fn checksum(b: &[u8]) -> u32 {
    let (chunks, rest) = b.as_chunks::<4>();
    let mut sum = chunks.iter().fold(0u32, |s, c| s.wrapping_add(u32::from_be_bytes(*c)));
    if !rest.is_empty() {
        let mut last = [0u8; 4];
        last[..rest.len()].copy_from_slice(rest);
        sum = sum.wrapping_add(u32::from_be_bytes(last));
    }
    sum
}

/// `head` 表的校验和：`checkSumAdjustment`（偏移 8 的 4 字节）按 0 算。
#[must_use]
pub fn head_checksum(b: &[u8]) -> u32 {
    let mut v = b.to_vec();
    if let Some(s) = v.get_mut(8..12) {
        s.fill(0);
    }
    checksum(&v)
}

/// 表目录的一项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub tag: [u8; 4],
    pub checksum: u32,
    pub offset: u32,
    pub length: u32,
}

impl Record {
    /// 表的字节（已核对过在文件里）。
    #[must_use]
    pub fn data<'a>(&self, file: &'a [u8]) -> &'a [u8] {
        file.get(self.offset as usize..self.offset as usize + self.length as usize).unwrap_or_default()
    }

    /// 按内容算的校验和（`head` 不算 `checkSumAdjustment`）。
    #[must_use]
    pub fn computed(&self, file: &[u8]) -> u32 {
        let d = self.data(file);
        if &self.tag == b"head" { head_checksum(d) } else { checksum(d) }
    }
}

/// 一个字体的表目录（offset table）。
#[derive(Debug, Clone)]
pub struct Directory {
    /// 字体版本标记 `sfntVersion`：0x00010000、`true`、`OTTO`。
    pub version: [u8; 4],
    /// 在文件里的偏移（单个字体是 0，TTC 里是集合头给的偏移）。
    pub offset: u32,
    pub search_range: u16,
    pub entry_selector: u16,
    pub range_shift: u16,
    pub records: Vec<Record>,
}

impl Directory {
    #[must_use]
    pub fn find(&self, tag: &[u8; 4]) -> Option<&Record> {
        self.records.iter().find(|r| &r.tag == tag)
    }

    /// 二分查找要用的三个值按规范算出来应该是多少（`searchRange`、`entrySelector`、`rangeShift`）。
    #[must_use]
    pub fn expected_search(&self) -> (u16, u16, u16) {
        search_fields(self.records.len())
    }
}

/// sfnt 头里三个二分查找字段按规范的值。
#[must_use]
pub fn search_fields(n: usize) -> (u16, u16, u16) {
    let n = u16::try_from(n).unwrap_or(u16::MAX);
    if n == 0 {
        return (0, 0, 0);
    }
    let sel = 15 - n.leading_zeros() as u16;
    let range = (1u16 << sel).wrapping_mul(16);
    (range, sel, n.wrapping_mul(16).wrapping_sub(range))
}

/// sfntVersion 是不是这三种之一。
#[must_use]
pub fn is_sfnt_version(v: [u8; 4]) -> bool {
    matches!(&v, [0, 1, 0, 0] | b"true" | b"OTTO")
}

/// 读 `at` 处的表目录：版本必须是三种之一，表的数据在文件里、标签不重复。
pub fn directory(file: &[u8], at: u32) -> Result<Directory> {
    let mut r = Rd::at(file, at as usize, tr!("表目录", "table directory"));
    let version = r.tag()?;
    ensure!(
        is_sfnt_version(version),
        trf!("偏移 0x{:X} 处不是字体的表目录：sfntVersion 是 {}", "No table directory at offset 0x{:X}: sfntVersion is {}", at, tag_text(version))
    );
    let n = r.u16()?;
    ensure!(n > 0, tr!("表目录里没有表", "The table directory lists no tables"));
    let search_range = r.u16()?;
    let entry_selector = r.u16()?;
    let range_shift = r.u16()?;
    let mut records = Vec::with_capacity(usize::from(n));
    for _ in 0..n {
        let tag = r.tag()?;
        let checksum = r.u32()?;
        let offset = r.u32()?;
        let length = r.u32()?;
        let end = u64::from(offset) + u64::from(length);
        ensure!(
            end <= file.len() as u64,
            trf!(
                "{} 表越界：偏移 0x{:X}，{} 字节，文件只有 {} 字节",
                "Table {} is out of bounds: offset 0x{:X}, {} bytes, the file has {} bytes",
                tag_text(tag),
                offset,
                length,
                file.len()
            )
        );
        ensure!(!records.iter().any(|x: &Record| x.tag == tag), trf!("表 {} 出现了两次", "Table {} is listed twice", tag_text(tag)));
        records.push(Record { tag, checksum, offset, length });
    }
    Ok(Directory { version, offset: at, search_range, entry_selector, range_shift, records })
}

/// TTC 集合头。
#[derive(Debug, Clone)]
pub struct Collection {
    pub major: u16,
    pub minor: u16,
    pub offsets: Vec<u32>,
    /// 2.0 版的 DSIG（标签、长度、偏移；没有签名时都是 0）。
    pub dsig: Option<(u32, u32, u32)>,
}

pub fn collection(file: &[u8]) -> Result<Collection> {
    let mut r = Rd::new(file, tr!("TTC 集合头", "TTC header"));
    ensure!(r.tag()? == *b"ttcf", tr!("不是 TTC：开头不是 ttcf", "Not a TTC: does not start with ttcf"));
    let major = r.u16()?;
    let minor = r.u16()?;
    ensure!(
        matches!(major, 1 | 2) && minor == 0,
        trf!("未知的 TTC 版本 {}.{}（仅支持 1.0、2.0）", "TTC version {}.{} is unknown (only 1.0 and 2.0 exist)", major, minor)
    );
    let n = r.u32()?;
    ensure!(n > 0, tr!("TTC 里没有字体", "The TTC holds no fonts"));
    ensure!(u64::from(n) * 4 <= file.len() as u64, trf!("TTC 的字体数 {} 超出文件", "The TTC font count {} exceeds the file", n));
    let offsets = (0..n).map(|_| r.u32()).collect::<Result<Vec<_>>>()?;
    let dsig = if major == 2 { Some((r.u32()?, r.u32()?, r.u32()?)) } else { None };
    Ok(Collection { major, minor, offsets, dsig })
}

/// 把若干表写成一个独立的 sfnt：表目录按标签排序，表 4 字节对齐，校验和重算，`head` 的
/// `checkSumAdjustment` 重算。
#[must_use]
pub fn write(version: [u8; 4], tables: &[([u8; 4], &[u8])]) -> Vec<u8> {
    let mut sorted: Vec<&([u8; 4], &[u8])> = tables.iter().collect();
    sorted.sort_by_key(|(t, _)| *t);
    let n = sorted.len();
    let (range, sel, shift) = search_fields(n);
    let mut out = Vec::with_capacity(12 + 16 * n + tables.iter().map(|(_, d)| d.len() + 3).sum::<usize>());
    out.extend_from_slice(&version);
    out.extend_from_slice(&u16::try_from(n).unwrap_or(u16::MAX).to_be_bytes());
    for v in [range, sel, shift] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    let mut at = 12 + 16 * n;
    let mut head_at = None;
    for (tag, data) in &sorted {
        let sum = if tag == b"head" { head_checksum(data) } else { checksum(data) };
        out.extend_from_slice(tag);
        out.extend_from_slice(&sum.to_be_bytes());
        out.extend_from_slice(&u32::try_from(at).unwrap_or(u32::MAX).to_be_bytes());
        out.extend_from_slice(&u32::try_from(data.len()).unwrap_or(u32::MAX).to_be_bytes());
        at += data.len().next_multiple_of(4);
    }
    for (tag, data) in &sorted {
        if tag == b"head" {
            head_at = Some(out.len());
        }
        out.extend_from_slice(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    if let Some(h) = head_at.filter(|h| h + 12 <= out.len()) {
        out[h + 8..h + 12].fill(0);
        let adj = 0xB1B0_AFBAu32.wrapping_sub(checksum(&out));
        out[h + 8..h + 12].copy_from_slice(&adj.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_fields_follow_the_spec() {
        assert_eq!(search_fields(1), (16, 0, 0));
        assert_eq!(search_fields(9), (128, 3, 16));
        assert_eq!(search_fields(16), (256, 4, 0));
        assert_eq!(search_fields(17), (256, 4, 16));
    }

    #[test]
    fn written_font_reads_back() -> Result<()> {
        let head = vec![0u8; 54];
        let f = write(*b"OTTO", &[(*b"name", b"abc"), (*b"head", &head)]);
        let d = directory(&f, 0)?;
        assert_eq!(d.records.iter().map(|r| r.tag).collect::<Vec<_>>(), vec![*b"head", *b"name"]);
        assert!(d.records.iter().all(|r| r.computed(&f) == r.checksum));
        assert_eq!(d.find(b"name").map(|r| r.data(&f)), Some(&b"abc"[..]));
        assert_eq!(checksum(&f), 0xB1B0_AFBA);
        Ok(())
    }

    #[test]
    fn out_of_bounds_table_is_an_error() {
        let mut f = write(*b"OTTO", &[(*b"name", b"abc")]);
        f.truncate(f.len() - 4);
        assert!(directory(&f, 0).is_err());
    }
}
