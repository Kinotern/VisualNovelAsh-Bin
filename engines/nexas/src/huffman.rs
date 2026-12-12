//! NeXAS writes the tree before its codes. The entire index is inverted on disk.
use anyhow::{Context, Result, ensure};

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Result<usize> {
        let byte = *self.data.get(self.pos / 8).context("truncated PAC index")?;
        let bit = ((!byte >> (7 - self.pos % 8)) & 1) as usize;
        self.pos += 1;
        Ok(bit)
    }

    // Leaves are byte values. Internal nodes are numbered starting at 256.
    fn tree(&mut self, branches: &mut Vec<[usize; 2]>) -> Result<usize> {
        if self.bit()? == 0 {
            let mut byte = 0;
            for _ in 0..8 {
                byte = (byte << 1) | self.bit()?;
            }
            return Ok(byte);
        }
        ensure!(branches.len() < 255, "invalid PAC Huffman tree");
        let i = branches.len();
        branches.push([0, 0]);
        let left = self.tree(branches)?;
        let right = self.tree(branches)?;
        branches[i] = [left, right];
        Ok(i + 256)
    }
}

pub(super) fn decode(data: &[u8], len: usize) -> Result<Vec<u8>> {
    let mut bits = Bits { data, pos: 0 };
    let mut branches = Vec::new();
    let root = bits.tree(&mut branches)?;
    let mut output = Vec::with_capacity(len);
    for _ in 0..len {
        let mut node = root;
        while node >= 256 {
            node = branches[node - 256][bits.bit()?];
        }
        output.push(node as u8);
    }
    Ok(output)
}
