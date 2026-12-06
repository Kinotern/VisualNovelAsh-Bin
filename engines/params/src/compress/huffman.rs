//! BMR 内部的静态 Huffman 编码。
//!
//! 流高位在前，以先序的树开头：位 `0` 是叶子，后跟 8 位符号；位 `1` 是内部节点，
//! 后跟左子树再右子树。随后每个符号是从根到叶的路径（`0` 左、`1` 右）。

use anyhow::{Result, bail};

use super::MAX_OUTPUT;
use super::bits::{BitReader, BitWriter};

const FIRST_INTERNAL: u16 = 0x100;
const MAX_INTERNAL: usize = 0xFF;
const LUT_BITS: u32 = 10;
const LUT_SIZE: usize = 1 << LUT_BITS;
const LUT_INTERNAL: u16 = 0x8000;

fn build(bits: &mut BitReader<'_>, nodes: &mut Vec<(u16, u16)>) -> Result<u16> {
    if bits.bit()? == 0 {
        return Ok(bits.bits(8)? as u16);
    }
    if nodes.len() >= MAX_INTERNAL {
        bail!("{}", tr!("Huffman 树的内部节点超过 255 个", "Huffman tree has more than 255 internal nodes"));
    }
    let id = nodes.len();
    nodes.push((0, 0));
    let left = build(bits, nodes)?;
    let right = build(bits, nodes)?;
    nodes[id] = (left, right);
    Ok(FIRST_INTERNAL + id as u16)
}

/// 填充 10 位前缀查表：叶子编码为 `(depth << 8) | sym`，深度超过 `LUT_BITS` 的内部节点编码为 `LUT_INTERNAL | node`。
fn fill_lut(node: u16, depth: u32, prefix: usize, nodes: &[(u16, u16)], lut: &mut [u16; LUT_SIZE]) {
    if node < FIRST_INTERNAL {
        let entry = ((depth as u16) << 8) | node;
        let shift = LUT_BITS - depth;
        let start = prefix << shift;
        let end = start + (1usize << shift);
        lut[start..end].fill(entry);
    } else if depth == LUT_BITS {
        lut[prefix] = LUT_INTERNAL | node;
    } else {
        let (left, right) = nodes[usize::from(node - FIRST_INTERNAL)];
        fill_lut(left, depth + 1, prefix << 1, nodes, lut);
        fill_lut(right, depth + 1, (prefix << 1) | 1, nodes, lut);
    }
}

/// 从 `stream`（树 + 数据）解出恰好 `len` 个符号。
pub fn decode(stream: &[u8], len: usize) -> Result<Vec<u8>> {
    if len > MAX_OUTPUT {
        bail!("{}", trf!("Huffman 输出大小 {len} 超出上限", "Huffman output size {len} exceeds the limit"));
    }
    let mut bits = BitReader::new(stream);
    let mut nodes = Vec::with_capacity(MAX_INTERNAL);
    let root = build(&mut bits, &mut nodes)?;
    if root < FIRST_INTERNAL {
        return Ok(vec![root as u8; len]);
    }
    let mut lut = [0u16; LUT_SIZE];
    fill_lut(root, 0, 0, &nodes, &mut lut);
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        bits.ensure(LUT_BITS);
        let entry = lut[bits.peek(LUT_BITS)];
        if entry & LUT_INTERNAL == 0 {
            let depth = u32::from(entry >> 8);
            if depth > bits.available() {
                bail!("{}", trf!("位流在第 {} 字节意外结束", "bit stream ended unexpectedly at byte {}", bits.byte_pos()));
            }
            bits.consume(depth);
            out.push(entry as u8);
        } else {
            if bits.available() < LUT_BITS {
                bail!("{}", trf!("位流在第 {} 字节意外结束", "bit stream ended unexpectedly at byte {}", bits.byte_pos()));
            }
            bits.consume(LUT_BITS);
            let mut symbol = entry & !LUT_INTERNAL;
            while symbol >= FIRST_INTERNAL {
                let (left, right) = nodes[usize::from(symbol - FIRST_INTERNAL)];
                symbol = if bits.bit()? == 0 { left } else { right };
            }
            out.push(symbol as u8);
        }
    }
    Ok(out)
}

/// 按频率建一棵 Huffman 树并编码 `data`。
pub fn encode(data: &[u8]) -> Vec<u8> {
    let mut freq = [0u64; 256];
    data.iter().for_each(|&b| freq[usize::from(b)] += 1);
    // 节点：(频率, 序号)；叶子 0..256，内部节点 256..。
    let mut children: Vec<(usize, usize)> = Vec::new();
    let mut heap: std::collections::BinaryHeap<std::cmp::Reverse<(u64, usize)>> =
        (0..256).filter(|&s| freq[s] > 0).map(|s| std::cmp::Reverse((freq[s], s))).collect();
    if heap.is_empty() {
        heap.push(std::cmp::Reverse((1, 0)));
    }
    let root = loop {
        let Some(std::cmp::Reverse((fa, a))) = heap.pop() else { break 0 };
        let Some(std::cmp::Reverse((fb, b))) = heap.pop() else { break a };
        children.push((a, b));
        heap.push(std::cmp::Reverse((fa + fb, 256 + children.len() - 1)));
    };
    // 码字用位序列保存：极端偏斜的分布下深度可达 255，放不进整数。
    let mut codes: Vec<Vec<u8>> = vec![Vec::new(); 256];
    let mut w = BitWriter::default();
    fn walk(node: usize, path: &mut Vec<u8>, children: &[(usize, usize)], codes: &mut [Vec<u8>], w: &mut BitWriter) {
        if node < 256 {
            w.bit(0);
            w.bits(node as u32, 8);
            codes[node] = path.clone();
        } else {
            w.bit(1);
            let (l, r) = children[node - 256];
            path.push(0);
            walk(l, path, children, codes, w);
            if let Some(last) = path.last_mut() {
                *last = 1;
            }
            walk(r, path, children, codes, w);
            path.pop();
        }
    }
    walk(root, &mut Vec::new(), &children, &mut codes, &mut w);
    for &b in data {
        codes[usize::from(b)].iter().for_each(|&bit| w.bit(u32::from(bit)));
    }
    w.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lut_handles_single_deep_and_truncated_streams() {
        // 单符号树（0 位码字）
        let single = vec![0xABu8; 128];
        let enc = encode(&single);
        assert_eq!(decode(&enc, single.len()).unwrap(), single);

        // 斐波那契频次构造深度 > LUT_BITS（10 位）的偏斜 Huffman 树
        let mut skewed = Vec::new();
        let (mut a, mut b) = (1usize, 1usize);
        for sym in 0..16u8 {
            skewed.extend(std::iter::repeat_n(sym, a));
            let next = a + b;
            a = b;
            b = next;
        }
        let enc_skewed = encode(&skewed);
        assert_eq!(decode(&enc_skewed, skewed.len()).unwrap(), skewed);

        // 截断流必须报错，不能把尾随 0 误当有效位
        assert!(decode(&enc_skewed[..enc_skewed.len() - 1], skewed.len()).is_err());
        assert!(decode(&enc_skewed, skewed.len() + 100).is_err());

        // 恰好 1 个短码字节边界
        let short = b"ab";
        let enc_short = encode(short);
        assert_eq!(decode(&enc_short, short.len()).unwrap(), short);
    }
}
