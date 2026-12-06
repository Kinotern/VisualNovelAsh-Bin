//! LINK flag 2（以及 params 内的数据块）：BMR 容器。
//!
//! ```text
//! 0x00  "BMR"
//! 0x03  u8   step         RLE 通道数；0 = 没有 RLE 阶段
//! 0x04  u32  final_size   全部阶段之后的大小
//! 0x08  u32  bwt_key      逆 BWT 的起始行
//! 0x0C  u32  unpacked     Huffman 之后的大小
//! 0x10  u32  huffman_len  Huffman 流字节数
//! 0x14  Huffman 流
//! ```
//!
//! 解码：Huffman → 逆 MTF → 逆 BWT →（step ≠ 0 时）交错游程展开。

use anyhow::{Result, bail};

use super::{MAX_OUTPUT, huffman};

pub const HEADER_SIZE: usize = 0x14;

pub fn has_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"BMR")
}

fn field(bytes: &[u8], at: usize) -> usize {
    bytes.get(at..).and_then(<[u8]>::first_chunk::<4>).map_or(0, |b| u32::from_le_bytes(*b) as usize)
}

pub fn decode(payload: &[u8]) -> Result<Vec<u8>> {
    if !has_magic(payload) {
        bail!("{}", tr!("不是 BMR 数据（缺少 \"BMR\" 标记）", "not BMR data (missing \"BMR\" marker)"));
    }
    if payload.len() < HEADER_SIZE {
        bail!("{}", tr!("BMR 文件头被截断", "BMR header truncated"));
    }
    let step = usize::from(payload[3]);
    let (final_size, key, unpacked, huffman_len) = (field(payload, 4), field(payload, 8), field(payload, 12), field(payload, 16));
    if huffman_len > payload.len() - HEADER_SIZE {
        bail!("{}", tr!("BMR 的 Huffman 流超出了载荷", "BMR Huffman stream exceeds the payload"));
    }
    // 空数据：encode(&[]) 写出的就是两个 0。
    if final_size == 0 && unpacked == 0 {
        return Ok(Vec::new());
    }
    if (step == 0 && final_size != unpacked) || final_size == 0 || unpacked == 0 {
        bail!("{}", tr!("BMR 的最终大小与解包大小不一致", "BMR final size does not match the unpacked size"));
    }
    if final_size > MAX_OUTPUT || unpacked > MAX_OUTPUT {
        bail!("{}", tr!("BMR 大小超出解码上限", "BMR size exceeds the decode limit"));
    }
    let mut buffer = huffman::decode(&payload[HEADER_SIZE..HEADER_SIZE + huffman_len], unpacked)?;
    undo_move_to_front(&mut buffer);
    let buffer = undo_bwt(&buffer, key)?;
    if step == 0 { Ok(buffer) } else { expand_rle(&buffer, final_size, step) }
}

/// 不带 RLE 阶段（step = 0）的编码；原版解码器同样接受。
pub fn encode(data: &[u8]) -> Vec<u8> {
    let (mut last, key) = bwt(data);
    move_to_front(&mut last);
    let stream = huffman::encode(&last);
    let mut out = Vec::with_capacity(HEADER_SIZE + stream.len());
    out.extend(b"BMR\0");
    for v in [data.len(), key, data.len(), stream.len()] {
        out.extend((v as u32).to_le_bytes());
    }
    out.extend(stream);
    out
}

fn undo_move_to_front(bytes: &mut [u8]) {
    let mut dict: [u8; 256] = std::array::from_fn(|i| i as u8);
    for byte in bytes {
        let index = usize::from(*byte);
        if index == 0 {
            *byte = dict[0];
            continue;
        }
        let value = dict[index];
        dict.copy_within(0..index, 1);
        dict[0] = value;
        *byte = value;
    }
}

fn move_to_front(bytes: &mut [u8]) {
    let mut dict: [u8; 256] = std::array::from_fn(|i| i as u8);
    for byte in bytes {
        let b = *byte;
        if dict[0] == b {
            *byte = 0;
            continue;
        }
        let index = dict.iter().position(|&d| d == b).unwrap_or(0);
        dict.copy_within(0..index, 1);
        dict[0] = b;
        *byte = index as u8;
    }
}

fn undo_bwt(last: &[u8], key: usize) -> Result<Vec<u8>> {
    if last.is_empty() || key >= last.len() {
        bail!("{}", trf!("BMR 的 BWT 起始行 {key} 越界", "BMR BWT start row {key} out of bounds"));
    }
    // 用 u32 省一半内存：长度不超过 MAX_OUTPUT（512 MB < 4 GB）。
    const _: () = assert!(MAX_OUTPUT <= u32::MAX as usize);
    if last.len() > MAX_OUTPUT {
        bail!("{}", tr!("BMR 大小超出解码上限", "BMR size exceeds the decode limit"));
    }
    let mut next = vec![0u32; last.len()];
    let mut starts = [0usize; 256];
    last.iter().for_each(|&b| starts[usize::from(b)] += 1);
    let mut total = 0;
    for slot in &mut starts {
        total += *slot;
        *slot = total;
    }
    for index in (0..last.len()).rev() {
        let slot = &mut starts[usize::from(last[index])];
        *slot -= 1;
        next[*slot] = index as u32;
    }
    let mut out = Vec::with_capacity(last.len());
    let mut position = next[key] as usize;
    for _ in 0..last.len() {
        out.push(last[position]);
        position = next[position] as usize;
    }
    Ok(out)
}

/// 循环移位排序（倍增 + 计数基数排序，O(N log N)，双缓冲 `u32` 且无 `% n`），返回最后一列和原串所在行。
fn bwt(data: &[u8]) -> (Vec<u8>, usize) {
    let n = data.len();
    if n == 0 {
        return (Vec::new(), 0);
    }
    if n == 1 {
        return (vec![data[0]], 0);
    }
    let mut sa = vec![0u32; n];
    let mut tmp = vec![0u32; n];
    let mut rank = vec![0u32; n];
    let mut next_rank = vec![0u32; n];
    let mut count = vec![0u32; n.max(256)];

    // 首轮按单字节稳定计数排序。
    for &b in data {
        count[usize::from(b)] += 1;
    }
    for i in 1..256 {
        count[i] += count[i - 1];
    }
    for i in (0..n).rev() {
        let b = usize::from(data[i]);
        count[b] -= 1;
        sa[count[b] as usize] = i as u32;
    }
    rank[sa[0] as usize] = 0;
    let mut classes = 1usize;
    for i in 1..n {
        if data[sa[i] as usize] != data[sa[i - 1] as usize] {
            classes += 1;
        }
        rank[sa[i] as usize] = (classes - 1) as u32;
    }

    let mut k = 1usize;
    while classes < n && k < n {
        // 第一趟：将已按前半排好序的 sa 左移 k 位，直接得到按后半 rank[(p + k) mod n] 有序的 tmp。
        for (dst, &p) in tmp.iter_mut().zip(&sa) {
            let p = p as usize;
            *dst = (if p >= k { p - k } else { p + n - k }) as u32;
        }
        // 第二趟：按前半 rank[p] 对 tmp 做稳定计数排序写回 sa。
        count[..classes].fill(0);
        for &p in &tmp {
            count[rank[p as usize] as usize] += 1;
        }
        for i in 1..classes {
            count[i] += count[i - 1];
        }
        for &p in tmp.iter().rev() {
            let c = rank[p as usize] as usize;
            count[c] -= 1;
            sa[count[c] as usize] = p;
        }
        next_rank[sa[0] as usize] = 0;
        classes = 1;
        for i in 1..n {
            let cur = sa[i] as usize;
            let prev = sa[i - 1] as usize;
            let cur2 = if cur + k < n { cur + k } else { cur + k - n };
            let prev2 = if prev + k < n { prev + k } else { prev + k - n };
            if rank[cur] != rank[prev] || rank[cur2] != rank[prev2] {
                classes += 1;
            }
            next_rank[cur] = (classes - 1) as u32;
        }
        std::mem::swap(&mut rank, &mut next_rank);
        k <<= 1;
    }

    let mut last = Vec::with_capacity(n);
    let mut key = 0usize;
    for (row, &p) in sa.iter().enumerate() {
        let i = p as usize;
        if i == 0 {
            key = row;
            last.push(data[n - 1]);
        } else {
            last.push(data[i - 1]);
        }
    }
    (last, key)
}

/// `step` 条交错通道各自游程编码：值紧接着重复时，后面跟重复次数
/// （一字节；高位置位时两字节：`((b & 0x7F) << 8) + 128 + next`）。
fn expand_rle(input: &[u8], final_size: usize, step: usize) -> Result<Vec<u8>> {
    if final_size < step {
        bail!("{}", tr!("BMR 的 RLE 通道数超过了最终大小", "BMR RLE channel count exceeds the final size"));
    }
    let mut out = vec![0u8; final_size];
    let mut source = 0usize;
    let mut read = || -> Result<u8> {
        let Some(&b) = input.get(source) else { bail!("{}", tr!("BMR 的 RLE 数据意外结束", "BMR RLE data ended unexpectedly")) };
        source += 1;
        Ok(b)
    };
    for lane in 0..step {
        let mut previous = read()?;
        out[lane] = previous;
        let mut at = lane + step;
        while at < final_size {
            let mut current = read()?;
            out[at] = current;
            at += step;
            if current == previous {
                let mut count = usize::from(read()?);
                if count & 0x80 != 0 {
                    count = ((count & 0x7F) << 8) + 128 + usize::from(read()?);
                }
                for _ in 0..count {
                    if at >= final_size {
                        bail!("{}", tr!("BMR 的 RLE 游程写出了缓冲区", "BMR RLE run writes past the buffer"));
                    }
                    out[at] = current;
                    at += step;
                }
                if at < final_size {
                    current = read()?;
                    out[at] = current;
                    at += step;
                }
            }
            previous = current;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn round_trip() {
        for data in [&b"banana banana banana"[..], b"a", b"aaaaaaaaaaaaaaaa", b"\x00\x01\x02\xff\xfe"] {
            assert_eq!(super::decode(&super::encode(data)).unwrap(), data);
            assert_eq!(super::super::lzss::decode(&super::super::lzss::encode(data)).unwrap(), data);
        }
    }

    #[test]
    fn empty() {
        assert!(super::decode(&super::encode(&[])).unwrap().is_empty());
    }

    #[test]
    fn bwt_radix_edge_cases() {
        let periodic: Vec<u8> = b"abababababababab".repeat(16);
        let descending: Vec<u8> = (0..=255u8).rev().cycle().take(1024).collect();
        let mut lcg = 0x1234_5678u32;
        let pseudo: Vec<u8> = (0..4096)
            .map(|_| {
                lcg = lcg.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (lcg >> 24) as u8
            })
            .collect();
        for data in [&periodic[..], &descending[..], &pseudo[..], &[0x42u8; 513]] {
            assert_eq!(super::decode(&super::encode(data)).unwrap(), data);
        }
    }
}
