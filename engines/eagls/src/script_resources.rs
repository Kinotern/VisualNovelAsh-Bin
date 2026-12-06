//! 供脚本导出与预览共用的只读资源目录缓存。

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::SystemTime;

use crate::crypt::Keys;
use crate::pak::{self, Archive};
use crate::resources::{Catalog, MOVIE_EXTS};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;

const CACHED_GAMES: usize = 4;
const CATALOG_CACHE_NS: vnab_core::cache::Scope<'static> = vnab_core::cache::Scope::engine("eagls", vnab_core::cache::kind::ANALYSIS);
const CATALOG_CACHE_MAGIC: &[u8; 8] = b"VEGLCAT2";

#[derive(PartialEq, Eq)]
struct Stamp {
    path: PathBuf,
    length: u64,
    modified: SystemTime,
}

struct Inventory {
    archives: Vec<PathBuf>,
    loose: Vec<PathBuf>,
    stamps: Vec<Stamp>,
}

struct Cached {
    root: PathBuf,
    keys: Keys,
    stamps: Vec<Stamp>,
    catalog: Arc<Catalog>,
}

fn catalog_cache_key(root: &Path, keys: &Keys, dirs: &[String; 3], inventory: &Inventory) -> String {
    let mut stamp = vnab_core::cache::Stamp::new("eagls-script-catalog", 1);
    stamp.module();
    stamp.path(root);
    stamp.bytes(&keys.index);
    stamp.bytes(&keys.data);
    for d in dirs {
        stamp.str(d);
    }
    stamp.u64(inventory.stamps.len() as u64);
    for s in &inventory.stamps {
        stamp.path(&s.path);
        stamp.u64(s.length);
        let nanos = match s.modified.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => i128::try_from(d.as_nanos()).unwrap_or(i128::MAX),
            Err(e) => -i128::try_from(e.duration().as_nanos()).unwrap_or(i128::MAX),
        };
        stamp.bytes(&nanos.to_le_bytes());
    }
    stamp.finish_hex()
}

/// 为并发预览请求构建并复用目录；任一源索引、PAK 或散资源
/// 发生增删、大小变更或修改时自动失效重建。
pub fn catalog(game: &crate::game::Game) -> Result<Arc<Catalog>> {
    let (root, work, keys) = (game.root.as_path(), game.work.as_path(), &game.keys);
    let dir = |c: crate::ini::Category| -> Result<String> {
        let Some(d) = game.loose_dir(c) else { return Ok(String::new()) };
        let rel = d.strip_prefix(&game.root).with_context(|| {
            trf!("散文件目录 {} 不在游戏目录 {} 下", "loose asset folder {} is outside game directory {}", d.display(), game.root.display())
        })?;
        Ok(rel.to_string_lossy().replace('\\', "/").to_lowercase())
    };
    let dirs = [dir(crate::ini::Category::Cg)?, dir(crate::ini::Category::Wave)?, dir(crate::ini::Category::Script)?];
    static CACHE: OnceLock<Mutex<VecDeque<Cached>>> = OnceLock::new();
    let root = root.canonicalize().with_context(|| trf!("定位游戏目录 {}", "Locate game directory {}", root.display()))?;
    let inventory = Inventory::read(&root, work, &dirs)?;
    {
        let mut cache = CACHE.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(index) = cache.iter().position(|old| old.root == root && old.keys == *keys && old.stamps == inventory.stamps && old.catalog.dirs == dirs)
            && let Some(current) = cache.remove(index)
        {
            let catalog = current.catalog.clone();
            cache.push_back(current);
            return Ok(catalog);
        }
    }

    let disk_key = catalog_cache_key(&root, keys, &dirs, &inventory);
    let current = if let Some(raw) = vnab_core::cache::read_bytes(CATALOG_CACHE_NS, &disk_key, CATALOG_CACHE_MAGIC)
        && let Some(cached) = Catalog::from_cache_bytes(&raw)
    {
        Arc::new(cached)
    } else {
        let built = build(&root, keys, &inventory, dirs.clone())?;
        // 若构建期间源文件发生变化，则不发布可能跨版本不一致的目录。
        ensure!(
            Inventory::read(&root, work, &dirs)?.stamps == inventory.stamps,
            "{}",
            tr!("资源文件在读取期间发生变化，请刷新后重试", "Resource files changed while being read. Refresh and try again.")
        );
        let _ = vnab_core::cache::write_bytes_for(CATALOG_CACHE_NS, &disk_key, CATALOG_CACHE_MAGIC, &built.to_cache_bytes(), &root);
        Arc::new(built)
    };

    let mut cache = CACHE.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(index) = cache.iter().position(|old| old.root == root && old.keys == *keys && old.stamps == inventory.stamps && old.catalog.dirs == dirs)
        && let Some(existing) = cache.remove(index)
    {
        let catalog = existing.catalog.clone();
        cache.push_back(existing);
        return Ok(catalog);
    }
    cache.retain(|old| old.root != root);
    cache.push_back(Cached { root, keys: keys.clone(), stamps: inventory.stamps, catalog: current.clone() });
    while cache.len() > CACHED_GAMES {
        cache.pop_front();
    }
    Ok(current)
}

impl Inventory {
    fn read(root: &Path, work: &Path, dirs: &[String; 3]) -> Result<Self> {
        let mut archives = crate::game::archives(root, Some(work))?;
        archives.sort();
        let mut stamps = Vec::new();
        for idx in &archives {
            stamp(idx, &mut stamps)?;
            let pak = pak::pak_of(idx).with_context(|| trf!("{} 缺少 PAK 文件", "{} is missing its PAK file", idx.display()))?;
            stamp(&pak, &mut stamps)?;
        }

        let work = work.canonicalize().unwrap_or_else(|_| work.to_owned());
        let mut loose = Vec::new();
        for entry in fs::read_dir(root).with_context(|| trf!("读取游戏目录 {}", "Read game directory {}", root.display()))? {
            let entry = entry?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)?;
            if excluded(&path, &metadata, &work) {
                continue;
            }
            if metadata.is_file() && asset(&path) {
                loose.push(path);
            } else if metadata.is_dir() && asset_dir(&entry.file_name().to_string_lossy(), dirs) {
                collect_loose(&path, &work, &mut loose)?;
            }
        }
        loose.sort();
        for path in &loose {
            stamp(path, &mut stamps)?;
        }
        Ok(Self { archives, loose, stamps })
    }
}

enum ArchiveScan {
    Unavailable(String, String),
    Opened { relative: String, entries: Vec<pak::Entry> },
}

fn build(root: &Path, keys: &Keys, inventory: &Inventory, dirs: [String; 3]) -> Result<Catalog> {
    let arc_scans: Vec<Result<ArchiveScan>> = inventory
        .archives
        .par_iter()
        .map(|idx| {
            let rel = relative(root, idx)?;
            let archive = match Archive::open(idx, &keys.index) {
                Ok(archive) => archive,
                Err(error) => return Ok(ArchiveScan::Unavailable(rel, format!("{error:#}"))),
            };
            Ok(ArchiveScan::Opened { relative: rel, entries: archive.index.entries })
        })
        .collect();

    let loose_scans: Vec<Result<(String, u64)>> = inventory
        .loose
        .par_iter()
        .map(|path| {
            let name = relative(root, path)?;
            let size = fs::metadata(path)?.len();
            Ok((name, size))
        })
        .collect();

    let mut catalog = Catalog::new();
    catalog.dirs = dirs;
    for scan in arc_scans {
        match scan? {
            ArchiveScan::Unavailable(rel, err) => catalog.add_unavailable(rel, err),
            ArchiveScan::Opened { relative, entries } => {
                catalog.add_archive(&relative, &entries);
            }
        }
    }
    for item in loose_scans {
        let (name, size) = item?;
        catalog.add_loose(&name, size);
    }
    Ok(catalog)
}

fn relative(root: &Path, path: &Path) -> Result<String> {
    Ok(path.strip_prefix(root)?.to_str().context(tr!("资源路径不是 Unicode", "The resource path is not Unicode"))?.replace('\\', "/"))
}

fn stamp(path: &Path, stamps: &mut Vec<Stamp>) -> Result<()> {
    let metadata = fs::metadata(path).with_context(|| trf!("读取资源元数据 {}", "Read resource metadata {}", path.display()))?;
    stamps.push(Stamp { path: path.to_owned(), length: metadata.len(), modified: metadata.modified()? });
    Ok(())
}

/// 引擎找散文件的目录：`EAGLS.INI` 的图片、声音、脚本目录（`dirs`），和影片目录 `Movie`（exe 里写死的，逆向笔记 F7）。
fn asset_dir(name: &str, dirs: &[String; 3]) -> bool {
    name.eq_ignore_ascii_case("Movie") || dirs.iter().any(|d| d.eq_ignore_ascii_case(name))
}

fn asset(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ["bmp", "gr", "wav", "ogg", "dat"].iter().chain(MOVIE_EXTS.iter()).any(|kind| ext.eq_ignore_ascii_case(kind)))
}

fn collect_loose(dir: &Path, work: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        if excluded(&path, &metadata, work) {
            continue;
        }
        if metadata.is_dir() {
            collect_loose(&path, work, files)?;
        } else if metadata.is_file() && asset(&path) {
            files.push(path);
        }
    }
    Ok(())
}

fn excluded(path: &Path, metadata: &fs::Metadata, work: &Path) -> bool {
    let name = path.file_name().map(|name| name.to_string_lossy());
    if path.starts_with(work) || name.is_some_and(|name| name.starts_with('.') || name.eq_ignore_ascii_case("Save")) || metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    false
}

#[cfg(test)]
#[path = "../test/script_resources.rs"]
mod tests;

#[cfg(test)]
#[path = "../test/resource_corpus.rs"]
mod corpus_tests;
