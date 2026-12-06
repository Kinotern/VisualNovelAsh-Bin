//! Hxv4（KiriKiri Z 的新式封包保护）：密钥派生、索引解密、名字哈希、exe 资源的解密。
//!
//! 参考 vnlens 的 `vnlens-crypto/src/cipher/hxv4`、`hash/hxv4.rs` 和 `vnlens-archive/src/krkr/special.rs`（MIT，
//! 改编自 xp3-brute）。派生：参数打散后 BLAKE2s-256；sub_10010550 是 Argon2i v1.3（8 KiB、3 遍、1 道）、
//! SHA3-224、SHAKE256。资源：SHA3-384 + ChaCha8（计数器是异或上去的）。索引是标签在前的 XChaCha20-Poly1305。

use std::collections::HashMap;

use anyhow::{Context, Result, ensure};
use argon2::{Algorithm, Argon2, Params, Version};
use blake2::Blake2s256;
use chacha20poly1305::aead::{AeadInPlace as _, KeyInit as _};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use sha3::digest::{ExtendableOutput as _, Update as _, XofReader as _};
use sha3::{Digest as _, Sha3_224, Sha3_384, Shake256};

use crate::io::{Reader, hex, inflate, utf16_bytes};

/// 一个游戏的全部密钥。
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Keys {
    #[serde(with = "serde_bytes")]
    pub params: Vec<u8>,
    pub index: [u8; 32],
    pub nonces: [[u8; 24]; 2],
    #[serde(with = "serde_bytes")]
    pub table: Vec<u8>,
    /// 名字哈希的媒体名后缀（`STARTUP.TJS` 启动参数冒号前的部分，默认 [`DOMAIN`]）。
    pub domain: String,
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Keys(index {}, domain {})", hex(&self.index), self.domain)
    }
}

impl Keys {
    /// 派生：PARAMS、启动参数 + 警告文字（UTF-16LE）、UNIQUE（UTF-16LE）、8 字节种子。
    pub fn derive(params: &[u8], password: &[u8], unique: &[u8], seed: [u8; 8]) -> Result<Self> {
        ensure!(params.len() >= crate::cxdec::PARAMS, "{}", tr!("Hxv4 的 PARAMS 太短", "Hxv4 PARAMS is too short"));
        let salt = Sha3_224::digest(params);
        let mut material = [0u8; 64];
        let config = Params::new(8, 3, 1, Some(64)).map_err(|e| anyhow::anyhow!("{e}"))?;
        Argon2::new(Algorithm::Argon2i, Version::V0x13, config)
            .hash_password_into(password, salt.get(..16).unwrap_or_default(), &mut material)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        let xor = |a: [u8; 32], b: &[u8]| {
            let mut out = a;
            out.iter_mut().zip(b).for_each(|(x, y)| *x ^= y);
            out
        };
        let index = xor(block(password, 0), &material);
        let alternate = xor(block(params, 1), &material);
        let holder = xor(block(unique, 2), &block(&seed, u32::from_le_bytes([seed[0], seed[1], seed[2], seed[3]])));
        let nonce = |b: [u8; 32]| {
            let mut n = [0u8; 24];
            n.copy_from_slice(b.get(..24).unwrap_or(&[0; 24]));
            n
        };
        let mut shake = Shake256::default();
        shake.update(&material);
        let mut stream = shake.finalize_xof();
        let mut table = vec![0u8; crate::cxdec::TABLE * 4];
        stream.read(&mut table);
        if params.get(17).is_some_and(|v| v & 1 != 0) {
            let mut second = vec![0u8; table.len()];
            stream.read(&mut second);
            table.iter_mut().zip(second).for_each(|(a, b)| *a ^= b);
        }
        Ok(Self { params: params.to_vec(), index, nonces: [nonce(holder), nonce(alternate)], table, domain: DOMAIN.to_owned() })
    }

    /// 设置非默认的媒体名后缀（来自 `STARTUP.TJS` 的 `mediaName`）。
    #[must_use]
    pub fn with_domain(mut self, domain: impl Into<String>) -> Self {
        let domain = domain.into();
        if !domain.is_empty() {
            self.domain = domain;
        }
        self
    }

    /// 整个游戏的密钥：第一个 nonce 的前 8 字节。
    pub fn holder(&self) -> u64 {
        let mut b = [0u8; 8];
        b.copy_from_slice(self.nonces[0].get(..8).unwrap_or(&[0; 8]));
        u64::from_le_bytes(b)
    }

    /// 解开索引的特殊块：返回它的成员表。`second` 用第二个 nonce。
    pub fn open(&self, blob: &[u8], second: bool) -> Result<Bindings> {
        let (tag, body) = blob.split_at_checked(16).context(tr!("Hxv4 索引太短", "Hxv4 index is too short"))?;
        let mut body = body.to_vec();
        XChaCha20Poly1305::new((&self.index).into())
            .decrypt_in_place_detached(XNonce::from_slice(&self.nonces[usize::from(second)]), b"", &mut body, tag.into())
            .map_err(|_| anyhow::anyhow!("{}", tr!("Hxv4 索引的密钥不对", "wrong key for the Hxv4 index")))?;
        let mut r = Reader::new(&body);
        let size = r.size()?;
        bindings(&inflate(r.rest(), size)?)
    }
}

/// 把输入打散成 8 个字再做 BLAKE2s-256。
fn block(input: &[u8], seed: u32) -> [u8; 32] {
    let mut words = [0u32; 8];
    let mut state = 0x0100_0193u32.wrapping_mul(seed ^ 0x811C_9DC5);
    for (i, &b) in input.iter().enumerate() {
        let mut v = u32::from(b) ^ state;
        v = (v ^ (v >> 17)).wrapping_mul(0xED5A_D4BB);
        v = (v ^ (v >> 11)).wrapping_mul(0xAC4C_1B51);
        v = (v ^ (v >> 15)).wrapping_mul(0x3184_8BAB);
        state = v ^ (v >> 14);
        if let Some(w) = words.get_mut(i % 8) {
            *w ^= state;
        }
    }
    let mut hash = Blake2s256::new();
    blake2::Digest::update(&mut hash, input);
    words.iter().for_each(|w| blake2::Digest::update(&mut hash, w.to_le_bytes()));
    blake2::Digest::finalize(hash).into()
}

/// exe 里的加密资源（STARTUP.TJS、BOOTSTRAP）。`path` 是 `bres://./` 后面那一段。
pub fn resource(input: &[u8], path: &str, salt: &[u8]) -> Vec<u8> {
    let mut hash = Sha3_384::new();
    sha3::Digest::update(&mut hash, utf16_bytes(path));
    sha3::Digest::update(&mut hash, salt);
    let material = hash.finalize();
    let word = |b: &[u8], i: usize| crate::io::u32_at(b, i * 4).unwrap_or(0);
    let mut initial = [0u32; 16];
    for (i, w) in initial.iter_mut().enumerate() {
        *w = match i {
            0..4 => word(b"expand 32-byte k", i),
            4..12 => word(&material, i - 4),
            12 | 13 => word(&material, i - 2),
            _ => word(&material, i - 6),
        };
    }
    let mut out = input.to_vec();
    for (i, chunk) in out.chunks_mut(64).enumerate() {
        let mut s = initial;
        s[12] ^= i as u32;
        let x = chacha8(&s);
        let stream = x.iter().zip(s).flat_map(|(a, b)| a.wrapping_add(b).to_le_bytes());
        chunk.iter_mut().zip(stream).for_each(|(d, k)| *d ^= k);
    }
    out
}

fn chacha8(state: &[u32; 16]) -> [u32; 16] {
    const ROUNDS: [[usize; 4]; 8] =
        [[0, 4, 8, 12], [1, 5, 9, 13], [2, 6, 10, 14], [3, 7, 11, 15], [0, 5, 10, 15], [1, 6, 11, 12], [2, 7, 8, 13], [3, 4, 9, 14]];
    let mut x = *state;
    for _ in 0..4 {
        for [a, b, c, d] in ROUNDS {
            let (mut va, mut vb, mut vc, mut vd) = (x[a & 15], x[b & 15], x[c & 15], x[d & 15]);
            for (r1, r2) in [(16, 12), (8, 7)] {
                va = va.wrapping_add(vb);
                vd = (vd ^ va).rotate_left(r1);
                vc = vc.wrapping_add(vd);
                vb = (vb ^ vc).rotate_left(r2);
            }
            (x[a & 15], x[b & 15], x[c & 15], x[d & 15]) = (va, vb, vc, vd);
        }
    }
    x
}

/// 一个哈希名字和它的成员密钥。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Binding {
    #[serde(with = "serde_bytes")]
    pub directory: [u8; 8],
    #[serde(with = "serde_bytes")]
    pub file: [u8; 32],
    pub key: u64,
    pub open: bool,
}

/// 索引里的假名 → 哈希名字（同一份数据可以有几个名字）。只有指向本封包的（槽 0）。
pub type Bindings = HashMap<String, Vec<Binding>>;

/// 特殊块的内容：TJS 的结构数据（大端），目录哈希、[文件哈希, [位置, 密钥]] 交替。
fn bindings(b: &[u8]) -> Result<Bindings> {
    let mut r = Reader::new(b);
    let n = array(&mut r)?;
    let mut out = Bindings::new();
    for _ in 0..n / 2 {
        let directory = octets::<8>(&mut r)?;
        let files = array(&mut r)?;
        for _ in 0..files / 2 {
            let file = octets::<32>(&mut r)?;
            let fields = array(&mut r)?;
            ensure!(fields >= 2, "{}", tr!("Hxv4 索引里的成员不完整", "incomplete Hxv4 entry"));
            let (locator, key) = (integer(&mut r)?, integer(&mut r)?);
            for _ in 2..fields {
                skip(&mut r, 0)?;
            }
            if locator >> 48 == 0 {
                let list = out.entry(fake_name(locator as u32)).or_default();
                let b = Binding { directory, file, key, open: locator >> 32 & 1 != 0 };
                if !list.contains(&b) {
                    list.push(b);
                }
            }
        }
    }
    ensure!(r.remaining() == 0, "{}", tr!("Hxv4 索引后面有多余的数据", "trailing data in the Hxv4 index"));
    Ok(out)
}

fn count(r: &mut Reader<'_>) -> Result<usize> {
    usize::try_from(r.u32_be()? as i32).context(tr!("Hxv4 索引里的个数是负的", "negative count in the Hxv4 index"))
}

fn array(r: &mut Reader<'_>) -> Result<usize> {
    ensure!(r.u8()? == 0x81, "{}", tr!("Hxv4 索引里应当是数组", "expected an array in the Hxv4 index"));
    count(r)
}

fn integer(r: &mut Reader<'_>) -> Result<u64> {
    ensure!(r.u8()? == 4, "{}", tr!("Hxv4 索引里应当是整数", "expected an integer in the Hxv4 index"));
    r.u64_be()
}

fn octets<const N: usize>(r: &mut Reader<'_>) -> Result<[u8; N]> {
    ensure!(r.u8()? == 3 && count(r)? == N, "{}", tr!("Hxv4 索引里的哈希长度不对", "bad hash length in the Hxv4 index"));
    r.array()
}

/// 跳过一个值。
fn skip(r: &mut Reader<'_>, depth: usize) -> Result<()> {
    ensure!(depth < 64, "{}", tr!("Hxv4 索引嵌套太深", "the Hxv4 index nests too deeply"));
    match r.u8()? {
        0 | 1 => {}
        2 => {
            let n = count(r)?;
            r.take(n.saturating_mul(2))?;
        }
        3 => {
            let n = count(r)?;
            r.take(n)?;
        }
        4 | 5 => {
            r.take(8)?;
        }
        kind @ (0x81 | 0xC1) => {
            for _ in 0..count(r)? {
                if kind == 0xC1 {
                    let n = count(r)?;
                    r.take(n.saturating_mul(2))?;
                }
                skip(r, depth + 1)?;
            }
        }
        t => anyhow::bail!("{}", trf!("Hxv4 索引中包含未知类型 {t:02X}", "unknown type {t:02X} in the Hxv4 index")),
    }
    Ok(())
}

/// 索引里的假名：14 位一个字，从 U+5000 起（sub_100179A0）。
pub fn fake_name(mut id: u32) -> String {
    let mut out = String::new();
    loop {
        out.extend(char::from_u32(0x5000 + (id & 0x3FFF)));
        id >>= 14;
        if id == 0 {
            return out;
        }
    }
}

/// 名字哈希的默认后缀（`STARTUP.TJS` 的默认媒体名）。
pub const DOMAIN: &str = "xp3hnp";

/// [`DOMAIN`] 的 UTF-16LE 字节序列。
pub(crate) const DOMAIN_UTF16: [u8; 12] = [b'x', 0, b'p', 0, b'3', 0, b'h', 0, b'n', 0, b'p', 0];

/// 流式 Hxv4 文件名哈希器：支持克隆已吸收前缀的 BLAKE2s-256 状态，消除批量试探循环中的堆分配。
#[derive(Clone)]
pub(crate) struct FileHasher(Blake2s256);

impl FileHasher {
    pub(crate) fn new() -> Self {
        Self(Blake2s256::new())
    }

    #[inline]
    pub(crate) fn update_utf16(&mut self, bytes: &[u8]) {
        blake2::Digest::update(&mut self.0, bytes);
    }

    #[inline]
    pub(crate) fn update_str(&mut self, s: &str) {
        let mut buf = [0u8; 128];
        let mut len = 0;
        for u in s.encode_utf16() {
            if len + 2 > buf.len() {
                blake2::Digest::update(&mut self.0, &buf[..len]);
                len = 0;
            }
            let [lo, hi] = u.to_le_bytes();
            buf[len] = lo;
            buf[len + 1] = hi;
            len += 2;
        }
        if len > 0 {
            blake2::Digest::update(&mut self.0, &buf[..len]);
        }
    }

    /// 附加 [`DOMAIN_UTF16`] 并输出最终 32 字节摘要。
    #[inline]
    pub(crate) fn finish(self) -> [u8; 32] {
        self.finish_with(&DOMAIN_UTF16)
    }

    /// 附加指定媒体名（UTF-16LE 字节）并输出最终 32 字节摘要。
    #[inline]
    pub(crate) fn finish_with(mut self, domain_utf16: &[u8]) -> [u8; 32] {
        blake2::Digest::update(&mut self.0, domain_utf16);
        blake2::Digest::finalize(self.0).into()
    }

    /// 已把媒体名后缀预先并入后缀切片时直接输出最终 32 字节摘要。
    #[inline]
    pub(crate) fn finish_raw(self) -> [u8; 32] {
        blake2::Digest::finalize(self.0).into()
    }
}

/// 文件名的哈希：BLAKE2s-256（UTF-16LE 的名字 + 默认后缀 [`DOMAIN`]）。
#[cfg(test)]
pub fn file_hash(name: &str) -> [u8; 32] {
    file_hash_with(name, DOMAIN)
}

/// 文件名的哈希（指定媒体名 `domain`）：BLAKE2s-256（UTF-16LE 的名字 + 媒体名）。
pub fn file_hash_with(name: &str, domain: &str) -> [u8; 32] {
    let mut h = FileHasher::new();
    h.update_str(name);
    if domain == DOMAIN {
        h.finish()
    } else {
        h.update_str(domain);
        h.finish_raw()
    }
}

/// 目录名的哈希：SipHash-2-4，密钥全 0（默认后缀 [`DOMAIN`]）。目录名以 `/` 结尾。
#[cfg(test)]
pub fn directory_hash(name: &str) -> [u8; 8] {
    directory_hash_with(name, DOMAIN)
}

/// 目录名的哈希（指定媒体名 `domain`）：SipHash-2-4，密钥全 0。目录名以 `/` 结尾。
/// 栈上流式编码 UTF-16LE 并送入 SipHash-2-4，零堆分配。
pub fn directory_hash_with(name: &str, domain: &str) -> [u8; 8] {
    #[inline]
    fn round(v: &mut [u64; 4]) {
        v[0] = v[0].wrapping_add(v[1]);
        v[1] = v[1].rotate_left(13) ^ v[0];
        v[0] = v[0].rotate_left(32);
        v[2] = v[2].wrapping_add(v[3]);
        v[3] = v[3].rotate_left(16) ^ v[2];
        v[0] = v[0].wrapping_add(v[3]);
        v[3] = v[3].rotate_left(21) ^ v[0];
        v[2] = v[2].wrapping_add(v[1]);
        v[1] = v[1].rotate_left(17) ^ v[2];
        v[2] = v[2].rotate_left(32);
    }
    let mut v = [0x736F_6D65_7073_6575u64, 0x646F_7261_6E64_6F6D, 0x6C79_6765_6E65_7261, 0x7465_6462_7974_6573];
    let mut block = [0u8; 8];
    let mut pos = 0usize;
    let mut total_bytes = 0usize;
    for u in name.encode_utf16().chain(domain.encode_utf16()) {
        let [lo, hi] = u.to_le_bytes();
        block[pos] = lo;
        block[pos + 1] = hi;
        pos += 2;
        total_bytes += 2;
        if pos == 8 {
            let m = u64::from_le_bytes(block);
            v[3] ^= m;
            round(&mut v);
            round(&mut v);
            v[0] ^= m;
            pos = 0;
        }
    }
    let mut last = [0u8; 8];
    last[..pos].copy_from_slice(&block[..pos]);
    last[7] = total_bytes as u8;
    let m = u64::from_le_bytes(last);
    v[3] ^= m;
    round(&mut v);
    round(&mut v);
    v[0] ^= m;
    v[2] ^= 0xFF;
    (0..4).for_each(|_| round(&mut v));
    (v[0] ^ v[1] ^ v[2] ^ v[3]).to_le_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(fake_name(0), "\u{5000}");
        assert_eq!(fake_name(0x4001), "\u{5001}\u{5001}");
        assert_ne!(directory_hash("/"), directory_hash("a/"));
        assert_ne!(file_hash("a"), file_hash("A"));
        assert_eq!(file_hash("a"), file_hash_with("a", DOMAIN));
        assert_ne!(file_hash("a"), file_hash_with("a", "custom"));
        assert_eq!(directory_hash("a/"), directory_hash_with("a/", DOMAIN));
        assert_ne!(directory_hash("a/"), directory_hash_with("a/", "custom"));
        let mut h = FileHasher::new();
        h.update_str("a");
        assert_eq!(h.finish_with(&utf16_bytes("custom")), file_hash_with("a", "custom"));
    }

    #[test]
    fn resources_are_symmetric() {
        let (salt, data) = ([7u8; 0x2000], (0..500u32).map(|i| i as u8).collect::<Vec<_>>());
        let c = resource(&data, "path", &salt);
        assert_ne!(c, data);
        assert_eq!(resource(&c, "path", &salt), data);
        assert_ne!(resource(&c, "Path", &salt), data);
    }

    #[test]
    fn index_round_trip() {
        let (params, _) = crate::cxdec::tests::sample();
        let keys = Keys::derive(&params, b"p\0w\0", b"{\0}\0", *b"12345678").unwrap();
        assert_eq!(keys, Keys::derive(&params, b"p\0w\0", b"{\0}\0", *b"12345678").unwrap());
        assert_ne!(keys, Keys::derive(&params, b"q\0w\0", b"{\0}\0", *b"12345678").unwrap());
        // 一个目录一个文件，后面带多余的字段。
        let mut t = vec![0x81, 0, 0, 0, 2, 3, 0, 0, 0, 8];
        t.extend([1; 8]);
        t.extend([0x81, 0, 0, 0, 2, 3, 0, 0, 0, 32]);
        t.extend([2; 32]);
        t.extend([0x81, 0, 0, 0, 3, 4, 0, 0, 0, 1, 0, 0, 0, 5, 4]);
        t.extend(0x1122_3344_5566_7788u64.to_be_bytes());
        t.extend([0xC1, 0, 0, 0, 1, 0, 0, 0, 1, b'a', 0, 5, 0, 0, 0, 0, 0, 0, 0, 0]);
        let mut plain = (t.len() as u32).to_le_bytes().to_vec();
        plain.extend(crate::io::deflate(&t).unwrap());
        let tag = XChaCha20Poly1305::new((&keys.index).into()).encrypt_in_place_detached(XNonce::from_slice(&keys.nonces[1]), b"", &mut plain).unwrap();
        let blob = [tag.as_slice(), &plain].concat();
        let b = keys.open(&blob, true).unwrap();
        assert_eq!(b[&fake_name(5)], [Binding { directory: [1; 8], file: [2; 32], key: 0x1122_3344_5566_7788, open: true }]);
        assert!(keys.open(&blob, false).is_err() && keys.open(&blob[..10], true).is_err());
    }
}
