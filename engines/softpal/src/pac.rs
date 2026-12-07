//! Amuse Craft `PAC ` archive. The index starts at 0x804; each record is
//! a 32-byte name followed by a little-endian size and absolute offset.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use memmap2::Mmap;

const INDEX: usize = 0x804;
const RECORD: usize = 40;

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub offset: u32,
    pub size: u32,
}

pub struct Archive {
    map: Mmap,
    entries: Vec<Entry>,
}

pub fn probe_head(head: &[u8]) -> bool {
    head.len() >= 12 && head.starts_with(b"PAC \0\0\0\0") && u32::from_le_bytes(head[8..12].try_into().unwrap_or_default()) > 0
}

fn parse_index(bytes: &[u8]) -> Result<Vec<Entry>> {
    ensure!(probe_head(bytes), "{}", tr!("不是 Amuse Craft PAC", "not an Amuse Craft PAC"));
    let count = u32::from_le_bytes(bytes[8..12].try_into()?) as usize;
    ensure!(count <= 1_000_000, "{}", tr!("PAC 条目过多", "too many PAC entries"));
    let end = INDEX.checked_add(count.checked_mul(RECORD).context("PAC index overflow")?).context("PAC index overflow")?;
    ensure!(end <= bytes.len(), "{}", tr!("PAC 索引超出文件", "PAC index exceeds file"));
    let first = u32::from_le_bytes(bytes[INDEX + 36..INDEX + 40].try_into()?) as usize;
    ensure!(first == end, "{}", tr!("PAC 首项偏移与目录长度不符", "PAC first entry offset does not match index length"));
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let at = INDEX + i * RECORD;
        let raw = &bytes[at..at + 32];
        let n = raw.iter().position(|&x| x == 0).unwrap_or(raw.len());
        let (name, _, bad) = encoding_rs::SHIFT_JIS.decode(&raw[..n]);
        ensure!(
            !bad && !name.is_empty() && !name.contains(['/', '\\', ':']) && name != "." && name != "..",
            "{}",
            trf!("PAC 第 {i} 项名称无效", "invalid name in PAC entry {i}")
        );
        let size = u32::from_le_bytes(bytes[at + 32..at + 36].try_into()?);
        let offset = u32::from_le_bytes(bytes[at + 36..at + 40].try_into()?);
        let start = offset as usize;
        let stop = start.checked_add(size as usize).context("PAC member overflow")?;
        ensure!(start >= end && stop <= bytes.len(), "{}", trf!("PAC 成员 {name} 越界", "PAC entry {name} out of bounds"));
        entries.push(Entry { name: name.into_owned(), offset, size });
    }
    Ok(entries)
}

impl Archive {
    pub fn open(path: &Path) -> Result<Self> {
        let f = std::fs::File::open(path).with_context(|| path.display().to_string())?;
        // SAFETY: the game archive is opened read-only and is not modified by this program.
        let map = unsafe { Mmap::map(&f) }.with_context(|| path.display().to_string())?;
        let entries = parse_index(&map).with_context(|| path.display().to_string())?;
        Ok(Self { map, entries })
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
    pub fn file_size(&self) -> usize {
        self.map.len()
    }
    pub fn payload(&self, index: usize) -> Result<&[u8]> {
        let e = self.entries.get(index).context(tr!("PAC 成员编号越界", "PAC entry index out of bounds"))?;
        Ok(&self.map[e.offset as usize..e.offset as usize + e.size as usize])
    }
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.name.eq_ignore_ascii_case(name))
    }

    /// Build an independent PAC with one member replaced. The source mapping is never modified.
    pub fn replace_member(&self, index: usize, replacement: &[u8]) -> Result<Vec<u8>> {
        ensure!(index < self.entries.len(), "PAC entry index out of bounds");
        let entry = &self.entries[index];
        let start = entry.offset as usize;
        let end = start + entry.size as usize;
        let total = self.map.len().checked_add(replacement.len()).and_then(|n| n.checked_sub(entry.size as usize)).context("PAC size overflow")?;
        ensure!(u32::try_from(total).is_ok(), "PAC exceeds 4 GiB offset limit");
        let mut out = self.map.to_vec();
        out.splice(start..end, replacement.iter().copied());
        let delta = replacement.len() as i64 - i64::from(entry.size);
        for (i, other) in self.entries.iter().enumerate() {
            let at = INDEX + i * RECORD;
            if i == index {
                out[at + 32..at + 36].copy_from_slice(&u32::try_from(replacement.len())?.to_le_bytes());
            } else if other.offset as usize >= end {
                let shifted = i64::from(other.offset) + delta;
                out[at + 36..at + 40].copy_from_slice(&u32::try_from(shifted)?.to_le_bytes());
            } else {
                ensure!(other.offset as usize + other.size as usize <= start, "overlapping PAC members");
            }
        }
        parse_index(&out)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_index_and_bounds() {
        let mut data = vec![0u8; INDEX + RECORD + 3];
        data[..4].copy_from_slice(b"PAC ");
        data[8..12].copy_from_slice(&1u32.to_le_bytes());
        data[INDEX..INDEX + 5].copy_from_slice(b"a.PGD");
        data[INDEX + 32..INDEX + 36].copy_from_slice(&3u32.to_le_bytes());
        data[INDEX + 36..INDEX + 40].copy_from_slice(&((INDEX + RECORD) as u32).to_le_bytes());
        data[INDEX + RECORD..].copy_from_slice(b"GE ");
        assert_eq!(parse_index(&data).unwrap()[0].name, "a.PGD");
        data[INDEX + 36..INDEX + 40].copy_from_slice(&0u32.to_le_bytes());
        assert!(parse_index(&data).is_err());
    }
}
