//! 本地可移植缓存池：默认位于 `<当前程序目录>\cache\`（不可写时回退到 `%LOCALAPPDATA%\vnab\cache` 或设置目录）。
//!
//! 目录按归属严格分两棵子树，防止引擎数量扩展后顶层目录杂乱：
//! - `cache\host\<bucket>`：宿主自身缓存（如 `viewer`、`media\es_index`）；
//! - `cache\engine\<id>\<bucket>`：引擎插件缓存，一引擎一目录，内部按标准桶（[`kind::INDEX`] / [`kind::ANALYSIS`] / [`kind::GALLERY`]）或引擎专有子桶（如 `krkr\names`）收口。
//!
//! 可通过环境变量 `VNAB_CACHE_DIR` 指定缓存根目录（不缓存进进程全局单例，便于测试隔离）。
//! 写入统一采用同目录临时文件 `.tmp.<pid>.<seq>` 加原子替换，并按总容量上限惰性清理最旧文件。

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail, ensure};

/// 默认缓存容量上限：512 MiB。
pub const DEFAULT_MAX_BYTES: u64 = 512 * 1024 * 1024;

/// 覆盖缓存根目录的环境变量。
pub const CACHE_DIR_ENV: &str = "VNAB_CACHE_DIR";

/// 可选的源路径信封头：`VNABC1\0\0` + `u32(len)` + UTF-8 源路径 + 原始载荷。
/// 用于记录缓存所属的游戏目录或源封包路径，当对应游戏目录被删除时由 [`prune_stale`] / [`clear_for_path`] 自动清理。
const SOURCE_ENVELOPE_MAGIC: &[u8; 8] = b"VNABC1\0\0";
const MAX_SOURCE_BYTES: usize = 32 * 1024;

static DEFAULT_ROOT: OnceLock<PathBuf> = OnceLock::new();
static MAX_BYTES: AtomicU64 = AtomicU64::new(DEFAULT_MAX_BYTES);
static BYTES_WRITTEN_SINCE_PRUNE: AtomicU64 = AtomicU64::new(0);
static WRITES_SINCE_PRUNE: AtomicU64 = AtomicU64::new(0);
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
const PRUNE_WRITE_INTERVAL: u64 = 32;

/// 缓存池当前统计。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheStats {
    pub root: PathBuf,
    pub files: usize,
    pub bytes: u64,
}

/// 读取当前允许的最大缓存字节数（0 表示禁用写入）。
#[must_use]
pub fn max_bytes() -> u64 {
    MAX_BYTES.load(Ordering::Relaxed)
}

/// 设置允许的最大缓存字节数（0 表示禁用写入）。
pub fn set_max_bytes(bytes: u64) {
    MAX_BYTES.store(bytes, Ordering::Relaxed);
}

fn env_cache_dir() -> Option<PathBuf> {
    let v = std::env::var_os(CACHE_DIR_ENV)?;
    if v.is_empty() || v.to_str().is_some_and(|s| s.trim().is_empty()) {
        return None;
    }
    Some(PathBuf::from(v))
}

fn probe_writable(dir: &Path) -> bool {
    if crate::fsx::check_writable(dir).is_err() {
        return false;
    }
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let pid = std::process::id();
    for _ in 0..8 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let probe = dir.join(format!(".probe.{pid}.{seq}"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
            Ok(mut f) => {
                let wrote = f.write_all(b"v").is_ok();
                drop(f);
                let removed = std::fs::remove_file(&probe).is_ok();
                return wrote && removed;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return false,
        }
    }
    false
}

fn resolve_default_root() -> Result<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        let portable = parent.join("cache");
        if probe_writable(&portable) {
            return Ok(portable);
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        let fallback = PathBuf::from(local).join("vnab").join("cache");
        if probe_writable(&fallback) {
            return Ok(fallback);
        }
    }
    let settings = crate::fsx::settings_dir()?.join("cache");
    if probe_writable(&settings) {
        return Ok(settings);
    }
    bail!("{}", tr!("无法找到可写的缓存目录", "Cannot find a writable cache directory"))
}

/// 解析缓存根目录：
/// 1. 非空 `VNAB_CACHE_DIR` 直接生效（不进进程单例缓存，便于测试隔离）；
/// 2. 否则尝试 `<current_exe().parent()>\cache` 并探测可写性，结果缓存进 `OnceLock`；
/// 3. 不可写时回退到 `%LOCALAPPDATA%\vnab\cache` 或设置目录下的 `cache`。
pub fn root_dir() -> Result<PathBuf> {
    if let Some(env_dir) = env_cache_dir() {
        return Ok(env_dir);
    }
    if let Some(cached) = DEFAULT_ROOT.get() {
        return Ok(cached.clone());
    }
    let resolved = resolve_default_root()?;
    Ok(DEFAULT_ROOT.get_or_init(|| resolved).clone())
}

/// 引擎常用的标准缓存桶名称。
///
/// 引擎专有子桶（如 `krkr` 的 `"names"`）可直接传字面量，同样被约束在 `cache\engine\<id>\` 下。
pub mod kind {
    /// 封包目录表、可执行文件解析、密钥等索引类缓存。
    pub const INDEX: &str = "index";
    /// 脚本依赖、编码探测、数据表路径、引用关系等静态分析缓存。
    pub const ANALYSIS: &str = "analysis";
    /// 立绘 / CG 图库分组与元数据缓存。
    pub const GALLERY: &str = "gallery";
}

/// 缓存作用域：强类型区分宿主缓存（`cache\host\<bucket>`）与引擎插件缓存（`cache\engine\<engine>\<bucket>`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope<'a> {
    /// 宿主模块缓存：`cache\host\<bucket>`。
    Host(&'a str),
    /// 引擎插件缓存：`cache\engine\<engine>\<bucket>`。
    Engine { engine: &'a str, bucket: &'a str },
}

impl<'a> Scope<'a> {
    /// 构造宿主缓存作用域（`cache\host\<bucket>`）。
    #[must_use]
    pub const fn host(bucket: &'a str) -> Self {
        Self::Host(bucket)
    }

    /// 构造引擎缓存作用域（`cache\engine\<engine>\<bucket>`）。
    #[must_use]
    pub const fn engine(engine: &'a str, bucket: &'a str) -> Self {
        Self::Engine { engine, bucket }
    }
}

fn check_engine_id(engine: &str) -> Result<()> {
    ensure!(
        !engine.is_empty() && !engine.starts_with('-') && engine.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'),
        "{}",
        trf!("引擎缓存标识 {engine} 无效（仅允许小写字母、数字、_ 或 -）", "Invalid engine cache id {engine} (expected lowercase ASCII, digits, _ or -)")
    );
    crate::fsx::check_path_part(engine).with_context(|| trf!("引擎缓存标识 {engine} 无效", "Invalid engine cache id {engine}"))
}

fn push_rel_segments(path: &mut PathBuf, bucket: &str) -> Result<()> {
    ensure!(!bucket.is_empty(), "{}", tr!("缓存桶名不能为空", "Cache bucket cannot be empty"));
    ensure!(
        !bucket.starts_with(['/', '\\']) && !bucket.ends_with(['/', '\\']),
        "{}",
        trf!("缓存桶名 {bucket} 不能以路径分隔符开头或结尾", "Cache bucket {bucket} must not start or end with a path separator")
    );
    for seg in bucket.split(['/', '\\']) {
        ensure!(!seg.is_empty(), "{}", trf!("缓存桶名 {bucket} 包含空路径段", "Cache bucket {bucket} contains an empty segment"));
        ensure!(!seg.starts_with('.'), "{}", trf!("缓存桶名段 {seg} 不能以点开头", "Cache bucket segment {seg} must not start with a dot"));
        crate::fsx::check_path_part(seg).with_context(|| trf!("缓存桶名 {bucket} 无效", "Invalid cache bucket {bucket}"))?;
        path.push(seg);
    }
    Ok(())
}

fn resolve_scope(scope: Scope<'_>) -> Result<PathBuf> {
    let mut path = root_dir()?;
    match scope {
        Scope::Host(bucket) => {
            path.push("host");
            push_rel_segments(&mut path, bucket)?;
        }
        Scope::Engine { engine, bucket } => {
            check_engine_id(engine)?;
            path.push("engine");
            path.push(engine);
            push_rel_segments(&mut path, bucket)?;
        }
    }
    Ok(path)
}

fn check_key(key: &str) -> Result<()> {
    ensure!(!key.is_empty() && !key.starts_with('.') && !key.contains(['/', '\\']), "{}", trf!("缓存键 {key} 无效", "Invalid cache key {key}"));
    crate::fsx::check_path_part(key).with_context(|| trf!("缓存键 {key} 无效", "Invalid cache key {key}"))
}

fn entry_file_name(key: &str) -> String {
    format!("{key}.bin")
}

/// 返回并创建指定作用域的缓存子目录（校验相对路径段）。
pub fn dir(scope: Scope<'_>) -> Result<PathBuf> {
    let path = resolve_scope(scope)?;
    crate::fsx::create_dir(&path)?;
    Ok(path)
}

/// 缓存版本与输入特征摘要器（BLAKE3，输出 16 位小写十六进制键）。
#[derive(Clone)]
pub struct Stamp(blake3::Hasher);

impl std::fmt::Debug for Stamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Stamp").field(&self.finish_hex()).finish()
    }
}

impl Stamp {
    /// 以标签字符串与格式版本号初始化摘要器。
    #[must_use]
    pub fn new(namespace: &str, version: u32) -> Self {
        let mut h = blake3::Hasher::new();
        h.update(b"vnab-cache-stamp\0");
        h.update(&(namespace.len() as u64).to_le_bytes());
        h.update(namespace.as_bytes());
        h.update(&version.to_le_bytes());
        Self(h)
    }

    /// 以缓存作用域与格式版本号初始化摘要器。
    #[must_use]
    pub fn for_scope(scope: Scope<'_>, version: u32) -> Self {
        let mut h = blake3::Hasher::new();
        h.update(b"vnab-cache-scope\0");
        match scope {
            Scope::Host(bucket) => {
                h.update(b"H");
                h.update(&(bucket.len() as u64).to_le_bytes());
                h.update(bucket.as_bytes());
            }
            Scope::Engine { engine, bucket } => {
                h.update(b"E");
                h.update(&(engine.len() as u64).to_le_bytes());
                h.update(engine.as_bytes());
                h.update(&(bucket.len() as u64).to_le_bytes());
                h.update(bucket.as_bytes());
            }
        }
        h.update(&version.to_le_bytes());
        Self(h)
    }

    /// 混入字符串。
    pub fn str(&mut self, value: &str) -> &mut Self {
        self.0.update(b"S");
        self.0.update(&(value.len() as u64).to_le_bytes());
        self.0.update(value.as_bytes());
        self
    }

    /// 混入原始字节切片。
    pub fn bytes(&mut self, value: &[u8]) -> &mut Self {
        self.0.update(b"Y");
        self.0.update(&(value.len() as u64).to_le_bytes());
        self.0.update(value);
        self
    }

    /// 混入布尔值。
    pub fn bool(&mut self, value: bool) -> &mut Self {
        self.0.update(&[b'B', u8::from(value)]);
        self
    }

    /// 混入无符号 64 位整数。
    pub fn u64(&mut self, value: u64) -> &mut Self {
        self.0.update(b"U");
        self.0.update(&value.to_le_bytes());
        self
    }

    /// 混入路径（Windows 上无损编码 UTF-16 码元）。
    pub fn path(&mut self, path: &Path) -> &mut Self {
        self.0.update(b"P");
        hash_path(&mut self.0, path);
        self
    }

    /// 混入文件元数据（路径 + 字节长度 + 修改时间）；无法读取元数据时混入缺失标记并返回 `false`。
    pub fn file(&mut self, path: &Path) -> bool {
        match std::fs::metadata(path) {
            Ok(meta) => {
                self.0.update(b"F");
                hash_path(&mut self.0, path);
                self.0.update(&meta.len().to_le_bytes());
                let mtime = metadata_mtime_nanos(&meta);
                self.0.update(&mtime.to_le_bytes());
                true
            }
            Err(_) => {
                self.0.update(b"!");
                hash_path(&mut self.0, path);
                false
            }
        }
    }

    /// 混入当前模块（插件 DLL 或主程序可执行文件）的文件元数据。
    pub fn module(&mut self) -> bool {
        let Some(p) = crate::plugin::module_path().or_else(|| std::env::current_exe().ok()) else {
            self.0.update(b"M!");
            return false;
        };
        self.0.update(b"M");
        self.file(&p)
    }

    /// 输出 16 位小写十六进制摘要键。
    #[must_use]
    pub fn finish_hex(&self) -> String {
        let hash = self.0.finalize();
        let mut out = String::with_capacity(16);
        for b in &hash.as_bytes()[..8] {
            let _ = write!(out, "{b:02x}");
        }
        out
    }
}

fn hash_path(h: &mut blake3::Hasher, path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        let units: Vec<u16> = path.as_os_str().encode_wide().collect();
        h.update(&(units.len() as u64).to_le_bytes());
        for u in units {
            h.update(&u.to_le_bytes());
        }
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let bytes = path.as_os_str().as_bytes();
        h.update(&(bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    }
}

fn metadata_mtime_nanos(meta: &std::fs::Metadata) -> i128 {
    let Ok(t) = meta.modified() else { return 0 };
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i128::try_from(d.as_nanos()).unwrap_or(i128::MAX),
        Err(e) => -i128::try_from(e.duration().as_nanos()).unwrap_or(i128::MAX),
    }
}

fn normalize_source_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{rest}");
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return rest.to_owned();
        }
    }
    s.into_owned()
}

/// 为自定义缓存载荷附带源路径信封（供直接写入缓存文件的模块使用，支持源目录删除后自动回收）。
#[must_use]
pub fn wrap_source(source: &Path, payload: &[u8]) -> Vec<u8> {
    let norm = normalize_source_path(source);
    let src = norm.as_bytes();
    if src.is_empty() || src.len() > MAX_SOURCE_BYTES {
        return payload.to_vec();
    }
    let Ok(len) = u32::try_from(src.len()) else {
        return payload.to_vec();
    };
    let mut out = Vec::with_capacity(SOURCE_ENVELOPE_MAGIC.len() + 4 + src.len() + payload.len());
    out.extend_from_slice(SOURCE_ENVELOPE_MAGIC);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(src);
    out.extend_from_slice(payload);
    out
}

/// 剥离可选的源路径信封，返回原始载荷切片（无信封时原样返回）。
#[must_use]
pub fn unwrap_source(raw: &[u8]) -> &[u8] {
    if raw.len() >= 12 && &raw[..8] == SOURCE_ENVELOPE_MAGIC {
        let len = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]) as usize;
        if len <= MAX_SOURCE_BYTES && 12usize.saturating_add(len) <= raw.len() {
            return &raw[12 + len..];
        }
    }
    raw
}

/// 仅读取文件头部的源路径信封（不读大体积载荷）。
fn read_envelope_source(path: &Path) -> Option<PathBuf> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = [0u8; 12];
    f.read_exact(&mut head).ok()?;
    if &head[..8] != SOURCE_ENVELOPE_MAGIC {
        return None;
    }
    let len = u32::from_le_bytes([head[8], head[9], head[10], head[11]]) as usize;
    if len == 0 || len > MAX_SOURCE_BYTES {
        return None;
    }
    let mut buf = vec![0u8; len];
    f.read_exact(&mut buf).ok()?;
    let s = std::str::from_utf8(&buf).ok()?;
    Some(PathBuf::from(s))
}

fn volume_root(path: &Path) -> Option<PathBuf> {
    let mut comps = path.components();
    match comps.next()? {
        Component::Prefix(prefix) => {
            let mut root = PathBuf::from(prefix.as_os_str());
            if matches!(comps.next(), Some(Component::RootDir)) {
                root.push(std::path::MAIN_SEPARATOR_STR);
            }
            Some(root)
        }
        Component::RootDir => Some(PathBuf::from(std::path::MAIN_SEPARATOR_STR)),
        _ => None,
    }
}

fn cached_exists(path: &Path, memo: &mut HashMap<PathBuf, bool>) -> bool {
    if let Some(&hit) = memo.get(path) {
        return hit;
    }
    let ok = path.exists();
    memo.insert(path.to_path_buf(), ok);
    ok
}

/// 仅当源路径所在盘符/卷仍在线且源路径自身不存在时，才确认其已从磁盘删除（防止拔掉外置盘误删缓存）。
fn source_is_missing(source: &Path, memo: &mut HashMap<PathBuf, bool>) -> bool {
    if cached_exists(source, memo) {
        return false;
    }
    let Some(vol) = volume_root(source) else {
        return false;
    };
    cached_exists(&vol, memo)
}

fn normalized_components(path: &Path) -> Vec<String> {
    let norm = normalize_source_path(path);
    Path::new(&norm)
        .components()
        .filter_map(|c| match c {
            Component::CurDir => None,
            other => {
                let s = other.as_os_str().to_string_lossy();
                #[cfg(windows)]
                {
                    Some(s.to_ascii_lowercase())
                }
                #[cfg(not(windows))]
                {
                    Some(s.into_owned())
                }
            }
        })
        .collect()
}

fn path_is_under(candidate: &Path, target: &Path) -> bool {
    let c = normalized_components(candidate);
    let t = normalized_components(target);
    !t.is_empty() && c.len() >= t.len() && c[..t.len()] == t[..]
}

/// 读取缓存条目：文件存在且（剥离源路径信封后）以 `magic` 开头时返回去掉 `magic` 后的载荷，否则返回 `None`。
#[must_use]
pub fn read_bytes(scope: Scope<'_>, key: &str, magic: &[u8]) -> Option<Vec<u8>> {
    check_key(key).ok()?;
    let path = resolve_scope(scope).ok()?.join(entry_file_name(key));
    let raw = std::fs::read(&path).ok()?;
    let body = unwrap_source(&raw);
    let rest = body.strip_prefix(magic)?;
    Some(rest.to_vec())
}

#[cfg(windows)]
fn replace_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MoveFileExW};

    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain(std::iter::once(0)).collect() };
    let src_w = wide(src);
    let dst_w = wide(dst);
    // SAFETY: both slices are NUL-terminated UTF-16 paths valid for the duration of the call.
    let ok = unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), MOVEFILE_REPLACE_EXISTING) };
    if ok != 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

#[cfg(not(windows))]
fn replace_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::rename(src, dst)
}

/// 原子写入缓存条目（`.tmp.<pid>.<seq>` + 原子替换）；`max_bytes() == 0` 时不落盘。
pub fn write_bytes(scope: Scope<'_>, key: &str, magic: &[u8], payload: &[u8]) -> Result<PathBuf> {
    write_bytes_inner(scope, key, magic, payload, None)
}

/// 原子写入并绑定源路径（游戏目录或源封包路径）；当源路径被删除时可由 [`prune_stale`] / [`clear_for_path`] 自动清理。
pub fn write_bytes_for(scope: Scope<'_>, key: &str, magic: &[u8], payload: &[u8], source: &Path) -> Result<PathBuf> {
    write_bytes_inner(scope, key, magic, payload, Some(source))
}

fn write_bytes_inner(scope: Scope<'_>, key: &str, magic: &[u8], payload: &[u8], source: Option<&Path>) -> Result<PathBuf> {
    check_key(key)?;
    let folder = resolve_scope(scope)?;
    let dest = folder.join(entry_file_name(key));
    let limit = max_bytes();
    if limit == 0 {
        return Ok(dest);
    }
    crate::fsx::create_dir(&folder)?;
    let pid = std::process::id();
    let (mut file, tmp) = loop {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = folder.join(format!(".tmp.{pid}.{seq}"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => break (f, tmp),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(anyhow::Error::from(e).context(trf!("无法写入缓存 {}", "Cannot write cache {}", dest.display()))),
        }
    };
    let mut header_bytes = 0u64;
    let write_res = (|| -> std::io::Result<()> {
        if let Some(src_path) = source {
            let norm = normalize_source_path(src_path);
            let src = norm.as_bytes();
            if !src.is_empty()
                && src.len() <= MAX_SOURCE_BYTES
                && let Ok(len) = u32::try_from(src.len())
            {
                file.write_all(SOURCE_ENVELOPE_MAGIC)?;
                file.write_all(&len.to_le_bytes())?;
                file.write_all(src)?;
                header_bytes = (SOURCE_ENVELOPE_MAGIC.len() + 4 + src.len()) as u64;
            }
        }
        file.write_all(magic)?;
        file.write_all(payload)
    })();
    drop(file);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(anyhow::Error::from(e).context(trf!("无法写入缓存 {}", "Cannot write cache {}", dest.display())));
    }
    if let Err(e) = replace_file(&tmp, &dest) {
        let _ = std::fs::remove_file(&tmp);
        return Err(anyhow::Error::from(e).context(trf!("无法写入缓存 {}", "Cannot write cache {}", dest.display())));
    }
    let added = header_bytes.saturating_add(magic.len() as u64).saturating_add(payload.len() as u64);
    let acc = BYTES_WRITTEN_SINCE_PRUNE.fetch_add(added, Ordering::Relaxed).saturating_add(added);
    let writes = WRITES_SINCE_PRUNE.fetch_add(1, Ordering::Relaxed).saturating_add(1);
    let threshold = (limit / 8).clamp(1, 32 * 1024 * 1024);
    if (acc >= threshold && writes >= PRUNE_WRITE_INTERVAL) || acc >= limit {
        BYTES_WRITTEN_SINCE_PRUNE.store(0, Ordering::Relaxed);
        WRITES_SINCE_PRUNE.store(0, Ordering::Relaxed);
        let _ = prune(limit);
    }
    Ok(dest)
}

fn is_transient_name(name: &std::ffi::OsStr) -> bool {
    let s = name.to_string_lossy();
    s.starts_with(".tmp.") || s.starts_with(".probe.")
}

fn collect_entries(root: &Path) -> Result<Vec<(PathBuf, u64, SystemTime)>> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, u64, SystemTime)>) -> Result<()> {
        let rd = match std::fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(anyhow::Error::from(e).context(trf!("无法读取缓存目录 {}", "Cannot read cache directory {}", dir.display()))),
        };
        for entry in rd {
            let entry = entry.with_context(|| trf!("无法读取缓存目录 {}", "Cannot read cache directory {}", dir.display()))?;
            let path = entry.path();
            let ft = match entry.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };
            if ft.is_dir() {
                walk(&path, out)?;
            } else if ft.is_file() && !is_transient_name(&entry.file_name()) {
                let Ok(meta) = entry.metadata() else { continue };
                let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
                out.push((path, meta.len(), mtime));
            }
        }
        Ok(())
    }
    let mut entries = Vec::new();
    walk(root, &mut entries)?;
    Ok(entries)
}

fn remove_empty_subdirs(root: &Path, dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let p = entry.path();
        if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            remove_empty_subdirs(root, &p);
        }
    }
    if dir != root {
        let _ = std::fs::remove_dir(dir);
    }
}

/// 统计当前缓存根目录下的文件数和总字节数。
pub fn stats() -> Result<CacheStats> {
    let root = root_dir()?;
    let entries = collect_entries(&root)?;
    let bytes = entries.iter().fold(0u64, |acc, (_, len, _)| acc.saturating_add(*len));
    Ok(CacheStats { root, files: entries.len(), bytes })
}

/// 清理失效缓存：
/// 清除 `host/` 与 `engine/` 下记录的源路径（游戏目录或源封包）已从磁盘删除的孤儿缓存
/// （先确认盘符仍在线，拔掉外置盘不误删）。
pub fn prune_stale() -> Result<usize> {
    let root = root_dir()?;
    if !root.exists() {
        return Ok(0);
    }
    let mut removed = 0usize;
    let mut exists_memo = HashMap::new();
    for top in ["host", "engine"] {
        let dir = root.join(top);
        for (path, _, _) in collect_entries(&dir)? {
            if let Some(src) = read_envelope_source(&path)
                && source_is_missing(&src, &mut exists_memo)
                && std::fs::remove_file(&path).is_ok()
            {
                removed += 1;
            }
        }
    }
    remove_empty_subdirs(&root, &root);
    Ok(removed)
}

/// 清理绑定到指定目录或文件（及其子路径）的全部缓存条目；返回删除的文件数。
pub fn clear_for_path(target: &Path) -> Result<usize> {
    let root = root_dir()?;
    let mut removed = 0usize;
    for (path, _, _) in collect_entries(&root)? {
        if let Some(src) = read_envelope_source(&path)
            && path_is_under(&src, target)
            && std::fs::remove_file(&path).is_ok()
        {
            removed += 1;
        }
    }
    remove_empty_subdirs(&root, &root);
    Ok(removed)
}

/// 清理缓存直到总大小不超过 `max_bytes`：优先回收失效/已删除游戏的孤儿缓存，再按修改时间从旧到新淘汰；返回删除的文件数。
pub fn prune(max_bytes: u64) -> Result<usize> {
    let mut removed = prune_stale()?;
    let root = root_dir()?;
    let mut entries = collect_entries(&root)?;
    let mut total = entries.iter().fold(0u64, |acc, (_, len, _)| acc.saturating_add(*len));
    if total <= max_bytes {
        return Ok(removed);
    }
    entries.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));
    for (path, len, _) in entries {
        if total <= max_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
            removed += 1;
        }
    }
    remove_empty_subdirs(&root, &root);
    Ok(removed)
}

/// 清空指定作用域下的全部缓存文件；返回删除的文件数。
pub fn clear_scope(scope: Scope<'_>) -> Result<usize> {
    let root = root_dir()?;
    let folder = resolve_scope(scope)?;
    clear_dir(&root, &folder)
}

/// 清空单个引擎（`cache\engine\<engine>`）下的全部缓存文件；返回删除的文件数。
pub fn clear_engine(engine: &str) -> Result<usize> {
    check_engine_id(engine)?;
    let root = root_dir()?;
    let folder = root.join("engine").join(engine);
    clear_dir(&root, &folder)
}

fn clear_dir(root: &Path, folder: &Path) -> Result<usize> {
    let entries = collect_entries(folder)?;
    let mut removed = 0usize;
    for (path, _, _) in entries {
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    remove_empty_subdirs(root, folder);
    Ok(removed)
}

/// 清空当前缓存根目录下的全部缓存文件；返回删除的文件数。
pub fn clear() -> Result<usize> {
    let root = root_dir()?;
    let removed = clear_dir(&root, &root)?;
    BYTES_WRITTEN_SINCE_PRUNE.store(0, Ordering::Relaxed);
    WRITES_SINCE_PRUNE.store(0, Ordering::Relaxed);
    Ok(removed)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::sync::{Mutex, PoisonError};

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        prev_env: Option<std::ffi::OsString>,
        prev_max: u64,
        dir: PathBuf,
    }

    impl EnvGuard {
        fn new(tag: &str) -> Self {
            let lock = ENV_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
            let dir = std::env::temp_dir().join(format!("vnab-cache-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let prev_env = std::env::var_os(CACHE_DIR_ENV);
            let prev_max = max_bytes();
            // SAFETY: serialized by ENV_LOCK in single-process tests.
            unsafe { std::env::set_var(CACHE_DIR_ENV, &dir) };
            set_max_bytes(DEFAULT_MAX_BYTES);
            BYTES_WRITTEN_SINCE_PRUNE.store(0, Ordering::Relaxed);
            WRITES_SINCE_PRUNE.store(0, Ordering::Relaxed);
            Self { _lock: lock, prev_env, prev_max, dir }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            set_max_bytes(self.prev_max);
            // SAFETY: serialized by ENV_LOCK in single-process tests.
            unsafe {
                match &self.prev_env {
                    Some(v) => std::env::set_var(CACHE_DIR_ENV, v),
                    None => std::env::remove_var(CACHE_DIR_ENV),
                }
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn stamp_determinism_and_file_invalidation() {
        let g = EnvGuard::new("stamp");
        std::fs::create_dir_all(&g.dir).unwrap();
        let sample = g.dir.join("sample.dat");
        std::fs::write(&sample, b"abc").unwrap();

        let mut s1 = Stamp::new("names", 1);
        s1.str("hello").bool(true).u64(42).path(&sample);
        assert!(s1.file(&sample));
        assert!(s1.module());
        let h1 = s1.finish_hex();
        assert_eq!(h1.len(), 16);
        assert!(h1.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));

        let mut s2 = Stamp::new("names", 1);
        s2.str("hello").bool(true).u64(42).path(&sample);
        assert!(s2.file(&sample));
        assert!(s2.module());
        assert_eq!(h1, s2.finish_hex());

        // 版本号或布尔值不同会改变指纹。
        let mut s3 = Stamp::new("names", 2);
        s3.str("hello").bool(true).u64(42).path(&sample);
        assert!(s3.file(&sample));
        assert!(s3.module());
        assert_ne!(h1, s3.finish_hex());

        // 文件长度变化会使指纹失效。
        std::fs::write(&sample, b"abcdef").unwrap();
        let mut s4 = Stamp::new("names", 1);
        s4.str("hello").bool(true).u64(42).path(&sample);
        assert!(s4.file(&sample));
        assert!(s4.module());
        assert_ne!(h1, s4.finish_hex());

        // 文件不存在时返回 false。
        let mut missing = Stamp::new("names", 1);
        assert!(!missing.file(&g.dir.join("does_not_exist.dat")));
    }

    #[test]
    fn write_read_magic_and_noop_zero_limit() {
        let g = EnvGuard::new("rw");
        assert_eq!(root_dir().unwrap(), g.dir);
        let host_scope = Scope::host("sub/ns");
        let ns_dir = dir(host_scope).unwrap();
        assert!(ns_dir.is_dir());
        assert_eq!(ns_dir, g.dir.join("host").join("sub").join("ns"));

        let engine_scope = Scope::engine("demo", kind::INDEX);
        assert_eq!(dir(engine_scope).unwrap(), g.dir.join("engine").join("demo").join("index"));

        let magic = b"VNAB1";
        let key = Stamp::for_scope(host_scope, 1).str("k").finish_hex();
        let written = write_bytes(host_scope, &key, magic, b"payload-123").unwrap();
        assert!(written.is_file());
        assert_eq!(read_bytes(host_scope, &key, magic).as_deref(), Some(&b"payload-123"[..]));
        // 魔数不匹配时返回 None。
        assert_eq!(read_bytes(host_scope, &key, b"WRONG"), None);
        // 原子覆盖写入应正常生效。
        write_bytes(host_scope, &key, magic, b"updated").unwrap();
        assert_eq!(read_bytes(host_scope, &key, magic).as_deref(), Some(&b"updated"[..]));

        // max_bytes() == 0 时 write_bytes 为空操作。
        set_max_bytes(0);
        let key2 = Stamp::for_scope(host_scope, 1).str("k2").finish_hex();
        let skipped = write_bytes(host_scope, &key2, magic, b"nope").unwrap();
        assert!(!skipped.exists());
        assert_eq!(read_bytes(host_scope, &key2, magic), None);

        // 非法作用域与非法键应被拒绝。
        assert!(dir(Scope::host("")).is_err());
        assert!(dir(Scope::host("../escape")).is_err());
        assert!(dir(Scope::host("/abs")).is_err());
        assert!(dir(Scope::engine("", kind::INDEX)).is_err());
        assert!(dir(Scope::engine("BadId", kind::INDEX)).is_err());
        assert!(dir(Scope::engine("a/b", kind::INDEX)).is_err());
        assert!(dir(Scope::engine("demo", "")).is_err());
        assert!(write_bytes(host_scope, ".hidden", magic, b"x").is_err());
        assert!(write_bytes(host_scope, "a/b", magic, b"x").is_err());
    }

    #[test]
    fn stats_prune_and_clear() {
        let g = EnvGuard::new("prune");
        let magic = b"MG";
        let pool = Scope::host("pool");
        let p1 = write_bytes(pool, "entry_a", magic, &[1u8; 60]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(25));
        let p2 = write_bytes(pool, "entry_b", magic, &[2u8; 60]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(25));
        let p3 = write_bytes(pool, "entry_c", magic, &[3u8; 60]).unwrap();

        let st = stats().unwrap();
        assert_eq!(st.root, g.dir);
        assert_eq!(st.files, 3);
        assert_eq!(st.bytes, 3 * 62);

        // 裁剪至最多保留 130 字节（2 条共 124 字节）：最旧的 `entry_a` 应被淘汰。
        let removed = prune(130).unwrap();
        assert_eq!(removed, 1);
        assert!(!p1.exists());
        assert!(p2.exists() && p3.exists());
        assert_eq!(stats().unwrap().files, 2);

        // 按引擎作用域清理仅移除该引擎的桶，不影响宿主缓存。
        let eng_idx = Scope::engine("demo", kind::INDEX);
        let eng_gal = Scope::engine("demo", kind::GALLERY);
        let other = Scope::engine("other", kind::INDEX);
        write_bytes(eng_idx, "i1", magic, b"abc").unwrap();
        write_bytes(eng_gal, "g1", magic, b"def").unwrap();
        let kept = write_bytes(other, "o1", magic, b"ghi").unwrap();
        assert_eq!(clear_engine("demo").unwrap(), 2);
        assert!(!g.dir.join("engine").join("demo").exists());
        assert!(kept.is_file());
        assert!(p2.is_file() && p3.is_file());

        // clear 应清空剩余全部缓存。
        let cleared = clear().unwrap();
        assert_eq!(cleared, 3);
        let empty = stats().unwrap();
        assert_eq!((empty.files, empty.bytes), (0, 0));
    }

    #[test]
    fn source_bound_prune_stale_and_clear_for_path() {
        let g = EnvGuard::new("stale");
        let magic = b"MG";
        let work = std::env::temp_dir().join(format!("vnab-cache-src-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        let game_a = work.join("GameA");
        let game_a2 = work.join("GameA2");
        let arc_a = game_a.join("data.arc");
        let arc_a2 = game_a2.join("data.arc");
        std::fs::create_dir_all(&game_a).unwrap();
        std::fs::create_dir_all(&game_a2).unwrap();
        std::fs::write(&arc_a, b"a").unwrap();
        std::fs::write(&arc_a2, b"a2").unwrap();

        let eng_idx = Scope::engine("demo", kind::INDEX);
        let host_view = Scope::host("viewer");
        let p_a_arc = write_bytes_for(eng_idx, "a_arc", magic, b"idx-a", &arc_a).unwrap();
        let p_a_view = write_bytes_for(host_view, "a_view", magic, b"view-a", &game_a).unwrap();
        let p_a2_arc = write_bytes_for(eng_idx, "a2_arc", magic, b"idx-a2", &arc_a2).unwrap();
        let p_unowned = write_bytes(host_view, "shared", magic, b"keep-me").unwrap();

        // 绑定源路径的缓存条目应能经 read_bytes 正常往返读取。
        assert_eq!(read_bytes(eng_idx, "a_arc", magic).as_deref(), Some(&b"idx-a"[..]));
        assert_eq!(read_bytes(host_view, "a_view", magic).as_deref(), Some(&b"view-a"[..]));

        // 两个游戏均存在时，prune_stale 不删除有效条目，也不碰 `host/`、`engine/` 之外的外部目录。
        let external = g.dir.join("external_dir").join("keep.bin");
        std::fs::create_dir_all(external.parent().unwrap()).unwrap();
        std::fs::write(&external, b"user").unwrap();
        assert_eq!(prune_stale().unwrap(), 0);
        assert!(external.is_file());
        assert!(p_a_arc.is_file() && p_a_view.is_file() && p_a2_arc.is_file() && p_unowned.is_file());

        // 从磁盘删除 GameA 后，prune_stale 应同时清理其索引与查看器缓存，
        // 同时完整保留 GameA2 及无源归属的共享缓存。
        std::fs::remove_dir_all(&game_a).unwrap();
        assert_eq!(prune_stale().unwrap(), 2);
        assert!(!p_a_arc.exists() && !p_a_view.exists());
        assert!(p_a2_arc.is_file() && p_unowned.is_file());

        // clear_for_path 仅清理 GameA2，不影响无关路径或同前缀兄弟目录。
        assert_eq!(clear_for_path(&game_a2).unwrap(), 1);
        assert!(!p_a2_arc.exists());
        assert!(p_unowned.is_file());

        let _ = std::fs::remove_dir_all(&work);
    }
}
