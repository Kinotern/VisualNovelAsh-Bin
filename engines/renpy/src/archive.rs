use crate::pickle::{self, Value};
use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};
use vnab_core::{Task, browse::MovieSource};

pub const LIMIT: u64 = 128 << 20;
pub fn inflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(data).take(LIMIT + 1).read_to_end(&mut out)?;
    ensure!(out.len() as u64 <= LIMIT, "RenPy decompression limit (128 MiB)");
    Ok(out)
}
#[derive(Clone, Debug)]
pub struct Chunk {
    pub offset: u64,
    pub len: u64,
    pub prefix: Vec<u8>,
}
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    pub chunks: Vec<Chunk>,
}
pub struct Archive {
    pub path: PathBuf,
    pub entries: Vec<Entry>,
}
pub fn probe(path: &Path) -> bool {
    let mut b = [0; 8];
    File::open(path).and_then(|mut f| f.read_exact(&mut b)).is_ok() && matches!(&b, b"RPA-2.0 " | b"RPA-3.0 ")
}
fn string(v: &Value) -> Result<String> {
    match v {
        Value::Str(s) => Ok(s.clone()),
        Value::Bytes(b) => Ok(std::str::from_utf8(b)?.into()),
        _ => anyhow::bail!("invalid RPA filename"),
    }
}
impl Archive {
    pub fn open(path: &Path, task: &Task) -> Result<Self> {
        task.check()?;
        let mut f = File::open(path)?;
        let len = f.metadata()?.len();
        let mut header = [0; 34];
        f.read_exact(&mut header)?;
        ensure!(matches!(&header[..8], b"RPA-2.0 " | b"RPA-3.0 "), "unsupported RPA header");
        let offset = u64::from_str_radix(std::str::from_utf8(&header[8..24])?, 16)?;
        let key = if header.starts_with(b"RPA-3.0") { u64::from_str_radix(std::str::from_utf8(&header[25..33])?, 16)? } else { 0 };
        ensure!(offset >= 24 && offset <= len && len - offset <= LIMIT, "invalid RPA index range");
        f.seek(SeekFrom::Start(offset))?;
        let mut index = Vec::new();
        f.read_to_end(&mut index)?;
        let graph = pickle::parse(&inflate(&index)?, task)?;
        ensure!(matches!(graph.values[graph.root], Value::Dict(_)), "RPA index is not a dictionary");
        let mut entries = Vec::new();
        for &(name, list) in graph.pairs(graph.root) {
            task.check()?;
            let name = string(&graph.values[name])?.replace('\\', "/");
            ensure!(!name.starts_with('/') && !name.contains(':') && !name.split('/').any(|p| p == ".." || p.is_empty()), "unsafe RPA path");
            let mut chunks = Vec::new();
            let mut size = 0u64;
            ensure!(!graph.seq(list).is_empty(), "RPA entry has no chunks");
            for &tuple in graph.seq(list) {
                let tuple = graph.seq(tuple);
                ensure!((2..=3).contains(&tuple.len()), "invalid RPA chunk tuple");
                let at = graph.integer(tuple[0]).context("invalid RPA offset")? as u64 ^ key;
                let n = graph.integer(tuple[1]).context("invalid RPA length")? as u64 ^ key;
                let prefix = if let Some(&id) = tuple.get(2) {
                    match &graph.values[id] {
                        Value::Bytes(b) => b.clone(),
                        Value::Str(s) => s.chars().map(|c| u8::try_from(c as u32).context("RPA prefix is not Latin-1")).collect::<Result<Vec<_>>>()?,
                        _ => anyhow::bail!("invalid RPA prefix"),
                    }
                } else {
                    Vec::new()
                };
                // dlen includes the bytes stored in the index prefix (loader.py SubFile).
                ensure!(
                    n >= prefix.len() as u64 && at >= 24 && at.checked_add(n - prefix.len() as u64).is_some_and(|end| end <= offset),
                    "RPA chunk outside data area"
                );
                size = size.checked_add(n).context("RPA member size overflow")?;
                chunks.push(Chunk { offset: at, len: n - prefix.len() as u64, prefix });
            }
            entries.push(Entry { name, size, chunks });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        ensure!(!entries.windows(2).any(|e| e[0].name == e[1].name), "duplicate RPA filename");
        Ok(Self { path: path.into(), entries })
    }
    pub fn read(&self, id: usize, task: &Task) -> Result<Vec<u8>> {
        let e = self.entries.get(id).context("invalid RPA member")?;
        ensure!(e.size <= 512 << 20, "RPA member exceeds 512 MiB");
        let mut f = File::open(&self.path)?;
        let mut out = Vec::with_capacity(e.size as usize);
        for c in &e.chunks {
            task.check()?;
            out.extend_from_slice(&c.prefix);
            f.seek(SeekFrom::Start(c.offset))?;
            let start = out.len();
            out.resize(start + c.len as usize, 0);
            f.read_exact(&mut out[start..])?;
        }
        task.check()?;
        Ok(out)
    }
    pub fn read_prefix(&self, id: usize, limit: usize, task: &Task) -> Result<Vec<u8>> {
        let e = self.entries.get(id).context("invalid RPA member")?;
        let mut f = File::open(&self.path)?;
        let mut out = Vec::with_capacity(limit.min(e.size as usize));
        for c in &e.chunks {
            task.check()?;
            let n = limit.saturating_sub(out.len()).min(c.prefix.len());
            out.extend_from_slice(&c.prefix[..n]);
            if out.len() == limit {
                break;
            }
            let n = limit.saturating_sub(out.len()).min(c.len as usize);
            f.seek(SeekFrom::Start(c.offset))?;
            let start = out.len();
            out.resize(out.len() + n, 0);
            f.read_exact(&mut out[start..])?;
            if out.len() == limit {
                break;
            }
        }
        task.check()?;
        Ok(out)
    }
    pub fn video(&self, id: usize) -> Result<MovieSource> {
        let e = self.entries.get(id).context("invalid RPA video")?;
        if e.chunks.len() == 1 && e.chunks[0].prefix.is_empty() {
            Ok(MovieSource::Range { path: self.path.clone(), offset: e.chunks[0].offset, len: e.chunks[0].len })
        } else {
            Ok(MovieSource::Bytes(std::sync::Arc::new(self.read(id, &Task::silent())?)))
        }
    }
}
