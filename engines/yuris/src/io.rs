//! 引擎用的几种校验；字节读写见 [`vnab_kit::bytes`]。

pub use vnab_kit::bytes::*;

/// MurmurHash2，种子 0（文件名、成员、标签的哈希）。
pub fn murmur2(bytes: &[u8]) -> u32 {
    const M: u32 = 0x5BD1_E995;
    let mut h = bytes.len() as u32;
    let (words, tail) = bytes.as_chunks::<4>();
    for w in words {
        let k = u32::from_le_bytes(*w).wrapping_mul(M);
        h = (k ^ (k >> 24)).wrapping_mul(M) ^ h.wrapping_mul(M);
    }
    if !tail.is_empty() {
        for (i, &b) in tail.iter().enumerate() {
            h ^= u32::from(b) << (8 * i);
        }
        h = h.wrapping_mul(M);
    }
    h = (h ^ (h >> 13)).wrapping_mul(M);
    h ^ (h >> 15)
}

/// 计算 CRC32（IEEE）校验和。
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut c = flate2::Crc::new();
    c.update(bytes);
    c.sum()
}

/// 计算 Adler-32 校验和。
pub fn adler32(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in bytes.chunks(5552) {
        for &v in chunk {
            a += u32::from(v);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    b << 16 | a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
        assert_eq!(murmur2(b""), 0);
        // 尾部 1、2、3 字节都参与。
        assert_ne!(murmur2(b"abcd1"), murmur2(b"abcd2"));
        assert_ne!(murmur2(b"abcd12"), murmur2(b"abcd13"));
        assert_ne!(murmur2(b"abcd123"), murmur2(b"abcd124"));
    }
}
