//! 字节读写。读取全部带边界检查，出错时报告偏移；缺省小端。

use anyhow::{Context, Result, bail, ensure};

/// 带边界检查的字节游标。
#[derive(Debug, Clone)]
pub struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }

    pub fn is_end(&self) -> bool {
        self.pos == self.bytes.len()
    }

    /// 剩下的全部（位置不动）。
    pub fn rest(&self) -> &'a [u8] {
        self.bytes.get(self.pos..).unwrap_or_default()
    }

    pub fn seek(&mut self, pos: usize) -> Result<()> {
        if pos > self.bytes.len() {
            bail!("{}", vnab_core::trf!("偏移 0x{pos:X} 超出数据末尾（共 {} 字节）", "offset 0x{pos:X} is past the end of the data ({} bytes)", self.len()));
        }
        self.pos = pos;
        Ok(())
    }

    /// 跳到 4 字节对齐处。
    pub fn align4(&mut self) -> Result<()> {
        self.take((4 - self.pos % 4) % 4).map(|_| ())
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let out = self.pos.checked_add(n).and_then(|end| self.bytes.get(self.pos..end));
        let out = out.with_context(|| {
            vnab_core::trf!("在 0x{:X} 处需要 {n} 字节，但只剩 {} 字节", "need {n} bytes at 0x{:X}, but only {} remain", self.pos, self.remaining())
        })?;
        self.pos += n;
        Ok(out)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(u8::from_le_bytes(self.array()?))
    }

    pub fn i8(&mut self) -> Result<i8> {
        Ok(i8::from_le_bytes(self.array()?))
    }

    pub fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    pub fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.array()?))
    }

    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    pub fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.array()?))
    }

    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    pub fn u32_be(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.array()?))
    }

    pub fn u64_be(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.array()?))
    }

    /// 长度、偏移这类 u32。
    pub fn size(&mut self) -> Result<usize> {
        Ok(self.u32()? as usize)
    }

    /// 个数：后面每项至少 `min` 字节，装不下的当坏数据。
    pub fn count_u32(&mut self, min: usize) -> Result<usize> {
        let at = self.pos;
        let n = self.u32()? as usize;
        if n.checked_mul(min.max(1)).is_none_or(|total| total > self.remaining()) {
            bail!("{}", vnab_core::trf!("0x{at:X} 处的数量 {n} 超出剩余数据", "count {n} at 0x{at:X} exceeds the remaining data"));
        }
        Ok(n)
    }

    /// 以 0 结尾的字节串（不含结尾的 0）。
    pub fn cstr(&mut self) -> Result<&'a [u8]> {
        let n = self.rest().iter().position(|&b| b == 0);
        let n = n.with_context(|| vnab_core::trf!("0x{:X} 处的字符串没有结尾", "unterminated string at 0x{:X}", self.pos))?;
        let s = self.take(n)?;
        self.pos += 1;
        Ok(s)
    }
}

/// 小端字节写入。
#[derive(Debug, Clone, Default)]
pub struct Writer {
    pub buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn bytes(&mut self, v: &[u8]) {
        self.buf.extend_from_slice(v);
    }

    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub fn u16(&mut self, v: u16) {
        self.bytes(&v.to_le_bytes());
    }

    pub fn i16(&mut self, v: i16) {
        self.bytes(&v.to_le_bytes());
    }

    pub fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }

    pub fn i32(&mut self, v: i32) {
        self.bytes(&v.to_le_bytes());
    }

    /// 写入长度；超出类型上限时报错，`what` 是报错里的名称。
    pub fn len_u8(&mut self, n: usize, what: &str) -> Result<()> {
        self.u8(limited(n, what, "u8")?);
        Ok(())
    }

    pub fn len_u16(&mut self, n: usize, what: &str) -> Result<()> {
        self.u16(limited(n, what, "u16")?);
        Ok(())
    }

    pub fn len_u32(&mut self, n: usize, what: &str) -> Result<()> {
        self.u32(limited(n, what, "u32")?);
        Ok(())
    }

    pub fn finish(self) -> Vec<u8> {
        self.buf
    }
}

fn limited<T: TryFrom<usize>>(n: usize, what: &str, kind: &str) -> Result<T> {
    T::try_from(n).ok().with_context(|| vnab_core::trf!("{what}为 {n}，超出 {kind} 上限", "{what} is {n}, exceeding the {kind} limit"))
}

pub fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(*b.get(at..)?.first_chunk()?))
}

pub fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*b.get(at..)?.first_chunk()?))
}

/// UTF-16LE 字节 → 字串。
pub fn utf16(b: &[u8]) -> Result<String> {
    let (units, odd) = b.as_chunks::<2>();
    ensure!(odd.is_empty(), "{}", vnab_core::trf!("UTF-16 文本长度 {} 是奇数", "UTF-16 text length {} is odd", b.len()));
    let units: Vec<u16> = units.iter().map(|c| u16::from_le_bytes(*c)).collect();
    String::from_utf16(&units).context(vnab_core::tr!("UTF-16 文本含无效代理项", "UTF-16 text contains invalid surrogates"))
}

/// 字串 → UTF-16LE 字节。
pub fn utf16_bytes(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// 十六进制（大写、不带空格）。
pub fn hex(b: &[u8]) -> String {
    use std::fmt::Write as _;
    b.iter().fold(String::with_capacity(b.len() * 2), |mut s, v| {
        let _ = write!(s, "{v:02X}");
        s
    })
}

/// 十六进制 → 字节；允许空白分隔。
pub fn unhex(text: &str) -> Result<Vec<u8>> {
    let digits: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let (pairs, odd) = digits.as_chunks::<2>();
    ensure!(odd.is_empty(), "{}", vnab_core::trf!("十六进制串长度是奇数：{text}", "hex string has odd length: {text}"));
    let digit = |c: u8| (c as char).to_digit(16).with_context(|| vnab_core::trf!("“{}”不是十六进制数字", "\"{}\" is not a hex digit", c as char));
    pairs.iter().map(|&[a, b]| Ok((digit(a)? << 4 | digit(b)?) as u8)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_are_checked() {
        let mut r = Reader::new(b"ab\0\x01\x02\x03\x04\xFF\x05\0\0\0");
        assert_eq!((r.cstr().unwrap(), r.u32().unwrap(), r.pos()), (&b"ab"[..], 0x0403_0201, 7));
        assert_eq!((r.i8().unwrap(), r.rest().len(), r.remaining()), (-1, 4, 4));
        assert!(r.count_u32(1).is_err() && r.seek(13).is_err());
        assert!(r.is_end() && r.u8().is_err() && r.take(usize::MAX).is_err() && r.cstr().is_err());
        r.seek(1).unwrap();
        r.align4().unwrap();
        assert_eq!((r.pos(), r.u32_be().unwrap()), (4, 0x0203_04FF));
        assert_eq!((u16_at(&[1, 2, 3], 1), u16_at(&[1], 0), u32_at(&[1, 0, 0, 0], 0)), (Some(0x0302), None, Some(1)));
    }

    #[test]
    fn writes_are_limited() {
        let mut w = Writer::new();
        w.u8(1);
        w.i16(-2);
        w.len_u16(3, "n").unwrap();
        assert!(w.len_u8(256, "n").is_err());
        assert_eq!((w.len(), w.finish()), (5, vec![1, 0xFE, 0xFF, 3, 0]));
        assert_eq!(utf16(&utf16_bytes("あa")).unwrap(), "あa");
        assert!(utf16(&[1]).is_err() && utf16(&[0, 0xD8]).is_err());
        assert_eq!((hex(&[10, 255]), unhex("0a FF").unwrap()), ("0AFF".to_owned(), vec![10, 255]));
        assert!(unhex("0").is_err() && unhex("xx").is_err());
    }
}
