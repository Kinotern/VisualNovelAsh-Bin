use std::collections::{BTreeSet, VecDeque};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use vnab_core::Task;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Payload {
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BrowserPayload {
    pub selector: String,
    pub named: bool,
    pub size: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BrowserIndex {
    pub payloads: Vec<BrowserPayload>,
    /// A single, unnamed ZIP wrapper with one named archive member.
    pub inner: Option<(String, crate::archives::Entry)>,
}

/// A password-protected member visible in an embedded ZIP's plain directory.
pub struct LockedZipMember {
    pub payload: String,
    pub name: String,
    pub is_archive: bool,
}

#[derive(Debug)]
struct LocatedPayload {
    name: String,
    named: bool,
    size: u64,
    source: Source,
}

#[derive(Debug, Clone, Copy)]
enum Source {
    Range(u64),
    Apate { mask: u64, saved: u64, end: u64 },
}

const EBML: &[u8] = &[0x1a, 0x45, 0xdf, 0xa3];
const ZIP_LOCAL: &[u8] = b"PK\x03\x04";
const ZIP_END: &[u8] = b"PK\x05\x06";
const ZIP_CENTRAL: &[u8] = b"PK\x01\x02";
const ZIP64_END: &[u8] = b"PK\x06\x06";
const MAX_APPENDED_ZIP_TRAILER: u64 = 64 << 10;
const LIST_VERSION: u32 = 2;
const INDEX_VERSION: u32 = 1;
const RANGE_LIST_VERSION: u32 = 2;
const MAX_ZIP_INDEX: u64 = 32 << 20;
const MAX_ZIP_ENTRIES: u64 = 100_000;
const LIMIT: u64 = 64 << 30;
/// Maximum number of archive members opened below the first media payload.
pub const MAX_NESTED_MEMBERS: usize = 4;

pub fn is_candidate(path: &Path) -> bool {
    path.is_file()
        && File::open(path)
            .and_then(|mut file| {
                let mut head = [0; 8];
                file.read_exact(&mut head)?;
                Ok(&head[4..] == b"ftyp" || head.starts_with(EBML))
            })
            .unwrap_or(false)
}

fn read_at<const N: usize>(file: &mut (impl Read + Seek), pos: u64) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    file.seek(SeekFrom::Start(pos))?;
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn u16le(b: &[u8], n: usize) -> u16 {
    u16::from_le_bytes([b[n], b[n + 1]])
}
fn u32le(b: &[u8], n: usize) -> u32 {
    u32::from_le_bytes([b[n], b[n + 1], b[n + 2], b[n + 3]])
}

fn u64le(b: &[u8], n: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(b.get(n..n + 8).context("truncated ZIP64 field")?.try_into()?))
}

#[derive(Clone, Copy)]
struct ZipDirectory {
    start: u64,
    position: u64,
    size: u64,
    count: u64,
}

fn zip64(file: &mut (impl Read + Seek), min: u64, locator: u64, accepts_start: &impl Fn(u64) -> bool) -> Result<Option<ZipDirectory>> {
    let loc = read_at::<20>(file, locator)?;
    if &loc[..4] != b"PK\x06\x07" || u32le(&loc, 4) != 0 || u32le(&loc, 16) != 1 {
        return Ok(None);
    }
    let from = locator.saturating_sub(1 << 16).max(min);
    let mut buf = vec![0; (locator - from) as usize];
    file.seek(SeekFrom::Start(from))?;
    file.read_exact(&mut buf)?;
    for (i, block) in buf.windows(56).enumerate().rev() {
        if &block[..4] != ZIP64_END || u64le(block, 4)?.checked_add(12) != Some((buf.len() - i) as u64) || u32le(block, 16) != 0 || u32le(block, 20) != 0 {
            continue;
        }
        let record = from + i as u64;
        let offset = u64le(&loc, 8)?;
        let Some(start) = record.checked_sub(offset).filter(|&n| n >= min && accepts_start(n)) else { continue };
        let (count, size, offset) = (u64le(block, 32)?, u64le(block, 40)?, u64le(block, 48)?);
        let Some(dir) = start.checked_add(offset) else { continue };
        if dir.checked_add(size) != Some(record) || u64le(block, 24)? != count {
            continue;
        }
        if (count == 0 && size == 0 && offset == 0)
            || (size >= 46 && offset >= 4 && read_at::<4>(file, start)? == ZIP_LOCAL && read_at::<4>(file, dir)? == ZIP_CENTRAL)
        {
            return Ok(Some(ZipDirectory { start, position: dir, size, count }));
        }
    }
    Ok(None)
}

fn zip_range(file: &mut (impl Read + Seek), min: u64, end: u64, max_trailer: u64, accepts_start: impl Fn(u64) -> bool) -> Result<Option<(ZipDirectory, u64)>> {
    if end.saturating_sub(min) < 22 {
        return Ok(None);
    }
    let size = (end - min).min(u64::from(u16::MAX) + 22 + max_trailer) as usize;
    let mut bytes = vec![0u8; size];
    let from = end - size as u64;
    file.seek(SeekFrom::Start(from))?;
    file.read_exact(&mut bytes)?;
    for (i, p) in bytes.windows(4).enumerate().rev() {
        if p != ZIP_END || i + 22 > size {
            continue;
        }
        let zip_end = i + 22 + usize::from(u16le(&bytes, i + 20));
        if zip_end > size || ((size - zip_end) as u64) > max_trailer {
            continue;
        }
        let zip_end = from + zip_end as u64;
        let dir_len = u64::from(u32le(&bytes, i + 12));
        let dir_offset = u64::from(u32le(&bytes, i + 16));
        let eocd = from + i as u64;
        if u16le(&bytes, i + 4) != 0 || u16le(&bytes, i + 6) != 0 || u16le(&bytes, i + 8) != u16le(&bytes, i + 10) {
            continue;
        }
        if let Some(locator) = eocd.checked_sub(20).filter(|&n| n >= min)
            && read_at::<4>(file, locator)? == *b"PK\x06\x07"
        {
            if let Some(directory) = zip64(file, min, locator, &accepts_start)? {
                return Ok(Some((directory, zip_end)));
            }
            continue;
        }
        let Some(dir) = eocd.checked_sub(dir_len) else { continue };
        let Some(start) = dir.checked_sub(dir_offset).filter(|&n| n >= min && accepts_start(n)) else {
            continue;
        };
        let count = u16le(&bytes, i + 10);
        let good = if count == 0 {
            dir == start && dir_len == 0 && eocd == start
        } else {
            dir_len >= 46 && dir >= start + 4 && read_at::<4>(file, dir)? == ZIP_CENTRAL && read_at::<4>(file, start)? == ZIP_LOCAL
        };
        if good {
            return Ok(Some((ZipDirectory { start, position: dir, size: dir_len, count: u64::from(count) }, zip_end)));
        }
    }
    Ok(None)
}

fn zip_extra(mut bytes: &[u8], wanted: u16) -> Option<&[u8]> {
    while bytes.len() >= 4 {
        let (field, rest) = bytes[4..].split_at_checked(usize::from(u16le(bytes, 2)))?;
        if u16le(bytes, 0) == wanted {
            return Some(field);
        }
        bytes = rest;
    }
    None
}

struct ZipRecord {
    entry: crate::archives::Entry,
    raw_name: Vec<u8>,
    local: u64,
    packed: u64,
    flags: u16,
    method: u16,
    crc: u32,
}

fn zip_member(header: &[u8], name: &[u8], extra: &[u8], body_limit: u64) -> Option<ZipRecord> {
    let flags = u16le(header, 8);
    let filename = if flags & 0x800 != 0 || name.is_ascii() {
        std::str::from_utf8(name).ok()?
    } else {
        // Info-ZIP Unicode Path: only use it if its CRC matches the raw filename.
        let unicode = zip_extra(extra, 0x7075)?;
        if unicode.len() < 5 || unicode[0] != 1 || u32le(unicode, 1) != crc32fast::hash(name) {
            return None;
        }
        std::str::from_utf8(&unicode[5..]).ok()?
    };
    if filename.is_empty() || filename.chars().any(char::is_control) {
        return None;
    }
    let mut extended = zip_extra(extra, 1).unwrap_or_default();
    let mut wide = |value: u32| -> Option<u64> {
        if value != u32::MAX {
            return Some(u64::from(value));
        }
        let (field, rest) = extended.split_at_checked(8)?;
        extended = rest;
        u64le(field, 0).ok()
    };
    let size = wide(u32le(header, 24))?;
    let packed = wide(u32le(header, 20))?;
    let local = wide(u32le(header, 42))?;
    let disk = u16le(header, 34);
    if disk != 0 && (disk != u16::MAX || extended.get(..4) != Some(&[0; 4])) {
        return None;
    }
    if local.checked_add(30)?.checked_add(packed)? > body_limit {
        return None;
    }
    let unix_mode = if matches!(header[5], 3 | 19) { u16le(header, 40) } else { 0 };
    Some(ZipRecord {
        entry: crate::archives::Entry::from_zip_index(filename.to_owned(), size, flags, unix_mode, u16le(header, 38)),
        raw_name: name.to_vec(),
        local,
        packed,
        flags,
        method: u16le(header, 10),
        crc: u32le(header, 16),
    })
}

fn zip_records(file: &mut (impl Read + Seek), start: u64, end: u64, task: &Task) -> Result<Option<(ZipDirectory, Vec<ZipRecord>)>> {
    let Some((directory, _)) = zip_range(file, start, end, 0, |n| n == start)? else { return Ok(None) };
    if directory.size > MAX_ZIP_INDEX || directory.count > MAX_ZIP_ENTRIES || directory.count > directory.size / 46 {
        return Ok(None);
    }
    let mut bytes = vec![0; directory.size as usize];
    file.seek(SeekFrom::Start(directory.position))?;
    file.read_exact(&mut bytes)?;
    let mut records = bytes.as_slice();
    let mut entries = Vec::with_capacity(directory.count as usize);
    for _ in 0..directory.count {
        task.check()?;
        let Some((header, rest)) = records.split_at_checked(46) else { return Ok(None) };
        if &header[..4] != ZIP_CENTRAL {
            return Ok(None);
        }
        let Some((name, rest)) = rest.split_at_checked(usize::from(u16le(header, 28))) else { return Ok(None) };
        let Some((extra, rest)) = rest.split_at_checked(usize::from(u16le(header, 30))) else { return Ok(None) };
        let Some((_, rest)) = rest.split_at_checked(usize::from(u16le(header, 32))) else { return Ok(None) };
        let Some(e) = zip_member(header, name, extra, directory.position - directory.start) else { return Ok(None) };
        entries.push(e);
        records = rest;
    }
    Ok(records.is_empty().then_some((directory, entries)))
}

fn zip_name(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| ["zip", "zipx", "apk", "jar", "cbz", "epub"].iter().any(|suffix| ext.eq_ignore_ascii_case(suffix)))
}

/// Directory-only inspection; never restore a carrier's payload or read its member data.
fn range_zip_index(file: &mut File, payload: &LocatedPayload, task: &Task) -> Result<Option<Vec<crate::archives::Entry>>> {
    let Source::Range(start) = payload.source else { return Ok(None) };
    if !zip_name(&payload.name) {
        return Ok(None);
    }
    let end = start.checked_add(payload.size).context("ZIP range overflow")?;
    Ok(zip_records(file, start, end, task)?.map(|(_, records)| records.into_iter().map(|r| r.entry).collect()))
}

/// Locate only plain, single-stream ZIP members. Encrypted or unsupported entries are
/// handled by the same authorized archive backend as before.
fn member_data(file: &mut File, directory: ZipDirectory, r: &ZipRecord) -> Result<Option<u64>> {
    // Only the UTF-8, data-descriptor and deflate-level bits are understood here.
    if !r.entry.can_open_archive() || !matches!(r.method, 0 | 8) || r.flags & !0x080e != 0 || (r.method == 0 && r.packed != r.entry.size) {
        return Ok(None);
    }
    let Some(local) = directory.start.checked_add(r.local) else { return Ok(None) };
    let header = read_at::<30>(file, local)?;
    if &header[..4] != ZIP_LOCAL || u16le(&header, 6) != r.flags || u16le(&header, 8) != r.method {
        return Ok(None);
    }
    let name_len = usize::from(u16le(&header, 26));
    let Some(start) = local.checked_add(30 + name_len as u64 + u64::from(u16le(&header, 28))) else { return Ok(None) };
    if name_len != r.raw_name.len() || start.checked_add(r.packed).is_none_or(|end| end > directory.position) {
        return Ok(None);
    }
    let mut name = vec![0; name_len];
    file.read_exact(&mut name)?;
    Ok((name == r.raw_name).then_some(start))
}

/// Sparse read-only view of an inflated ZIP. The leading signature and bounded
/// tail suffice for a central-directory read without writing the inner archive.
struct InflatedIndex {
    head: [u8; 4],
    tail: Vec<u8>,
    size: u64,
    pos: u64,
}

impl Read for InflatedIndex {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let base = self.size - self.tail.len() as u64;
        let view = if self.pos >= base {
            self.tail.get(usize::try_from(self.pos - base).unwrap_or(usize::MAX)..).unwrap_or_default()
        } else {
            self.head.get(usize::try_from(self.pos).unwrap_or(usize::MAX)..).unwrap_or_default()
        };
        let count = buf.len().min(view.len());
        buf[..count].copy_from_slice(&view[..count]);
        self.pos += count as u64;
        Ok(count)
    }
}

impl Seek for InflatedIndex {
    fn seek(&mut self, at: SeekFrom) -> io::Result<u64> {
        self.pos = match at {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.size.checked_add_signed(delta),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

fn inflated_zip_index(file: &mut File, from: u64, r: &ZipRecord, task: &Task) -> Result<Option<Vec<crate::archives::Entry>>> {
    file.seek(SeekFrom::Start(from))?;
    let input = BufReader::with_capacity(1 << 20, file.take(r.packed));
    let mut reader = flate2::bufread::DeflateDecoder::new(input);
    let mut head = [0; 4];
    let mut buf = vec![0; 1 << 20];
    let mut done = 0;
    let mut crc = crc32fast::Hasher::new();
    let capacity = r.entry.size.min(MAX_ZIP_INDEX + (256 << 10)) as usize;
    let mut tail = VecDeque::with_capacity(capacity);
    task.stage("Read embedded ZIP", r.entry.size);
    loop {
        task.check()?;
        let n = reader.read(&mut buf).context("invalid compressed ZIP member")?;
        if n == 0 {
            break;
        }
        let next = done + n as u64;
        ensure!(next <= r.entry.size, "ZIP member exceeds stated length");
        if done < 4 {
            let i = done as usize;
            let count = (4 - i).min(n);
            head[i..i + count].copy_from_slice(&buf[..count]);
            if next >= 4 && head != ZIP_LOCAL && head != ZIP_END && head != ZIP64_END {
                return Ok(None);
            }
        }
        crc.update(&buf[..n]);
        tail.drain(..(tail.len() + n).saturating_sub(capacity));
        tail.extend(buf[..n].iter().copied());
        done = next;
        task.advance(n as u64);
    }
    ensure!(done == r.entry.size && reader.total_in() == r.packed && crc.finalize() == r.crc, "ZIP member length or CRC mismatch");
    let mut index = InflatedIndex { head, tail: tail.into(), size: done, pos: 0 };
    match zip_records(&mut index, 0, done, task) {
        Ok(records) => Ok(records.map(|(_, records)| records.into_iter().map(|r| r.entry).collect())),
        Err(e) if e.downcast_ref::<io::Error>().is_some_and(|e| e.kind() == io::ErrorKind::UnexpectedEof) => Ok(None),
        Err(e) => Err(e),
    }
}

fn range_zip_branch(file: &mut File, payload: &LocatedPayload, members: &[String], task: &Task) -> Result<Option<Vec<crate::archives::Entry>>> {
    if members.is_empty() {
        return range_zip_index(file, payload, task);
    }
    let Source::Range(mut start) = payload.source else { return Ok(None) };
    if !zip_name(&payload.name) || !members.iter().all(|name| zip_name(name)) {
        return Ok(None);
    }
    let mut end = start.checked_add(payload.size).context("ZIP range overflow")?;
    let mut remaining = LIMIT.checked_sub(payload.size).context("attachment output exceeds 64 GiB")?;
    for (i, name) in members.iter().enumerate() {
        let Some((directory, records)) = zip_records(file, start, end, task)? else { return Ok(None) };
        let folded = name.to_lowercase();
        let mut matching = records.iter().filter(|r| r.entry.path.to_lowercase() == folded);
        let Some(record) = matching.next().filter(|r| r.entry.path == *name) else { return Ok(None) };
        ensure!(matching.next().is_none(), "ambiguous archive member: {name}");
        let Some(data) = member_data(file, directory, record)? else { return Ok(None) };
        remaining = remaining.checked_sub(record.entry.size).context("nested archive data exceeds the output size limit")?;
        if record.method == 8 {
            return if i + 1 == members.len() { inflated_zip_index(file, data, record, task) } else { Ok(None) };
        }
        start = data;
        end = data + record.packed; // Already checked by member_data.
    }
    Ok(zip_records(file, start, end, task)?.map(|(_, records)| records.into_iter().map(|r| r.entry).collect()))
}

fn payload_name(name: &str) -> Result<String> {
    crate::publish::safe_name(name)?;
    Ok(name.to_owned())
}

fn numbered_payload(payloads: &mut Vec<LocatedPayload>, start: u64, end: u64, ext: &str) {
    let name = if payloads.is_empty() { format!("payload.{ext}") } else { format!("payload-{}.{ext}", payloads.len() + 1) };
    payloads.push(LocatedPayload { name, named: false, size: end - start, source: Source::Range(start) });
}

fn free_archive(file: &mut File, data: u64, end: u64) -> Result<Option<(u64, &'static str)>> {
    if let Some((directory, _)) = zip_range(file, data, end, 0, |n| matches!(n - data, 0 | 128))? {
        return Ok(Some((directory.start, "zip")));
    }
    for prefix in [0, 128] {
        let start = data + prefix;
        if end.saturating_sub(start) < 13 {
            continue;
        }
        let head = read_at::<8>(file, start)?;
        if head.starts_with(b"7z\xbc\xaf'\x1c") && end - start >= 32 {
            let header = read_at::<32>(file, start)?;
            if crc32fast::hash(&header[12..]) == u32le(&header, 8)
                && u64le(&header, 12)?.checked_add(u64le(&header, 20)?).is_some_and(|n| n <= end - start - 32)
            {
                return Ok(Some((start, "7z")));
            }
        } else if head.starts_with(b"Rar!\x1a\x07\0") && end - start >= 14 {
            let rar = read_at::<7>(file, start + 7)?;
            let size = u64::from(u16le(&rar, 5));
            if rar[2] == 0x73 && (7..=end - start - 7).contains(&size) {
                return Ok(Some((start, "rar")));
            }
        } else if head.starts_with(b"Rar!\x1a\x07\x01\0") {
            return Ok(Some((start, "rar")));
        }
    }
    Ok(None)
}

fn mp4(file: &mut File, len: u64, task: &Task) -> Result<Vec<LocatedPayload>> {
    let mut pos = 0;
    let mut payloads = Vec::new();
    let mut last_movie_atom = 0;
    let mut first_atom_end = 0;
    for _ in 0..100_000 {
        task.check()?;
        if len.saturating_sub(pos) < 8 {
            break;
        }
        let h = read_at::<8>(file, pos)?;
        if &h[..4] == ZIP_LOCAL || &h[..4] == ZIP_END || &h[..4] == ZIP64_END {
            break;
        }
        let kind = &h[4..];
        let (header, size) = match u32::from_be_bytes(h[..4].try_into()?) {
            0 => (8, len - pos),
            1 if len - pos >= 16 => (16, u64::from_be_bytes(read_at::<8>(file, pos + 8)?)),
            1 => break,
            n => (8, u64::from(n)),
        };
        if size < header || size > len - pos {
            break;
        }
        let end = pos + size;
        if pos == 0 {
            first_atom_end = end;
        }
        if kind == b"free"
            && let Some((start, ext)) = free_archive(file, pos + header, end)?
        {
            numbered_payload(&mut payloads, start, end, ext);
        }
        last_movie_atom = end;
        pos = end;
    }
    // Allow a bounded trailer only when the ZIP starts at a verified atom boundary.
    if last_movie_atom != 0
        && last_movie_atom < len
        && let Some((directory, end)) = zip_range(file, last_movie_atom, len, MAX_APPENDED_ZIP_TRAILER, |n| n == last_movie_atom)?
    {
        numbered_payload(&mut payloads, directory.start, end, "zip");
    }
    // Some legacy covers use a final size-zero mdat. The validated end record
    // and its ZIP-relative offsets can still identify a ZIP ending at EOF.
    if payloads.is_empty()
        && first_atom_end != 0
        && let Some((directory, end)) = zip_range(file, first_atom_end, len, 0, |_| true)?
    {
        numbered_payload(&mut payloads, directory.start, end, "zip");
    }
    if payloads.is_empty()
        && let Some(p) = apate(file, len)?
    {
        payloads.push(p);
    }
    Ok(payloads)
}

fn extension(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(ZIP_LOCAL) || b.starts_with(ZIP_END) || b.starts_with(ZIP64_END) {
        Some("zip")
    } else if b.starts_with(b"7z\xbc\xaf'\x1c") {
        Some("7z")
    } else if b.starts_with(b"Rar!\x1a\x07") {
        Some("rar")
    } else if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if b.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if b.starts_with(b"%PDF-") {
        Some("pdf")
    } else if b.get(257..262) == Some(b"ustar") {
        Some("tar")
    } else if b.starts_with(b"\x1f\x8b\x08") {
        Some("gz")
    } else if b.starts_with(b"BZh") {
        Some("bz2")
    } else if b.starts_with(b"\xfd7zXZ\0") {
        Some("xz")
    } else if b.starts_with(EBML) {
        Some("mkv")
    } else if b.get(4..8) == Some(b"ftyp") {
        Some("mp4")
    } else {
        None
    }
}

fn known_mask(file: &mut File, mask: u64, size: u64) -> Result<bool> {
    const SIMPLE: &[u8; 32] = b"\0\0\0\x20ftypisom\0\0\x02\0isomiso2avc1mp41";
    const KNOWN: &str = "2a21ca2dab1caaa34238accc403774224feec4e0b688b35db797e382c591f6d3";
    if mask == 32 && size < mask {
        return Ok(&read_at::<32>(file, 0)? == SIMPLE);
    }
    if mask != 1_175_741 {
        return Ok(false);
    }
    let mut digest = Sha256::new();
    file.seek(SeekFrom::Start(0))?;
    std::io::copy(&mut file.take(mask), &mut digest)?;
    Ok(format!("{:x}", digest.finalize()) == KNOWN)
}

fn apate(file: &mut File, len: u64) -> Result<Option<LocatedPayload>> {
    if len < 37 {
        return Ok(None);
    }
    let end = len - 4;
    let mask = u64::from(u32::from_le_bytes(read_at::<4>(file, end)?));
    if !(8..=306_783_378).contains(&mask) || mask >= end {
        return Ok(None);
    }
    let ftyp_len = u64::from(u32::from_be_bytes(read_at::<4>(file, 0)?));
    if ftyp_len < 8 || ftyp_len > mask {
        return Ok(None);
    }
    let size = end - mask;
    let saved = mask.min(size);
    let n = saved.min(512) as usize;
    let mut prefix = vec![0; n];
    file.seek(SeekFrom::Start(end - n as u64))?;
    file.read_exact(&mut prefix)?;
    prefix.reverse();
    let remaining = size.min(512) as usize - n;
    if remaining > 0 {
        file.seek(SeekFrom::Start(mask))?;
        file.take(remaining as u64).read_to_end(&mut prefix)?;
    }
    let ext = match extension(&prefix) {
        Some(ext) => ext,
        None if known_mask(file, mask, size)? => "bin",
        None => return Ok(None),
    };
    Ok(Some(LocatedPayload { name: format!("payload.{ext}"), named: false, size, source: Source::Apate { mask, saved, end } }))
}

#[derive(Clone, Copy)]
struct Element {
    id: u64,
    start: u64,
    end: u64,
    unknown: bool,
}

fn vint(file: &mut File, at: u64, end: u64, id: bool) -> Result<(u64, u64, bool)> {
    ensure!(at < end, "truncated EBML element");
    let first = read_at::<1>(file, at)?[0];
    ensure!(first != 0, "invalid EBML integer");
    let width = u64::from(first.leading_zeros()) + 1;
    ensure!(width <= if id { 4 } else { 8 } && width <= end - at, "invalid EBML width");
    let mut value = if id { u64::from(first) } else { u64::from(first) & (0xffu64 >> width) };
    for i in 1..width {
        value = (value << 8) | u64::from(read_at::<1>(file, at + i)?[0]);
    }
    Ok((value, width, !id && value == (1u64 << (7 * width)) - 1))
}

fn element(file: &mut File, pos: u64, bound: u64) -> Result<Element> {
    let (id, ni, _) = vint(file, pos, bound, true)?;
    let (size, ns, unknown) = vint(file, pos + ni, bound, false)?;
    let start = pos + ni + ns;
    let end = if unknown { bound } else { start.checked_add(size).filter(|&n| n <= bound).context("EBML element exceeds container")? };
    Ok(Element { id, start, end, unknown })
}

fn attachments(file: &mut File, container: Element, out: &mut Vec<LocatedPayload>, task: &Task) -> Result<()> {
    let mut pos = container.start;
    while pos < container.end {
        task.check()?;
        let e = element(file, pos, container.end)?;
        ensure!(!e.unknown, "unknown-size attachment element");
        if e.id == 0x61a7 {
            let (mut pos, mut name, mut data) = (e.start, None, None);
            while pos < e.end {
                task.check()?;
                let field = element(file, pos, e.end)?;
                ensure!(!field.unknown, "unknown-size attachment field");
                match field.id {
                    0x466e => {
                        ensure!(name.is_none() && field.end - field.start <= 4096, "invalid attachment name length or duplicate name");
                        let mut bytes = Vec::new();
                        file.seek(SeekFrom::Start(field.start))?;
                        file.take(field.end - field.start).read_to_end(&mut bytes)?;
                        name = Some(payload_name(std::str::from_utf8(&bytes)?)?);
                    }
                    0x465c => {
                        ensure!(data.replace(field).is_none(), "duplicate Matroska attachment data");
                    }
                    _ => {}
                }
                pos = field.end;
            }
            if let (Some(name), Some(data)) = (name, data) {
                ensure!(out.len() < 4096, "too many Matroska attachments");
                out.push(LocatedPayload { name, named: true, size: data.end - data.start, source: Source::Range(data.start) });
            }
        }
        pos = e.end;
    }
    Ok(())
}

fn mkv(file: &mut File, len: u64, task: &Task) -> Result<Vec<LocatedPayload>> {
    const SEGMENT: u64 = 0x18538067;
    const ATTACHMENTS: u64 = 0x1941a469;
    const CLUSTER: u64 = 0x1f43b675;
    let mut out = Vec::new();
    let mut pos = 0;
    for _ in 0..16 {
        if pos >= len {
            break;
        }
        let e = element(file, pos, len)?;
        if e.id == SEGMENT {
            let mut at = e.start;
            while at < e.end {
                task.check()?;
                let child = element(file, at, e.end)?;
                if child.id == ATTACHMENTS {
                    attachments(file, child, &mut out, task)?;
                }
                if child.unknown && child.id == CLUSTER {
                    let mut next = child.start;
                    while next < e.end {
                        task.check()?;
                        let c = element(file, next, e.end)?;
                        if matches!(c.id, ATTACHMENTS | CLUSTER | 0x1c53bb6b | 0x1549a966 | 0x1654ae6b | 0x1043a770 | 0x1254c367 | 0x114d9b74) {
                            break;
                        }
                        ensure!(!c.unknown, "invalid unknown-sized Cluster child");
                        next = c.end;
                    }
                    at = next;
                } else {
                    at = child.end;
                }
            }
            break;
        }
        pos = e.end;
    }
    Ok(out)
}

fn scan(file: &mut File, task: &Task) -> Result<Vec<LocatedPayload>> {
    task.check()?;
    let len = file.metadata()?.len();
    if len < 8 {
        return Ok(Vec::new());
    }
    let head = read_at::<8>(file, 0)?;
    if &head[4..] == b"ftyp" {
        mp4(file, len, task)
    } else if head.starts_with(EBML) {
        mkv(file, len, task)
    } else {
        Ok(Vec::new())
    }
}

pub fn list(path: &Path) -> Result<Vec<Payload>> {
    list_task(path, &Task::silent())
}

pub fn list_task(path: &Path, task: &Task) -> Result<Vec<Payload>> {
    crate::cache::listing("stego-index", LIST_VERSION, path, None, task, || {
        let list = restore_index(path, &mut File::open(path)?, task)?;
        Ok(list.into_iter().map(|p| Payload { name: p.name, size: p.size }).collect())
    })
}

pub fn browser_index(path: &Path, task: &Task) -> Result<BrowserIndex> {
    crate::cache::listing("stego-browser-index", INDEX_VERSION, path, None, task, || {
        let mut file = File::open(path)?;
        let list = restore_index(path, &mut file, task)?;
        let inner = if let [wrapper] = list.as_slice()
            && !wrapper.named
            && let Some(entries) = range_zip_index(&mut file, wrapper, task)?
            && let Ok([member]) = <Vec<_> as TryInto<[_; 1]>>::try_into(entries)
            && member.is_archive_member()
        {
            Some((wrapper.name.clone(), member))
        } else {
            None
        };
        let payloads = list.into_iter().map(|p| BrowserPayload { selector: p.name, named: p.named, size: p.size }).collect();
        Ok(BrowserIndex { payloads, inner })
    })
}

/// Plan a single unambiguous extraction. Never silently discard siblings or
/// trust a previously cached browse result for a write operation.
pub struct SingleArchive {
    pub chain: Vec<String>,
    pub name: String,
    pub locked_member: bool,
    pub locked_contents: bool,
}

pub fn single_archive(path: &Path, task: &Task) -> Result<Option<SingleArchive>> {
    let mut file = File::open(path)?;
    let payloads = restore_index(path, &mut file, task)?;
    let [payload] = payloads.as_slice() else { return Ok(None) };
    if !crate::archives::has_archive_suffix(&payload.name) {
        return Ok(None);
    }
    let entries = range_zip_index(&mut file, payload, task)?;
    if !payload.named
        && let Some([member]) = entries.as_deref()
        && member.is_archive_member()
    {
        return Ok(Some(SingleArchive {
            chain: vec![payload.name.clone(), member.path.clone()],
            name: member.path.clone(),
            locked_member: member.is_password_protected(),
            locked_contents: false,
        }));
    }
    let name = if payload.named { payload.name.clone() } else { path.file_stem().and_then(|n| n.to_str()).unwrap_or("archive").to_owned() };
    Ok(Some(SingleArchive {
        chain: vec![payload.name.clone()],
        name,
        locked_member: false,
        locked_contents: entries.as_ref().is_some_and(|rows| rows.iter().any(crate::archives::Entry::is_password_protected)),
    }))
}

/// Preflight bulk unpacking without restoring the payload or reading encrypted data.
pub fn locked_zip_member(path: &Path, task: &Task) -> Result<Option<LockedZipMember>> {
    let mut file = File::open(path)?;
    let payloads = restore_index(path, &mut file, task)?;
    Ok(bulk_zip_estimate(&mut file, &payloads, task)?.0)
}

/// Estimate peak known writes (raw staging plus decoded ZIPs). Other archive
/// formats are checked after their own metadata is read, before expanding them.
fn bulk_zip_estimate(file: &mut File, payloads: &[LocatedPayload], task: &Task) -> Result<(Option<LockedZipMember>, (u64, usize))> {
    let mut bytes = payload_size(payloads)?;
    let mut count = payloads.len();
    for payload in payloads {
        task.check()?;
        if let Some(entries) = range_zip_index(file, payload, task)? {
            for entry in entries {
                if entry.is_password_protected() {
                    let locked = LockedZipMember { payload: payload.name.clone(), is_archive: entry.is_archive_member(), name: entry.path };
                    return Ok((Some(locked), (bytes, count)));
                }
                bytes = bytes.checked_add(if entry.is_dir { 0 } else { entry.size }).context("expanded archive size overflow")?;
                count = count.saturating_add(1);
            }
        }
    }
    Ok((None, (bytes, count)))
}

fn select_payload(found: Vec<LocatedPayload>, name: &str) -> Result<LocatedPayload> {
    let folded = name.to_lowercase();
    let mut matches = found.into_iter().filter(|p| p.name.to_lowercase() == folded);
    let chosen = matches.next().filter(|p| p.name == name).context("archive attachment no longer exists")?;
    ensure!(matches.next().is_none(), "ambiguous archive attachment: {name}");
    Ok(chosen)
}

/// Read the listing of a single payload, or of a chain of nested archive members.
/// Does not publish extracted files; only the selected archives are restored in private scratch space on a cache miss.
pub fn list_archive(path: &Path, payload: &str, members: &[String], task: &Task) -> Result<Vec<crate::archives::Entry>> {
    task.check()?;
    ensure!(members.len() <= MAX_NESTED_MEMBERS, "nested archive depth limit reached");
    ensure!(crate::archives::has_archive_suffix(payload), "not a supported archive attachment: {payload}");
    let selector = rmp_serde::to_vec(&(payload, members))?;
    if let Some(entries) = crate::cache::listing_variant("stego-zip-index", RANGE_LIST_VERSION, path, None, &selector, task, || {
        let mut file = File::open(path)?;
        let payload = select_payload(restore_index(path, &mut file, task)?, payload)?;
        range_zip_branch(&mut file, &payload, members, task)
    })? {
        return Ok(entries);
    }
    let backend = crate::archives::backend()?;
    crate::cache::listing_variant("stego-archive-index", LIST_VERSION, path, Some(&backend), &selector, task, || {
        let mut file = File::open(path)?;
        let chosen = select_payload(restore_index(path, &mut file, task)?, payload)?;
        let remaining = LIMIT.checked_sub(chosen.size).context("attachment output exceeds 64 GiB")?;
        let scratch = tempfile::Builder::new().prefix("vnab-stego-preview-").tempdir()?;
        check_first_member_space(&mut file, &chosen, members.first(), scratch.path(), task)?;
        let input = scratch.path().join(&chosen.name);
        recover(&mut file, &[chosen], scratch.path(), task)?;
        crate::archives::list_nested(&backend, input, scratch.path(), members, task, remaining)
    })
}

/// Restore one chosen archive branch to session-owned scratch storage. If supplied, the
/// password is passed only to the parent archive of the last selected member.
pub fn open_archive_session(
    path: &Path, payload: &str, members: &[String], password: Option<&crate::archives::KnownPassword>, task: &Task,
) -> Result<crate::archives::ArchiveSession> {
    ensure!(members.len() <= MAX_NESTED_MEMBERS, "nested archive depth limit reached");
    ensure!(password.is_none() || !members.is_empty(), "a password for a selected member requires a member path");
    let backend = crate::archives::backend()?;
    let mut file = File::open(path)?;
    let chosen = select_payload(restore_index(path, &mut file, task)?, payload)?;
    let mut remaining = LIMIT.checked_sub(chosen.size).context("attachment output exceeds 64 GiB")?;
    let scratch = tempfile::Builder::new().prefix("vnab-stego-private-").tempdir()?;
    check_first_member_space(&mut file, &chosen, members.first(), scratch.path(), task)?;
    let mut input = scratch.path().join(&chosen.name);
    recover(&mut file, &[chosen], scratch.path(), task)?;
    for (depth, name) in members.iter().enumerate() {
        let folder = scratch.path().join(format!("level-{depth}"));
        std::fs::create_dir(&folder)?;
        let credential = (depth + 1 == members.len()).then_some(password).flatten();
        let (next, available) = crate::archives::stage_member(&backend, &input, &folder, name, remaining, credential, task)?;
        std::fs::remove_file(input)?;
        input = next;
        remaining = available;
    }
    Ok(crate::archives::ArchiveSession::new(scratch, input, backend, remaining, members.len()))
}

/// Recover only the selected non-archive attachment into a private directory.
pub fn read_payload(path: &Path, name: &str, limit: u64, task: &Task) -> Result<Vec<u8>> {
    task.check()?;
    let mut file = File::open(path)?;
    let chosen = select_payload(restore_index(path, &mut file, task)?, name)?;
    crate::publish::safe_name(&chosen.name)?;
    ensure!(chosen.size <= limit, "attachment exceeds preview limit");
    let scratch = tempfile::tempdir()?;
    let output = scratch.path().join(&chosen.name);
    recover(&mut file, &[chosen], scratch.path(), task)?;
    task.check()?;
    Ok(std::fs::read(output)?)
}

fn restore_index(path: &Path, file: &mut File, task: &Task) -> Result<Vec<LocatedPayload>> {
    let mut payloads = scan(file, task)?;
    if let [p] = payloads.as_mut_slice()
        && matches!(p.source, Source::Apate { .. })
        && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        && let Some(ext) = Path::new(stem).extension().and_then(|s| s.to_str())
    {
        let suffix = p.name.rsplit_once('.').map(|(_, ext)| ext);
        if suffix.is_some_and(|s| s.eq_ignore_ascii_case(ext)) || suffix == Some("bin") {
            p.name = payload_name(stem)?;
            p.named = true;
        }
    }
    Ok(payloads)
}

fn check_first_member_space(file: &mut File, payload: &LocatedPayload, name: Option<&String>, folder: &Path, task: &Task) -> Result<()> {
    if let Some(name) = name
        && let Some(entries) = range_zip_index(file, payload, task)?
        && let Some(entry) = entries.iter().find(|e| e.path == *name && e.is_archive_member())
    {
        let bytes = payload.size.checked_add(entry.size).context("nested archive size overflow")?;
        crate::space::check(folder, bytes, 2)?;
    }
    Ok(())
}

fn copy(file: &mut File, out: &mut File, start: u64, length: u64, task: &Task, space: &mut crate::space::WriteGuard<'_>) -> Result<()> {
    file.seek(SeekFrom::Start(start))?;
    let mut buffer = vec![0; 1 << 20];
    let mut remaining = length;
    while remaining != 0 {
        task.check()?;
        let n = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..n])?;
        space.before_write(n)?;
        out.write_all(&buffer[..n])?;
        remaining -= n as u64;
        task.advance(n as u64);
    }
    Ok(())
}

fn payload_size(payloads: &[LocatedPayload]) -> Result<u64> {
    payloads.iter().try_fold(0u64, |total, p| total.checked_add(p.size).context("attachment size overflow"))
}

fn recover(file: &mut File, payloads: &[LocatedPayload], folder: &Path, task: &Task) -> Result<()> {
    ensure!(!payloads.is_empty(), "no supported embedded files in this media");
    let mut names = BTreeSet::new();
    for p in payloads {
        ensure!(names.insert(p.name.to_lowercase()), "duplicate attachment filename: {}", p.name);
    }
    let total = payload_size(payloads)?;
    ensure!(total <= LIMIT, "attachment output exceeds 64 GiB");
    crate::space::check(folder, total, payloads.len())?;
    let mut space = crate::space::WriteGuard::new(folder);
    task.stage("Extract embedded files", total);
    for p in payloads {
        task.check()?;
        task.detail(p.name.clone());
        let mut out = File::create_new(folder.join(&p.name))?;
        match p.source {
            Source::Range(start) => copy(file, &mut out, start, p.size, task, &mut space)?,
            Source::Apate { mask, saved, end } => {
                let mut buffer = vec![0; 128 << 10];
                let mut done = 0;
                while done < saved {
                    task.check()?;
                    let count = (saved - done).min(buffer.len() as u64) as usize;
                    file.seek(SeekFrom::Start(end - done - count as u64))?;
                    file.read_exact(&mut buffer[..count])?;
                    buffer[..count].reverse();
                    space.before_write(count)?;
                    out.write_all(&buffer[..count])?;
                    done += count as u64;
                    task.advance(count as u64);
                }
                copy(file, &mut out, mask, p.size - saved, task, &mut space)?;
            }
        }
    }
    task.check()?;
    task.end_quiet();
    Ok(())
}

pub fn extract(path: &Path, destination: &Path, task: &Task) -> Result<usize> {
    let mut file = File::open(path)?;
    let payloads = restore_index(path, &mut file, task)?;
    crate::publish::new_directory(destination, (payload_size(&payloads)?, payloads.len()), |stage| {
        recover(&mut file, &payloads, stage, task)?;
        Ok(payloads.len())
    })
}

/// Restore the cover's attachments, then expand recognized archives.
/// Each archive has its own output directory; plain attachments keep their name.
pub fn extract_contents(path: &Path, destination: &Path, task: &Task) -> Result<usize> {
    let mut file = File::open(path)?;
    let payloads = restore_index(path, &mut file, task)?;
    let (locked, estimate) = bulk_zip_estimate(&mut file, &payloads, task)?;
    if let Some(entry) = locked {
        anyhow::bail!("embedded archive member requires its known password: {}; extract the raw attachment to keep it encrypted", entry.name);
    }
    crate::publish::new_directory(destination, estimate, |out| {
        let raw = tempfile::Builder::new().prefix(".vnab-payloads-").tempdir_in(out)?;
        recover(&mut file, &payloads, raw.path(), task)?;
        let mut outputs = BTreeSet::new();
        let mut count = 0usize;
        let mut remaining = LIMIT;
        for p in &payloads {
            task.check()?;
            let src = raw.path().join(&p.name);
            let archive = crate::archives::is_candidate(&src);
            let name = if archive { crate::archives::extraction_folder_name(&p.name) } else { &p.name };
            ensure!(outputs.insert(name.to_lowercase()), "duplicate extracted output: {name}");
            let dst = out.join(name);
            if archive {
                let (written, bytes) = crate::archives::extract_budget(&src, &dst, task, remaining)
                    .with_context(|| format!("cannot expand {}; use raw extraction to keep the archive", p.name))?;
                remaining -= bytes;
                count += written;
            } else {
                remaining = remaining.checked_sub(p.size).context("attachment output exceeds 64 GiB")?;
                std::fs::rename(src, dst)?;
                count += 1;
            }
        }
        raw.close()?;
        task.check()?;
        Ok(count)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_zip(name: &str, data: &[u8], method: u16, flags: u16) -> Result<Vec<u8>> {
        let packed = if method == 8 {
            let mut stream = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
            stream.write_all(data)?;
            stream.finish()?
        } else {
            data.to_vec()
        };
        let crc = crc32fast::hash(data).to_le_bytes();
        let packed_len = (packed.len() as u32).to_le_bytes();
        let data_len = (data.len() as u32).to_le_bytes();
        let name_len = (name.len() as u16).to_le_bytes();
        let mut local = [0; 30];
        local[..4].copy_from_slice(ZIP_LOCAL);
        local[4] = 20;
        local[6..8].copy_from_slice(&flags.to_le_bytes());
        local[8..10].copy_from_slice(&method.to_le_bytes());
        local[14..18].copy_from_slice(&crc);
        local[18..22].copy_from_slice(&packed_len);
        local[22..26].copy_from_slice(&data_len);
        local[26..28].copy_from_slice(&name_len);
        let mut central = [0; 46];
        central[..4].copy_from_slice(ZIP_CENTRAL);
        central[4..6].copy_from_slice(&20u16.to_le_bytes());
        central[6..30].copy_from_slice(&local[4..28]);
        let mut end = [0; 22];
        end[..4].copy_from_slice(ZIP_END);
        end[8..10].copy_from_slice(&1u16.to_le_bytes());
        end[10..12].copy_from_slice(&1u16.to_le_bytes());
        end[12..16].copy_from_slice(&(46 + name.len() as u32).to_le_bytes());
        end[16..20].copy_from_slice(&(30 + name.len() as u32 + packed.len() as u32).to_le_bytes());
        Ok([&local[..], name.as_bytes(), &packed, &central, name.as_bytes(), &end].concat())
    }

    #[test]
    fn stored_nested_zip_uses_the_original_byte_range() -> Result<()> {
        let root = tempfile::tempdir()?;
        let proof = test_zip("proof.txt", b"contents", 0, 0)?;
        let middle = test_zip("inner.apk", &proof, 0, 0)?;
        let outer = test_zip("middle.zip", &middle, 0, 0)?;
        let file = root.path().join("media.mp4");
        let offset = b"unrelated".len() as u64;
        std::fs::write(&file, [b"unrelated".as_slice(), &outer, b"not part of the attachment"].concat())?;
        let payload = LocatedPayload { name: "payload.zip".into(), named: false, size: outer.len() as u64, source: Source::Range(offset) };
        let members = ["middle.zip".into(), "inner.apk".into()];
        let task = Task::silent();
        let result = range_zip_branch(&mut File::open(&file)?, &payload, &members, &task)?.context("expected stored ZIP fast path")?;
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].path, "proof.txt");
        assert_eq!(result[0].size, 8);
        assert!(task.progress().0.is_empty(), "stored member body should not be inflated");
        Ok(())
    }

    #[test]
    fn inflater_retains_only_zip_tail_and_checks_crc() -> Result<()> {
        let root = tempfile::tempdir()?;
        let plain_len = MAX_ZIP_INDEX as usize + (2 << 20);
        let inner = test_zip("proof.txt", &vec![42; plain_len], 0, 0)?;
        let mut outer = test_zip("inner.zip", &inner, 8, 0)?;
        let file = root.path().join("media.mp4");
        std::fs::write(&file, &outer)?;
        let payload = LocatedPayload { name: "payload.zip".into(), named: false, size: outer.len() as u64, source: Source::Range(0) };
        let members = ["inner.zip".into()];
        let task = Task::silent();
        let result = range_zip_branch(&mut File::open(&file)?, &payload, &members, &task)?.context("expected deflate fast path")?;
        assert_eq!(result[0].path, "proof.txt");
        assert_eq!(result[0].size, plain_len as u64);
        assert_eq!(task.progress().1, inner.len() as u64);
        let central = outer.len() - 22 - 46 - "inner.zip".len();
        outer[central + 16] ^= 1; // Damaged member CRC must not return a listing.
        std::fs::write(&file, &outer)?;
        assert!(range_zip_branch(&mut File::open(&file)?, &payload, &members, &Task::silent()).is_err());
        // Even apparently valid ZIP bytes cannot use the plaintext path when the member is marked locked.
        outer[6] |= 1;
        outer[central + 8] |= 1;
        std::fs::write(&file, &outer)?;
        assert!(range_zip_branch(&mut File::open(&file)?, &payload, &members, &Task::silent())?.is_none());
        Ok(())
    }

    fn atom(kind: &[u8; 4], b: &[u8]) -> Vec<u8> {
        [(b.len() as u32 + 8).to_be_bytes().as_slice(), kind, b].concat()
    }

    #[test]
    fn mp4_free_appended_and_apate() -> Result<()> {
        let root = tempfile::tempdir()?;
        let cover = atom(b"ftyp", &[0; 24]);
        let zip = [ZIP_END, &[0; 18]].concat();
        for (i, tail) in [
            atom(b"free", &zip),
            atom(b"free", &[&[0u8; 128][..], &zip].concat()),
            zip.clone(),
            [zip.iter().rev().copied().collect::<Vec<_>>(), 32u32.to_le_bytes().to_vec()].concat(),
        ]
        .into_iter()
        .enumerate()
        {
            let path = root.path().join(format!("{i}.mp4"));
            let out = root.path().join(format!("{i}.out"));
            std::fs::write(&path, [&cover[..], &tail].concat())?;
            assert_eq!(extract(&path, &out, &Task::silent())?, 1);
            assert_eq!(std::fs::read(out.join("payload.zip"))?, zip);
        }
        Ok(())
    }

    #[test]
    fn matroska_attachment() -> Result<()> {
        fn e(id: &[u8], data: &[u8]) -> Vec<u8> {
            [id, &[0x80 | data.len() as u8], data].concat()
        }
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("cover.mkv");
        let out = tmp.path().join("out");
        let attached = [e(&[0x46, 0x6e], b"proof.txt"), e(&[0x46, 0x5c], b"proof")].concat();
        let element = e(&[0x19, 0x41, 0xa4, 0x69], &e(&[0x61, 0xa7], &attached));
        std::fs::write(&path, [e(EBML, &[]), e(&[0x18, 0x53, 0x80, 0x67], &element)].concat())?;
        assert_eq!(extract(&path, &out, &Task::silent())?, 1);
        assert_eq!(std::fs::read(out.join("proof.txt"))?, b"proof");
        Ok(())
    }

    fn empty_zip64(comment: &[u8]) -> Vec<u8> {
        let mut zip = vec![0; 56];
        zip[..4].copy_from_slice(ZIP64_END);
        zip[4..12].copy_from_slice(&44u64.to_le_bytes());
        let mut locator = [0; 20];
        locator[..4].copy_from_slice(b"PK\x06\x07");
        locator[16..].copy_from_slice(&1u32.to_le_bytes());
        zip.extend(locator);
        zip.extend(ZIP_END);
        zip.extend([0; 16]);
        zip.extend((comment.len() as u16).to_le_bytes());
        zip.extend(comment);
        zip
    }

    #[test]
    fn extended_free_box_with_zip64_directory() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("cover.mp4");
        let out = tmp.path().join("out");
        let zip = empty_zip64(b"");
        let mut cover = atom(b"ftyp", &[0; 24]);
        cover.extend([1u32.to_be_bytes().as_slice(), b"free", &(16u64 + zip.len() as u64).to_be_bytes(), &zip].concat());
        std::fs::write(&path, cover)?;
        assert_eq!(extract(&path, &out, &Task::silent())?, 1);
        assert_eq!(std::fs::read(out.join("payload.zip"))?, zip);
        Ok(())
    }

    #[test]
    fn appended_zip64_excludes_trailer_but_keeps_comment() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("cover.mp4");
        let out = tmp.path().join("out");
        let zip = empty_zip64(&[0xab; 286]);
        let mut cover = [atom(b"ftyp", b"isom"), atom(b"moov", b"mock metadata")].concat();
        cover.extend(&zip);
        // A second, later EOCD does not match the MP4 boundary.
        cover.extend(empty_zip64(b"decoy"));
        cover.resize(cover.len() + 12307, 0xa5);
        std::fs::write(&path, &cover)?;
        assert_eq!(extract(&path, &out, &Task::silent())?, 1);
        assert_eq!(std::fs::read(out.join("payload.zip"))?, zip);

        let too_long = tmp.path().join("over_limit.mp4");
        cover.resize(cover.len() + MAX_APPENDED_ZIP_TRAILER as usize, 0xa5);
        std::fs::write(&too_long, cover)?;
        assert!(scan(&mut File::open(&too_long)?, &Task::silent())?.is_empty());
        Ok(())
    }

    #[test]
    fn plain_video_has_no_payload_and_cancelled_output_is_not_created() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("plain.mp4");
        let out = tmp.path().join("out");
        std::fs::write(&path, [atom(b"ftyp", &[0; 24]), atom(b"mdat", &[0; 20])].concat())?;
        assert!(list(&path)?.is_empty());
        assert!(extract(&path, &out, &Task::silent()).is_err());
        assert!(!out.exists());
        let stopped = Task::silent();
        stopped.cancel();
        assert!(extract(&path, &out, &stopped).is_err());
        assert!(!out.exists());
        Ok(())
    }
}
