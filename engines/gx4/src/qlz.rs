//! QuickLZ（GX4 变体）：`Stand_c.pac` 每个条目的外壳。
//!
//! ```text
//! 0   u8   0x5E = 原样存储 / 0x5F = QuickLZ 流
//! 1   i32  压缩后总长（含这 9 字节头）
//! 5   i32  原始长度
//! 9   ...  负载
//! ```
//!
//! 解压是 QuickLZ level 1 的变体：4 字节控制字 + 预读 dword，回引长度分 5 档，
//! 末尾剩 4+1 字节按字面量补齐。移植自 `GX4.Unsafe.QLZCompressor.Decompress_Unsafe`。

use anyhow::{bail, Context, Result};

/// 容器头长度。
pub const HEADER_LEN: usize = 9;
/// 原样存储标记。
pub const TAG_STORED: u8 = 0x5E;
/// 压缩标记。
pub const TAG_PACKED: u8 = 0x5F;

/// 头部信息。
#[derive(Debug, Clone, Copy)]
pub struct Header {
    pub packed: bool,
    pub compressed_size: i32,
    pub raw_size: i32,
}

/// 解析 9 字节头。
pub fn parse_header(src: &[u8]) -> Result<Header> {
    let tag = *src.first().context(tr!("QLZ：数据为空", "QLZ: empty data"))?;
    let packed = tag & 1 == 1;
    let base = if packed { tag.wrapping_sub(1) } else { tag };
    if base != TAG_STORED {
        bail!("{}", trf!("QLZ：头字节 0x{tag:02X} 非法", "QLZ: invalid header byte 0x{tag:02X}"));
    }
    let cs = src.get(1..5).context(tr!("QLZ：头不完整", "QLZ: incomplete header"))?;
    let rs = src.get(5..9).context(tr!("QLZ：头不完整", "QLZ: incomplete header"))?;
    Ok(Header {
        packed,
        compressed_size: i32::from_le_bytes([cs[0], cs[1], cs[2], cs[3]]),
        raw_size: i32::from_le_bytes([rs[0], rs[1], rs[2], rs[3]]),
    })
}

/// 判定是否 QLZ 容器。
#[must_use]
pub fn is_qlz(src: &[u8]) -> bool {
    src.len() >= HEADER_LEN && matches!(src.first(), Some(&TAG_STORED | &TAG_PACKED))
}

/// 解压（原样存储时直接切片）。
pub fn decompress(src: &[u8]) -> Result<Vec<u8>> {
    let h = parse_header(src)?;
    let raw = usize::try_from(h.raw_size).context(tr!("QLZ：原始长度为负", "QLZ: negative original length"))?;
    if raw == 0 {
        return Ok(Vec::new());
    }
    if !h.packed {
        let body = src.get(HEADER_LEN..HEADER_LEN + raw).context(tr!("QLZ：数据不足", "QLZ: insufficient data"))?;
        return Ok(body.to_vec());
    }
    let raw_size = raw;
    let mut out = vec![0u8; raw_size];
    let mut i = HEADER_LEN;
    let mut d = 0usize;
    let mut cword: u32 = 1;
    let last = raw_size.saturating_sub(6 + 4 + 1);
    let mut ahead: u32 = 0;

    let u32_at = |src: &[u8], at: usize| -> u32 {
        let mut b = [0u8; 4];
        for (k, slot) in b.iter_mut().enumerate() {
            *slot = src.get(at + k).copied().unwrap_or(0);
        }
        u32::from_le_bytes(b)
    };

    loop {
        if cword == 1 {
            cword = u32_at(src, i);
            i += 4;
            if d <= last {
                ahead = u32_at(src, i);
            }
        }
        if cword & 1 == 1 {
            cword >>= 1;
            let (offset, mlen) = if ahead & 3 == 0 {
                let v = ((ahead & 0xFF) >> 2, 3usize);
                i += 1;
                v
            } else if ahead & 2 == 0 {
                let v = ((ahead & 0xFFFF) >> 2, 3usize);
                i += 2;
                v
            } else if ahead & 1 == 0 {
                let v = ((ahead & 0xFFFF) >> 6, (((ahead >> 2) & 0xF) as usize) + 3);
                i += 2;
                v
            } else if ahead & 0x7F != 3 {
                let v = ((ahead >> 7) & 0x1_FFFF, (((ahead >> 2) & 0x1F) as usize) + 2);
                i += 3;
                v
            } else {
                let v = (ahead >> 15, (((ahead >> 7) & 0xFF) as usize) + 3);
                i += 4;
                v
            };
            let off = offset as usize;
            if off == 0 || off > d {
                bail!("{}", trf!("QLZ：非法回引 {off}（已输出 {d}）", "QLZ: invalid back-reference {off} (output {d})"));
            }
            let end = d.checked_add(mlen).context(tr!("QLZ：输出溢出", "QLZ: output overflow"))?;
            if end > raw_size {
                bail!("{}", trf!("QLZ：输出越界（{end} > {raw_size}）", "QLZ: output out of bounds ({end} > {raw_size})"));
            }
            for s in (d - off..).take(mlen) {
                out[d] = out[s];
                d += 1;
            }
            ahead = u32_at(src, i);
        } else {
            if d > last {
                break;
            }
            out[d] = src.get(i).copied().unwrap_or(0);
            d += 1;
            i += 1;
            cword >>= 1;
            ahead = ((ahead >> 8) & 0xFFFF)
                | (u32::from(src.get(i + 2).copied().unwrap_or(0)) << 16)
                | (u32::from(src.get(i + 3).copied().unwrap_or(0)) << 24);
        }
    }
    while d < raw_size {
        if cword == 1 {
            i += 4;
            cword = 0x8000_0000;
        }
        out[d] = src.get(i).copied().unwrap_or(0);
        d += 1;
        i += 1;
        cword >>= 1;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_passthrough() {
        let mut v = vec![TAG_STORED];
        v.extend_from_slice(&5i32.to_le_bytes());
        v.extend_from_slice(&5i32.to_le_bytes());
        v.extend_from_slice(b"hello");
        assert!(is_qlz(&v));
        let h = parse_header(&v).unwrap();
        assert!(!h.packed);
        assert_eq!(h.raw_size, 5);
        assert_eq!(decompress(&v).unwrap(), b"hello");
    }

    #[test]
    fn rejects_foreign() {
        assert!(!is_qlz(b"UnityFS"));
        assert!(parse_header(b"\x5E\0\0\0\0").is_err());
        assert!(parse_header(b"\x42\0\0\0\0\0\0\0\0").is_err());
    }
}
