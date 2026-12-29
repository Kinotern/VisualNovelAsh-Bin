//! PFS v6/v8. Format reference: GARbro Artemis/ArcPFS.cs (morkt, MIT).
use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};
use vnab_core::Task;

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub offset: u64,
    pub size: u64,
}
pub struct Archive {
    pub path: PathBuf,
    pub entries: Vec<Entry>,
    pub key: Option<[u8; 20]>,
}
pub fn probe(path: &Path) -> bool {
    let mut b = [0; 3];
    File::open(path).and_then(|mut f| f.read_exact(&mut b)).is_ok() && matches!(&b, b"pf6" | b"pf8")
}
impl Archive {
    pub fn open(path: &Path, task: &Task) -> Result<Self> {
        let mut f = File::open(path)?;
        let total = f.metadata()?.len();
        let mut head = [0; 7];
        f.read_exact(&mut head)?;
        ensure!(matches!(&head[..3], b"pf6" | b"pf8"), "unsupported PFS header");
        let size = u32::from_le_bytes(head[3..].try_into()?) as usize;
        ensure!((4..=32 * 1024 * 1024).contains(&size) && 7 + size as u64 <= total, "invalid PFS index length");
        let mut index = vec![0; size];
        f.read_exact(&mut index)?;
        let key = (&head[..3] == b"pf8").then(|| sha1(&index));
        let word = |at: usize| -> Result<u32> { Ok(u32::from_le_bytes(index.get(at..at + 4).context("truncated PFS index")?.try_into()?)) };
        let count = word(0)? as usize;
        ensure!(count <= 1_000_000 && count <= size / 16, "invalid PFS entry count");
        let mut entries = Vec::with_capacity(count);
        let mut at = 4;
        let mut previous_end = 0u64;
        let mut names = std::collections::HashSet::new();
        for _ in 0..count {
            task.check()?;
            let n = word(at)? as usize;
            ensure!(n > 0 && n <= 4096, "invalid PFS filename length");
            let raw = index.get(at + 4..at + 4 + n).context("PFS name outside index")?;
            let name = match std::str::from_utf8(raw) {
                Ok(s) => s.to_owned(),
                Err(_) => vnab_core::encoding::strict(raw, vnab_core::encoding::Codepage::Cp932).context("invalid PFS filename encoding")?,
            }
            .replace('\\', "/");
            ensure!(
                !name.starts_with('/')
                    && !name.contains(':')
                    && !name.chars().any(char::is_control)
                    && name.split('/').all(|p| !p.is_empty() && p != "." && p != ".."),
                "unsafe PFS name"
            );
            ensure!(names.insert(name.to_lowercase()), "duplicate PFS name");
            let mut offset = u64::from(word(at + n + 8)?);
            let length = u64::from(word(at + n + 12)?);
            at += n + 16;
            // Large Amakano3 packs store low 32 bits. Preserve contiguous runs
            // across a wrap; reset for a new run rather than lifting all lows.
            if previous_end >= 1u64 << 32 && previous_end as u32 == offset as u32 {
                offset = previous_end;
            } else if offset < 7 + size as u64 && total > 1u64 << 32 {
                offset += 1u64 << 32;
            }
            ensure!(offset >= 7 + size as u64 && offset.checked_add(length).is_some_and(|end| end <= total), "PFS member outside archive: {name}");
            previous_end = offset + length;
            entries.push(Entry { name, offset, size: length });
        }
        // The observed >4 GiB variant packs data without gaps. Reject layouts
        // where lifting a contiguous run produces an overlap or an unexplained
        // hole; this is not a general recovery heuristic for arbitrary PFS.
        if total > 1u64 << 32 {
            let mut ranges: Vec<_> = entries.iter().map(|e| (e.offset, e.offset + e.size)).collect();
            ranges.sort_unstable();
            let mut end = 7 + size as u64;
            for (start, next) in ranges {
                ensure!(start == end, "unsupported/ambiguous large PFS layout");
                end = next;
            }
            ensure!(end == total, "unexplained trailing data in large PFS");
        }
        Ok(Self { path: path.into(), entries, key })
    }
    pub fn stream(&self, i: usize) -> Result<Stream> {
        let e = self.entries.get(i).context("PFS entry missing")?;
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(e.offset))?;
        Ok(Stream { file, start: e.offset, len: e.size, pos: 0, key: self.key })
    }
    pub fn read(&self, i: usize, task: &Task) -> Result<Vec<u8>> {
        let mut stream = self.stream(i)?;
        ensure!(stream.len <= 512 * 1024 * 1024, "PFS member exceeds in-memory preview limit; export using streaming");
        let mut out = Vec::new();
        let mut buf = [0; 65536];
        loop {
            task.check()?;
            let n = stream.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        Ok(out)
    }
    #[cfg(test)]
    pub fn prefix(&self, i: usize, limit: usize) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        self.stream(i)?.take(limit as u64).read_to_end(&mut out)?;
        Ok(out)
    }
}
pub struct Stream {
    file: File,
    start: u64,
    len: u64,
    pos: u64,
    key: Option<[u8; 20]>,
}
impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let limit = (self.len - self.pos).min(buf.len() as u64) as usize;
        let n = self.file.read(&mut buf[..limit])?;
        if n == 0 && limit > 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        if let Some(key) = self.key {
            for (i, b) in buf[..n].iter_mut().enumerate() {
                *b ^= key[((self.pos % 20) as usize + i) % 20];
            }
        }
        self.pos += n as u64;
        Ok(n)
    }
}
impl Seek for Stream {
    fn seek(&mut self, where_: SeekFrom) -> std::io::Result<u64> {
        let next = match where_ {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::Current(n) => i128::from(self.pos) + i128::from(n),
            SeekFrom::End(n) => i128::from(self.len) + i128::from(n),
        };
        if !(0..=i128::from(self.len)).contains(&next) {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        self.file.seek(SeekFrom::Start(self.start + next as u64))?;
        self.pos = next as u64;
        Ok(self.pos)
    }
}

// SHA-1 is required by this legacy container, not used for authentication.
pub fn sha1(input: &[u8]) -> [u8; 20] {
    let mut data = input.to_vec();
    let bits = (input.len() as u64) * 8;
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend(bits.to_be_bytes());
    let mut h = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    for block in data.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, c) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, word) in w.into_iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5a827999),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, v) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(v);
        }
    }
    let mut out = [0; 20];
    for (c, v) in out.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        c.copy_from_slice(&v.to_be_bytes());
    }
    out
}
