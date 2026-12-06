//! EAGLS 的加密：两种伪随机数发生器 + 按密钥串取字节异或。
//!
//! | 用在哪 | 发生器 | 种子 | 密钥 |
//! |---|---|---|---|
//! | 封包索引（`*.idx`） | C 运行库 `rand()` | 文件末 4 字节 | 索引密钥（exe 里的一个字符串） |
//! | 脚本（`.dat`）正文 | C 运行库 `rand()` | 文件最后一个字节（按有符号扩展） | 数据密钥 |
//! | 图片（`.gr`）开头 | Lehmer（48271） | 文件最后一个字节 | 数据密钥 |
//!
//! 每个字节：`b ^= key[rand() % key.len()]`。两个密钥都是 exe 里的明文字符串，见 [`Keys`]。

/// MSVC C 运行库的 `rand()`：`seed = seed * 214013 + 2531011`，取 `(seed >> 16) & 0x7FFF`。
pub struct CRand(pub u32);

impl CRand {
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(214013).wrapping_add(2531011);
        (self.0 >> 16) & 0x7fff
    }
}

/// Lehmer 发生器（乘数 48271，Schrage 分解 q = 44488、r = 3399，模 2³¹−1），输出取高 8 位。
/// 播种时先异或 123459876。
pub struct Lehmer(i32);

impl Lehmer {
    pub fn new(seed: i32) -> Self {
        Self(seed ^ 123_459_876)
    }

    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> u32 {
        self.0 = 48271i32.wrapping_mul(self.0 % 44488).wrapping_sub(3399i32.wrapping_mul(self.0 / 44488));
        if self.0 < 0 {
            self.0 = self.0.wrapping_add(i32::MAX);
        }
        (f64::from(self.0) * 4.656_612_875_245_797e-10 * 256.0) as u32
    }
}

/// 两个密钥（exe 里的明文字符串）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keys {
    /// 索引密钥：解 `*.idx`。
    pub index: Vec<u8>,
    /// 数据密钥：解脚本正文和图片开头。
    pub data: Vec<u8>,
}

impl Default for Keys {
    /// 目前见过的 EAGLS 版本都用这一对；引擎 exe 里有这两个串时就是它们（见 [`crate::exe`]）。
    fn default() -> Self {
        Self { index: crate::exe::INDEX_KEY.to_vec(), data: crate::exe::DATA_KEY.to_vec() }
    }
}

/// 用 C 运行库发生器异或 `data` 里每隔 `step` 个字节的一个（`step` = 1 是每个字节）。加密、解密是同一个操作。
pub fn xor_crand(data: &mut [u8], seed: u32, key: &[u8], step: usize) -> anyhow::Result<()> {
    anyhow::ensure!(!key.is_empty(), "{}", tr!("密钥是空的", "the key is empty"));
    let mut r = CRand(seed);
    for b in data.iter_mut().step_by(step.max(1)) {
        *b ^= key[r.next() as usize % key.len()];
    }
    Ok(())
}

/// 用 Lehmer 发生器异或 `data` 的每个字节。
pub fn xor_lehmer(data: &mut [u8], seed: i32, key: &[u8]) -> anyhow::Result<()> {
    anyhow::ensure!(!key.is_empty(), "{}", tr!("密钥是空的", "the key is empty"));
    let mut r = Lehmer::new(seed);
    for b in data {
        *b ^= key[r.next() as usize % key.len()];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generators() {
        // MSVC rand()：种子 1 的前几个输出。
        let mut r = CRand(1);
        assert_eq!([r.next(), r.next(), r.next()], [41, 18467, 6334]);
        // 异或两次还原；step = 2 只动偶数位置。
        let mut d = *b"0123456789";
        xor_crand(&mut d, 0x2C, b"EAGLS_SYSTEM", 2).unwrap();
        assert!(d.iter().skip(1).step_by(2).eq(b"13579".iter()));
        xor_crand(&mut d, 0x2C, b"EAGLS_SYSTEM", 2).unwrap();
        assert_eq!(&d, b"0123456789");
        let mut d = *b"0123456789";
        xor_lehmer(&mut d, 0x14, b"EAGLS_SYSTEM").unwrap();
        xor_lehmer(&mut d, 0x14, b"EAGLS_SYSTEM").unwrap();
        assert_eq!(&d, b"0123456789");
        assert!(xor_crand(&mut d, 1, b"", 1).is_err() && xor_lehmer(&mut d, 1, b"").is_err());
    }
}
