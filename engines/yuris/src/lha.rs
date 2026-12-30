//! Read-only, bounded LHA level-2 reader for the YU-RIS gallery's nested UI masks.
//! Supports stored members and LH5 (8 KiB LZ window with block-local Huffman tables).

use anyhow::{Context, Result, bail, ensure};

pub(crate) const MAX_INPUT: usize = 1 << 20;
const MAX_OUTPUT: usize = 4 << 20;
const MAX_ENTRIES: usize = 64;

pub(crate) struct Member {
    pub name: String,
    pub data: Vec<u8>,
}

fn word(data: &[u8], offset: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(data.get(offset..offset + 2).context("truncated LHA word")?.try_into()?))
}

fn dword(data: &[u8], offset: usize) -> Result<usize> {
    Ok(crate::io::u32_at(data, offset).context("truncated LHA dword")? as usize)
}

fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0, |mut crc, &b| {
        crc ^= u16::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 != 0 { 0xA001 } else { 0 };
        }
        crc
    })
}

pub(crate) fn read(mut bytes: &[u8]) -> Result<Vec<Member>> {
    ensure!(bytes.len() <= MAX_INPUT, "LHA input exceeds gallery limit");
    let mut result = Vec::new();
    let mut total = 0;
    loop {
        if bytes == [0] {
            return Ok(result);
        }
        ensure!(result.len() < MAX_ENTRIES, "too many nested LHA entries");
        let header_len = usize::from(word(bytes, 0)?);
        let header = bytes.get(..header_len).context("truncated LHA header")?;
        ensure!(header.len() >= 26 && header[20] == 2, "expected an LHA level-2 header");
        let packed = dword(header, 7)?;
        let size = dword(header, 11)?;
        let expected_crc = word(header, 21)?;
        let mut ext = 24;
        let mut name = None;
        loop {
            let n = usize::from(word(header, ext)?);
            if n == 0 {
                break;
            }
            ensure!(n >= 3, "invalid LHA extension length");
            let field = header.get(ext + 2..ext + n).context("truncated LHA extension")?;
            if field[0] == 1 {
                ensure!(name.is_none(), "duplicate LHA filename");
                name = Some(std::str::from_utf8(&field[1..])?);
            }
            ext += n;
        }
        let name = name.context("missing LHA filename")?;
        // This reader exposes single filenames, not output paths.
        ensure!(!name.contains(['/', '\\']), "invalid nested LHA filename");
        vnab_core::fsx::check_path_part(name)?;
        ensure!(size <= MAX_OUTPUT - total, "LHA output exceeds gallery limit");
        let after_header = &bytes[header_len..];
        let payload = after_header.get(..packed).context("truncated LHA payload")?;
        let data = match &header[2..7] {
            b"-lh0-" if packed == size => payload.to_vec(),
            b"-lh5-" => lh5(payload, size)?,
            _ => bail!("unsupported LHA method or invalid stored length"),
        };
        ensure!(crc16(&data) == expected_crc, "LHA CRC-16 mismatch: {name}");
        result.push(Member { name: name.to_owned(), data });
        total += size;
        bytes = &after_header[packed..];
    }
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn get(&mut self, n: usize) -> Result<usize> {
        ensure!(self.pos + n <= self.data.len() * 8, "truncated LH5 bitstream");
        let mut out = 0;
        for _ in 0..n {
            out = (out << 1) | usize::from((self.data[self.pos / 8] >> (7 - self.pos % 8)) & 1);
            self.pos += 1;
        }
        Ok(out)
    }
}

struct Tree {
    constant: Option<usize>,
    count: [usize; 17],
    symbols: Vec<usize>,
}

impl Tree {
    fn constant(symbol: usize, alphabet: usize) -> Result<Self> {
        ensure!(symbol < alphabet, "invalid LH5 symbol");
        Ok(Self { constant: Some(symbol), count: [0; 17], symbols: Vec::new() })
    }

    fn new(lengths: &[usize]) -> Result<Self> {
        let mut count = [0; 17];
        for &len in lengths {
            ensure!(len <= 16, "invalid LH5 code length");
            if len != 0 {
                count[len] += 1;
            }
        }
        let mut free = 1;
        for &at_len in &count[1..] {
            free = (free * 2usize).checked_sub(at_len).context("oversubscribed LH5 tree")?;
        }
        ensure!(free == 0, "incomplete LH5 tree");
        let mut symbols: Vec<_> = (0..lengths.len()).filter(|&i| lengths[i] != 0).collect();
        symbols.sort_by_key(|&i| (lengths[i], i));
        Ok(Self { constant: None, count, symbols })
    }

    fn symbol(&self, bits: &mut Bits<'_>) -> Result<usize> {
        if let Some(s) = self.constant {
            return Ok(s);
        }
        let mut code = 0;
        let mut first_symbol = 0;
        for &count in &self.count[1..] {
            code = (code << 1) | bits.get(1)?;
            if code < count {
                return Ok(self.symbols[first_symbol + code]);
            }
            code -= count;
            first_symbol += count;
        }
        bail!("invalid LH5 Huffman code")
    }
}

fn pt(bits: &mut Bits<'_>, alphabet: usize, width: usize, skip_after_three: bool) -> Result<Tree> {
    let n = bits.get(width)?;
    if n == 0 {
        return Tree::constant(bits.get(width)?, alphabet);
    }
    ensure!(n <= alphabet, "too many LH5 code lengths");
    let mut lengths = Vec::with_capacity(n);
    while lengths.len() < n {
        let mut len = bits.get(3)?;
        if len == 7 {
            while bits.get(1)? != 0 {
                len += 1;
                ensure!(len <= 16, "invalid LH5 code length");
            }
        }
        lengths.push(len);
        if skip_after_three && lengths.len() == 3 {
            let zeros = bits.get(2)?;
            ensure!(lengths.len() + zeros <= alphabet, "invalid LH5 zero run");
            lengths.resize(lengths.len() + zeros, 0);
        }
    }
    Tree::new(&lengths)
}

fn literals(bits: &mut Bits<'_>, lengths_tree: &Tree) -> Result<Tree> {
    const ALPHABET: usize = 510;
    let n = bits.get(9)?;
    if n == 0 {
        return Tree::constant(bits.get(9)?, ALPHABET);
    }
    ensure!(n <= ALPHABET, "too many LH5 literal lengths");
    let mut lengths = Vec::with_capacity(n);
    while lengths.len() < n {
        let code = lengths_tree.symbol(bits)?;
        let zeros = match code {
            0 => 1,
            1 => bits.get(4)? + 3,
            2 => bits.get(9)? + 20,
            _ => {
                lengths.push(code - 2);
                continue;
            }
        };
        ensure!(lengths.len() + zeros <= n, "invalid LH5 literal zero run");
        lengths.resize(lengths.len() + zeros, 0);
    }
    Tree::new(&lengths)
}

fn lh5(data: &[u8], size: usize) -> Result<Vec<u8>> {
    let mut bits = Bits { data, pos: 0 };
    let mut out = Vec::with_capacity(size);
    while out.len() < size {
        let tokens = bits.get(16)?;
        ensure!(tokens != 0, "empty LH5 block");
        let lengths = pt(&mut bits, 19, 5, true)?;
        let literal = literals(&mut bits, &lengths)?;
        let distance = pt(&mut bits, 14, 4, false)?;
        for _ in 0..tokens {
            let token = literal.symbol(&mut bits)?;
            ensure!(out.len() < size, "LH5 output exceeds declared length");
            if token < 256 {
                out.push(token as u8);
            } else {
                let len = token - 253;
                let d = distance.symbol(&mut bits)?;
                let back = if d == 0 { 1 } else { 1 + (1 << (d - 1)) + bits.get(d - 1)? };
                ensure!(back <= out.len() && len <= size - out.len(), "invalid LH5 back-reference");
                for _ in 0..len {
                    out.push(out[out.len() - back]);
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packed_bits(fields: &[(usize, usize)]) -> Vec<u8> {
        let bits: Vec<_> = fields.iter().flat_map(|&(n, width)| (0..width).rev().map(move |i| ((n >> i) & 1) as u8)).collect();
        bits.chunks(8).map(|c| c.iter().enumerate().map(|(i, b)| b << (7 - i)).sum()).collect()
    }

    fn const_block(fields: &mut Vec<(usize, usize)>, n: usize, symbol: usize) {
        fields.extend([(n, 16), (0, 5), (0, 5), (0, 9), (symbol, 9), (0, 4), (0, 4)]);
    }

    fn stored(name: &str, data: &[u8]) -> Vec<u8> {
        let mut h = vec![0; 24];
        h[2..7].copy_from_slice(b"-lh0-");
        h[7..11].copy_from_slice(&(data.len() as u32).to_le_bytes());
        h[11..15].copy_from_slice(&(data.len() as u32).to_le_bytes());
        h[20] = 2;
        h[21..23].copy_from_slice(&crc16(data).to_le_bytes());
        h.extend(((name.len() + 3) as u16).to_le_bytes());
        h.push(1);
        h.extend(name.as_bytes());
        h.extend([0, 0]);
        let len = h.len() as u16;
        h[0..2].copy_from_slice(&len.to_le_bytes());
        h.extend(data);
        h
    }

    #[test]
    fn level2_multiple_members_and_validation() {
        let mut bytes = stored("first.png", b"abc");
        bytes.extend(stored("second.png", b"def"));
        bytes.push(0);
        let members = read(&bytes).unwrap();
        assert_eq!(members.len(), 2);
        assert_eq!((&*members[0].name, &*members[0].data), ("first.png", b"abc".as_slice()));
        assert_eq!((&*members[1].name, &*members[1].data), ("second.png", b"def".as_slice()));
        assert!(read(&bytes[..bytes.len() - 1]).is_err());
        bytes[21] ^= 1;
        assert!(read(&bytes).is_err());
        let mut nested_path = stored("../escape.png", b"x");
        nested_path.push(0);
        assert!(read(&nested_path).is_err());
    }

    #[test]
    fn lh5_literals_backrefs_and_bounds() {
        let mut fields = Vec::new();
        const_block(&mut fields, 1, b'A' as usize);
        const_block(&mut fields, 1, 256); // Three bytes, distance one.
        let packed = packed_bits(&fields);
        assert_eq!(lh5(&packed, 4).unwrap(), b"AAAA");
        assert!(lh5(&packed, 3).is_err() && lh5(&packed[..packed.len() - 1], 4).is_err());
    }

    #[test]
    fn crc_and_canonical_codes() {
        assert_eq!(crc16(b"123456789"), 0xBB3D);
        let tree = Tree::new(&[2, 1, 2]).unwrap();
        let mut bits = Bits { data: &[0b01011000], pos: 0 };
        assert_eq!(tree.symbol(&mut bits).unwrap(), 1);
        assert_eq!(tree.symbol(&mut bits).unwrap(), 0);
        assert_eq!(tree.symbol(&mut bits).unwrap(), 2);
        assert!(Tree::new(&[1, 1, 1]).is_err() && Tree::new(&[2, 2]).is_err());
    }
}
