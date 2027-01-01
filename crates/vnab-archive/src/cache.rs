use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::Result;
use serde::{Serialize, de::DeserializeOwned};
use vnab_core::Task;
use vnab_core::cache::{self, Scope, Stamp};

const MAGIC: &[u8] = b"VNAB-ARCHIVE-LIST\0";
const SLICE: u64 = 64 << 10;
const MAX_RECORD: usize = 32 << 20;

fn key(scope: Scope<'_>, version: u32, source: &Path, backend: Option<&Path>, variant: &[u8]) -> Option<String> {
    let source = source.canonicalize().ok()?;
    let mut stamp = Stamp::for_scope(scope, version);
    if !stamp.file(&source) {
        return None;
    }
    if let Some(p) = backend {
        if !stamp.file(p) {
            return None;
        }
        // 7z.exe may load codecs from its sibling DLL. Invalidate on either upgrade.
        if let Some(parent) = p.parent() {
            stamp.file(&parent.join("7z.dll"));
        }
    }
    let mut input = File::open(&source).ok()?;
    let size = input.metadata().ok()?.len();
    let mut buffer = vec![0; size.min(SLICE) as usize];
    input.read_exact(&mut buffer).ok()?;
    stamp.bytes(&buffer);
    if size > SLICE {
        input.seek(SeekFrom::End(-(SLICE as i64))).ok()?;
        input.read_exact(&mut buffer).ok()?;
        stamp.bytes(&buffer);
    }
    if !variant.is_empty() {
        stamp.bytes(variant);
    }
    Some(stamp.finish_hex())
}

/// Cache only read-only list results. Extraction must not use cached paths or offsets.
pub(crate) fn listing<T: Serialize + DeserializeOwned>(
    bucket: &str, version: u32, source: &Path, backend: Option<&Path>, task: &Task, read: impl FnOnce() -> Result<T>,
) -> Result<T> {
    listing_variant(bucket, version, source, backend, &[], task, read)
}

pub(crate) fn listing_variant<T: Serialize + DeserializeOwned>(
    bucket: &str, version: u32, source: &Path, backend: Option<&Path>, variant: &[u8], task: &Task, read: impl FnOnce() -> Result<T>,
) -> Result<T> {
    task.check()?;
    if cache::max_bytes() == 0 {
        return read();
    }
    let scope = Scope::host(bucket);
    let Some(stamp) = key(scope, version, source, backend, variant) else {
        return read();
    };
    if let Some(raw) = cache::read_bytes(scope, &stamp, MAGIC)
        && raw.len() <= MAX_RECORD
        && let Ok(value) = rmp_serde::from_slice(&raw)
    {
        task.detail("Cached archive/media listing");
        task.check()?;
        return Ok(value);
    }
    let value = read()?;
    task.check()?;
    if key(scope, version, source, backend, variant).as_deref() == Some(&stamp)
        && let Ok(bytes) = rmp_serde::to_vec(&value)
        && bytes.len() <= MAX_RECORD
        && let Ok(source) = source.canonicalize()
    {
        let _ = cache::write_bytes_for(scope, &stamp, MAGIC, &bytes, &source);
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_bytes_and_backend_version_change_the_cache_key() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("video.mp4");
        let exe = dir.path().join("7z.exe");
        let dll = dir.path().join("7z.dll");
        std::fs::write(&source, b"first")?;
        std::fs::write(&exe, b"first")?;
        let scope = Scope::host("archive-index-ut");
        let before = key(scope, 1, &source, Some(&exe), &[]);
        assert!(before.is_some());
        assert_eq!(before, key(scope, 1, &source, Some(&exe), &[]));
        assert_ne!(before, key(scope, 2, &source, Some(&exe), &[]));
        assert_ne!(key(scope, 1, &source, Some(&exe), b"left"), key(scope, 1, &source, Some(&exe), b"right"));
        let mtime = std::fs::metadata(&source)?.modified()?;
        std::fs::write(&source, b"other")?;
        std::fs::OpenOptions::new().write(true).open(&source)?.set_modified(mtime)?;
        let updated = key(scope, 1, &source, Some(&exe), &[]);
        assert_ne!(before, updated);
        std::fs::write(&dll, b"new codec")?;
        assert_ne!(updated, key(scope, 1, &source, Some(&exe), &[]));
        Ok(())
    }

    #[test]
    #[ignore = "requires a writable test VNAB_CACHE_DIR"]
    fn cached_list_does_not_call_the_parser_on_hit() -> Result<()> {
        anyhow::ensure!(std::env::var_os(cache::CACHE_DIR_ENV).is_some(), "use an isolated VNAB_CACHE_DIR");
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("sample.mp4");
        std::fs::write(&source, b"first")?;
        let task = Task::silent();
        let first = listing("archive-preview-test", 1, &source, None, &task, || Ok(vec!["file1".to_owned()]))?;
        assert_eq!(first, ["file1"]);
        let second: Vec<String> = listing("archive-preview-test", 1, &source, None, &task, || anyhow::bail!("parser ran on cache hit"))?;
        assert_eq!(second, first);
        let newer = listing("archive-preview-test", 2, &source, None, &task, || Ok(vec!["file2".to_owned()]))?;
        assert_eq!(newer, ["file2"]);
        std::fs::write(&source, b"other")?;
        let third = listing("archive-preview-test", 1, &source, None, &task, || Ok(vec!["file3".to_owned()]))?;
        assert_eq!(third, ["file3"]);
        Ok(())
    }
}
