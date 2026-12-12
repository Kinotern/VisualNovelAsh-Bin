use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, ensure};

const ROW: usize = 76;
const MAX_ENTRIES: u32 = 250_000;
const MAX_MEMBER: u64 = 512 * 1024 * 1024;

fn le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn count(header: &[u8; 12]) -> Option<u32> {
    let n = le(&header[4..8]);
    (header.starts_with(b"PAC\0") && le(&header[8..]) == 7 && (1..=MAX_ENTRIES).contains(&n)).then_some(n)
}

pub fn probe(path: &Path) -> Option<u32> {
    if !path.extension()?.eq_ignore_ascii_case("pac") {
        return None;
    }
    let mut header = [0; 12];
    File::open(path).ok()?.read_exact(&mut header).ok()?;
    count(&header)
}

pub struct Entry {
    pub name: String,
    pub size: u32,
    pub stored: u32,
    pub offset: u32,
}

pub struct Archive {
    pub path: PathBuf,
    pub stamp: String,
    pub entries: Vec<Entry>,
    pub movies: crate::movie::Cache,
    file: Mutex<File>,
}

impl Archive {
    pub fn open(path: &Path) -> Result<Self> {
        Self::parse(path).with_context(|| path.display().to_string())
    }

    fn parse(path: &Path) -> Result<Self> {
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        let mut header = [0; 12];
        file.read_exact(&mut header)?;
        let count = count(&header).context("unsupported NeXAS PAC header")? as usize;
        file.seek(SeekFrom::End(-4))?;
        let mut footer = [0; 4];
        file.read_exact(&mut footer)?;
        let packed = le(&footer) as usize;
        ensure!(packed > 0 && packed <= count * ROW * 2, "invalid PAC index length");
        let start = meta.len().checked_sub(packed as u64 + 4).context("invalid PAC footer")?;
        ensure!(start >= 12, "PAC index overlaps header");
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = vec![0; packed];
        file.read_exact(&mut bytes)?;
        let rows = super::huffman::decode(&bytes, count * ROW)?;
        let mut entries = Vec::with_capacity(count);
        for (i, row) in rows.chunks_exact(ROW).enumerate() {
            let end = row[..64].iter().position(|b| *b == 0).unwrap_or(64);
            let name = std::str::from_utf8(&row[..end]).with_context(|| format!("invalid UTF-8 filename at entry {i}"))?;
            ensure!(!name.is_empty(), "empty name at PAC entry {i}");
            let offset = le(&row[64..68]);
            let size = le(&row[68..72]);
            let stored = le(&row[72..76]);
            ensure!(offset >= 12 && u64::from(offset) + u64::from(stored) <= start, "PAC member outside data section: {name}");
            entries.push(Entry { name: name.to_owned(), offset, size, stored });
        }
        let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
        Ok(Self { path: path.to_owned(), stamp: format!("{}@{modified}", meta.len()), entries, file: Mutex::new(file), movies: Default::default() })
    }

    pub fn read(&self, index: usize) -> Result<Vec<u8>> {
        self.read_task(index, &vnab_core::Task::silent())
    }

    pub fn prefix(&self, index: usize, length: usize) -> Result<Vec<u8>> {
        let e = self.entries.get(index).context("invalid PAC member index")?;
        if e.stored != e.size {
            return Ok(self.read(index)?.into_iter().take(length).collect());
        }
        let mut file = self.file.lock().map_err(|_| anyhow::anyhow!("PAC file lock poisoned"))?;
        file.seek(SeekFrom::Start(u64::from(e.offset)))?;
        let mut bytes = vec![0; length.min(e.size as usize)];
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    pub fn read_task(&self, index: usize, task: &vnab_core::Task) -> Result<Vec<u8>> {
        task.check()?;
        let e = self.entries.get(index).context("invalid PAC member index")?;
        ensure!(u64::from(e.size) <= MAX_MEMBER, "PAC member exceeds 512 MiB: {}", e.name);
        let mut file = self.file.lock().map_err(|_| anyhow::anyhow!("PAC file lock poisoned"))?;
        file.seek(SeekFrom::Start(u64::from(e.offset)))?;
        let mut bytes = Vec::with_capacity(e.size as usize);
        let mut input = (&mut *file).take(u64::from(e.stored));
        if e.stored == e.size {
            read_checked(&mut input, &mut bytes, e.size, task)?;
        } else {
            let mut decoder = ruzstd::decoding::StreamingDecoder::new(BufReader::new(input)).with_context(|| format!("invalid Zstandard frame: {}", e.name))?;
            read_checked(&mut decoder, &mut bytes, e.size, task)?;
        }
        ensure!(bytes.len() == e.size as usize, "PAC size mismatch: {}", e.name);
        Ok(bytes)
    }
}

fn read_checked(reader: &mut impl Read, bytes: &mut Vec<u8>, size: u32, task: &vnab_core::Task) -> Result<()> {
    let mut input = reader.take(u64::from(size) + 1);
    let mut block = [0; 64 * 1024];
    loop {
        task.check()?;
        let len = input.read(&mut block)?;
        if len == 0 {
            break;
        }
        bytes.extend_from_slice(&block[..len]);
    }
    Ok(())
}
