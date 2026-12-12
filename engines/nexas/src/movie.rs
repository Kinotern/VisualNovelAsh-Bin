use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::archive::Archive;
use anyhow::{Context, Result, ensure};
use vnab_core::browse::{MovieSource, MovieStream};

static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

struct Cached {
    path: PathBuf,
    // Keep the delete-on-close handle alive while any stream uses this file.
    _file: File,
}
#[cfg(not(windows))]
impl Drop for Cached {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
struct Reader {
    file: File,
    _owner: Arc<Cached>,
}
impl Read for Reader {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        self.file.read(bytes)
    }
}
impl Seek for Reader {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.file.seek(to)
    }
}
#[derive(Default)]
pub struct Cache(Mutex<VecDeque<(usize, Arc<Cached>)>>);

impl Cache {
    fn open(&self, archive: &Archive, index: usize) -> Result<Box<dyn MovieStream>> {
        let mut cache = self.0.lock().map_err(|_| anyhow::anyhow!("movie cache lock poisoned"))?;
        let owner = match cache.iter().position(|(i, _)| *i == index) {
            Some(pos) => cache.remove(pos).context("movie cache entry missing")?.1,
            None => spool(archive, index)?,
        };
        let file = File::open(&owner.path)?;
        cache.push_back((index, owner.clone()));
        while cache.len() > 2 {
            cache.pop_front();
        }
        Ok(Box::new(Reader { file, _owner: owner }))
    }
}

pub fn source(archive: &Arc<Archive>, index: usize) -> Result<MovieSource> {
    let e = archive.entries.get(index).context("invalid movie member index")?;
    if e.size == e.stored {
        return Ok(MovieSource::Range { path: archive.path.clone(), offset: e.offset.into(), len: e.size.into() });
    }
    let archive = archive.clone();
    Ok(MovieSource::Open(Arc::new(move || archive.movies.open(&archive, index))))
}

fn spool(archive: &Archive, index: usize) -> Result<Arc<Cached>> {
    let e = archive.entries.get(index).context("invalid movie member index")?;
    ensure!(u64::from(e.size) <= 512 * 1024 * 1024, "movie exceeds 512 MiB");
    let mut input = File::open(&archive.path)?;
    input.seek(SeekFrom::Start(e.offset.into()))?;
    let mut decoder = ruzstd::decoding::StreamingDecoder::new(BufReader::new(input.take(e.stored.into())))?;
    let (path, file) = loop {
        let id = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("vnab_movie_{}_{id}.tmp", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const DELETE_ON_CLOSE: u32 = 0x0400_0000;
            const TEMPORARY: u32 = 0x0000_0100;
            options.custom_flags(DELETE_ON_CLOSE | TEMPORARY);
        }
        match options.open(&path) {
            Ok(file) => break (path, file),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    };
    let mut output = BufWriter::new(file);
    let length = std::io::copy(&mut decoder.by_ref().take(u64::from(e.size) + 1), &mut output)?;
    ensure!(length == u64::from(e.size), "movie decompressed size mismatch: {}", e.name);
    output.flush()?;
    let file = output.into_inner().map_err(|err| err.into_error())?;
    Ok(Arc::new(Cached { path, _file: file }))
}
