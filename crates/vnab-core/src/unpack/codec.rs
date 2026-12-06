//! 面向静态 PE 脱壳的纯净压缩与加解密原语：
//! - Raw LZMA1（MPRESS）
//! - LZMAT（MPRESS 旧变体）
//! - aPLib（Enigma Virtual Box）
//! - FIPS-197 AES-256 ECB / CBC + PKCS#7（SteamStub 3.1）
//! - SdWrap 非反射 CRC-32 与 521 字 GFSR PRNG

use anyhow::{Context as _, Result, bail, ensure};

/// SoftDenchi SdWrap `SdW4`..`SdW7` 头部使用的非反射 MSB 优先 CRC-32
/// （多项式 `0x04C11DB7`，初值 `0xFFFF_FFFF`，末尾取反；已对照 `0x405060` 核验）。
#[must_use]
pub fn crc32_sdwrap(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            if (crc & 0x8000_0000) != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
        }
    }
    !crc
}

// =========================================================================
// SdWrap 521 字 GFSR PRNG 流密码（已对照 0x405DD0..0x405ED8 核验）
// =========================================================================

pub fn sdw_prng_xor(buf: &mut [u8], seed: u32) {
    let mut s = [0u32; 521];
    let mut a = seed;
    for slot in s.iter_mut().take(17) {
        let mut c = 0u32;
        for _ in 0..32 {
            a = a.wrapping_mul(0x5D58_8B65).wrapping_add(1);
            c = (c >> 1) | (a & 0x8000_0000);
        }
        *slot = c;
    }
    s[16] = (s[16] << 23) ^ (s[0] >> 9) ^ s[15];
    for i in 17..521 {
        s[i] = (s[i - 17] << 23) ^ (s[i - 16] >> 9) ^ s[i - 1];
    }
    let twist = |st: &mut [u32; 521]| {
        for i in 0..32 {
            st[i] ^= st[i + 489];
        }
        for i in 32..521 {
            st[i] ^= st[i - 32];
        }
    };
    twist(&mut s);
    twist(&mut s);
    twist(&mut s);

    let mut idx = 520usize;
    for byte in buf.iter_mut() {
        idx += 1;
        if idx >= 521 {
            twist(&mut s);
            idx = 0;
        }
        *byte ^= (s[idx] & 0xFF) as u8;
    }
}

// =========================================================================
// FIPS-197 AES-256（ECB 块加解密与 CBC + PKCS#7 解密）
// =========================================================================

#[rustfmt::skip]
const AES_SBOX: [u8; 256] = [
    0x63,0x7c,0x77,0x7b,0xf2,0x6b,0x6f,0xc5,0x30,0x01,0x67,0x2b,0xfe,0xd7,0xab,0x76,
    0xca,0x82,0xc9,0x7d,0xfa,0x59,0x47,0xf0,0xad,0xd4,0xa2,0xaf,0x9c,0xa4,0x72,0xc0,
    0xb7,0xfd,0x93,0x26,0x36,0x3f,0xf7,0xcc,0x34,0xa5,0xe5,0xf1,0x71,0xd8,0x31,0x15,
    0x04,0xc7,0x23,0xc3,0x18,0x96,0x05,0x9a,0x07,0x12,0x80,0xe2,0xeb,0x27,0xb2,0x75,
    0x09,0x83,0x2c,0x1a,0x1b,0x6e,0x5a,0xa0,0x52,0x3b,0xd6,0xb3,0x29,0xe3,0x2f,0x84,
    0x53,0xd1,0x00,0xed,0x20,0xfc,0xb1,0x5b,0x6a,0xcb,0xbe,0x39,0x4a,0x4c,0x58,0xcf,
    0xd0,0xef,0xaa,0xfb,0x43,0x4d,0x33,0x85,0x45,0xf9,0x02,0x7f,0x50,0x3c,0x9f,0xa8,
    0x51,0xa3,0x40,0x8f,0x92,0x9d,0x38,0xf5,0xbc,0xb6,0xda,0x21,0x10,0xff,0xf3,0xd2,
    0xcd,0x0c,0x13,0xec,0x5f,0x97,0x44,0x17,0xc4,0xa7,0x7e,0x3d,0x64,0x5d,0x19,0x73,
    0x60,0x81,0x4f,0xdc,0x22,0x2a,0x90,0x88,0x46,0xee,0xb8,0x14,0xde,0x5e,0x0b,0xdb,
    0xe0,0x32,0x3a,0x0a,0x49,0x06,0x24,0x5c,0xc2,0xd3,0xac,0x62,0x91,0x95,0xe4,0x79,
    0xe7,0xc8,0x37,0x6d,0x8d,0xd5,0x4e,0xa9,0x6c,0x56,0xf4,0xea,0x65,0x7a,0xae,0x08,
    0xba,0x78,0x25,0x2e,0x1c,0xa6,0xb4,0xc6,0xe8,0xdd,0x74,0x1f,0x4b,0xbd,0x8b,0x8a,
    0x70,0x3e,0xb5,0x66,0x48,0x03,0xf6,0x0e,0x61,0x35,0x57,0xb9,0x86,0xc1,0x1d,0x9e,
    0xe1,0xf8,0x98,0x11,0x69,0xd9,0x8e,0x94,0x9b,0x1e,0x87,0xe9,0xce,0x55,0x28,0xdf,
    0x8c,0xa1,0x89,0x0d,0xbf,0xe6,0x42,0x68,0x41,0x99,0x2d,0x0f,0xb0,0x54,0xbb,0x16,
];

#[rustfmt::skip]
const AES_INV_SBOX: [u8; 256] = [
    0x52,0x09,0x6a,0xd5,0x30,0x36,0xa5,0x38,0xbf,0x40,0xa3,0x9e,0x81,0xf3,0xd7,0xfb,
    0x7c,0xe3,0x39,0x82,0x9b,0x2f,0xff,0x87,0x34,0x8e,0x43,0x44,0xc4,0xde,0xe9,0xcb,
    0x54,0x7b,0x94,0x32,0xa6,0xc2,0x23,0x3d,0xee,0x4c,0x95,0x0b,0x42,0xfa,0xc3,0x4e,
    0x08,0x2e,0xa1,0x66,0x28,0xd9,0x24,0xb2,0x76,0x5b,0xa2,0x49,0x6d,0x8b,0xd1,0x25,
    0x72,0xf8,0xf6,0x64,0x86,0x68,0x98,0x16,0xd4,0xa4,0x5c,0xcc,0x5d,0x65,0xb6,0x92,
    0x6c,0x70,0x48,0x50,0xfd,0xed,0xb9,0xda,0x5e,0x15,0x46,0x57,0xa7,0x8d,0x9d,0x84,
    0x90,0xd8,0xab,0x00,0x8c,0xbc,0xd3,0x0a,0xf7,0xe4,0x58,0x05,0xb8,0xb3,0x45,0x06,
    0xd0,0x2c,0x1e,0x8f,0xca,0x3f,0x0f,0x02,0xc1,0xaf,0xbd,0x03,0x01,0x13,0x8a,0x6b,
    0x3a,0x91,0x11,0x41,0x4f,0x67,0xdc,0xea,0x97,0xf2,0xcf,0xce,0xf0,0xb4,0xe6,0x73,
    0x96,0xac,0x74,0x22,0xe7,0xad,0x35,0x85,0xe2,0xf9,0x37,0xe8,0x1c,0x75,0xdf,0x6e,
    0x47,0xf1,0x1a,0x71,0x1d,0x29,0xc5,0x89,0x6f,0xb7,0x62,0x0e,0xaa,0x18,0xbe,0x1b,
    0xfc,0x56,0x3e,0x4b,0xc6,0xd2,0x79,0x20,0x9a,0xdb,0xc0,0xfe,0x78,0xcd,0x5a,0xf4,
    0x1f,0xdd,0xa8,0x33,0x88,0x07,0xc7,0x31,0xb1,0x12,0x10,0x59,0x27,0x80,0xec,0x5f,
    0x60,0x51,0x7f,0xa9,0x19,0xb5,0x4a,0x0d,0x2d,0xe5,0x7a,0x9f,0x93,0xc9,0x9c,0xef,
    0xa0,0xe0,0x3b,0x4d,0xae,0x2a,0xf5,0xb0,0xc8,0xeb,0xbb,0x3c,0x83,0x53,0x99,0x61,
    0x17,0x2b,0x04,0x7e,0xba,0x77,0xd6,0x26,0xe1,0x69,0x14,0x63,0x55,0x21,0x0c,0x7d,
];

const AES_RCON: [u8; 8] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80];

#[inline]
fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0x1B;
        }
        b >>= 1;
    }
    p
}

pub struct Aes256 {
    rk: [[u8; 16]; 15],
}

impl Aes256 {
    #[must_use]
    pub fn new(key: &[u8; 32]) -> Self {
        let mut w = [0u8; 240];
        w[..32].copy_from_slice(key);
        let mut rcon_idx = 0usize;
        let mut i = 32usize;
        while i < 240 {
            let mut t = [w[i - 4], w[i - 3], w[i - 2], w[i - 1]];
            if i.is_multiple_of(32) {
                t = [AES_SBOX[usize::from(t[1])] ^ AES_RCON[rcon_idx], AES_SBOX[usize::from(t[2])], AES_SBOX[usize::from(t[3])], AES_SBOX[usize::from(t[0])]];
                rcon_idx += 1;
            } else if i % 32 == 16 {
                for b in &mut t {
                    *b = AES_SBOX[usize::from(*b)];
                }
            }
            for k in 0..4 {
                w[i + k] = w[i - 32 + k] ^ t[k];
            }
            i += 4;
        }
        let mut rk = [[0u8; 16]; 15];
        for r in 0..15 {
            rk[r].copy_from_slice(&w[r * 16..(r + 1) * 16]);
        }
        Self { rk }
    }

    #[cfg(test)]
    #[must_use]
    pub fn encrypt_block(&self, block: &[u8; 16]) -> [u8; 16] {
        let mut s = *block;
        for (a, b) in s.iter_mut().zip(&self.rk[0]) {
            *a ^= *b;
        }
        for r in 1..=14 {
            for b in &mut s {
                *b = AES_SBOX[usize::from(*b)];
            }
            // ShiftRows
            let t = s;
            s[1] = t[5];
            s[5] = t[9];
            s[9] = t[13];
            s[13] = t[1];
            s[2] = t[10];
            s[6] = t[14];
            s[10] = t[2];
            s[14] = t[6];
            s[3] = t[15];
            s[7] = t[3];
            s[11] = t[7];
            s[15] = t[11];
            if r < 14 {
                for c in 0..4 {
                    let o = c * 4;
                    let (a0, a1, a2, a3) = (s[o], s[o + 1], s[o + 2], s[o + 3]);
                    s[o] = gf_mul(a0, 2) ^ gf_mul(a1, 3) ^ a2 ^ a3;
                    s[o + 1] = a0 ^ gf_mul(a1, 2) ^ gf_mul(a2, 3) ^ a3;
                    s[o + 2] = a0 ^ a1 ^ gf_mul(a2, 2) ^ gf_mul(a3, 3);
                    s[o + 3] = gf_mul(a0, 3) ^ a1 ^ a2 ^ gf_mul(a3, 2);
                }
            }
            for (a, b) in s.iter_mut().zip(&self.rk[r]) {
                *a ^= *b;
            }
        }
        s
    }

    #[must_use]
    pub fn decrypt_block(&self, block: &[u8; 16]) -> [u8; 16] {
        let mut s = *block;
        for (a, b) in s.iter_mut().zip(&self.rk[14]) {
            *a ^= *b;
        }
        for r in (0..14).rev() {
            // InvShiftRows
            let t = s;
            s[1] = t[13];
            s[5] = t[1];
            s[9] = t[5];
            s[13] = t[9];
            s[2] = t[10];
            s[6] = t[14];
            s[10] = t[2];
            s[14] = t[6];
            s[3] = t[7];
            s[7] = t[11];
            s[11] = t[15];
            s[15] = t[3];
            // InvSubBytes
            for b in &mut s {
                *b = AES_INV_SBOX[usize::from(*b)];
            }
            for (a, b) in s.iter_mut().zip(&self.rk[r]) {
                *a ^= *b;
            }
            if r > 0 {
                for c in 0..4 {
                    let o = c * 4;
                    let (a0, a1, a2, a3) = (s[o], s[o + 1], s[o + 2], s[o + 3]);
                    s[o] = gf_mul(a0, 14) ^ gf_mul(a1, 11) ^ gf_mul(a2, 13) ^ gf_mul(a3, 9);
                    s[o + 1] = gf_mul(a0, 9) ^ gf_mul(a1, 14) ^ gf_mul(a2, 11) ^ gf_mul(a3, 13);
                    s[o + 2] = gf_mul(a0, 13) ^ gf_mul(a1, 9) ^ gf_mul(a2, 14) ^ gf_mul(a3, 11);
                    s[o + 3] = gf_mul(a0, 11) ^ gf_mul(a1, 13) ^ gf_mul(a2, 9) ^ gf_mul(a3, 14);
                }
            }
        }
        s
    }

    pub fn decrypt_cbc_pkcs7(&self, iv: &[u8; 16], ciphertext: &[u8]) -> Result<Vec<u8>> {
        ensure!(
            !ciphertext.is_empty() && ciphertext.len().is_multiple_of(16),
            "{}",
            tr!("AES-256-CBC 密文长度不是 16 的倍数", "AES-256-CBC ciphertext length is not a multiple of 16")
        );
        let mut out = Vec::with_capacity(ciphertext.len());
        let mut prev = *iv;
        for blk in ciphertext.as_chunks::<16>().0 {
            let mut dec = self.decrypt_block(blk);
            for (d, p) in dec.iter_mut().zip(&prev) {
                *d ^= *p;
            }
            out.extend_from_slice(&dec);
            prev = *blk;
        }
        let pad = usize::from(*out.last().unwrap_or(&0));
        ensure!(
            (1..=16).contains(&pad) && pad <= out.len() && out[out.len() - pad..].iter().all(|&b| usize::from(b) == pad),
            "{}",
            tr!("AES-256-CBC PKCS#7 填充校验失败（密钥或 IV 不匹配）", "AES-256-CBC PKCS#7 padding check failed (key or IV mismatch)")
        );
        out.truncate(out.len() - pad);
        Ok(out)
    }

    #[cfg(test)]
    #[must_use]
    pub fn encrypt_cbc_pkcs7(&self, iv: &[u8; 16], plaintext: &[u8]) -> Vec<u8> {
        let pad = 16 - (plaintext.len() % 16);
        let mut padded = Vec::with_capacity(plaintext.len() + pad);
        padded.extend_from_slice(plaintext);
        padded.resize(plaintext.len() + pad, pad as u8);
        let mut out = Vec::with_capacity(padded.len());
        let mut prev = *iv;
        for chunk in padded.as_chunks::<16>().0 {
            let mut blk = [0u8; 16];
            for ((d, &p), &pv) in blk.iter_mut().zip(chunk).zip(&prev) {
                *d = p ^ pv;
            }
            let enc = self.encrypt_block(&blk);
            out.extend_from_slice(&enc);
            prev = enc;
        }
        out
    }
}

// =========================================================================
// aPLib 解压器（标准 `aP_depack` 纯净实现）
// =========================================================================

pub fn aplib_decompress(src: &[u8], max_out: usize) -> Result<Vec<u8>> {
    aplib_decompress_inner(src, None, max_out, false, false)
}

/// 严格校验展开长度（可选校验流尾无剩余字节并检查当前任务取消状态）的 aPLib 解压。
pub(crate) fn aplib_decompress_exact(src: &[u8], expected: usize, strict: bool) -> Result<Vec<u8>> {
    ensure!(expected > 0, "{}", tr!("aPLib 期望输出为空", "empty aPLib output"));
    aplib_decompress_inner(src, Some(expected), expected, strict, true)
}

fn aplib_decompress_inner(src: &[u8], expected: Option<usize>, max_out: usize, strict: bool, check_cancel: bool) -> Result<Vec<u8>> {
    if check_cancel {
        crate::unpack::enigma::devirt::budget::check_task()?;
    }
    ensure!(!src.is_empty(), "{}", tr!("aPLib 输入为空", "aPLib input is empty"));
    let mut out = Vec::new();
    if let Some(exp) = expected {
        out.try_reserve_exact(exp).context(tr!("无法分配声明的 aPLib 输出缓冲", "cannot allocate declared aPLib output"))?;
    } else {
        out.reserve(src.len().saturating_mul(2).min(max_out));
    }
    let mut pos = 0usize;
    let mut tag = 0u8;
    let mut bitcount = 0u8;

    let mut get_bit = |pos: &mut usize| -> Result<u32> {
        if bitcount == 0 {
            let Some(&b) = src.get(*pos) else {
                bail!("{}", tr!("aPLib 流意外截断", "unexpected end of aPLib stream"));
            };
            *pos += 1;
            tag = b;
            bitcount = 8;
        }
        let bit = u32::from((tag >> 7) & 1);
        tag <<= 1;
        bitcount -= 1;
        Ok(bit)
    };

    let get_gamma = |pos: &mut usize, gb: &mut dyn FnMut(&mut usize) -> Result<u32>| -> Result<usize> {
        let mut res = 1u32;
        loop {
            let bit = gb(pos)?;
            res = res.checked_mul(2).and_then(|v| v.checked_add(bit)).ok_or_else(|| anyhow::anyhow!("{}", tr!("aPLib 长度溢出", "aPLib gamma overflow")))?;
            if gb(pos)? == 0 {
                return Ok(res as usize);
            }
        }
    };

    let copy_match = |out: &mut Vec<u8>, offs: usize, len: usize| -> Result<()> {
        ensure!(
            offs > 0 && offs <= out.len(),
            "{}",
            trf!("aPLib 回溯偏移越界（偏移 {offs}，已解 {}）", "aPLib back-reference out of range (offset {offs}, len {})", out.len())
        );
        ensure!(out.len().saturating_add(len) <= max_out, "{}", tr!("aPLib 解压超出上限", "aPLib output exceeds size limit"));
        for i in 0..len {
            if check_cancel && i != 0 && i & 0xFFFF == 0 {
                crate::unpack::enigma::devirt::budget::check_task()?;
            }
            let b = out[out.len() - offs];
            out.push(b);
        }
        Ok(())
    };

    out.push(src[pos]);
    pos += 1;
    let mut lwm = false;
    let mut r0 = 0usize;
    let mut tokens = 0u32;
    let mut terminated = false;

    while pos <= src.len() {
        if check_cancel && tokens & 0xFFF == 0 {
            crate::unpack::enigma::devirt::budget::check_task()?;
        }
        tokens = tokens.wrapping_add(1);
        if get_bit(&mut pos)? != 0 {
            if get_bit(&mut pos)? != 0 {
                if get_bit(&mut pos)? != 0 {
                    let mut offs = 0usize;
                    for _ in 0..4 {
                        offs = (offs << 1) | (get_bit(&mut pos)? as usize);
                    }
                    ensure!(out.len() < max_out, "{}", tr!("aPLib 解压超出上限", "aPLib output exceeds size limit"));
                    if offs == 0 {
                        out.push(0);
                    } else {
                        ensure!(offs <= out.len(), "{}", tr!("aPLib 短偏移越界", "aPLib short match out of range"));
                        let b = out[out.len() - offs];
                        out.push(b);
                    }
                    lwm = false;
                } else {
                    let Some(&byte) = src.get(pos) else {
                        bail!("{}", tr!("aPLib 流意外截断", "unexpected end of aPLib stream"));
                    };
                    pos += 1;
                    let len = 2 + usize::from(byte & 1);
                    let offs = usize::from(byte >> 1);
                    if offs == 0 {
                        terminated = true;
                        break;
                    }
                    copy_match(&mut out, offs, len)?;
                    r0 = offs;
                    lwm = true;
                }
            } else {
                let mut offs = get_gamma(&mut pos, &mut get_bit)?;
                if !lwm && offs == 2 {
                    let len = get_gamma(&mut pos, &mut get_bit)?;
                    copy_match(&mut out, r0, len)?;
                } else {
                    let sub = if lwm { 2 } else { 3 };
                    ensure!(offs >= sub, "{}", tr!("aPLib 偏移无效", "invalid aPLib match offset"));
                    offs -= sub;
                    let Some(&low) = src.get(pos) else {
                        bail!("{}", tr!("aPLib 流意外截断", "unexpected end of aPLib stream"));
                    };
                    pos += 1;
                    offs = offs
                        .checked_mul(256)
                        .and_then(|high| high.checked_add(usize::from(low)))
                        .ok_or_else(|| anyhow::anyhow!("{}", tr!("aPLib 偏移溢出", "aPLib match offset overflow")))?;
                    let extra = usize::from(offs >= 0x7D00) + usize::from(offs >= 0x0500) + 2 * usize::from(offs < 0x80);
                    let len = get_gamma(&mut pos, &mut get_bit)?
                        .checked_add(extra)
                        .ok_or_else(|| anyhow::anyhow!("{}", tr!("aPLib 匹配长度溢出", "aPLib match length overflow")))?;
                    copy_match(&mut out, offs, len)?;
                    r0 = offs;
                }
                lwm = true;
            }
        } else {
            let Some(&b) = src.get(pos) else {
                bail!("{}", tr!("aPLib 流意外截断", "unexpected end of aPLib stream"));
            };
            pos += 1;
            ensure!(out.len() < max_out, "{}", tr!("aPLib 解压超出上限", "aPLib output exceeds size limit"));
            out.push(b);
            lwm = false;
        }
    }

    if let Some(exp) = expected {
        ensure!(terminated, "{}", tr!("aPLib 流缺少终止标记", "aPLib stream missing terminator"));
        ensure!(out.len() == exp, "{}", trf!("aPLib 展开长度不匹配：{} != {exp}", "aPLib expanded size mismatch: {} != {exp}", out.len()));
        ensure!(!strict || pos == src.len(), "{}", tr!("aPLib 终止标记后存在未消费字节", "unconsumed bytes after aPLib terminator"));
    }

    Ok(out)
}

// =========================================================================
// Raw LZMA1 解压器（面向 MPRESS 的纯净区间解码器）
// =========================================================================

const NUM_STATES: usize = 12;
const NUM_POS_STATES_MAX: usize = 16;
const NUM_LEN_TO_POS_STATES: usize = 4;
const NUM_ALIGN_BITS: usize = 4;
const START_POS_MODEL_INDEX: usize = 4;
const END_POS_MODEL_INDEX: usize = 14;
const NUM_FULL_DISTANCES: usize = 1 << (END_POS_MODEL_INDEX / 2); // 128
const MATCH_MIN_LEN: usize = 2;
const PROB_INIT: u16 = 1024;
const NUM_BIT_MODEL_TOTAL_BITS: u32 = 11;
const NUM_MOVE_BITS: u32 = 5;
const TOP_VALUE: u32 = 1 << 24;

struct RangeDec<'a> {
    src: &'a [u8],
    pos: usize,
    range: u32,
    code: u32,
}

impl<'a> RangeDec<'a> {
    fn new(src: &'a [u8]) -> Result<Self> {
        ensure!(src.len() >= 5, "{}", tr!("LZMA 流不足 5 字节", "LZMA stream shorter than 5 bytes"));
        ensure!(src[0] == 0, "{}", tr!("LZMA 范围编码首字节非 0", "LZMA range coder leading byte is non-zero"));
        let code = u32::from_be_bytes([src[1], src[2], src[3], src[4]]);
        Ok(Self { src, pos: 5, range: 0xFFFF_FFFF, code })
    }

    #[inline]
    fn normalize(&mut self) {
        if self.range < TOP_VALUE {
            self.range <<= 8;
            let b = self.src.get(self.pos).copied().unwrap_or(0);
            self.pos += 1;
            self.code = (self.code << 8) | u32::from(b);
        }
    }

    #[inline]
    fn decode_bit(&mut self, prob: &mut u16) -> u32 {
        let p = u32::from(*prob);
        let bound = (self.range >> NUM_BIT_MODEL_TOTAL_BITS) * p;
        let bit = if self.code < bound {
            self.range = bound;
            *prob = (*prob).wrapping_add((((1u32 << NUM_BIT_MODEL_TOTAL_BITS) - p) >> NUM_MOVE_BITS) as u16);
            0
        } else {
            self.range -= bound;
            self.code -= bound;
            *prob = (*prob).wrapping_sub((p >> NUM_MOVE_BITS) as u16);
            1
        };
        self.normalize();
        bit
    }

    #[inline]
    fn decode_direct_bits(&mut self, count: u32) -> u32 {
        let mut res = 0u32;
        for _ in 0..count {
            self.range >>= 1;
            self.code = self.code.wrapping_sub(self.range);
            let t = 0u32.wrapping_sub(self.code >> 31);
            self.code = self.code.wrapping_add(self.range & t);
            res = (res << 1) | (t.wrapping_add(1));
            self.normalize();
        }
        res
    }

    #[inline]
    fn decode_bit_tree(&mut self, probs: &mut [u16], num_bits: u32) -> usize {
        let mut m = 1usize;
        for _ in 0..num_bits {
            m = (m << 1) | (self.decode_bit(&mut probs[m]) as usize);
        }
        m - (1usize << num_bits)
    }

    #[inline]
    fn decode_reverse_bit_tree(&mut self, probs: &mut [u16], num_bits: u32) -> usize {
        let mut m = 1usize;
        let mut sym = 0usize;
        for i in 0..num_bits {
            let bit = self.decode_bit(&mut probs[m]) as usize;
            m = (m << 1) | bit;
            sym |= bit << i;
        }
        sym
    }
}

struct LenDecoder {
    choice: u16,
    choice2: u16,
    low: [[u16; 8]; NUM_POS_STATES_MAX],
    mid: [[u16; 8]; NUM_POS_STATES_MAX],
    high: [u16; 256],
}

impl LenDecoder {
    fn new() -> Self {
        Self {
            choice: PROB_INIT,
            choice2: PROB_INIT,
            low: [[PROB_INIT; 8]; NUM_POS_STATES_MAX],
            mid: [[PROB_INIT; 8]; NUM_POS_STATES_MAX],
            high: [PROB_INIT; 256],
        }
    }

    fn decode(&mut self, rc: &mut RangeDec<'_>, pos_state: usize) -> usize {
        if rc.decode_bit(&mut self.choice) == 0 {
            rc.decode_bit_tree(&mut self.low[pos_state], 3)
        } else if rc.decode_bit(&mut self.choice2) == 0 {
            8 + rc.decode_bit_tree(&mut self.mid[pos_state], 3)
        } else {
            16 + rc.decode_bit_tree(&mut self.high, 8)
        }
    }
}

/// 解压裸 LZMA1 流（直接从 5 字节区间编码器头开始，无 13 字节标准头）。
pub fn lzma1_decompress(src: &[u8], out_len: usize, lc: u8, lp: u8, pb: u8) -> Result<Vec<u8>> {
    ensure!(lc <= 8 && lp <= 4 && pb <= 4, "{}", trf!("LZMA 参数非法（lc={lc}, lp={lp}, pb={pb}）", "invalid LZMA properties (lc={lc}, lp={lp}, pb={pb})"));
    let mut rc = RangeDec::new(src)?;
    let mut out = Vec::with_capacity(out_len);

    let pos_mask = (1usize << pb) - 1;
    let lp_mask = (1usize << lp) - 1;
    let lit_probs_len = 0x300usize << (usize::from(lc) + usize::from(lp));
    let mut lit_probs = vec![PROB_INIT; lit_probs_len];

    let mut is_match = [[PROB_INIT; NUM_POS_STATES_MAX]; NUM_STATES];
    let mut is_rep = [PROB_INIT; NUM_STATES];
    let mut is_rep_g0 = [PROB_INIT; NUM_STATES];
    let mut is_rep_g1 = [PROB_INIT; NUM_STATES];
    let mut is_rep_g2 = [PROB_INIT; NUM_STATES];
    let mut is_rep0_long = [[PROB_INIT; NUM_POS_STATES_MAX]; NUM_STATES];
    let mut pos_slot = [[PROB_INIT; 64]; NUM_LEN_TO_POS_STATES];
    let mut spec_pos = [PROB_INIT; NUM_FULL_DISTANCES - END_POS_MODEL_INDEX + 1];
    let mut align = [PROB_INIT; 1 << NUM_ALIGN_BITS];
    let mut len_dec = LenDecoder::new();
    let mut rep_len_dec = LenDecoder::new();

    let mut state = 0usize;
    let mut rep = [0usize; 4];

    while out.len() < out_len {
        let pos_state = out.len() & pos_mask;
        if rc.decode_bit(&mut is_match[state][pos_state]) == 0 {
            // 字面字节
            let prev = out.last().copied().unwrap_or(0);
            let lit_state = ((out.len() & lp_mask) << lc) + (usize::from(prev) >> (8 - lc));
            let base = lit_state * 0x300;
            let probs = &mut lit_probs[base..base + 0x300];
            let mut sym = 1usize;
            if state >= 7 {
                let mut match_byte = out.get(out.len().wrapping_sub(rep[0] + 1)).copied().unwrap_or(0);
                while sym < 0x100 {
                    let match_bit = usize::from((match_byte >> 7) & 1);
                    match_byte <<= 1;
                    let bit = rc.decode_bit(&mut probs[((1 + match_bit) << 8) + sym]) as usize;
                    sym = (sym << 1) | bit;
                    if match_bit != bit {
                        break;
                    }
                }
            }
            while sym < 0x100 {
                let bit = rc.decode_bit(&mut probs[sym]) as usize;
                sym = (sym << 1) | bit;
            }
            out.push((sym & 0xFF) as u8);
            state = if state < 4 {
                0
            } else if state < 10 {
                state - 3
            } else {
                state - 6
            };
        } else {
            let len;
            if rc.decode_bit(&mut is_rep[state]) == 1 {
                if rc.decode_bit(&mut is_rep_g0[state]) == 0 {
                    if rc.decode_bit(&mut is_rep0_long[state][pos_state]) == 0 {
                        state = if state < 7 { 9 } else { 11 };
                        let dist = rep[0] + 1;
                        ensure!(dist <= out.len(), "{}", tr!("LZMA 短重复偏移越界", "LZMA short rep distance out of range"));
                        let b = out[out.len() - dist];
                        out.push(b);
                        continue;
                    }
                } else {
                    let dist = if rc.decode_bit(&mut is_rep_g1[state]) == 0 {
                        rep[1]
                    } else if rc.decode_bit(&mut is_rep_g2[state]) == 0 {
                        let d = rep[2];
                        rep[2] = rep[1];
                        d
                    } else {
                        let d = rep[3];
                        rep[3] = rep[2];
                        rep[2] = rep[1];
                        d
                    };
                    rep[1] = rep[0];
                    rep[0] = dist;
                }
                len = rep_len_dec.decode(&mut rc, pos_state) + MATCH_MIN_LEN;
                state = if state < 7 { 8 } else { 11 };
            } else {
                rep[3] = rep[2];
                rep[2] = rep[1];
                rep[1] = rep[0];
                len = len_dec.decode(&mut rc, pos_state) + MATCH_MIN_LEN;
                state = if state < 7 { 7 } else { 10 };
                let lps = (len - MATCH_MIN_LEN).min(NUM_LEN_TO_POS_STATES - 1);
                let slot = rc.decode_bit_tree(&mut pos_slot[lps], 6);
                if slot >= START_POS_MODEL_INDEX {
                    let num_direct = (slot >> 1) - 1;
                    let mut dist = (2 | (slot & 1)) << num_direct;
                    if slot < END_POS_MODEL_INDEX {
                        let off = dist - slot;
                        dist += rc.decode_reverse_bit_tree(&mut spec_pos[off..], num_direct as u32);
                    } else {
                        dist += (rc.decode_direct_bits((num_direct - NUM_ALIGN_BITS) as u32) as usize) << NUM_ALIGN_BITS;
                        dist += rc.decode_reverse_bit_tree(&mut align, NUM_ALIGN_BITS as u32);
                        if dist == 0xFFFF_FFFF {
                            // 流结束标记
                            break;
                        }
                    }
                    rep[0] = dist;
                } else {
                    rep[0] = slot;
                }
            }
            let dist = rep[0] + 1;
            ensure!(
                dist <= out.len(),
                "{}",
                trf!("LZMA 匹配偏移越界（dist={dist}，已解 {}）", "LZMA match distance out of range (dist={dist}, out={})", out.len())
            );
            let copy = len.min(out_len - out.len());
            for _ in 0..copy {
                let b = out[out.len() - dist];
                out.push(b);
            }
        }
    }

    ensure!(
        out.len() == out_len,
        "{}",
        trf!("LZMA 解压长度不符（得到 {}，期望 {out_len}）", "LZMA output size mismatch (got {}, expected {out_len})", out.len())
    );
    Ok(out)
}

// =========================================================================
// LZMAT 解压器（MPRESS LZMAT 模式）
// =========================================================================

pub fn lzmat_decompress(src: &[u8], out_len: usize) -> Result<Vec<u8>> {
    ensure!(!src.is_empty(), "{}", tr!("LZMAT 输入为空", "LZMAT input is empty"));
    let mut out = Vec::with_capacity(out_len);
    out.push(src[0]);
    let mut in_pos = 1usize;
    let mut cur_nib: Option<u8> = None;

    let read_nibble = |in_pos: &mut usize, cur_nib: &mut Option<u8>| -> Result<u8> {
        if let Some(hi) = cur_nib.take() {
            Ok(hi)
        } else {
            let Some(&b) = src.get(*in_pos) else {
                bail!("{}", tr!("LZMAT 流意外截断", "unexpected end of LZMAT stream"));
            };
            *in_pos += 1;
            *cur_nib = Some(b >> 4);
            Ok(b & 0x0F)
        }
    };

    while in_pos < src.len() && out.len() < out_len {
        let Some(&tag) = src.get(in_pos) else { break };
        in_pos += 1;
        for bit in 0..8 {
            if out.len() >= out_len || in_pos >= src.len() {
                break;
            }
            if (tag & (0x80 >> bit)) != 0 {
                // 匹配拷贝
                let (dist, mut len): (usize, usize) = if out.len() > 0x0800 {
                    let lo = usize::from(*src.get(in_pos).ok_or_else(|| anyhow::anyhow!("{}", tr!("LZMAT 流意外截断", "unexpected end of LZMAT stream")))?);
                    let hi = usize::from(*src.get(in_pos + 1).ok_or_else(|| anyhow::anyhow!("{}", tr!("LZMAT 流意外截断", "unexpected end of LZMAT stream")))?);
                    in_pos += 2;
                    let w = lo | (hi << 8);
                    let d = (w & 0x0FFF) + 1;
                    let l = (w >> 12) + 3;
                    (d, l)
                } else {
                    let lo = usize::from(*src.get(in_pos).ok_or_else(|| anyhow::anyhow!("{}", tr!("LZMAT 流意外截断", "unexpected end of LZMAT stream")))?);
                    in_pos += 1;
                    let nib = usize::from(read_nibble(&mut in_pos, &mut cur_nib)?);
                    let w = lo | (nib << 8);
                    let d = (w & 0x07FF) + 1;
                    let l = if (w & 0x0800) != 0 {
                        let extra = usize::from(read_nibble(&mut in_pos, &mut cur_nib)?);
                        extra + 3
                    } else {
                        2
                    };
                    (d, l)
                };
                if len == 18 {
                    let mut extra = usize::from(read_nibble(&mut in_pos, &mut cur_nib)?);
                    if extra == 0x0F {
                        let b = usize::from(*src.get(in_pos).ok_or_else(|| anyhow::anyhow!("{}", tr!("LZMAT 流意外截断", "unexpected end of LZMAT stream")))?);
                        in_pos += 1;
                        extra += b;
                        if b == 0xFF {
                            let b0 =
                                usize::from(*src.get(in_pos).ok_or_else(|| anyhow::anyhow!("{}", tr!("LZMAT 流意外截断", "unexpected end of LZMAT stream")))?);
                            let b1 = usize::from(
                                *src.get(in_pos + 1).ok_or_else(|| anyhow::anyhow!("{}", tr!("LZMAT 流意外截断", "unexpected end of LZMAT stream")))?,
                            );
                            in_pos += 2;
                            extra = b0 | (b1 << 8);
                        }
                    }
                    len += extra;
                }
                ensure!(dist > 0 && dist <= out.len(), "{}", tr!("LZMAT 回溯偏移越界", "LZMAT back-reference out of range"));
                let copy = len.min(out_len - out.len());
                for _ in 0..copy {
                    let b = out[out.len() - dist];
                    out.push(b);
                }
            } else {
                let b = *src.get(in_pos).ok_or_else(|| anyhow::anyhow!("{}", tr!("LZMAT 流意外截断", "unexpected end of LZMAT stream")))?;
                in_pos += 1;
                out.push(b);
            }
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes256_matches_fips197_c3_and_cbc_roundtrip() {
        let key: [u8; 32] = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17,
            0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
        ];
        let pt: [u8; 16] = [0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff];
        let want: [u8; 16] = [0x8e, 0xa2, 0xb7, 0xca, 0x51, 0x67, 0x45, 0xbf, 0xea, 0xfc, 0x49, 0x90, 0x4b, 0x49, 0x60, 0x89];
        let aes = Aes256::new(&key);
        let ct = aes.encrypt_block(&pt);
        assert_eq!(ct, want);
        assert_eq!(aes.decrypt_block(&ct), pt);

        let iv = [0x42u8; 16];
        let msg = b"SteamStub 3.1 AES-256-CBC roundtrip payload!";
        let enc = aes.encrypt_cbc_pkcs7(&iv, msg);
        let dec = aes.decrypt_cbc_pkcs7(&iv, &enc).unwrap();
        assert_eq!(dec, msg);
    }
}
