//! 校验和 zlib；字节读写见 [`vnab_kit::bytes`]。

use anyhow::{Context, Result};
pub use vnab_kit::bytes::*;

/// Adler-32 校验和计算器。
#[derive(Debug, Clone, Copy)]
pub struct Adler {
    a: u32,
    b: u32,
}

impl Default for Adler {
    fn default() -> Self {
        Self { a: 1, b: 0 }
    }
}

impl Adler {
    pub fn update(&mut self, bytes: &[u8]) {
        // 5552 是 u32 不溢出的最长一段。
        for chunk in bytes.chunks(5552) {
            for &x in chunk {
                self.a += u32::from(x);
                self.b += self.a;
            }
            self.a %= 65521;
            self.b %= 65521;
        }
    }

    pub fn value(self) -> u32 {
        (self.b << 16) | self.a
    }

    pub fn of(bytes: &[u8]) -> u32 {
        let mut s = Self::default();
        s.update(bytes);
        s.value()
    }
}

/// zlib 解压到正好 `size` 字节。
pub fn inflate(b: &[u8], size: usize) -> Result<Vec<u8>> {
    use std::io::Read as _;
    let mut out = Vec::with_capacity(size.min(1 << 28));
    flate2::read::ZlibDecoder::new(b).take(size as u64 + 1).read_to_end(&mut out).context(tr!("zlib 解压失败", "zlib decompression failed"))?;
    anyhow::ensure!(out.len() == size, "{}", trf!("解压出 {} 字节，应当是 {size}", "decompressed to {} bytes, expected {size}", out.len()));
    Ok(out)
}

/// zlib 压缩（最高级别）。
pub fn deflate(b: &[u8]) -> Result<Vec<u8>> {
    deflate_level(b, flate2::Compression::best())
}

/// zlib 压缩（默认级别，兼顾压缩率与速度）。
pub fn deflate_default(b: &[u8]) -> Result<Vec<u8>> {
    deflate_level(b, flate2::Compression::default())
}

fn deflate_level(b: &[u8], level: flate2::Compression) -> Result<Vec<u8>> {
    use std::io::Write as _;
    let mut w = flate2::write::ZlibEncoder::new(Vec::new(), level);
    w.write_all(b)?;
    Ok(w.finish()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks() {
        assert_eq!(Adler::of(b"Wikipedia"), 0x11E6_0398);
        let b = vec![0xFF; 20000];
        let mut two = Adler::default();
        two.update(&b[..7000]);
        two.update(&b[7000..]);
        assert_eq!(two.value(), Adler::of(&b));
        assert_eq!(inflate(&deflate(&b).unwrap(), 20000).unwrap(), b);
        assert!(inflate(&deflate(&b).unwrap(), 19999).is_err());
    }
}
