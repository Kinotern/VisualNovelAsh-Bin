//! BKEngine binary scripts. Runtime evidence and sample identity: see the BKC report.
mod code;
mod display;

use anyhow::{Context, Result, ensure};
pub use code::{Instruction, Operation, Value};
use std::collections::BTreeMap;
use vnab_core::browse::Body;

const STRING_KEY: [u8; 64] = [
    0xf1, 0xec, 0x25, 0x5b, 0x50, 0x1c, 0xe3, 0xf8, 0x9c, 0x77, 0xc0, 0x9f, 0x14, 0xc9, 0xee, 0x24, 0xd0, 0x68, 0xd4, 0xd2, 0x59, 0x94, 0x42, 0xa6, 0xde, 0x8f,
    0xdd, 0xca, 0x22, 0x32, 0x56, 0x15, 0xcd, 0x48, 0x1e, 0x39, 0xce, 0xa4, 0x21, 0xc1, 0x18, 0xfb, 0xd6, 0xb0, 0x72, 0xf4, 0x6c, 0xa0, 0x78, 0xb9, 0x55, 0xd7,
    0x4c, 0x60, 0x90, 0xff, 0x88, 0xb2, 0x59, 0xd7, 0x92, 0x5b, 0x39, 0x2a,
];
const CODE_KEY: [u8; 32] = [
    0xcd, 0x1e, 0xce, 0x21, 0x18, 0xd6, 0x72, 0x6c, 0x78, 0x55, 0x4c, 0x90, 0x88, 0x59, 0x92, 0xf1, 0xd5, 0x50, 0xe3, 0x9c, 0xc0, 0x14, 0xee, 0xd0, 0xd4, 0x59,
    0x42, 0xde, 0xdd, 0x22, 0x56, 0x39,
];

pub struct Script {
    pub strings: BTreeMap<u32, String>,
    pub labels: Vec<(usize, String)>,
    pub instructions: Vec<Instruction>,
    pub lines: Vec<u32>,
    pub code_len: usize,
    pub extra_len: usize,
    pub field: u32,
    pub warning: Option<String>,
}

impl Script {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.starts_with(b"bkc") && (48..=16 << 20).contains(&bytes.len()), "invalid or oversized BKC header");
        let h: Vec<u32> = bytes[..48].chunks_exact(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect();
        let lengths: Vec<usize> = h[3..8].iter().map(|n| (n ^ h[0]) as usize).collect();
        ensure!(lengths[0] % 2 == 0 && lengths[3] % 4 == 0, "misaligned BKC strings or source line table");
        let mut p = 48;
        let pool = take(bytes, &mut p, lengths[0])?;
        let mut strings = BTreeMap::new();
        let words: Vec<u16> =
            pool.chunks_exact(2).enumerate().map(|(i, b)| u16::from_le_bytes([b[0] ^ STRING_KEY[(2 * i) % 64], b[1] ^ STRING_KEY[(2 * i + 1) % 64]])).collect();
        let mut at = 0;
        while at < words.len() {
            let n = words[at..].iter().position(|&u| u == 0).context("unterminated BKC constant")?;
            strings.insert(at as u32, String::from_utf16(&words[at..at + n]).context("BKC constant decoding failed (unsupported runtime key)")?);
            at += n + 1;
        }
        p = (p + 3) & !3;
        let mut code = take(bytes, &mut p, lengths[1])?.to_vec();
        if h[8] != 0 {
            for (i, b) in code.iter_mut().enumerate() {
                *b ^= CODE_KEY[i % 32];
            }
        }
        let label_data = take(bytes, &mut p, lengths[2])?;
        let line_data = take(bytes, &mut p, lengths[3])?;
        take(bytes, &mut p, lengths[4])?;
        ensure!(p == bytes.len(), "BKC section lengths do not consume the file");
        let mut labels = Vec::new();
        let mut p = 0;
        while p < label_data.len() {
            let mut name = Vec::new();
            loop {
                let b = take(label_data, &mut p, 2)?;
                let u = u16::from_le_bytes([b[0], b[1]]);
                if u == 0 {
                    break;
                }
                name.push(u);
            }
            let offset = crate::archive::u32le(take(label_data, &mut p, 4)?)? as usize;
            ensure!(offset <= code.len(), "BKC label outside bytecode");
            labels.push((offset, String::from_utf16(&name)?));
        }
        labels.sort();
        let lines: Vec<u32> = line_data.chunks_exact(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect();
        ensure!(lines.windows(2).all(|v| v[0] <= v[1]) && lines.iter().all(|&n| n as usize <= code.len()), "invalid BKC source line offsets");
        let (instructions, warning) = code::decode(&code, &strings, h[0] ^ h[2]);
        Ok(Self { strings, labels, instructions, lines, code_len: code.len(), extra_len: lengths[4], field: h[1], warning })
    }
    pub fn source_line(&self, offset: usize) -> usize {
        self.lines.partition_point(|&n| n as usize <= offset)
    }
}

fn take<'a>(b: &'a [u8], p: &mut usize, n: usize) -> Result<&'a [u8]> {
    let end = p.checked_add(n).context("BKC section overflow")?;
    let part = b.get(*p..end).context("truncated BKC section")?;
    *p = end;
    Ok(part)
}

pub fn inspect(b: &[u8]) -> Result<Body> {
    let script = Script::parse(b)?;
    Ok(Body::text(display::lines(&script), None))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_truncated_and_overflowing_sections() {
        assert!(Script::parse(b"bkc").is_err());
        let mut b = vec![0; 48];
        b[..3].copy_from_slice(b"bkc");
        assert!(Script::parse(&b).is_err());
    }
}
