//! 虚拟文件树：磁盘目录 → LINK 封包 → 封包里的条目（名字里的 `\` 当子目录），以及封包里按图库 / 名字分出的
//! 虚拟文件夹。
//!
//! 封包用内存映射打开，只在看到它的时候才打开，列表只读索引；条目内容在预览时才解码。

use std::any::Any;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use anyhow::{Context, Result, bail};
use memmap2::Mmap;
use vnab_core::browse::{EngineLoc, Item, ItemKind, Loc, Media, Tag};

use super::groups::Node;
use crate::link::Archive;

/// 封包路径的缓存键（统一用 `\` 并小写，Windows 不分大小写）。
pub(super) fn path_key(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_lowercase()
}

/// 打开的封包：映射 + 索引 + 解密用的密钥（同目录 params.dat 里的；解不开时保留报错原因）。
pub struct OpenArchive {
    pub path: PathBuf,
    stem: String,
    arc_colon: String,
    path_key: String,
    map: Mmap,
    pub archive: Archive,
    key: std::result::Result<Option<Arc<[u8]>>, String>,
    /// 所属游戏目录（params.dat 所在的那一层）。
    root: Option<PathBuf>,
    /// 按资源名查成员的索引（第一次查找时建并缓存）。
    res_index: OnceLock<crate::res::Index>,
}

impl OpenArchive {
    pub fn read(&self, index: usize) -> Result<Vec<u8>> {
        let e = self.archive.entries.get(index).context(tr!("没有这个条目", "No such entry"))?;
        let payload = self.archive.payload(&self.map, e);
        let key = if e.is_keyed(self.archive.version) {
            match &self.key {
                Ok(k) => k.as_deref(),
                Err(err) => bail!("{err}"),
            }
        } else {
            None
        };
        e.decode(payload, self.archive.version, key).with_context(|| trf!("解码 {} 失败", "Failed to decode {}", e.name))
    }

    /// 按引擎的资源引用（`封包:\成员` / `标题.封包`）查找本封包里的成员下标（索引按封包缓存）。
    pub fn resolve(&self, reference: &str) -> Option<usize> {
        let idx = self.res_index.get_or_init(|| {
            let mut index = crate::res::Index::default();
            index.add(0, self.stem(), self.archive.entries.iter().map(|e| e.name.as_str()));
            index
        });
        idx.resolve(reference).map(|(_, i)| i)
    }

    /// 封包名（不带 `.arc`，小写），资源名 `封包:\名字` 的前半（打开时缓存）。
    pub fn stem(&self) -> &str {
        &self.stem
    }

    /// `封包:`（小写，打开时缓存，用于快速查引用表）。
    pub fn arc_colon(&self) -> &str {
        &self.arc_colon
    }

    /// 规范化封包路径键（打开时缓存，用于查虚拟树缓存）。
    pub fn path_key(&self) -> &str {
        &self.path_key
    }

    /// 条目名（封包里的完整名字）。
    pub fn entry_name(&self, index: usize) -> &str {
        self.archive.entries.get(index).map_or("", |e| e.name.as_str())
    }

    /// 未压缩未加密条目的原始头部切片（最多 `max` 字节），用于按内容魔数识别，不解码整份条目。
    pub fn payload_head(&self, index: usize, max: usize) -> Option<&[u8]> {
        let e = self.archive.entries.get(index)?;
        if e.flags != 0 {
            return None;
        }
        let p = self.archive.payload(&self.map, e);
        Some(&p[..p.len().min(max)])
    }

    /// 封包文件字节数（来自已建立的映射，无需再查元数据）。
    pub fn file_len(&self) -> u64 {
        self.map.len() as u64
    }

    /// 音频包：成员全是 OGG / WAV（直接看已映射的载荷开头，遇到首个非音频条目即返回 `false`）。
    pub fn is_audio(&self) -> bool {
        !self.archive.entries.is_empty() && self.archive.entries.iter().all(|e| crate::link::is_audio_payload(self.archive.payload(&self.map, e)))
    }
}

/// 封包里的位置。
#[derive(Clone)]
pub enum ArcLoc {
    /// 封包里的目录；`prefix` 以 `\` 结尾（封包根直接用磁盘路径表示）。
    Dir {
        arc: Arc<OpenArchive>,
        prefix: String,
    },
    Entry {
        arc: Arc<OpenArchive>,
        index: usize,
    },
    /// 虚拟文件夹（封包本身没有这个目录）；`path` 是一路的文件夹名（唯一键用）。
    Group {
        arc: Arc<OpenArchive>,
        node: Arc<Node>,
        path: String,
    },
}

impl ArcLoc {
    pub fn arc(&self) -> &Arc<OpenArchive> {
        match self {
            ArcLoc::Dir { arc, .. } | ArcLoc::Entry { arc, .. } | ArcLoc::Group { arc, .. } => arc,
        }
    }

    pub fn loc(self) -> Loc {
        Loc::Engine(Arc::new(self))
    }
}

impl EngineLoc for ArcLoc {
    fn key(&self) -> String {
        match self {
            ArcLoc::Dir { arc, prefix } => format!("{}|{prefix}", arc.path.display()),
            ArcLoc::Entry { arc, index } => format!("{}#{index}", arc.path.display()),
            ArcLoc::Group { arc, path, .. } => format!("{}|group|{path}", arc.path.display()),
        }
    }

    fn cache_key(&self) -> String {
        // 封包被改写后成员表也变了：带上封包的大小和修改时间。取不到时每次都不一样（不用缓存）。
        match crate::cache::stamp(&self.arc().path) {
            Some((size, time)) => format!("{}@{size}:{time}", self.key()),
            None => {
                static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                format!("{}@?{}", self.key(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
            }
        }
    }

    fn name(&self) -> String {
        let arc = self.arc().path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        match self {
            ArcLoc::Dir { prefix, .. } => format!("{arc}\\{}", prefix.trim_end_matches('\\')),
            ArcLoc::Entry { arc: a, index } => format!("{arc}\\{}", a.entry_name(*index)),
            ArcLoc::Group { path, .. } => format!("{arc}{}", path.replace('/', "\\")),
        }
    }

    fn file_name(&self) -> String {
        match self {
            ArcLoc::Dir { prefix, .. } => prefix.trim_end_matches('\\').rsplit('\\').next().unwrap_or_default().to_owned(),
            ArcLoc::Entry { arc, index } => arc.entry_name(*index).rsplit('\\').next().unwrap_or_default().to_owned(),
            ArcLoc::Group { node, .. } => node.label(),
        }
    }

    fn is_container(&self) -> bool {
        !matches!(self, ArcLoc::Entry { .. })
    }

    fn game_root(&self) -> Option<PathBuf> {
        self.arc().root.clone()
    }

    fn read(&self) -> Result<Vec<u8>> {
        match self {
            ArcLoc::Entry { arc, index } => arc.read(*index),
            ArcLoc::Dir { .. } | ArcLoc::Group { .. } => anyhow::bail!(tr!("这是目录", "This is a folder")),
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

type CachedArchive = (Option<(u64, u64)>, Arc<OpenArchive>);

/// 打开过的封包缓存（只缓存看过的；按文件大小与修改时间校验，磁盘文件改动后自动重开）。
#[derive(Default)]
pub struct Vfs {
    archives: Mutex<HashMap<String, CachedArchive>>,
}

fn mtime(meta: &std::fs::Metadata) -> i64 {
    meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// 封包里的时间（年月日时分秒）→ 可比较的数。
fn stamp(t: &crate::link::Timestamp) -> i64 {
    ((((i64::from(t.year) * 12 + i64::from(t.month)) * 31 + i64::from(t.day)) * 24 + i64::from(t.hour)) * 60 + i64::from(t.minute)) * 60 + i64::from(t.second)
}

/// 磁盘上的 LINK 封包（按文件头认；读不了的当普通文件，打开时会报出原因）。
pub fn is_archive(path: &Path) -> bool {
    path.is_file() && crate::cmd::game::is_link(path).unwrap_or(false)
}

impl Vfs {
    /// 打开（并缓存）一个封包；`root` 是所属游戏目录，`key` 是它的封包密钥（或读取密钥失败的原因）。
    pub fn open_archive(&self, path: &Path, root: Option<&Path>, key: std::result::Result<Option<Arc<[u8]>>, String>) -> Result<Arc<OpenArchive>> {
        let k = path_key(path);
        let cur = crate::cache::stamp(path);
        if let Some((cached, a)) = self.archives.lock().unwrap_or_else(PoisonError::into_inner).get(&k)
            && cur.is_some()
            && *cached == cur
        {
            return Ok(a.clone());
        }
        let file = std::fs::File::open(path).with_context(|| trf!("无法打开 {}", "Cannot open {}", path.display()))?;
        // SAFETY: read-only mapping; the game directory is read-only and never modified during browsing.
        let map = unsafe { Mmap::map(&file) }.with_context(|| trf!("映射 {} 失败", "Cannot map {}", path.display()))?;
        // 被截断的封包照样打开，列出前面完整的成员；优先读取本地索引缓存（cache/engine/params/index）。
        let archive = match crate::cache::load_archive(path, map.len()) {
            Some(a) => a,
            None => {
                let a = Archive::parse_partial(&map).with_context(|| trf!("解析 {} 失败", "Cannot parse {}", path.display()))?;
                crate::cache::store_archive(path, &a);
                a
            }
        };
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
        let arc_colon = format!("{stem}:");
        let a = Arc::new(OpenArchive {
            path: path.to_path_buf(),
            stem,
            arc_colon,
            path_key: k.clone(),
            map,
            archive,
            key,
            root: root.map(Path::to_path_buf),
            res_index: OnceLock::new(),
        });
        self.archives.lock().unwrap_or_else(PoisonError::into_inner).insert(k, (cur, a.clone()));
        Ok(a)
    }

    /// 丢掉缓存（刷新时：文件可能换过了）。
    pub fn forget(&self) {
        self.archives.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }
}

/// 磁盘目录：目录在前，再按名字排序。只看 .arc 和没有扩展名的文件头（一目录上万张 PNG 时不逐个打开）。
pub fn dir_children(p: &Path) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    for path in crate::cmd::game::entries(p)? {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let meta = std::fs::metadata(&path).with_context(|| trf!("无法读取 {}", "Cannot read {}", path.display()))?;
        if meta.is_dir() {
            items.push(Item { name, kind: ItemKind::Dir, size: 0, count: None, time: mtime(&meta), loc: Loc::Path(path), tag: Tag::default() });
        } else {
            let sniff = path.extension().is_none_or(|x| x.eq_ignore_ascii_case("arc"));
            let kind = if sniff && is_archive(&path) { ItemKind::Archive } else { ItemKind::File };
            let tag = if kind == ItemKind::File { Tag::media(media_of(&name)) } else { Tag::default() };
            items.push(Item { name, kind, size: meta.len(), count: None, time: mtime(&meta), loc: Loc::Path(path), tag });
        }
    }
    items.sort_by(|a, b| (a.kind != ItemKind::Dir).cmp(&(b.kind != ItemKind::Dir)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(items)
}

pub fn entry_item(arc: &Arc<OpenArchive>, i: usize, name: String) -> Item {
    let (size, time) = arc.archive.entries.get(i).map_or((0, 0), |e| (e.len as u64, stamp(&e.time)));
    let tag = Tag::media(media_of(&name));
    Item { name, kind: ItemKind::File, size, count: None, time, loc: ArcLoc::Entry { arc: arc.clone(), index: i }.loc(), tag }
}

/// 虚拟文件夹 `node` 里的东西：子文件夹和直接的成员。
pub fn group_children(arc: &Arc<OpenArchive>, node: &Arc<Node>, path: &str) -> Vec<Item> {
    let mut out: Vec<Item> = node
        .folders
        .iter()
        .map(|f| {
            let label = f.label();
            Item {
                name: label.clone(),
                kind: ItemKind::Group,
                size: 0,
                count: Some(f.count()),
                time: 0,
                loc: ArcLoc::Group { arc: arc.clone(), node: f.clone(), path: format!("{path}/{label}") }.loc(),
                tag: Tag::default(),
            }
        })
        .collect();
    out.extend(node.members.iter().map(|&i| entry_item(arc, i, arc.entry_name(i).to_owned())));
    out
}

/// 封包里 `prefix` 这一层：直接的条目，以及名字里还有 `\` 的归成子目录。
pub fn arc_children(arc: &Arc<OpenArchive>, prefix: &str) -> Vec<Item> {
    let mut dirs: Vec<(String, usize)> = Vec::new();
    let mut dir_idx: HashMap<&str, usize> = HashMap::new();
    let mut files = Vec::new();
    for (i, e) in arc.archive.entries.iter().enumerate() {
        let Some(rest) = e.name.strip_prefix(prefix) else { continue };
        match rest.split_once('\\') {
            Some((dir, _)) => match dir_idx.get(dir) {
                Some(&k) => dirs[k].1 += 1,
                None => {
                    dir_idx.insert(dir, dirs.len());
                    dirs.push((dir.to_owned(), 1));
                }
            },
            None => files.push(entry_item(arc, i, rest.to_owned())),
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
            loc: ArcLoc::Dir { arc: arc.clone(), prefix: format!("{prefix}{d}\\") }.loc(),
            tag: Tag::default(),
        })
        .collect();
    out.extend(files);
    out
}

/// 列表里的内容种类：按引擎在封包里的命名（扩展名）和引擎认的固定文件名给（菜单用它给“导出为 PNG / WAV / 文本”；
/// 预览照旧按文件头认）。图：BMP、AP 系、AN / PL 动画（.alp .anm .plt …）、PNG；声音：OGG、WAV；影片：.mpg 等；
/// 脚本：.scr；数据：params.dat、message.dat、存档 / 系统数据；文本：.txt .toml .ini …；程序：.exe .dll。
pub fn media_of(name: &str) -> Media {
    let file = name.rsplit(['\\', '/']).next().unwrap_or(name).to_lowercase();
    if crate::cmd::save::save_kind(&file).is_some() || super::DATA_FILES.contains(&file.as_str()) {
        return Media::Data;
    }
    match file.rsplit_once('.').map_or("", |(_, e)| e) {
        _ if super::tools::is_image_name(&file) => Media::Image,
        "png" => Media::Image,
        "ogg" | "wav" => Media::Audio,
        "mpg" | "mpeg" | "wmv" | "avi" | "ymv" | "mp4" | "ogv" => Media::Video,
        "scr" => Media::Script,
        "txt" | "toml" | "ini" | "cfg" | "csv" | "log" | "md" | "htm" | "html" => Media::Text,
        "exe" | "dll" => Media::Binary,
        _ => Media::Unknown,
    }
}
