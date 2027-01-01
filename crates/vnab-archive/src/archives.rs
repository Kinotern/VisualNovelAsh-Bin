use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use vnab_core::Task;
use zeroize::Zeroizing;

const LIMIT: u64 = 64 << 30;
const INDEX_LIMIT: u64 = 32 << 20;

/// One explicitly supplied password, for one selected archive layer.
pub struct KnownPassword(Zeroizing<String>);

impl KnownPassword {
    pub fn new(value: Zeroizing<String>) -> Result<Self> {
        ensure!(!value.is_empty(), "enter the known archive password");
        ensure!(value.len() <= 1024 && !value.contains(['\r', '\n', '\0']), "password is too long or contains a line break or NUL");
        Ok(Self(value))
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub is_dir: bool,
    original: String,
    crc: Option<u32>,
    link: bool,
    locked: bool,
}

impl Entry {
    /// Validate every component before mapping archive names into a virtual tree.
    pub fn checked_path(&self) -> Result<&str> {
        normalized(self)
    }

    pub fn is_link_or_special(&self) -> bool {
        self.link
    }

    pub fn is_password_protected(&self) -> bool {
        self.locked
    }

    pub fn can_open_archive(&self) -> bool {
        !self.locked && self.is_archive_member()
    }

    pub fn is_archive_member(&self) -> bool {
        !self.is_dir && !self.link && normalized(self).is_ok() && has_archive_suffix(&self.path)
    }

    pub(crate) fn from_zip_index(original: String, size: u64, flags: u16, unix_mode: u16, dos_attr: u16) -> Self {
        let path = original.replace('\\', "/");
        let file_type = unix_mode & 0o170000;
        let is_dir = path.ends_with('/') || dos_attr & 0x10 != 0 || file_type == 0o040000;
        let link = !matches!(file_type, 0 | 0o040000 | 0o100000);
        Self { path, size, is_dir, original, crc: None, link, locked: flags & 0x41 != 0 }
    }
}

const ARCHIVE_SUFFIXES: &[&str] =
    &[".tar.gz", ".tar.bz2", ".tar.xz", ".zip", ".zipx", ".apk", ".jar", ".cbz", ".epub", ".7z", ".rar", ".tar", ".tgz", ".tbz2", ".tbz", ".txz"];

fn suffix_start(name: &str) -> Option<usize> {
    ARCHIVE_SUFFIXES.iter().find_map(|ext| {
        let start = name.len().checked_sub(ext.len())?;
        name.get(start..).is_some_and(|s| s.eq_ignore_ascii_case(ext)).then_some(start)
    })
}

/// A UI hint only; opening still checks the file signature.
pub fn has_archive_suffix(name: &str) -> bool {
    suffix_start(name).is_some()
}

/// Default output folder, preserving the archive's basename without its compression suffix.
pub fn extraction_folder_name(name: &str) -> &str {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let stem = &base[..suffix_start(base).unwrap_or(base.len())];
    if crate::publish::safe_name(stem).is_ok() { stem } else { "archive" }
}

/// Early destination check for a UI that already has a directory listing.
/// Extraction always rechecks from the authoritative index before publishing.
pub fn check_extraction_space(destination: &Path, bytes: u64, entries: usize) -> Result<()> {
    let parent = destination.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).canonicalize()?;
    crate::space::check(&parent, bytes, entries)
}

#[derive(Debug, Clone, Copy)]
enum Format {
    Zip,
    Seven,
    Tar,
    Rar,
    Rar5,
    Wrapped(&'static str),
}

impl Format {
    fn switch(self) -> &'static str {
        match self {
            Self::Zip => "-tzip",
            Self::Seven => "-t7z",
            Self::Tar => "-ttar",
            Self::Rar => "-trar",
            Self::Rar5 => "-trar5",
            Self::Wrapped(kind) => kind,
        }
    }
}

fn probe(path: &Path) -> Result<Option<Format>> {
    if !path.is_file() {
        return Ok(None);
    }
    let mut b = Vec::new();
    File::open(path)?.take(512).read_to_end(&mut b)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
    Ok(if b.starts_with(b"7z\xbc\xaf'\x1c") {
        Some(Format::Seven)
    } else if b.starts_with(b"Rar!\x1a\x07\0") {
        Some(Format::Rar)
    } else if b.starts_with(b"Rar!\x1a\x07\x01\0") {
        Some(Format::Rar5)
    } else if [b"PK\x03\x04", b"PK\x05\x06", b"PK\x06\x06"].iter().any(|sig| b.starts_with(*sig)) {
        Some(Format::Zip)
    } else if b.get(257..262) == Some(b"ustar") || (name.ends_with(".tar") && tar_header(&b)) {
        Some(Format::Tar)
    } else if b.starts_with(&[0x1f, 0x8b]) && (name.ends_with(".tar.gz") || name.ends_with(".tgz")) {
        Some(Format::Wrapped("-tgzip"))
    } else if b.starts_with(b"BZh") && (name.ends_with(".tar.bz2") || name.ends_with(".tbz2") || name.ends_with(".tbz")) {
        Some(Format::Wrapped("-tbzip2"))
    } else if b.starts_with(b"\xfd7zXZ\0") && (name.ends_with(".tar.xz") || name.ends_with(".txz")) {
        Some(Format::Wrapped("-txz"))
    } else {
        None
    })
}

fn tar_header(b: &[u8]) -> bool {
    if b.len() != 512 {
        return false;
    }
    if b.iter().all(|&x| x == 0) {
        return true;
    }
    let mut digits = b[148..156].iter().copied().skip_while(|&c| c == b' ').take_while(|&c| c != b' ' && c != 0);
    let expect = digits.try_fold(0u32, |sum, b| (b'0'..=b'7').contains(&b).then(|| sum * 8 + u32::from(b - b'0')));
    let actual = b[..148].iter().chain(&b[156..]).map(|&x| u32::from(x)).sum::<u32>() + 8 * u32::from(b' ');
    expect == Some(actual)
}

pub fn is_candidate(path: &Path) -> bool {
    probe(path).ok().flatten().is_some()
}

pub(crate) fn backend() -> Result<PathBuf> {
    if let Some(explicit) = std::env::var_os("VNAB_7Z") {
        let p = PathBuf::from(explicit);
        ensure!(p.is_file(), "VNAB_7Z is not an executable file path: {}", p.display());
        return Ok(p.canonicalize()?);
    }
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        dirs.push(dir.join("lib"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    #[cfg(windows)]
    dirs.extend(windows_install_dirs());
    #[cfg(windows)]
    for variable in ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(path) = std::env::var_os(variable) {
            dirs.push(PathBuf::from(path).join("7-Zip"));
        }
    }
    let names = if cfg!(windows) { ["7zz.exe", "7z.exe"] } else { ["7zz", "7z"] };
    for dir in dirs.into_iter().filter(|d| d.is_absolute()) {
        for name in names {
            let p = dir.join(name);
            if p.is_file() {
                return Ok(p);
            }
        }
    }
    bail!("7-Zip not found; set VNAB_7Z to the absolute path to 7z (or 7zz)")
}

#[cfg(windows)]
fn windows_install_dirs() -> Vec<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }
    let mut dirs = Vec::new();
    let key = wide("SOFTWARE\\7-Zip");
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        for value in ["Path64", "Path", "Path32"] {
            let name = wide(value);
            let mut out = vec![0u16; 32768];
            let mut n = (out.len() * 2) as u32;
            let status = unsafe { RegGetValueW(hive, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), out.as_mut_ptr().cast(), &mut n) };
            if status == 0
                && let Some(end) = out.iter().position(|&x| x == 0)
                && end != 0
            {
                dirs.push(PathBuf::from(OsString::from_wide(&out[..end])));
            }
        }
    }
    dirs
}

fn invoke(exe: &Path, path: &Path, args: &[&OsStr], task: &Task, limit: u64, mut write: impl FnMut(&[u8]) -> Result<()>) -> Result<u64> {
    invoke_authorized(exe, path, args, None, task, limit, &mut write)
}

#[derive(Debug)]
struct PasswordRequired;

impl std::fmt::Display for PasswordRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("archive requires a different or missing password")
    }
}

impl std::error::Error for PasswordRequired {}

/// Only a backend password prompt/refusal, never a generic I/O, CRC or process error.
pub fn password_required(error: &anyhow::Error) -> bool {
    error.is::<PasswordRequired>()
}

const PASSWORD_PROMPT: &[u8] = b"Enter password (will not be echoed):";

// Drain concurrently to avoid blocking a child producing both data and diagnostics.
// Retain only a bounded prefix, never log the backend's raw text (including file names).
fn refused_password(mut pipe: impl Read) -> bool {
    let mut prefix = Zeroizing::new(Vec::new());
    let _ = (&mut pipe).take(8192).read_to_end(&mut prefix);
    let _ = std::io::copy(&mut pipe, &mut std::io::sink());
    prefix.split(|&b| b == b'\n').any(|line| {
        let line = line.trim_ascii();
        line.starts_with(b"ERROR: Wrong password :") || (line.starts_with(b"ERROR: ") && line.ends_with(b"Cannot open encrypted archive. Wrong password?"))
    })
}

fn invoke_authorized(
    exe: &Path, path: &Path, args: &[&OsStr], password: Option<&KnownPassword>, task: &Task, limit: u64, mut write: impl FnMut(&[u8]) -> Result<()>,
) -> Result<u64> {
    task.check()?;
    let mut command = Command::new(exe);
    command
        .args(args)
        .arg("--")
        .arg(path)
        .stdin(if password.is_some() { Stdio::piped() } else { Stdio::null() })
        .stderr(if password.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn().context("cannot launch 7-Zip")?;
    let mut diagnostic = child.stderr.take().map(|pipe| std::thread::spawn(move || refused_password(pipe)));
    if let Some(password) = password {
        let sent = child.stdin.take().is_some_and(|mut pipe| pipe.write_all(password.0.as_bytes()).and_then(|_| pipe.write_all(b"\n")).is_ok());
        if !sent {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(handle) = diagnostic {
                let _ = handle.join();
            }
            bail!("the archive backend did not accept password input");
        }
    }
    let mut stdout = child.stdout.take().context("missing 7-Zip output pipe")?;
    let (tx, rx) = mpsc::sync_channel(4);
    let reader = std::thread::spawn(move || {
        loop {
            let mut buf = vec![0u8; 64 << 10];
            match stdout.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    buf.truncate(n);
                    if tx.send(Ok(buf)).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                    break;
                }
            }
        }
    });
    let result = (|| {
        let mut bytes: u64 = 0;
        loop {
            task.check()?;
            match rx.recv_timeout(Duration::from_millis(80)) {
                Ok(data) => {
                    let data = data?;
                    bytes = bytes.checked_add(data.len() as u64).context("archive member size overflow")?;
                    ensure!(bytes <= limit, "7-Zip output exceeds configured or declared size");
                    write(&data)?;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        loop {
            task.check()?;
            if let Some(status) = child.try_wait()? {
                if !status.success() && diagnostic.take().is_some_and(|h| h.join().unwrap_or(false)) {
                    return Err(PasswordRequired.into());
                }
                ensure!(status.success(), "7-Zip failed ({status}); archive may be damaged, unsupported, or password-protected");
                return Ok(bytes);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    })();
    drop(rx);
    if result.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    let _ = reader.join();
    if let Some(handle) = diagnostic {
        let _ = handle.join();
    }
    result
}

fn parse_index(data: &[u8]) -> Result<Vec<Entry>> {
    let s = std::str::from_utf8(data).context("7-Zip listing is not UTF-8")?;
    let mut result = Vec::new();
    let mut fields = BTreeMap::new();
    for line in s.lines().chain(Some("")) {
        if !line.is_empty() {
            let (k, v) = line.split_once(" = ").context("ambiguous 7-Zip listing")?;
            ensure!(fields.insert(k, v).is_none(), "duplicate property in 7-Zip listing");
            continue;
        }
        if fields.is_empty() {
            continue;
        }
        let original = fields.get("Path").context("missing archive member path")?.to_string();
        let path = original.replace('\\', "/");
        let size = fields.get("Size").context("missing archive member size")?.parse()?;
        let attr = fields.get("Attributes").copied().unwrap_or_default();
        let mode = fields.get("Mode").copied().unwrap_or_default();
        let is_dir = fields.get("Folder") == Some(&"+") || attr.starts_with('D') || mode.starts_with('d');
        let link = ["Symbolic Link", "Hard Link", "Alternate Stream", "Anti"].iter().any(|k| fields.get(k).is_some_and(|v| !matches!(*v, "" | "-")))
            || attr.split_ascii_whitespace().any(|a| a.starts_with('l') && a.len() >= 10)
            || mode.as_bytes().first().is_some_and(|b| !matches!(b, b'-' | b'd'));
        let locked = fields.get("Encrypted") == Some(&"+");
        let crc = fields.get("CRC").filter(|v| !v.is_empty()).map(|v| u32::from_str_radix(v, 16)).transpose()?;
        result.push(Entry { path, size, is_dir, original, crc, link, locked });
        fields.clear();
    }
    Ok(result)
}

fn read_index(exe: &Path, path: &Path, format: Format, task: &Task) -> Result<Vec<Entry>> {
    read_index_authorized(exe, path, format, None, task)
}

fn read_index_authorized(exe: &Path, path: &Path, format: Format, password: Option<&KnownPassword>, task: &Task) -> Result<Vec<Entry>> {
    let args = ["l", "-slt", "-ba", "-sccUTF-8", format.switch()].map(OsStr::new);
    let mut bytes = Vec::new();
    let result = invoke_authorized(exe, path, &args, password, task, INDEX_LIMIT, |chunk| {
        bytes.extend_from_slice(chunk);
        Ok(())
    });
    if result.is_err() && password.is_none() && bytes.trim_ascii() == PASSWORD_PROMPT {
        task.check()?;
        return Err(PasswordRequired.into());
    }
    result?;
    let mut listing = bytes.as_slice();
    if password.is_some() {
        let trimmed = listing.trim_ascii_start();
        if let Some(rest) = trimmed.strip_prefix(PASSWORD_PROMPT)
            && matches!(rest.first(), Some(b'\n' | b'\r'))
        {
            listing = rest.trim_ascii_start();
        }
    }
    parse_index(listing)
}

fn with_archive<T>(path: &Path, exe: &Path, task: &Task, callback: impl FnOnce(&Path, Format) -> Result<T>) -> Result<T> {
    let format = probe(path)?.context("expected ZIP, 7z, RAR, TAR or compressed TAR")?;
    let path = path.canonicalize()?;
    if matches!(format, Format::Wrapped(_)) {
        let temp = tempfile::tempdir()?;
        crate::space::check(temp.path(), 0, 1)?;
        let mut space = crate::space::WriteGuard::new(temp.path());
        let tar = temp.path().join("payload.tar");
        let mut out = File::create(&tar)?;
        let args = ["x", "-so", "-bd", format.switch()].map(OsStr::new);
        invoke(exe, &path, &args, task, LIMIT, |b| {
            space.before_write(b.len())?;
            Ok(out.write_all(b)?)
        })?;
        drop(out);
        callback(&tar, Format::Tar)
    } else {
        callback(&path, format)
    }
}

pub fn list(path: &Path) -> Result<Vec<Entry>> {
    list_task(path, &Task::silent())
}

pub fn list_task(path: &Path, task: &Task) -> Result<Vec<Entry>> {
    task.check()?;
    let exe = backend()?;
    crate::cache::listing("archive-index", 1, path, Some(&exe), task, || with_archive(path, &exe, task, |path, format| read_index(&exe, path, format, task)))
}

fn normalized(entry: &Entry) -> Result<&str> {
    let path = if entry.is_dir { entry.path.strip_suffix('/').unwrap_or(&entry.path) } else { &entry.path };
    for part in path.split('/') {
        crate::publish::safe_name(part).with_context(|| format!("invalid archive path: {path}"))?;
    }
    Ok(path)
}

fn validate(entries: &[Entry], limit: u64, has_password: bool) -> Result<(u64, usize)> {
    let mut paths = BTreeSet::new();
    let mut files = BTreeSet::new();
    let mut total = 0u64;
    for entry in entries {
        ensure!(!entry.link, "archive contains a link or special entry: {}", entry.path);
        ensure!(!entry.locked || has_password, "archive contains a password-protected entry: {}", entry.path);
        let key = normalized(entry)?.to_lowercase();
        ensure!(paths.insert(key.clone()), "duplicate archive member: {}", entry.path);
        if !entry.is_dir {
            files.insert(key);
            total = total.checked_add(entry.size).context("archive size overflow")?;
        }
    }
    ensure!(total <= limit, "expanded archive exceeds the output size limit");
    let mut implicit_dirs = 0usize;
    let mut previous: Option<&str> = None;
    for path in &paths {
        for (i, _) in path.match_indices('/') {
            ensure!(!files.contains(&path[..i]), "file is also an archive directory: {path}");
            if !previous.is_some_and(|p| p.starts_with(&path[..=i])) && !paths.contains(&path[..i]) {
                implicit_dirs = implicit_dirs.saturating_add(1);
            }
        }
        previous = Some(path);
    }
    Ok((total, entries.len().saturating_add(implicit_dirs)))
}

fn write_member(
    path: &Path, format: Format, exe: &Path, e: &Entry, out: &Path, password: Option<&KnownPassword>,
    (task, by_bytes, space): (&Task, bool, &mut crate::space::WriteGuard<'_>),
) -> Result<()> {
    let mut output = File::create_new(out)?;
    let selector = format!("-i!{}", e.original);
    let args = ["x", "-so", "-bd", "-bso0", "-bsp0", "-sccUTF-8", "-spd", format.switch(), &selector].map(OsStr::new);
    let mut crc = crc32fast::Hasher::new();
    let n = invoke_authorized(exe, path, &args, password, task, e.size, |b| {
        space.before_write(b.len())?;
        output.write_all(b)?;
        crc.update(b);
        if by_bytes {
            task.advance(b.len() as u64);
        }
        Ok(())
    })
    .with_context(|| format!("cannot extract {}", e.path))?;
    ensure!(n == e.size, "wrong member length: {}", e.path);
    ensure!(e.crc.is_none_or(|want| crc.finalize() == want), "wrong member CRC: {}", e.path);
    Ok(())
}

pub(crate) fn stage_member(
    exe: &Path, input: &Path, dir: &Path, name: &str, remaining: u64, password: Option<&KnownPassword>, task: &Task,
) -> Result<(PathBuf, u64)> {
    with_archive(input, exe, task, |path, format| {
        let entries = read_index_authorized(exe, path, format, password, task)?;
        let folded = name.to_lowercase();
        let mut matches = entries.iter().filter(|e| e.path.to_lowercase() == folded);
        let e = matches.next().filter(|e| e.path == name).context("archive member no longer exists")?;
        ensure!(matches.next().is_none(), "ambiguous archive member: {name}");
        ensure!(e.is_archive_member(), "archive member is not a browsable archive: {name}");
        ensure!(!e.locked || password.is_some(), "archive member requires its known password: {name}");
        let remaining = remaining.checked_sub(e.size).context("nested archive data exceeds the output size limit")?;
        let base = Path::new(normalized(e)?).file_name().context("missing archive member name")?;
        let out = dir.join(base);
        crate::space::check(dir, e.size, 1)?;
        let mut space = crate::space::WriteGuard::new(dir);
        task.stage(if e.locked { "Unlock archive member" } else { "Read archive member" }, e.size);
        write_member(path, format, exe, e, &out, password, (task, true, &mut space))?;
        Ok((out, remaining))
    })
}

/// A single opened path in a browsing session. No password or decrypted listing is persisted.
pub struct ArchiveSession {
    _scratch: Option<tempfile::TempDir>,
    path: PathBuf,
    exe: PathBuf,
    remaining: u64,
    depth: usize,
}

impl ArchiveSession {
    pub(crate) fn new(scratch: tempfile::TempDir, path: PathBuf, exe: PathBuf, remaining: u64, depth: usize) -> Self {
        Self { _scratch: Some(scratch), path, exe, remaining, depth }
    }

    /// Borrow a physical archive without staging a copy. Nested sessions still
    /// own their private scratch directories and share the same output budget.
    pub fn open_disk(path: &Path) -> Result<Self> {
        let path = path.canonicalize()?;
        ensure!(is_candidate(&path), "unsupported archive");
        Ok(Self { _scratch: None, path, exe: backend()?, remaining: LIMIT, depth: 0 })
    }

    /// Preview exactly one regular file; never trust cached sizes or selectors.
    pub fn read_member(&self, name: &str, limit: u64, task: &Task) -> Result<Vec<u8>> {
        task.check()?;
        with_archive(&self.path, &self.exe, task, |path, format| {
            let entries = read_index(&self.exe, path, format, task)?;
            let folded = name.to_lowercase();
            let mut matches = entries.iter().filter(|e| e.path.to_lowercase() == folded);
            let e = matches.next().filter(|e| e.path == name).context("archive member no longer exists")?;
            ensure!(matches.next().is_none(), "ambiguous archive member: {name}");
            ensure!(!e.is_dir && !e.link && !e.locked && normalized(e)? == name, "not a readable regular file");
            ensure!(e.size <= limit.min(self.remaining), "member exceeds preview limit");
            let mut bytes = Vec::new();
            let selector = format!("-i!{}", e.original);
            let args = ["x", "-so", "-bd", "-bso0", "-bsp0", "-sccUTF-8", "-spd", format.switch(), &selector].map(OsStr::new);
            let n = invoke(&self.exe, path, &args, task, e.size, |chunk| {
                bytes.extend_from_slice(chunk);
                Ok(())
            })?;
            ensure!(n == e.size && e.crc.is_none_or(|want| crc32fast::hash(&bytes) == want), "member verification failed");
            Ok(bytes)
        })
    }

    pub fn members(&self, password: Option<&KnownPassword>, task: &Task) -> Result<Vec<Entry>> {
        with_archive(&self.path, &self.exe, task, |path, format| read_index_authorized(&self.exe, path, format, password, task))
    }

    pub fn open_member(&self, name: &str, password: Option<&KnownPassword>, task: &Task) -> Result<Self> {
        ensure!(self.depth < crate::stego::MAX_NESTED_MEMBERS, "nested archive depth limit reached");
        let scratch = tempfile::Builder::new().prefix("vnab-stego-private-").tempdir()?;
        let (path, remaining) = stage_member(&self.exe, &self.path, scratch.path(), name, self.remaining, password, task)?;
        Ok(Self::new(scratch, path, self.exe.clone(), remaining, self.depth + 1))
    }

    /// Extract the current archive, not any archives it contains. A supplied password
    /// applies to this archive only, never to a parent or a deeper archive.
    pub fn extract_contents(&self, destination: &Path, password: Option<&KnownPassword>, task: &Task) -> Result<usize> {
        Ok(extract_authorized(&self.exe, &self.path, destination, password, task, self.remaining)?.0)
    }

    /// Save the selected archive itself, without expanding or executing it.
    pub fn save_original(&self, destination: &Path, task: &Task) -> Result<()> {
        task.check()?;
        let name = destination.file_name().and_then(|s| s.to_str()).context("invalid output filename")?;
        crate::publish::safe_name(name)?;
        let parent = destination.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).canonicalize()?;
        let target = parent.join(name);
        vnab_core::fsx::check_writable(&target)?;
        ensure!(!target.exists(), "output already exists: {}", target.display());
        let mut input = File::open(&self.path)?;
        let expected = input.metadata()?.len();
        crate::space::check(&parent, expected, 1)?;
        let mut space = crate::space::WriteGuard::new(&parent);
        let mut output = tempfile::NamedTempFile::new_in(&parent)?;
        let mut buffer = vec![0; 128 << 10];
        let mut remaining = expected;
        while remaining > 0 {
            task.check()?;
            let n = remaining.min(buffer.len() as u64) as usize;
            input.read_exact(&mut buffer[..n])?;
            space.before_write(n)?;
            output.write_all(&buffer[..n])?;
            remaining -= n as u64;
        }
        output.flush()?;
        task.check()?;
        output.persist_noclobber(&target).with_context(|| format!("cannot publish {}", target.display()))?;
        Ok(())
    }
}

/// List a selected archive chain. Intermediates only exist in the caller's private temp directory.
pub(crate) fn list_nested(exe: &Path, mut input: PathBuf, work: &Path, members: &[String], task: &Task, mut remaining: u64) -> Result<Vec<Entry>> {
    for (depth, name) in members.iter().enumerate() {
        task.check()?;
        let dir = work.join(format!("level-{depth}"));
        std::fs::create_dir(&dir)?;
        let previous = input;
        (input, remaining) = stage_member(exe, &previous, &dir, name, remaining, None, task)?;
        std::fs::remove_file(previous)?;
    }
    with_archive(&input, exe, task, |path, format| read_index(exe, path, format, task))
}

pub fn extract(path: &Path, destination: &Path, task: &Task) -> Result<usize> {
    Ok(extract_budget(path, destination, task, LIMIT)?.0)
}

pub(crate) fn extract_budget(path: &Path, destination: &Path, task: &Task, limit: u64) -> Result<(usize, u64)> {
    let exe = backend()?;
    extract_authorized(&exe, path, destination, None, task, limit)
}

fn extract_authorized(exe: &Path, path: &Path, destination: &Path, password: Option<&KnownPassword>, task: &Task, limit: u64) -> Result<(usize, u64)> {
    with_archive(path, exe, task, |path, format| {
        let entries = read_index_authorized(exe, path, format, password, task)?;
        let estimate = validate(&entries, limit.min(LIMIT), password.is_some())?;
        crate::publish::new_directory(destination, estimate, |stage| {
            task.stage("Extract archive", entries.len() as u64);
            let mut space = crate::space::WriteGuard::new(stage);
            let mut count = 0;
            for e in &entries {
                task.check()?;
                task.detail(e.path.clone());
                let out = stage.join(normalized(e)?);
                if e.is_dir {
                    std::fs::create_dir_all(&out)?;
                } else {
                    if let Some(parent) = out.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    write_member(path, format, exe, e, &out, password, (task, false, &mut space))?;
                    count += 1;
                }
                task.advance(1);
            }
            task.check()?;
            task.end_quiet();
            Ok((count, estimate.0))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_diagnostics_exclude_corruption_and_member_names() {
        assert!(refused_password(&b"ERROR: Wrong password : proof.txt\r\n"[..]));
        assert!(refused_password(&b"ERROR: in.7z : Cannot open encrypted archive. Wrong password?\n"[..]));
        for line in ["ERROR: CRC Failed : Wrong password : data", "ERROR: Data Error", "ERROR: Headers Error", "Wrong password"] {
            assert!(!refused_password(line.as_bytes()));
        }
        assert!(password_required(&anyhow::Error::new(PasswordRequired).context("member")));
        assert!(!password_required(&anyhow::anyhow!("wrong member CRC")));
    }

    #[test]
    fn folder_names_follow_the_archive_basename() {
        for (file, folder) in [
            ("【PC】EUPHORIA.zip", "【PC】EUPHORIA"),
            ("dir\\测试.v2.TAR.GZ", "测试.v2"),
            ("dir/sub/backup.tar.bz2", "backup"),
            ("game.rar", "game"),
            ("data", "data"),
            (".zip", "archive"),
            ("CON.7z", "archive"),
        ] {
            assert_eq!(extraction_folder_name(file), folder);
        }
    }

    #[test]
    fn rejects_traversal_duplicates_and_links() -> Result<()> {
        for records in [
            "Path = ../escape\nSize = 0\n",
            "Path = C:\\escape\nSize = 0\n",
            "Path = x\nSize = 0\n\nPath = X\nSize = 0\n",
            "Path = x\nSize = 0\n\nPath = x/y\nSize = 0\n",
            "Path = p\nSize = 0\nSymbolic Link = ../target\n",
            "Path = p\nSize = 0\nEncrypted = +\n",
        ] {
            assert!(validate(&parse_index(records.as_bytes())?, LIMIT, false).is_err());
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires an installed 7-Zip or VNAB_7Z"]
    fn known_password_opens_only_the_selected_archive_layer() -> Result<()> {
        let exe = backend()?;
        let root = tempfile::tempdir()?;
        let task = Task::silent();
        std::fs::write(root.path().join("proof.txt"), b"nested package\n")?;
        let add = |args: &[&str]| -> Result<()> {
            ensure!(Command::new(&exe).current_dir(root.path()).args(["a", "-bd", "-bso0"]).args(args).status()?.success(), "archive fixture creation failed");
            Ok(())
        };
        add(&["-tzip", "真实.zip", "proof.txt"])?;
        add(&["-tzip", "-mem=AES256", "-pFixture-Only-Password", "wrapper.zip", "真实.zip"])?;
        let ftyp = b"\0\0\0\x0cftypisom";
        let media = root.path().join("locked.mp4");
        std::fs::write(&media, [ftyp.as_slice(), &std::fs::read(root.path().join("wrapper.zip"))?].concat())?;
        let preview = crate::stego::browser_index(&media, &task)?;
        let (outer, entry) = preview.inner.context("ZIP wrapper did not project its archive")?;
        assert_eq!((outer.as_str(), entry.path.as_str()), ("payload.zip", "真实.zip"));
        assert!(entry.is_password_protected());
        let detected = crate::stego::locked_zip_member(&media, &task)?.context("bulk preflight did not see the lock")?;
        assert!(detected.is_archive);
        assert_eq!((detected.payload.as_str(), detected.name.as_str()), ("payload.zip", "真实.zip"));
        let blocked = root.path().join("partial-bulk-output");
        let error = crate::stego::extract_contents(&media, &blocked, &task).unwrap_err();
        assert!(error.to_string().contains("真实.zip"));
        assert!(!blocked.exists());
        let raw = root.path().join("raw");
        assert_eq!(crate::stego::extract(&media, &raw, &task)?, 1);
        assert_eq!(std::fs::read(raw.join("payload.zip"))?, std::fs::read(root.path().join("wrapper.zip"))?);
        let trail = [entry.path];
        assert!(crate::stego::open_archive_session(&media, &outer, &trail, None, &task).is_err());
        let wrong = KnownPassword::new(Zeroizing::new(String::from("Incorrect-Fixture-Password")))?;
        assert!(crate::stego::open_archive_session(&media, &outer, &trail, Some(&wrong), &task).is_err());
        let known = KnownPassword::new(Zeroizing::new(String::from("Fixture-Only-Password")))?;
        let opened = crate::stego::open_archive_session(&media, &outer, &trail, Some(&known), &task)?;
        let entries = opened.members(None, &task)?;
        assert_eq!(entries[0].path, "proof.txt");
        let files = root.path().join("extracted-inner");
        assert_eq!(opened.extract_contents(&files, None, &task)?, 1);
        assert_eq!(std::fs::read(files.join("proof.txt"))?, b"nested package\n");
        assert!(opened.extract_contents(&files, None, &task).is_err());
        let output = root.path().join("saved.zip");
        opened.save_original(&output, &task)?;
        assert_eq!(std::fs::read(&output)?, std::fs::read(root.path().join("真实.zip"))?);
        assert!(opened.save_original(&output, &task).is_err());

        add(&["-t7z", "-mhe=on", "-pFixture-Only-Password", "headers.7z", "真实.zip"])?;
        let bytes = std::fs::read(root.path().join("headers.7z"))?;
        let media = root.path().join("encrypted-directory.mp4");
        let free_size = (bytes.len() as u32 + 8).to_be_bytes();
        std::fs::write(&media, [ftyp.as_slice(), &free_size, b"free", &bytes].concat())?;
        let opened = crate::stego::open_archive_session(&media, "payload.7z", &[], None, &task)?;
        assert!(opened.members(None, &task).is_err());
        assert_eq!(opened.members(Some(&known), &task)?[0].path, "真实.zip");
        let files = root.path().join("extracted-locked-layer");
        assert!(opened.extract_contents(&files, Some(&wrong), &task).is_err());
        assert!(!files.exists());
        assert_eq!(opened.extract_contents(&files, Some(&known), &task)?, 1);
        assert_eq!(std::fs::read(files.join("真实.zip"))?, std::fs::read(root.path().join("真实.zip"))?);
        let deep = opened.open_member("真实.zip", Some(&known), &task)?;
        assert_eq!(deep.members(None, &task)?[0].path, "proof.txt");
        Ok(())
    }

    #[test]
    #[ignore = "requires an installed 7-Zip or VNAB_7Z"]
    fn seven_zip_backend_interop() -> Result<()> {
        let exe = backend()?;
        let root = tempfile::tempdir()?;
        std::fs::create_dir(root.path().join("目录"))?;
        std::fs::write(root.path().join("目录/你好.txt"), b"round trip\n")?;
        std::fs::write(root.path().join("empty.txt"), [])?;
        let add = |kind: &str, name: &str, members: &[&str]| -> Result<()> {
            let status = Command::new(&exe).current_dir(root.path()).args(["a", kind, "-bd", "-bso0", "--", name]).args(members).status()?;
            ensure!(status.success(), "fixture creation failed: {name}");
            Ok(())
        };
        let members = &["目录", "empty.txt"];
        add("-tzip", "one.zip", members)?;
        add("-t7z", "two.7z", members)?;
        add("-ttar", "three.tar", members)?;
        add("-tgzip", "four.tar.gz", &["three.tar"])?;
        add("-tbzip2", "five.tar.bz2", &["three.tar"])?;
        add("-txz", "six.tar.xz", &["three.tar"])?;
        for name in ["one.zip", "two.7z", "three.tar", "four.tar.gz", "five.tar.bz2", "six.tar.xz"] {
            let input = root.path().join(name);
            let output = input.with_extension(format!("{}.result", input.extension().unwrap_or_default().to_string_lossy()));
            let entries = list(&input)?;
            assert_eq!(entries.iter().filter(|e| !e.is_dir).count(), 2, "{name}");
            assert_eq!(extract(&input, &output, &Task::silent())?, 2, "{name}");
            assert_eq!(std::fs::read(output.join("目录/你好.txt"))?, b"round trip\n", "{name}");
            assert_eq!(std::fs::metadata(output.join("empty.txt"))?.len(), 0, "{name}");
            assert!(extract(&input, &output, &Task::silent()).is_err());
        }
        fn atom(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
            [&(data.len() as u32 + 8).to_be_bytes(), name.as_slice(), data].concat()
        }
        let ftyp = atom(b"ftyp", b"isom");
        for (name, ext) in [("one.zip", "zip"), ("two.7z", "7z")] {
            let inside = std::fs::read(root.path().join(name))?;
            let carrier = root.path().join(format!("inner-{ext}.mp4"));
            std::fs::write(&carrier, [ftyp.as_slice(), &atom(b"free", &[&[0u8; 128][..], &inside].concat())].concat())?;
            let out = root.path().join(format!("media-{ext}"));
            assert_eq!(crate::stego::extract_contents(&carrier, &out, &Task::silent())?, 2);
            assert_eq!(std::fs::read(out.join("payload/目录/你好.txt"))?, b"round trip\n");
        }
        let zip = std::fs::read(root.path().join("one.zip"))?;
        add("-tzip", "outer.zip", &["one.zip", "two.7z"])?;
        let outer = std::fs::read(root.path().join("outer.zip"))?;
        let nested = root.path().join("nested.mp4");
        std::fs::write(&nested, [ftyp.as_slice(), &outer, &[0xa5; 12307]].concat())?;
        let task = Task::silent();
        let listed = crate::stego::list_archive(&nested, "payload.zip", &[], &task)?;
        assert_eq!(listed.iter().filter(|e| e.can_open_archive()).count(), 2);
        for member in ["one.zip", "two.7z"] {
            let children = crate::stego::list_archive(&nested, "payload.zip", &[member.to_owned()], &task)?;
            assert!(children.iter().any(|e| e.path == "目录/你好.txt" && e.size == 11));
        }
        assert!(crate::stego::list_archive(&nested, "payload.zip", &["absent.zip".to_owned()], &task).is_err());
        let too_deep = vec!["one.zip".to_owned(); crate::stego::MAX_NESTED_MEMBERS + 1];
        assert!(crate::stego::list_archive(&nested, "payload.zip", &too_deep, &task).is_err());
        let cancelled = Task::silent();
        cancelled.cancel();
        assert!(crate::stego::list_archive(&nested, "payload.zip", &[], &cancelled).is_err());
        let padded = root.path().join("padded.mp4");
        std::fs::write(&padded, [ftyp.as_slice(), &atom(b"moov", b""), &zip, &[0xa5; 12307]].concat())?;
        let out = root.path().join("padded-out");
        assert_eq!(crate::stego::extract_contents(&padded, &out, &Task::silent())?, 2);
        assert_eq!(std::fs::read(out.join("payload/目录/你好.txt"))?, b"round trip\n");
        let saved = zip[..ftyp.len()].iter().rev().copied().collect::<Vec<_>>();
        let apate = root.path().join("example.zip.mp4");
        std::fs::write(&apate, [ftyp.as_slice(), &zip[ftyp.len()..], &saved, &(ftyp.len() as u32).to_le_bytes()].concat())?;
        let out = root.path().join("apate-out");
        assert_eq!(crate::stego::extract_contents(&apate, &out, &Task::silent())?, 2);
        assert_eq!(std::fs::read(out.join("example/目录/你好.txt"))?, b"round trip\n");
        let legacy = root.path().join("legacy.mp4");
        std::fs::write(&legacy, [ftyp.as_slice(), b"\0\0\0\0mdatvideo", &zip].concat())?;
        let out = root.path().join("legacy-out");
        assert_eq!(crate::stego::extract_contents(&legacy, &out, &Task::silent())?, 2);
        assert_eq!(std::fs::read(out.join("payload/目录/你好.txt"))?, b"round trip\n");
        fn ebml(id: &[u8], data: &[u8]) -> Vec<u8> {
            [id, &(0x4000 | data.len() as u16).to_be_bytes(), data].concat()
        }
        fn attached(name: &[u8], data: &[u8]) -> Vec<u8> {
            ebml(&[0x61, 0xa7], &[ebml(&[0x46, 0x6e], name), ebml(&[0x46, 0x5c], data)].concat())
        }
        for (name, zip) in [("mixed", std::fs::read(root.path().join("one.zip"))?), ("damaged", b"PK\x03\x04invalid".to_vec())] {
            let carrier = root.path().join(format!("{name}.mkv"));
            let files = [attached(b"plain.txt", b"keep this"), attached(b"hidden.zip", &zip)].concat();
            let segment = ebml(&[0x18, 0x53, 0x80, 0x67], &ebml(&[0x19, 0x41, 0xa4, 0x69], &files));
            std::fs::write(&carrier, [ebml(&[0x1a, 0x45, 0xdf, 0xa3], &[]), segment].concat())?;
            let out = root.path().join(name);
            if name == "mixed" {
                assert_eq!(crate::stego::extract_contents(&carrier, &out, &Task::silent())?, 3);
                assert_eq!(std::fs::read(out.join("plain.txt"))?, b"keep this");
                assert_eq!(std::fs::read(out.join("hidden/目录/你好.txt"))?, b"round trip\n");
            } else {
                assert!(crate::stego::extract_contents(&carrier, &out, &Task::silent()).is_err());
                assert!(!out.exists(), "failed nested archives must not publish any files");
            }
        }
        Ok(())
    }
}
