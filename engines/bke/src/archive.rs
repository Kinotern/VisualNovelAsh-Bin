//! BKARC 2 hash layout. All offsets refer to the original archive, not a copy.
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, ensure};
use vnab_core::Task;

const MAX_COUNT: u32 = 250_000;
const MAX_INDEX: usize = 16 << 20;
const MAX_MEMBER: u32 = 512 << 20;

pub fn u32le(b: &[u8]) -> Result<u32> {
    Ok(u32::from_le_bytes(b.get(..4).context("truncated BKARC integer")?.try_into()?))
}

pub fn probe(path: &Path) -> bool {
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("bkarc")) {
        return false;
    }
    let mut header = [0; 6];
    File::open(path).and_then(|mut f| f.read_exact(&mut header)).is_ok() && &header == b"BKARC\x02"
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub hash: u32,
    pub offset: u32,
    pub size: u32,
    pub stored: u32,
    pub compressed: bool,
}

pub struct Archive {
    pub path: PathBuf,
    pub stamp: String,
    pub entries: Vec<Entry>,
    key: u32,
    file: Mutex<File>,
}

// EXE 0x412840. The state uses the ciphertext byte, not the decoded byte.
fn index_transform(bytes: &mut [u8], mut key: u32) -> u32 {
    let length = bytes.len();
    for (i, b) in bytes.iter_mut().enumerate() {
        let c = u32::from(*b);
        key = (key ^ c).wrapping_add(0x5d588b65).wrapping_add(c.wrapping_mul((length - i) as u32));
        *b ^= key as u8;
    }
    key
}

// EXE 0x407780 uses signed remainders, followed by unsigned wrapping arithmetic.
fn transform(bytes: &mut [u8], key: u32, e: &Entry, within: u32) {
    let span = ((key as i32 % 35) as u32).wrapping_add(e.offset.wrapping_mul(2)).wrapping_add(e.stored.wrapping_mul(3)) % 488 + 236;
    let k = e.offset.wrapping_mul(7).wrapping_add((key as i32 % 27) as u32).wrapping_add(e.stored.wrapping_mul(5)) % 241 + 11;
    let n = span.saturating_sub(within).min(bytes.len() as u32) as usize;
    for b in &mut bytes[..n] {
        *b ^= k as u8;
    }
}

fn read_bounded(reader: &mut impl Read, limit: usize, task: &Task) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut input = reader.take(limit as u64 + 1);
    let mut block = [0; 64 * 1024];
    loop {
        task.check()?;
        let n = input.read(&mut block)?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&block[..n]);
        ensure!(bytes.len() <= limit, "BKARC output exceeds declared length");
    }
    Ok(bytes)
}

impl Archive {
    pub fn open(path: &Path, task: &Task) -> Result<Self> {
        Self::parse(path, task).with_context(|| path.display().to_string())
    }
    fn parse(path: &Path, task: &Task) -> Result<Self> {
        task.check()?;
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        ensure!(meta.len() >= 18, "truncated BKARC");
        let mut header = [0; 6];
        file.read_exact(&mut header)?;
        ensure!(&header == b"BKARC\x02", "unsupported BKARC header (expected hash layout v2)");
        file.seek(SeekFrom::End(-12))?;
        let mut footer = [0; 12];
        file.read_exact(&mut footer)?;
        let length = u32le(&footer)? as usize;
        let count = u32le(&footer[4..])?;
        ensure!(count > 0 && count <= MAX_COUNT, "invalid BKARC entry count");
        ensure!(length > 0 && length <= MAX_INDEX, "invalid BKARC index size");
        let start = meta.len().checked_sub(12 + length as u64).context("BKARC index outside file")?;
        ensure!(start >= 6, "BKARC index overlaps header");
        file.seek(SeekFrom::Start(start))?;
        let mut packed = vec![0; length];
        file.read_exact(&mut packed)?;
        let key = index_transform(&mut packed, u32le(&footer[8..])?);
        let mut decoder = bzip2::read::BzDecoder::new(packed.as_slice());
        let raw = read_bounded(&mut decoder, count as usize * 20, task).context("invalid BKARC BZip2 index")?;
        let mut tail = raw.as_slice();
        let mut entries = Vec::with_capacity(count as usize);
        let mut seen = std::collections::HashSet::new();
        for _ in 0..count {
            task.check()?;
            ensure!(tail.len() >= 16, "truncated BKARC hash row");
            let hash = u32le(tail)?;
            let offset = u32le(&tail[4..])?;
            let size = u32le(&tail[8..])?;
            let kind = u32le(&tail[12..])?;
            tail = &tail[16..];
            ensure!(kind <= 1, "unsupported BKARC member type {kind}");
            let stored = if kind == 1 {
                let n = u32le(tail)?;
                tail = &tail[4..];
                n
            } else {
                size
            };
            ensure!(offset >= 6 && u64::from(offset) + u64::from(stored) <= start, "BKARC member outside data section: {hash:08X}");
            ensure!(seen.insert(hash), "duplicate BKARC hash: {hash:08X}");
            entries.push(Entry { hash, offset, size, stored, compressed: kind == 1 });
        }
        ensure!(tail.is_empty(), "BKARC hash index has trailing data (unsupported layout)");
        let time = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |t| t.as_nanos());
        Ok(Self { path: path.into(), stamp: format!("{}:{}:{time}", path.display(), meta.len()), entries, key, file: Mutex::new(file) })
    }

    pub fn read(&self, index: usize, task: &Task) -> Result<Vec<u8>> {
        let e = self.entries.get(index).context("invalid BKARC member index")?;
        ensure!(e.size <= MAX_MEMBER, "BKARC member exceeds 512 MiB");
        let bytes = self.range(index, 0, e.size as usize, task)?;
        ensure!(bytes.len() == e.size as usize, "BKARC member size mismatch: {:08X}", e.hash);
        Ok(bytes)
    }

    pub fn prefix(&self, index: usize, length: usize, task: &Task) -> Result<Vec<u8>> {
        self.range(index, 0, length, task)
    }

    pub fn range(&self, index: usize, within: u32, length: usize, task: &Task) -> Result<Vec<u8>> {
        task.check()?;
        let e = self.entries.get(index).context("invalid BKARC member index")?;
        ensure!(within <= e.size, "BKARC member seek outside resource");
        let length = length.min((e.size - within) as usize);
        ensure!(length <= MAX_MEMBER as usize, "BKARC read exceeds 512 MiB");
        let mut file = self.file.lock().map_err(|_| anyhow::anyhow!("BKARC file lock poisoned"))?;
        if e.compressed {
            file.seek(SeekFrom::Start(u64::from(e.offset)))?;
            let input = Cursor::new(b"BZ").chain((&mut *file).take(u64::from(e.stored)));
            let mut decoder = bzip2::read::BzDecoder::new(input);
            let mut remaining = within as usize;
            let mut block = [0; 64 * 1024];
            while remaining > 0 {
                task.check()?;
                let n = remaining.min(block.len());
                decoder.read_exact(&mut block[..n])?;
                remaining -= n;
            }
            if within == 0 && length == e.size as usize {
                return read_bounded(&mut decoder, length, task);
            }
            // Prefix sniffing does not allocate or decompress the rest of a large member.
            let mut bytes = vec![0; length];
            decoder.read_exact(&mut bytes)?;
            Ok(bytes)
        } else {
            file.seek(SeekFrom::Start(u64::from(e.offset) + u64::from(within)))?;
            let mut bytes = vec![0; length];
            for block in bytes.chunks_mut(64 * 1024) {
                task.check()?;
                file.read_exact(block)?;
            }
            transform(&mut bytes, self.key, e, within);
            Ok(bytes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn negative_key_remainder_and_partial_reads_agree() {
        let e = Entry { hash: 0, offset: 61821160, size: 138491, stored: 138491, compressed: false };
        let original = vec![0x5a; 1200];
        let mut full = original.clone();
        transform(&mut full, 0xb7f95533, &e, 0);
        for (start, end) in [(0, 12), (83, 344), (300, 900), (1000, 1200)] {
            let mut part = original[start..end].to_vec();
            transform(&mut part, 0xb7f95533, &e, start as u32);
            assert_eq!(part, full[start..end]);
        }
        assert_ne!(full[0], original[0]);
        assert_eq!(full[1000], original[1000]);
        // Independent fixture: encrypted ID3 header from the real archive.
        let mut id3 = [0xc5, 0xc8, 0xbf, 0x8f, 0x8c, 0x8c, 0x8c, 0x8c, 0x8c, 0xaf, 0xd8, 0xdf, 0xdf, 0xc9, 0x8c, 0x8c];
        transform(&mut id3, 0xb7f95533, &e, 0);
        assert_eq!(&id3, b"ID3\x03\0\0\0\0\0#TSSE\0\0");
    }

    #[test]
    fn bzip_output_limit_crc_and_cancellation_are_enforced() -> Result<()> {
        use std::io::Write;
        let mut writer = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::best());
        writer.write_all(b"hello")?;
        let packed = writer.finish()?;
        assert_eq!(read_bounded(&mut bzip2::read::BzDecoder::new(packed.as_slice()), 5, &Task::silent())?, b"hello");
        assert!(read_bounded(&mut bzip2::read::BzDecoder::new(packed.as_slice()), 4, &Task::silent()).is_err());
        let mut corrupt = packed;
        corrupt[10] ^= 0x80; // block CRC, not padding bits
        assert!(read_bounded(&mut bzip2::read::BzDecoder::new(corrupt.as_slice()), 5, &Task::silent()).is_err());
        let task = Task::silent();
        task.cancel();
        let result = read_bounded(&mut b"hello".as_slice(), 5, &task);
        assert!(result.as_ref().is_err_and(vnab_core::task::is_cancelled));
        Ok(())
    }
}
