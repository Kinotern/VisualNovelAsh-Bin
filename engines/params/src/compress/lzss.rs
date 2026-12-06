//! LINK flag 1：4096 字节环形窗口的位式 LZSS。
//!
//! 载荷：`u32 输出大小`，然后是高位在前的位流。位 `1` = 字面字节（8 位）；位 `0` = 12 位窗口位置
//! （`0` 表示结束），再跟 4 位长度，实际长度加 2。输出从窗口位置 1 开始写入环形窗口。

use anyhow::{Result, bail};

use super::MAX_OUTPUT;
use super::bits::{BitReader, BitWriter};

const WINDOW: usize = 0x1000;
const MAX_MATCH: usize = 17;

pub fn decode(payload: &[u8]) -> Result<Vec<u8>> {
    let Some(size) = payload.first_chunk::<4>() else { bail!("{}", tr!("LZSS 载荷不足 4 字节", "LZSS payload is shorter than 4 bytes")) };
    let size = u32::from_le_bytes(*size) as usize;
    if size > MAX_OUTPUT {
        bail!("{}", trf!("LZSS 声明的输出大小 {size} 超出上限", "LZSS declared output size {size} exceeds the limit"));
    }
    let mut out = Vec::with_capacity(size.min(payload.len().saturating_mul(18)));
    let mut bits = BitReader::new(&payload[4..]);
    let mut window = [0u8; WINDOW];
    let mut cursor = 1usize;
    loop {
        if bits.bit()? == 1 {
            let value = bits.bits(8)? as u8;
            if out.len() == size {
                bail!("{}", tr!("LZSS 数据写出了声明大小之外", "LZSS data writes past the declared size"));
            }
            out.push(value);
            window[cursor] = value;
            cursor = (cursor + 1) & (WINDOW - 1);
            continue;
        }
        let position = bits.bits(12)? as usize;
        if position == 0 {
            break;
        }
        let count = bits.bits(4)? as usize + 2;
        for i in 0..count {
            let value = window[(position + i) & (WINDOW - 1)];
            if out.len() == size {
                bail!("{}", tr!("LZSS 数据写出了声明大小之外", "LZSS data writes past the declared size"));
            }
            out.push(value);
            window[cursor] = value;
            cursor = (cursor + 1) & (WINDOW - 1);
        }
    }
    if out.len() != size {
        bail!("{}", trf!("LZSS 在声明大小之前结束（{} / {size}）", "LZSS ended before the declared size ({} / {size})", out.len()));
    }
    Ok(out)
}

/// 贪心编码：哈希链找窗口内最长匹配（距离不超过 4095，避开不可引用的窗口位置 0）。
pub fn encode(data: &[u8]) -> Vec<u8> {
    const NONE: usize = usize::MAX;
    let mut w = BitWriter::default();
    let mut head = vec![NONE; 1 << 16];
    let mut prev = vec![NONE; data.len()];
    let key = |j: usize| usize::from(data[j]) << 8 | usize::from(data[j + 1]);
    let insert = |j: usize, head: &mut [usize], prev: &mut [usize]| {
        if j + 1 < data.len() {
            prev[j] = head[key(j)];
            head[key(j)] = j;
        }
    };
    let mut i = 0;
    while i < data.len() {
        let limit = MAX_MATCH.min(data.len() - i);
        let mut best = (0usize, 0usize);
        if limit >= 2 {
            let mut j = head[key(i)];
            let mut steps = 0;
            while j != NONE && i - j < WINDOW && steps < 256 {
                let position = (1 + j) & (WINDOW - 1);
                if position != 0 {
                    let len = (0..limit).take_while(|&k| data[j + k] == data[i + k]).count();
                    if len > best.1 {
                        best = (position, len);
                        if len == limit {
                            break;
                        }
                    }
                }
                j = prev[j];
                steps += 1;
            }
        }
        let take = if best.1 >= 2 {
            w.bit(0);
            w.bits(best.0 as u32, 12);
            w.bits((best.1 - 2) as u32, 4);
            best.1
        } else {
            w.bit(1);
            w.bits(u32::from(data[i]), 8);
            1
        };
        for j in i..i + take {
            insert(j, &mut head, &mut prev);
        }
        i += take;
    }
    w.bit(0);
    w.bits(0, 12);
    let mut out = (data.len() as u32).to_le_bytes().to_vec();
    out.extend(w.finish());
    out
}
