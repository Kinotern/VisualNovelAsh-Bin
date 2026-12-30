//! 浏览用的位置：封包里的目录（成员名里的 `\`）、成员，和合并后的虚拟路径。
//! `ysbin` 里的脚本按 `yst_list.ybn` 里的源文件路径列（见 [`crate::game::Sources`]）。

use std::any::Any;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use vnab_core::browse::{EngineLoc, Item, ItemKind, Loc, Media, Tag};

use crate::game::{self, Game, ext_of};
use crate::ypf::Archive;

/// 一个封包。游戏自己的一直开着（内存映射）；别处的（如 archive\out 里回封出来的）每次用到才打开，
/// 免得占着文件、之后回封时替换不了。
#[derive(Clone)]
pub struct ArcRef {
    pub path: PathBuf,
    pub root: PathBuf,
    pub kept: Option<Arc<Archive>>,
}

impl ArcRef {
    pub fn open(&self) -> Result<Arc<Archive>> {
        match &self.kept {
            Some(a) => Ok(a.clone()),
            None => Ok(Arc::new(Archive::open(&self.path)?)),
        }
    }

    pub fn name(&self) -> String {
        game::file_name(&self.path)
    }
}

/// 引擎自己的位置。
pub enum YurisLoc {
    /// 封包里的目录（`dir` 以 `\` 分隔，不带结尾的 `\`）。
    Dir { arc: ArcRef, dir: String },
    /// 封包成员：`name` 是封包里的名字，`shown` 是显示的路径（脚本是源文件路径）。
    Entry { arc: ArcRef, index: usize, name: String, shown: String },
    /// 虚拟路径里的目录（空 = 根）。
    Vfs { game: Arc<Game>, dir: String },
}

impl EngineLoc for YurisLoc {
    fn key(&self) -> String {
        match self {
            YurisLoc::Dir { arc, dir } => format!("{}|{dir}\\", arc.path.display()),
            YurisLoc::Entry { arc, index, name, .. } => format!("{}|{index}|{name}", arc.path.display()),
            YurisLoc::Vfs { game, dir } => format!("{}|vfs|{dir}", game.root.display()),
        }
    }

    fn cache_key(&self) -> String {
        match self {
            YurisLoc::Entry { arc, .. } => {
                let t = std::fs::metadata(&arc.path).and_then(|m| m.modified()).ok();
                let t = t.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
                format!("{}@{t}", self.key())
            }
            _ => self.key(),
        }
    }

    fn name(&self) -> String {
        match self {
            YurisLoc::Dir { arc, dir } => format!("{}\\{dir}", arc.name()),
            YurisLoc::Entry { arc, shown, .. } => format!("{}\\{shown}", arc.name()),
            YurisLoc::Vfs { dir, .. } => dir.clone(),
        }
    }

    fn file_name(&self) -> String {
        let full = match self {
            YurisLoc::Dir { dir, .. } | YurisLoc::Vfs { dir, .. } => dir,
            YurisLoc::Entry { shown, .. } => shown,
        };
        full.rsplit('\\').next().unwrap_or(full).to_owned()
    }

    fn raw_name(&self) -> String {
        match self {
            YurisLoc::Entry { name, .. } => name.rsplit('\\').next().unwrap_or(name).to_owned(),
            _ => self.file_name(),
        }
    }

    fn is_container(&self) -> bool {
        !matches!(self, YurisLoc::Entry { .. })
    }

    fn game_root(&self) -> Option<PathBuf> {
        Some(match self {
            YurisLoc::Dir { arc, .. } | YurisLoc::Entry { arc, .. } => arc.root.clone(),
            YurisLoc::Vfs { game, .. } => game.root.clone(),
        })
    }

    fn read(&self) -> Result<Vec<u8>> {
        match self {
            YurisLoc::Entry { arc, index, name, .. } => arc.open()?.read(*index).with_context(|| name.clone()),
            _ => anyhow::bail!("{}", tr!("这是目录，不是文件", "this is a folder, not a file")),
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// 已知的纯文本扩展名（与列表类型、文本预览共用）。
pub(crate) fn is_text_ext(name: &str) -> bool {
    matches!(ext_of(name).as_str(), "txt" | "ini" | "csv" | "xml" | "toml" | "cfg" | "log" | "yst" | "md" | "json" | "asm" | "c" | "bat")
}

/// 图片扩展名（与列表分类、图库查看器共用）。
pub(crate) const IMAGE_EXTS: &[&str] = &["bmp", "png", "jpg", "jpeg", "gif", "ycg", "webp"];
/// 影片扩展名（与列表分类、图库查看器共用）。
pub(crate) const VIDEO_EXTS: &[&str] = &["ymv", "mpg", "mpeg", "wmv", "avi", "mp4", "mkv", "webm", "ogv", "flv"];

/// 文件的内容种类（列表时给，菜单按它给转换项）：按引擎自己按扩展名编的成员类型（`ypf::kind_of`，0x440A28）
/// 和脚本名的格式（`ysbin\yst%05d.ybn`）。认不出的不说（Unknown）。
pub fn media_of(name: &str) -> Media {
    let ext = ext_of(name);
    if IMAGE_EXTS.contains(&ext.as_str()) {
        return Media::Image;
    }
    if VIDEO_EXTS.contains(&ext.as_str()) {
        return Media::Video;
    }
    match ext.as_str() {
        "wav" | "ogg" => Media::Audio,
        "ybn" if crate::assets::script_id(name).is_some() => Media::Script,
        "ybn" | "sd" => Media::Data,
        "dat" if matches!(game::file_name(Path::new(name)).to_ascii_lowercase().as_str(), "yscfg.dat" | "yssfs.dat") => Media::Data,
        "exe" | "dll" => Media::Binary,
        _ if is_text_ext(name) => Media::Text,
        _ => Media::Unknown,
    }
}

/// Disk-only dispatch: no payload reads for ordinary entries or archive members.
pub(crate) fn disk_file_type(path: &Path, name: &str) -> Result<(ItemKind, Media)> {
    if let Some(head) = game::ypf_prefix(path)? {
        if crate::ypf::is_ypf(&head) {
            return Ok((ItemKind::Archive, Media::Unknown));
        }
        if crate::ops::detect(&head) == crate::ops::Kind::Video {
            return Ok((ItemKind::File, Media::Video));
        }
    }
    Ok((ItemKind::File, media_of(name)))
}

/// 预切分并规范化好的目录前缀匹配器（ASCII 段走零分配 `eq_ignore_ascii_case`，Unicode 段保持精确折叠）。
pub(crate) struct DirMatcher {
    segs: Vec<(String, bool)>,
}

impl DirMatcher {
    pub(crate) fn new(dir: &str) -> Self {
        if dir.is_empty() {
            return Self { segs: Vec::new() };
        }
        let segs = dir
            .split('\\')
            .map(|s| {
                let ascii = s.is_ascii();
                let lower = if ascii { s.to_ascii_lowercase() } else { s.to_lowercase() };
                (lower, ascii)
            })
            .collect();
        Self { segs }
    }

    pub(crate) fn strip<'a>(&self, name: &'a str) -> Option<&'a str> {
        let mut rest = name;
        for (want, want_ascii) in &self.segs {
            let (seg, after) = rest.split_once('\\')?;
            let eq = if *want_ascii && seg.is_ascii() { seg.eq_ignore_ascii_case(want) } else { seg.to_lowercase() == *want };
            if !eq {
                return None;
            }
            rest = after;
        }
        Some(rest)
    }
}

/// 名字在目录 `dir` 下的剩余部分（按 `\` 分段做 Unicode 不分大小写比较，避免按字节长度切片越界）。
#[cfg(test)]
pub(crate) fn below<'a>(name: &'a str, dir: &str) -> Option<&'a str> {
    DirMatcher::new(dir).strip(name)
}

/// 一层里的一个子目录。
struct Sub {
    name: String,
    size: u64,
    count: usize,
    /// 全是按源文件路径列的脚本时，它们共同的目录（从这一层算起）：一路只有一个子目录的并成一项。
    common: Option<String>,
}

/// 一层里的东西：子目录（按不分大小写的名字合并），和直接的成员。
#[derive(Default)]
struct Level {
    dirs: BTreeMap<String, Sub>,
    files: Vec<(String, usize, u64)>,
}

fn seg_eq_fold(x: &str, y: &str) -> bool {
    if x.is_ascii() && y.is_ascii() { x.eq_ignore_ascii_case(y) } else { x.to_lowercase() == y.to_lowercase() }
}

/// 两个目录共同的开头（按 `\` 分的整段，不分大小写）。
fn common(a: &str, b: &str) -> String {
    let parts = a.split('\\').zip(b.split('\\')).take_while(|(x, y)| seg_eq_fold(x, y));
    parts.map(|(x, _)| x).collect::<Vec<_>>().join("\\")
}

impl Level {
    /// `renamed`：名字是脚本清单里的源文件路径，不是封包里的。
    fn add(&mut self, rest: &str, id: usize, size: u64, renamed: bool) {
        let Some((d, _)) = rest.split_once('\\') else {
            self.files.push((rest.to_owned(), id, size));
            return;
        };
        let parent = rest.rsplit_once('\\').map(|p| p.0).filter(|_| renamed);
        let key = if d.is_ascii() { d.to_ascii_lowercase() } else { d.to_lowercase() };
        match self.dirs.entry(key) {
            Entry::Vacant(e) => {
                e.insert(Sub { name: d.to_owned(), size, count: 1, common: parent.map(str::to_owned) });
            }
            Entry::Occupied(mut e) => {
                let s = e.get_mut();
                s.size += size;
                s.count += 1;
                if d < s.name.as_str() {
                    d.clone_into(&mut s.name);
                }
                s.common = s.common.take().zip(parent).map(|(a, b)| common(&a, b));
            }
        }
    }

    /// 子目录在前，成员按名字排序。`file` 给出成员的位置和标记。
    fn items(mut self, dir: &str, sub: impl Fn(String) -> YurisLoc, file: impl Fn(usize) -> Option<(YurisLoc, Tag)>) -> Vec<Item> {
        self.files.sort_by_cached_key(|f| if f.0.is_ascii() { f.0.to_ascii_lowercase() } else { f.0.to_lowercase() });
        let dirs = self.dirs.into_values().map(|s| {
            let name = s.common.unwrap_or(s.name);
            let loc = Loc::Engine(Arc::new(sub(join(dir, &name))));
            Item { name, kind: ItemKind::Group, size: s.size, count: Some(s.count), time: 0, loc, tag: Tag::default() }
        });
        let files = self.files.into_iter().filter_map(|(name, id, size)| {
            let (loc, tag) = file(id)?;
            Some(Item { name, kind: ItemKind::File, size, count: None, time: 0, loc: Loc::Engine(Arc::new(loc)), tag })
        });
        dirs.chain(files).collect()
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_owned() } else { format!("{dir}\\{name}") }
}

/// 封包里一个目录的内容；打开封包根且顶层仅有唯一与封包同名子目录（如 `ysbin.ypf → ysbin`）时自动解包该冗余层。
pub fn archive_items(game: &Game, arc: &ArcRef, dir: &str) -> Result<Vec<Item>> {
    let a = arc.open()?;
    let sources = game.sources_in(&a)?;
    let build = |cur: &str| {
        let matcher = DirMatcher::new(cur);
        let mut level = Level::default();
        for (i, e) in a.index.entries.iter().enumerate() {
            let name = e.path();
            let shown = sources.shown_cow(name);
            if let Some(rest) = matcher.strip(&shown) {
                level.add(rest, i, u64::from(e.size), shown.as_ref() != name);
            }
        }
        level
    };
    let mut cur = dir.to_owned();
    let mut level = build(&cur);
    if cur.is_empty() && level.files.is_empty() && level.dirs.len() == 1 {
        let stem = game::stem(&arc.path);
        if let Some(only) = level.dirs.values().next() {
            let only_name = only.common.as_deref().unwrap_or(&only.name);
            if seg_eq_fold(only_name, &stem) {
                cur = only_name.to_owned();
                level = build(&cur);
            }
        }
    }
    let file = |index: usize| {
        let name = a.index.entries.get(index)?.path().to_owned();
        let shown = sources.shown(&name);
        let tag = Tag::media(media_of(&name));
        Some((YurisLoc::Entry { arc: arc.clone(), index, name, shown }, tag))
    };
    Ok(level.items(&cur, |dir| YurisLoc::Dir { arc: arc.clone(), dir }, file))
}

/// 虚拟路径里一个目录的内容：合并后生效的成员（含 `update` 标注）。
pub fn vfs_items(game: &Arc<Game>, dir: &str) -> Result<Vec<Item>> {
    let sources = game.sources(None)?;
    let matcher = DirMatcher::new(dir);
    let mut level = Level::default();
    let mut direct: Vec<(usize, usize)> = Vec::new();
    for &(a, i) in game.assets.map.values() {
        let Some(e) = game.assets.member_entry(a, i) else { continue };
        let name = e.path();
        let shown = sources.shown_cow(name);
        if let Some(rest) = matcher.strip(&shown) {
            let renamed = shown.as_ref() != name;
            let id = if rest.contains('\\') {
                0
            } else {
                let k = direct.len();
                direct.push((a, i));
                k
            };
            level.add(rest, id, u64::from(e.size), renamed);
        }
    }
    game.assets.prefetch_update_same_as_base(&direct);
    let file = |k: usize| {
        let &(a, index) = direct.get(k)?;
        let kept = game.assets.archives.get(a)?.clone();
        let name = kept.index.entries.get(index)?.path().to_owned();
        let shown = sources.shown(&name);
        let arc_name = kept.name();
        let arc = ArcRef { path: kept.path.clone(), root: game.root.clone(), kept: Some(kept) };
        let mut tag = Tag::media(media_of(&name));
        if let Some((_, _, base_name)) = game.assets.overridden_base(a, index) {
            let detail = trf!("来自 {arc_name}（覆盖 {base_name} 中的同名成员）", "from {arc_name} (overrides same-name member in {base_name})");
            let same = game.assets.update_same_as_base(a, index).unwrap_or(false);
            tag.origin = Some(vnab_core::browse::Origin::update(detail, same));
        }
        Some((YurisLoc::Entry { arc, index, name, shown }, tag))
    };
    let mut items = level.items(dir, |dir| YurisLoc::Vfs { game: game.clone(), dir }, file);
    // 虚拟路径只负责合并整理封包资源，不屏蔽游戏根目录的正常文件与文件夹（如 exe / dll / ini / 存档目录等）。
    if dir.is_empty() {
        let arc_paths: std::collections::HashSet<&Path> = game.assets.archives.iter().map(|a| a.path.as_path()).collect();
        let existing: std::collections::HashSet<String> = items.iter().map(|i| i.name.to_lowercase()).collect();
        let mut extras: Vec<Item> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&game.root) {
            for e in rd.flatten() {
                let p = e.path();
                if p == game.work {
                    continue;
                }
                let name = e.file_name().to_string_lossy().into_owned();
                if name.eq_ignore_ascii_case(".bk") || existing.contains(&name.to_lowercase()) {
                    continue;
                }
                let Ok(meta) = e.metadata() else { continue };
                let time = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
                if meta.is_dir() {
                    // 若该目录仅存放已被合并进虚拟树的封包（例如 pac/ 下全是 .ypf），跳过空壳封包目录；有其他文件则正常保留。
                    let only_merged_archives = std::fs::read_dir(&p).ok().is_some_and(|sub| {
                        let mut any = false;
                        for se in sub.flatten() {
                            any = true;
                            if !arc_paths.contains(se.path().as_path()) {
                                return false;
                            }
                        }
                        any
                    });
                    if only_merged_archives {
                        continue;
                    }
                    extras.push(Item { name, kind: ItemKind::Dir, size: 0, count: None, time, loc: Loc::Path(p), tag: Tag::default() });
                } else {
                    if arc_paths.contains(p.as_path()) {
                        continue;
                    }
                    let (kind, media) = disk_file_type(&p, &name).unwrap_or_else(|_| (ItemKind::File, media_of(&name)));
                    extras.push(Item { name, kind, size: meta.len(), count: None, time, loc: Loc::Path(p), tag: Tag::media(media) });
                }
            }
        }
        if !extras.is_empty() {
            items.extend(extras);
            items.sort_by_cached_key(|a| (!matches!(a.kind, ItemKind::Dir | ItemKind::Group | ItemKind::Archive), a.name.to_lowercase()));
        }
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn below_handles_unicode_case_length_changes() {
        assert_eq!(below("a\\b\\c.png", ""), Some("a\\b\\c.png"));
        assert_eq!(below("a\\b\\c.png", "A\\B"), Some("c.png"));
        assert_eq!(below("a\\b", "a\\b"), None);
        // 'İ' (U+0130, 2 bytes) 小写化为 "i\u{0307}" (3 bytes)：按段规范化不越界。
        assert_eq!(below("\u{0130}\\sub\\file.png", "i\u{0307}"), Some("sub\\file.png"));
        assert_eq!(below("i\u{0307}\\file.png", "\u{0130}"), Some("file.png"));
    }

    #[test]
    fn vfs_update_badge_distinguishes_modified_and_identical_overrides() {
        let t = crate::game::tests::make("yuris-upd-same");
        let pac = t.0.join("pac");
        // make() 已经把 cg\bg\room.png 与原版一模一样地放进了 update1.ypf；再放一个改动过的 note.txt 到 update1.ypf。
        let cg = Archive::open(&pac.join("cg.ypf")).unwrap();
        let room_bytes = cg.read(cg.index.find("cg\\bg\\room.png").unwrap()).unwrap();
        drop(cg);
        crate::assets::tests::pack(&pac.join("update1.ypf"), &[("cg\\bg\\room.png", &room_bytes), ("note.txt", b"CHANGED\r\n")]);

        let g = Arc::new(crate::game::Game::open(Some(t.0.clone()), None).unwrap());
        let root_items = vfs_items(&g, "").unwrap();
        let note = root_items.iter().find(|i| i.name == "note.txt").expect("note.txt");
        let note_origin = note.tag.origin.as_ref().expect("modified update origin");
        assert_eq!(note_origin.label, "update");
        assert!(!note_origin.is_update_same());

        let bg_items = vfs_items(&g, "cg\\bg").unwrap();
        let room = bg_items.iter().find(|i| i.name == "room.png").expect("room.png");
        let room_origin = room.tag.origin.as_ref().expect("identical update origin");
        assert!(room_origin.is_update_same(), "room label: {}", room_origin.label);
    }
}
