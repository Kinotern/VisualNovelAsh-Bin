//! 资源浏览的虚拟文件树：磁盘目录 → KIF 封包（.int）→ 封包里的成员（名字里的 `\` 当子目录）。
//!
//! 封包只在看到它的时候才打开，列表只读索引；条目内容在预览时才解码。游戏目录里的封包内存映射，
//! 别处的（如工作目录 archive\out 里回封出来的）读进内存，免得占着文件、之后回封时替换不了。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result};
use vnab_core::browse::{EngineLoc, Item, ItemKind, Loc, Tag};

use crate::game::OpenInt;

/// 打开的封包（成员名用所属游戏的文件名密钥解出）。
pub type OpenArchive = OpenInt;

/// 引擎自己的位置：封包里的目录、成员、虚拟文件夹。磁盘上的目录和文件（含封包本身）是 `Loc::Path`。
#[derive(Clone)]
pub enum CsLoc {
    /// 封包里的目录；`prefix` 不为空，以 `\` 结尾。
    ArcDir {
        arc: Arc<OpenArchive>,
        prefix: String,
    },
    Entry {
        arc: Arc<OpenArchive>,
        index: usize,
    },
}

impl CsLoc {
    pub fn arc(&self) -> &Arc<OpenArchive> {
        match self {
            CsLoc::ArcDir { arc, .. } | CsLoc::Entry { arc, .. } => arc,
        }
    }

    /// 包装成浏览模型的位置。
    pub fn loc(self) -> Loc {
        Loc::Engine(Arc::new(self))
    }

    /// 成员名（Entry）。
    pub fn member(&self) -> Option<&str> {
        match self {
            CsLoc::Entry { arc, index } => arc.archive.entries.get(*index).map(|e| e.name.as_str()),
            _ => None,
        }
    }
}

impl EngineLoc for CsLoc {
    fn key(&self) -> String {
        match self {
            CsLoc::ArcDir { arc, prefix } => format!("{}|{prefix}", arc.path.display()),
            CsLoc::Entry { arc, index } => crate::refs::member_key(&arc.path, *index),
        }
    }

    /// 封包文件改写过（大小或修改时间变了）就是新的键。
    fn cache_key(&self) -> String {
        let p = &self.arc().path;
        let stamp = std::fs::metadata(p).ok().map(|m| {
            let t = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
            format!("{}:{t}", m.len())
        });
        format!("{}@{}", self.key(), stamp.unwrap_or_default())
    }

    fn name(&self) -> String {
        let arc = self.arc();
        let base = arc.name();
        match self {
            CsLoc::ArcDir { prefix, .. } => format!("{base}\\{}", prefix.trim_end_matches('\\')),
            CsLoc::Entry { .. } => format!("{base}\\{}", self.member().unwrap_or_default()),
        }
    }

    fn file_name(&self) -> String {
        match self {
            CsLoc::ArcDir { prefix, .. } => prefix.trim_end_matches('\\').rsplit('\\').next().unwrap_or_default().to_owned(),
            CsLoc::Entry { .. } => self.member().unwrap_or_default().rsplit('\\').next().unwrap_or_default().to_owned(),
        }
    }

    fn is_container(&self) -> bool {
        !matches!(self, CsLoc::Entry { .. })
    }

    fn game_root(&self) -> Option<PathBuf> {
        self.arc().owner.clone()
    }

    fn read(&self) -> Result<Vec<u8>> {
        match self {
            CsLoc::Entry { arc, index } => arc.read(*index),
            CsLoc::ArcDir { .. } => anyhow::bail!("{}", tr!("这是目录", "This is a folder")),
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// 封包成员的流式读取（影片用）：按位置解密需要的那几块，不整份读进内存。
pub struct MemberStream {
    pub arc: Arc<OpenArchive>,
    pub index: usize,
    pub pos: u64,
}

impl std::io::Read for MemberStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.arc.archive.read_at(self.arc.bytes(), self.index, self.pos, buf).map_err(std::io::Error::other)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl std::io::Seek for MemberStream {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        let len = self.arc.archive.entries.get(self.index).map_or(0, |e| u64::from(e.size));
        let target = match to {
            std::io::SeekFrom::Start(p) => Some(p),
            std::io::SeekFrom::End(d) => len.checked_add_signed(d),
            std::io::SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = target.ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before start"))?;
        Ok(self.pos)
    }
}

type CachedArchive = (Arc<OpenArchive>, u64, Option<std::time::SystemTime>);

/// 一个游戏的打开过的封包的缓存（只缓存看过的）。文件名密钥是这个游戏的（工作目录 archive\out 里的封包也用它）。
pub struct Vfs {
    root: PathBuf,
    archives: Mutex<HashMap<PathBuf, CachedArchive>>,
}

fn mtime(meta: &std::fs::Metadata) -> i64 {
    meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64)
}

/// 磁盘上的 KIF 封包（按文件头认）。读不了的在列表里当普通文件，打开时会报错。
pub fn is_archive(path: &Path) -> bool {
    path.is_file() && crate::game::is_kif(path).unwrap_or(false)
}

impl Vfs {
    pub fn new(root: &Path) -> Self {
        Self { root: root.to_path_buf(), archives: Mutex::default() }
    }

    /// 放开打开过的封包（文件可能被工具改写过）。
    pub fn forget(&self) {
        self.archives.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    pub fn open_archive(&self, path: &Path) -> Result<Arc<OpenArchive>> {
        let key = crate::int::game_key(&self.root)?;
        self.open_archive_with_key(path, key)
    }

    /// 复用缓存打开封包（带调用方已知的 `key`）；打开本身在锁外执行，支持 `rayon` 并行调用。
    pub fn open_archive_with_key(&self, path: &Path, key: Option<crate::int::NameKey>) -> Result<Arc<OpenArchive>> {
        let stamp = std::fs::metadata(path).ok().map(|m| (m.len(), m.modified().ok()));
        if let Some((a, len, mod_time)) = self.archives.lock().unwrap_or_else(PoisonError::into_inner).get(path) {
            // 文件长度或修改时间变了就重开。
            if stamp == Some((*len, *mod_time)) && (key.is_none() || a.archive.key == key || a.archive.seed.is_none()) {
                return Ok(a.clone());
            }
        }
        let in_game = path.parent() == Some(self.root.as_path());
        let mut a = if in_game { OpenInt::open(path, key)? } else { OpenInt::load(path, key)? };
        a.owner = Some(self.root.clone());
        let a = Arc::new(a);
        let (len, mod_time) = stamp.unwrap_or((a.bytes().len() as u64, None));
        self.archives.lock().unwrap_or_else(PoisonError::into_inner).insert(path.to_path_buf(), (a.clone(), len, mod_time));
        Ok(a)
    }

    /// 磁盘目录的子项：目录在前，再按名字排序。只看 .int 的文件头（一目录上万张 PNG 时不逐个打开）。
    pub fn dir_children(&self, p: &Path) -> Result<Vec<Item>> {
        let mut items = Vec::new();
        for e in std::fs::read_dir(p).with_context(|| trf!("无法读取 {}", "Cannot read {}", p.display()))? {
            let e = e.with_context(|| trf!("无法读取 {}", "Cannot read {}", p.display()))?;
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            let meta = e.metadata().with_context(|| trf!("无法读取 {}", "Cannot read {}", path.display()))?;
            if meta.is_dir() {
                items.push(Item { name, kind: ItemKind::Dir, size: 0, count: None, time: mtime(&meta), loc: Loc::Path(path), tag: Tag::default() });
            } else {
                let sniff = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("int"));
                let kind = if sniff && (is_archive(&path) || super::evb::probe(&path)) { ItemKind::Archive } else { ItemKind::File };
                items.push(Item { name, kind, size: meta.len(), count: None, time: mtime(&meta), loc: Loc::Path(path), tag: Tag::default() });
            }
        }
        items.sort_by(|a, b| (a.kind != ItemKind::Dir).cmp(&(b.kind != ItemKind::Dir)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        Ok(items)
    }
}

/// 游戏目录的 startup.xml（config\startup.xml，或 config.int 里的那份），按目录缓存。
pub fn vpath_table(root: &Path) -> Result<Arc<crate::vpath::Table>> {
    static CACHE: Mutex<Option<HashMap<PathBuf, Arc<crate::vpath::Table>>>> = Mutex::new(None);
    if let Some(t) = CACHE.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(HashMap::new).get(root) {
        return Ok(t.clone());
    }
    let t = Arc::new(crate::game::load_vpaths(root)?);
    CACHE.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(HashMap::new).insert(root.to_path_buf(), t.clone());
    Ok(t)
}

/// 引擎认的虚拟路径（`image:bg01a_111`）：游戏封包的成员，或类别散文件目录里的文件；别的是 None。
pub fn vpath_of(loc: &Loc, root: &Path, table: &crate::vpath::Table) -> Option<String> {
    match loc {
        Loc::Engine(_) => {
            let c = loc.engine::<CsLoc>()?;
            let arc = c.arc();
            if arc.path.parent() != Some(root) {
                return None;
            }
            let member = c.member()?;
            table.name_of(&arc.name(), member).or_else(|| list_vpath(root, table, &arc.path, member))
        }
        Loc::Path(p) if p.is_file() => table.name_of_loose(&p.strip_prefix(root).ok()?.to_string_lossy()),
        Loc::Path(_) => None,
    }
}

/// 清单里的封包与虚拟子目录按游戏缓存；成员打标时不反复读 `.lst` 和封包头。
fn list_vpath(root: &Path, table: &crate::vpath::Table, archive: &Path, member: &str) -> Option<String> {
    type Mapping = (PathBuf, usize, String);
    static LISTS: Mutex<Option<HashMap<PathBuf, Vec<Mapping>>>> = Mutex::new(None);
    let mut cache = LISTS.lock().unwrap_or_else(PoisonError::into_inner);
    let refs = cache.get_or_insert_with(HashMap::new).entry(root.to_path_buf()).or_insert_with(|| {
        table
            .categories
            .iter()
            .enumerate()
            .filter(|(_, cat)| cat.int.to_ascii_lowercase().ends_with(".lst"))
            .flat_map(|(idx, cat)| crate::game::category_archives(root, cat).unwrap_or_default().into_iter().map(move |(prefix, path)| (path, idx, prefix)))
            .collect()
    });
    let (_, idx, prefix) = refs.iter().find(|(path, _, _)| path == archive)?;
    let cat = table.categories.get(*idx)?;
    Some(format!("{}:{prefix}{}", cat.name, cat.short(member)))
}

/// 封包里 `prefix` 这一层：直接的条目，以及名字里还有 `\` 的归成子目录。
pub fn arc_children(arc: &Arc<OpenArchive>, prefix: &str) -> Vec<Item> {
    let mut dirs: Vec<(String, usize)> = Vec::new();
    let mut dir_index: HashMap<&str, usize> = HashMap::new();
    let mut files = Vec::new();
    for (i, e) in arc.archive.entries.iter().enumerate() {
        let Some(rest) = e.name.strip_prefix(prefix) else { continue };
        match rest.split_once('\\') {
            Some((dir, _)) => match dir_index.get(dir) {
                Some(&idx) => dirs[idx].1 += 1,
                None => {
                    dir_index.insert(dir, dirs.len());
                    dirs.push((dir.to_owned(), 1));
                }
            },
            None => files.push(Item {
                name: rest.to_owned(),
                kind: ItemKind::File,
                size: u64::from(e.size),
                count: None,
                time: 0,
                loc: CsLoc::Entry { arc: arc.clone(), index: i }.loc(),
                tag: Tag::default(),
            }),
        }
    }
    let mut out: Vec<Item> = dirs
        .into_iter()
        .map(|(d, n)| Item {
            name: d.clone(),
            kind: ItemKind::Dir,
            size: 0,
            count: Some(n),
            time: 0,
            loc: CsLoc::ArcDir { arc: arc.clone(), prefix: format!("{prefix}{d}\\") }.loc(),
            tag: Tag::default(),
        })
        .collect();
    out.extend(files);
    out
}
