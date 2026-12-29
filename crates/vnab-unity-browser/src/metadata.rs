//! Bounded SerializedFile indexes for gallery discovery. Object payloads stay on disk.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use anyhow::{Context, Result, ensure};
use vnab_core::Task;
use vnab_unity as unity;

use crate::bundle::{Bundle, CryptoProfile};

/// Includes the SerializedFile header, but excludes alignment padding before data.
const MAX_INDEX_BYTES: usize = 32 * 1024 * 1024;
/// Matches the existing UnityFS range reader's allocation ceiling.
const MAX_OBJECT_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug)]
enum Source {
    File { reader: Mutex<File>, size: u64 },
    Bundle { bundle: Bundle, base: u64, size: u64 },
}
impl Source {
    fn size(&self) -> u64 {
        match self {
            Self::File { size, .. } | Self::Bundle { size, .. } => *size,
        }
    }
    fn read_range(&self, start: u64, size: usize) -> Result<Vec<u8>> {
        ensure!(start.checked_add(size as u64).is_some_and(|end| end <= self.size()), "Unity source range out of bounds");
        ensure!(size <= MAX_OBJECT_BYTES, "Unity range exceeds the 256 MiB read limit");
        if size == 0 {
            return Ok(Vec::new());
        }
        match self {
            Self::File { reader, .. } => {
                let mut reader = reader.lock().unwrap_or_else(|e| e.into_inner());
                reader.seek(SeekFrom::Start(start))?;
                let mut bytes = vec![0; size];
                reader.read_exact(&mut bytes)?;
                Ok(bytes)
            }
            Self::Bundle { bundle, base, .. } => bundle.read_range(base.checked_add(start).context("UnityFS node offset overflow")?, size as u64),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: Option<SystemTime>,
}
impl Stamp {
    fn of(path: &Path) -> Result<Self> {
        let metadata = std::fs::metadata(path)?;
        Ok(Self { size: metadata.len(), modified: metadata.modified().ok() })
    }
}

#[derive(Debug)]
struct Header {
    prefix_size: usize,
    data_offset: u64,
}
impl Header {
    fn parse(bytes: &[u8], source_size: u64) -> Result<Self> {
        let u32_at = |at: usize| -> Result<u32> { Ok(u32::from_be_bytes(bytes.get(at..at + 4).context("SerializedFile header truncated")?.try_into()?)) };
        let u64_at = |at: usize| -> Result<u64> { Ok(u64::from_be_bytes(bytes.get(at..at + 8).context("SerializedFile v22 header truncated")?.try_into()?)) };
        ensure!(bytes.len() >= 20, "SerializedFile header truncated");
        let version = u32_at(8)?;
        ensure!((17..=22).contains(&version), "Unsupported SerializedFile metadata version {version}");
        ensure!(bytes[16] == 0 && bytes[17..20] == [0; 3], "Unsupported SerializedFile endianness or reserved header bytes");
        let (header_size, metadata_size, declared_size, data_offset) =
            if version == 22 { (48usize, u32_at(20)?, u64_at(24)?, u64_at(32)?) } else { (20usize, u32_at(0)?, u64::from(u32_at(4)?), u64::from(u32_at(12)?)) };
        ensure!(metadata_size > 0, "SerializedFile metadata is empty");
        ensure!(declared_size == source_size, "SerializedFile declared size {declared_size} differs from source size {source_size}");
        let prefix_size = header_size.checked_add(metadata_size as usize).context("SerializedFile metadata size overflow")?;
        ensure!(prefix_size <= MAX_INDEX_BYTES, "SerializedFile metadata exceeds the 32 MiB index limit");
        ensure!(prefix_size as u64 <= data_offset && data_offset <= source_size, "SerializedFile metadata/data offset out of bounds");
        Ok(Self { prefix_size, data_offset })
    }
}

/// A metadata index scoped to one SerializedFile (a file or one UnityFS node).
/// No object, image, or audio body is retained after a read request completes.
#[derive(Debug)]
pub struct SourceMetadata {
    pub path: PathBuf,
    pub node: usize,
    pub ser: unity::Serialized,
    /// Logical bytes requested for this SerializedFile's index, including header.
    /// Excludes file-format probing, UnityFS directory tables and compressed-block
    /// I/O/decompression performed by the existing Bundle reader.
    pub metadata_bytes: usize,
    source: Source,
    data_offset: u64,
    stamp: Stamp,
    object_bytes_read: AtomicU64,
    scratch: Mutex<Option<Vec<u8>>>,
}

impl SourceMetadata {
    pub fn open(path: &Path, node: usize, profiles: &'static [CryptoProfile]) -> Result<Self> {
        Self::open_task(path, node, profiles, &Task::silent())
    }

    /// Cancellation is checked between I/O and parse steps and while validating
    /// the object table; an individual existing Bundle read is not interruptible.
    pub fn open_task(path: &Path, node: usize, profiles: &'static [CryptoProfile], task: &Task) -> Result<Self> {
        Self::open_impl(path, node, profiles, task, false)
    }

    /// Gallery discovery batches one small node, releasing its scratch after indexing.
    pub fn open_gallery(path: &Path, node: usize, profiles: &'static [CryptoProfile], task: &Task) -> Result<Self> {
        Self::open_impl(path, node, profiles, task, true)
    }
    fn open_impl(path: &Path, node: usize, profiles: &'static [CryptoProfile], task: &Task, batch_small: bool) -> Result<Self> {
        task.check()?;
        let stamp = Stamp::of(path).with_context(|| path.display().to_string())?;
        let source = if crate::game::is_bundle(path, profiles) {
            let bundle = Bundle::open(path, profiles)?;
            let info = bundle.nodes.get(node).context("UnityFS SerializedFile node index out of bounds")?;
            let (base, size) = (info.offset, info.size);
            Source::Bundle { bundle, base, size }
        } else {
            ensure!(node == 0, "Loose SerializedFile has only node 0");
            Source::File { reader: Mutex::new(File::open(path)?), size: stamp.size }
        };
        task.check()?;
        let mut batch = if batch_small && source.size() <= 512 * 1024 { Some(source.read_range(0, source.size() as usize)?) } else { None };
        let mut prefix = match &batch {
            Some(bytes) => bytes[..bytes.len().min(48)].to_vec(),
            None => source.read_range(0, source.size().min(48) as usize)?,
        };
        let header = Header::parse(&prefix, source.size()).with_context(|| format!("SerializedFile header: {} / node {node}", path.display()))?;
        task.check()?;
        if header.prefix_size > prefix.len() {
            if let Some(bytes) = &batch {
                prefix.extend_from_slice(&bytes[prefix.len()..header.prefix_size]);
            } else {
                prefix.extend_from_slice(&source.read_range(prefix.len() as u64, header.prefix_size - prefix.len())?);
            }
        }
        let metadata_bytes = prefix.len();
        task.check()?;
        // Parse only the declared metadata, never padding or object payloads.
        let ser =
            unity::Serialized::parse(&prefix[..header.prefix_size]).with_context(|| format!("SerializedFile metadata: {} / node {node}", path.display()))?;
        task.check()?;
        let index = Self {
            path: path.to_path_buf(),
            node,
            ser,
            metadata_bytes,
            source,
            data_offset: header.data_offset,
            stamp,
            object_bytes_read: AtomicU64::new(0),
            scratch: Mutex::new(batch.take().map(|bytes| bytes[header.data_offset as usize..].to_vec())),
        };
        for i in 0..index.ser.objects.len() {
            if i.is_multiple_of(1024) {
                task.check()?;
            }
            index.object_range(i)?;
        }
        index.check_unchanged()?;
        task.check()?;
        Ok(index)
    }

    /// Temporary per-source batch cache for small SerializedFile object sections.
    /// The caller must release it before retaining an index in a gallery.
    pub fn prefetch_small_objects(&self, limit: usize) -> Result<()> {
        self.check_unchanged()?;
        if self.scratch.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            return Ok(());
        }
        let size = self.source.size() - self.data_offset;
        if size > limit.min(512 * 1024) as u64 {
            return Ok(());
        }
        let bytes = self.source.read_range(self.data_offset, size as usize)?;
        self.check_unchanged()?;
        *self.scratch.lock().unwrap_or_else(|e| e.into_inner()) = Some(bytes);
        Ok(())
    }
    pub fn clear_prefetch(&self) {
        *self.scratch.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    pub fn prefetched_bytes(&self) -> usize {
        self.scratch.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, Vec::len)
    }

    /// Selected SerializedFile length, rather than the enclosing bundle length.
    pub fn source_size(&self) -> u64 {
        self.source.size()
    }

    /// Logical payload bytes returned by successful prefix/full-object reads.
    pub fn object_bytes_read(&self) -> u64 {
        self.object_bytes_read.load(Ordering::Relaxed)
    }

    /// Returns up to `limit` bytes without reading the remaining object payload.
    /// The complete declared object range is validated even for an empty prefix.
    pub fn object_prefix(&self, index: usize, limit: usize) -> Result<Vec<u8>> {
        let (start, size) = self.object_range(index)?;
        self.read_object_range(start, size.min(limit))
    }

    /// Returns the complete object, rejecting it before allocation if too large.
    pub fn object_bytes(&self, index: usize, max: usize) -> Result<Vec<u8>> {
        let (start, size) = self.object_range(index)?;
        ensure!(size <= max, "Unity object size {size} exceeds requested limit {max}");
        self.read_object_range(start, size)
    }

    fn object_range(&self, index: usize) -> Result<(u64, usize)> {
        let object = self.ser.objects.get(index).context("Unity object index out of bounds")?;
        let start = self.data_offset.checked_add(object.start).context("Unity object data offset overflow")?;
        let size = object.size as usize;
        ensure!(
            start.checked_add(u64::from(object.size)).is_some_and(|end| end <= self.source.size()),
            "Unity object PathID {} exceeds its SerializedFile range",
            object.path_id
        );
        Ok((start, size))
    }

    fn read_object_range(&self, start: u64, size: usize) -> Result<Vec<u8>> {
        self.check_unchanged()?;
        let cached = {
            let scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
            scratch
                .as_ref()
                .and_then(|b| usize::try_from(start.checked_sub(self.data_offset)?).ok().and_then(|i| b.get(i..i.checked_add(size)?)))
                .map(<[u8]>::to_vec)
        };
        let bytes = match cached {
            Some(bytes) => bytes,
            None => self.source.read_range(start, size)?,
        };
        self.check_unchanged()?;
        self.object_bytes_read.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        Ok(bytes)
    }

    fn check_unchanged(&self) -> Result<()> {
        ensure!(Stamp::of(&self.path)? == self.stamp, "Unity source changed; reopen its metadata index: {}", self.path.display());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::AtomicUsize;

    const DATA_OFFSET: u64 = 4096;
    const LARGE_OBJECT: u32 = 8 * 1024 * 1024;
    const TAIL: &[u8; 8] = b"taildata";
    static NEXT_FILE: AtomicUsize = AtomicUsize::new(0);

    struct FixtureFile(PathBuf);
    impl FixtureFile {
        fn new(extension: &str) -> Result<Self> {
            let serial = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("vnab-unity-metadata-{}-{serial}.{extension}", std::process::id()));
            File::options().write(true).create_new(true).open(&path)?;
            Ok(Self(path))
        }
        fn write_sparse(&self, prefix: &[u8], size: u64, object_base: u64) -> Result<()> {
            let mut file = File::options().write(true).truncate(true).open(&self.0)?;
            file.write_all(prefix)?;
            file.set_len(size)?;
            file.seek(SeekFrom::Start(object_base))?;
            file.write_all(b"prefix-only")?;
            file.seek(SeekFrom::Start(object_base + u64::from(LARGE_OBJECT)))?;
            file.write_all(TAIL)?;
            Ok(())
        }
    }
    impl Drop for FixtureFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    struct SerializedFixture {
        prefix: Vec<u8>,
        size: u64,
        start_field: usize,
    }
    fn serialized(version: u32) -> SerializedFixture {
        let mut raw = vec![0; if version == 22 { 48 } else { 20 }];
        let header_size = raw.len();
        raw.extend_from_slice(b"2019.4.33f1\0");
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.push(0); // no type tree
        raw.extend_from_slice(&1i32.to_le_bytes());
        raw.extend_from_slice(&49i32.to_le_bytes());
        raw.push(0);
        raw.extend_from_slice(&(-1i16).to_le_bytes());
        raw.extend_from_slice(&[0; 16]);
        raw.extend_from_slice(&2i32.to_le_bytes());
        let mut start_field = 0;
        for (index, id, start, size) in [(0, -99i64, 0u64, LARGE_OBJECT), (1, 42, u64::from(LARGE_OBJECT), 8)] {
            while !raw.len().is_multiple_of(4) {
                raw.push(0);
            }
            raw.extend_from_slice(&id.to_le_bytes());
            if index == 0 {
                start_field = raw.len();
            }
            if version == 22 {
                raw.extend_from_slice(&start.to_le_bytes());
            } else {
                raw.extend_from_slice(&(start as u32).to_le_bytes());
            }
            raw.extend_from_slice(&size.to_le_bytes());
            raw.extend_from_slice(&0i32.to_le_bytes());
        }
        raw.extend_from_slice(&0i32.to_le_bytes()); // script references
        raw.extend_from_slice(&0i32.to_le_bytes()); // external references
        let metadata_size = (raw.len() - header_size) as u32;
        let size = DATA_OFFSET + u64::from(LARGE_OBJECT) + TAIL.len() as u64;
        raw[8..12].copy_from_slice(&version.to_be_bytes());
        if version == 22 {
            raw[20..24].copy_from_slice(&metadata_size.to_be_bytes());
            raw[24..32].copy_from_slice(&size.to_be_bytes());
            raw[32..40].copy_from_slice(&DATA_OFFSET.to_be_bytes());
        } else {
            raw[..4].copy_from_slice(&metadata_size.to_be_bytes());
            raw[4..8].copy_from_slice(&(size as u32).to_be_bytes());
            raw[12..16].copy_from_slice(&(DATA_OFFSET as u32).to_be_bytes());
        }
        SerializedFixture { prefix: raw, size, start_field }
    }

    #[test]
    fn gallery_prefetch_is_bounded_temporary_and_preserves_node_scope() -> Result<()> {
        let mut fixture = serialized(21);
        let size = DATA_OFFSET + 32;
        fixture.prefix[4..8].copy_from_slice(&(size as u32).to_be_bytes());
        let first = fixture.start_field;
        fixture.prefix[first + 4..first + 8].copy_from_slice(&8u32.to_le_bytes());
        fixture.prefix[first + 20..first + 24].copy_from_slice(&8u32.to_le_bytes());
        let file = FixtureFile::new("assets")?;
        let mut writer = std::fs::OpenOptions::new().write(true).open(&file.0)?;
        writer.write_all(&fixture.prefix)?;
        writer.set_len(size)?;
        writer.seek(SeekFrom::Start(DATA_OFFSET))?;
        writer.write_all(&[0; 32])?;
        drop(writer);
        let index = SourceMetadata::open_gallery(&file.0, 0, &[], &Task::silent())?;
        assert_eq!(index.prefetched_bytes(), 32);
        let before = index.object_bytes(0, 8)?;
        index.clear_prefetch();
        assert_eq!(index.prefetched_bytes(), 0);
        assert_eq!(index.object_bytes(0, 8)?, before);
        let regular = SourceMetadata::open(&file.0, 0, &[])?;
        assert_eq!(regular.prefetched_bytes(), 0);
        let large = serialized(21);
        let large_file = FixtureFile::new("assets")?;
        large_file.write_sparse(&large.prefix, large.size, DATA_OFFSET)?;
        assert_eq!(SourceMetadata::open_gallery(&large_file.0, 0, &[], &Task::silent())?.prefetched_bytes(), 0);
        Ok(())
    }

    #[test]
    fn loose_large_payload_indexes_metadata_and_reads_only_requested_object_ranges() -> Result<()> {
        for version in [17, 18, 19, 20, 21, 22] {
            let fixture = serialized(version);
            let file = FixtureFile::new("assets")?;
            file.write_sparse(&fixture.prefix, fixture.size, DATA_OFFSET)?;
            let index = SourceMetadata::open(&file.0, 0, &[])?;
            assert_eq!(index.ser.version, version);
            assert_eq!(index.ser.objects[0].path_id, -99);
            assert_eq!(index.metadata_bytes, fixture.prefix.len());
            assert!(index.metadata_bytes < 512);
            assert_eq!(index.source_size(), fixture.size);
            assert_eq!(index.object_bytes_read(), 0);
            assert_eq!(index.object_prefix(0, 6)?, b"prefix");
            assert_eq!(index.object_bytes_read(), 6);
            assert!(index.object_bytes(0, 1024).is_err());
            assert_eq!(index.object_bytes_read(), 6, "size rejection must not read payloads");
            assert_eq!(index.object_bytes(1, 8)?, TAIL);
            assert_eq!(index.object_bytes_read(), 14);
            assert!(index.object_prefix(2, 0).is_err());
            assert!(index.object_prefix(usize::MAX, 16).is_err());
            assert!(SourceMetadata::open(&file.0, 1, &[]).is_err());
        }
        Ok(())
    }

    fn bundle_prefix(serialized: &SerializedFixture) -> (Vec<u8>, u64, u64) {
        let leading = b"different node!!";
        let total_data = leading.len() as u64 + serialized.size;
        let mut info = vec![0; 16];
        info.extend_from_slice(&1u32.to_be_bytes());
        info.extend_from_slice(&(total_data as u32).to_be_bytes());
        info.extend_from_slice(&(total_data as u32).to_be_bytes());
        info.extend_from_slice(&0u16.to_be_bytes());
        info.extend_from_slice(&2u32.to_be_bytes());
        for (name, offset, size) in [("not-serialized", 0, leading.len() as u64), ("CAB-index", leading.len() as u64, serialized.size)] {
            info.extend_from_slice(&offset.to_be_bytes());
            info.extend_from_slice(&size.to_be_bytes());
            info.extend_from_slice(&0u32.to_be_bytes());
            info.extend_from_slice(name.as_bytes());
            info.push(0);
        }
        let mut raw = b"UnityFS\0".to_vec();
        raw.extend_from_slice(&6u32.to_be_bytes());
        raw.extend_from_slice(b"5.x.x\x002019.4.33f1\0");
        let size_at = raw.len();
        raw.extend_from_slice(&0u64.to_be_bytes());
        raw.extend_from_slice(&(info.len() as u32).to_be_bytes());
        raw.extend_from_slice(&(info.len() as u32).to_be_bytes());
        raw.extend_from_slice(&0x40u32.to_be_bytes());
        raw.extend_from_slice(&info);
        let data_start = raw.len() as u64;
        raw.extend_from_slice(leading);
        raw.extend_from_slice(&serialized.prefix);
        let size = data_start + total_data;
        raw[size_at..size_at + 8].copy_from_slice(&size.to_be_bytes());
        (raw, size, data_start + leading.len() as u64 + DATA_OFFSET)
    }

    #[test]
    fn unityfs_index_uses_selected_node_scope_without_retaining_large_payload() -> Result<()> {
        let fixture = serialized(22);
        let (prefix, size, object_base) = bundle_prefix(&fixture);
        let file = FixtureFile::new("bundle")?;
        file.write_sparse(&prefix, size, object_base)?;
        let index = SourceMetadata::open(&file.0, 1, &[])?;
        assert_eq!(index.node, 1);
        assert_eq!(index.ser.objects.len(), 2);
        assert_eq!(index.ser.objects[0].path_id, -99);
        assert_eq!(index.metadata_bytes, fixture.prefix.len());
        assert!(index.metadata_bytes < 512);
        assert_eq!(index.source_size(), fixture.size);
        assert_eq!(index.object_prefix(0, 11)?, b"prefix-only");
        assert_eq!(index.object_bytes(1, 8)?, TAIL);
        assert!(SourceMetadata::open(&file.0, 2, &[]).is_err());
        assert!(SourceMetadata::open(&file.0, 0, &[]).is_err());
        Ok(())
    }

    #[test]
    fn invalid_or_truncated_headers_and_metadata_fail_before_payload_reads() -> Result<()> {
        let original = serialized(17);
        let file = FixtureFile::new("assets")?;
        std::fs::write(&file.0, &original.prefix[..19])?;
        assert!(SourceMetadata::open(&file.0, 0, &[]).is_err());
        for case in 0..8 {
            let mut fixture = serialized(17);
            match case {
                0 => fixture.prefix[8..12].copy_from_slice(&23u32.to_be_bytes()),
                1 => fixture.prefix[16] = 1,
                2 => fixture.prefix[17] = 1,
                3 => fixture.prefix[4..8].copy_from_slice(&1u32.to_be_bytes()),
                4 => fixture.prefix[..4].copy_from_slice(&(MAX_INDEX_BYTES as u32 + 1).to_be_bytes()),
                5 => fixture.prefix[12..16].copy_from_slice(&20u32.to_be_bytes()),
                6 => fixture.prefix[12..16].copy_from_slice(&u32::MAX.to_be_bytes()),
                7 => {
                    let too_short = (fixture.prefix.len() - 20 - 4) as u32;
                    fixture.prefix[..4].copy_from_slice(&too_short.to_be_bytes());
                }
                _ => unreachable!(),
            }
            file.write_sparse(&fixture.prefix, fixture.size, DATA_OFFSET)?;
            assert!(SourceMetadata::open(&file.0, 0, &[]).is_err(), "invalid header/metadata case {case}");
        }
        let fixture = serialized(22);
        std::fs::write(&file.0, &fixture.prefix[..40])?;
        assert!(SourceMetadata::open(&file.0, 0, &[]).is_err());
        Ok(())
    }

    #[test]
    fn object_ranges_are_checked_for_entire_object_and_offset_overflow() -> Result<()> {
        let file = FixtureFile::new("assets")?;
        for version in [17, 22] {
            let mut fixture = serialized(version);
            let invalid = fixture.size - DATA_OFFSET - 1;
            if version == 22 {
                fixture.prefix[fixture.start_field..fixture.start_field + 8].copy_from_slice(&invalid.to_le_bytes());
            } else {
                fixture.prefix[fixture.start_field..fixture.start_field + 4].copy_from_slice(&(invalid as u32).to_le_bytes());
            }
            file.write_sparse(&fixture.prefix, fixture.size, DATA_OFFSET)?;
            assert!(SourceMetadata::open(&file.0, 0, &[]).is_err());
        }
        let mut fixture = serialized(22);
        fixture.prefix[fixture.start_field..fixture.start_field + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        file.write_sparse(&fixture.prefix, fixture.size, DATA_OFFSET)?;
        assert!(SourceMetadata::open(&file.0, 0, &[]).is_err());
        Ok(())
    }

    #[test]
    fn cancellation_and_changed_source_fail_without_returning_stale_object_data() -> Result<()> {
        let task = Task::silent();
        task.cancel();
        let error = SourceMetadata::open_task(Path::new("nonexistent-cancelled-source.assets"), 0, &[], &task).unwrap_err();
        assert!(error.downcast_ref::<vnab_core::Cancelled>().is_some());
        let fixture = serialized(17);
        let file = FixtureFile::new("assets")?;
        file.write_sparse(&fixture.prefix, fixture.size, DATA_OFFSET)?;
        let index = SourceMetadata::open(&file.0, 0, &[])?;
        File::options().write(true).open(&file.0)?.set_len(fixture.size - 1)?;
        assert!(index.object_prefix(0, 0).is_err(), "changed source must not bypass validation for an empty prefix");
        assert_eq!(index.object_bytes_read(), 0);
        Ok(())
    }
}
