//! 引擎实际看到的资源：封包和它旁边的散文件合并之后的样子（EAGLS 没有补丁包，补丁就是散文件）。
//!
//! 按引擎找资源的次序：图是散 `名.bmp`、散 `名.gr`、封包 `名.bmp`、封包 `名.gr`；
//! 声音是散 `.wav`、封包 `.wav`、散 `.ogg`、封包 `.ogg`；脚本和别的散文件在前。同一个目录里同名（图、声音不看扩展名）
//! 的只列引擎会用的那一份。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::Result;
use vnab_core::browse::{EngineLoc, Item, ItemKind, Loc, Tag};

use crate::browse::archive::{EaglsLoc, OpenArchive};
use crate::game::{Game, ext_of, file_name};

/// 一份文件在哪。
#[derive(Clone)]
enum Src {
    Loose(PathBuf),
    Member(Arc<OpenArchive>, usize),
}

impl Src {
    fn loc(&self) -> Loc {
        match self {
            Src::Loose(p) => Loc::Path(p.clone()),
            Src::Member(arc, index) => Loc::Engine(Arc::new(EaglsLoc::Entry { arc: arc.clone(), index: *index })),
        }
    }

    fn name(&self) -> String {
        match self {
            Src::Loose(p) => file_name(p),
            Src::Member(a, i) => a.index.entries.get(*i).map(|e| e.name.clone()).unwrap_or_default(),
        }
    }

    fn size(&self) -> u64 {
        match self {
            Src::Loose(p) => std::fs::metadata(p).map_or(0, |m| m.len()),
            Src::Member(a, i) => a.index.entries.get(*i).map_or(0, |e| e.size),
        }
    }

    fn place(&self, root: &Path) -> String {
        match self {
            Src::Loose(p) => vnab_core::log::path(p, &[root]),
            Src::Member(a, _) => format!("{}/{}", vnab_core::log::path(&a.path, &[root]), self.name()),
        }
    }

    /// 区分各份用的键。
    fn key(&self) -> String {
        match self {
            Src::Loose(p) => p.display().to_string().to_lowercase(),
            Src::Member(a, i) => format!("{}#{i}", a.path.display()).to_lowercase(),
        }
    }

    fn read(&self) -> Result<Vec<u8>> {
        match self {
            Src::Loose(p) => crate::fsx::read(p),
            Src::Member(a, i) => a.read(*i),
        }
    }
}

fn loc_key(loc: &Loc) -> Option<String> {
    match loc {
        Loc::Path(p) => Some(p.display().to_string().to_lowercase()),
        Loc::Engine(_) => match loc.engine::<EaglsLoc>()? {
            EaglsLoc::Entry { arc, index } => Some(format!("{}#{index}", arc.path.display()).to_lowercase()),
            EaglsLoc::Group { .. } => None,
        },
    }
}

/// 同一个东西的键（图、声音不看扩展名）和次序（小的先）。
fn slot(name: &str, loose: bool) -> (String, u8) {
    let l = name.replace('\\', "/").to_lowercase();
    let stem = l.rsplit_once('.').map_or(l.as_str(), |(s, _)| s).to_owned();
    let side = u8::from(!loose);
    match ext_of(&l).as_str() {
        "bmp" => (format!("image/{stem}"), side * 2),
        "gr" => (format!("image/{stem}"), side * 2 + 1),
        "wav" => (format!("sound/{stem}"), side),
        "ogg" => (format!("sound/{stem}"), side + 2),
        _ => (format!("file/{l}"), side),
    }
}

/// 一个资源：引擎会用的那一份，和有 update 的几份（引擎找到的这一份就是它们的 update）。
struct File {
    src: Src,
    over: Vec<Src>,
}

/// 规范化磁盘路径键（小写、反斜杠、去末尾分隔符）。
fn norm_path(p: &Path) -> String {
    let clean: PathBuf = p.components().filter(|c| !matches!(c, std::path::Component::CurDir)).collect();
    clean.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

/// 判断目录是否只包含已合并的 `.idx`/`.pak` 封包文件（至少含一个封包文件且无其他非封包文件）。
fn is_pure_merged_archive_dir(dir: &Path, merged_archives: &HashSet<String>) -> bool {
    fn walk(d: &Path, merged_archives: &HashSet<String>, has_merged: &mut bool) -> bool {
        let Ok(rd) = std::fs::read_dir(d) else { return false };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(meta) = e.metadata() else { return false };
            if meta.is_dir() {
                if !walk(&p, merged_archives, has_merged) {
                    return false;
                }
            } else if merged_archives.contains(&norm_path(&p)) {
                *has_merged = true;
            } else {
                return false;
            }
        }
        true
    }
    let mut has_merged = false;
    walk(dir, merged_archives, &mut has_merged) && has_merged
}

/// 合并之后的资源：目录（相对游戏目录）→ 资源。
pub struct Merged {
    root: PathBuf,
    game: Game,
    files: Vec<File>,
    dirs: BTreeMap<String, Vec<usize>>,
    /// 胜出位置键（小写）→ `files` 下标（O(1) 查 `overridden_base`）。
    by_src: HashMap<String, usize>,
    /// 胜出位置键（小写）→ 是否与最早被覆盖的原版内容逐字节一致（按需惰性缓存）。
    same_as_base_cache: Mutex<HashMap<String, bool>>,
    /// 各份的键 → 说明。
    notes: HashMap<String, String>,
    /// 已合并的 `.idx` 与对应 `.pak` 路径键（小写规范化），用于在虚拟路径根跳过已合并封包。
    merged_archives: HashSet<String>,
}

impl Merged {
    pub fn build(game: &Game, open: impl Fn(&Path) -> Result<Arc<OpenArchive>>) -> Result<Self> {
        let mut slots: BTreeMap<String, BTreeMap<String, Vec<(u8, Src)>>> = BTreeMap::new();
        let mut merged_archives: HashSet<String> = HashSet::new();
        let dir_of = |p: &Path| p.parent().and_then(|d| d.strip_prefix(&game.root).ok()).map(|d| d.display().to_string()).unwrap_or_default();
        for idx in game.archives()? {
            merged_archives.insert(norm_path(&idx));
            if let Some(pak) = crate::pak::pak_of(&idx) {
                merged_archives.insert(norm_path(&pak));
            }
            let arc = open(&idx)?;
            let dir = slots.entry(dir_of(&idx)).or_default();
            for (i, e) in arc.index.entries.iter().enumerate() {
                let (key, rank) = slot(&e.name, false);
                dir.entry(key).or_default().push((rank, Src::Member(arc.clone(), i)));
            }
        }
        for p in crate::port::loose_files(&game.root, &game.work)? {
            let dir = dir_of(&p);
            // 游戏目录本身的是程序、设置，不是资源。
            if dir.is_empty() && !slots.contains_key("") {
                continue;
            }
            let (key, rank) = slot(&file_name(&p), true);
            slots.entry(dir).or_default().entry(key).or_default().push((rank, Src::Loose(p)));
        }
        let mut notes = HashMap::new();
        let mut files: Vec<File> = Vec::new();
        let mut dirs: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        let mut by_src: HashMap<String, usize> = HashMap::new();
        for (dir, list) in slots {
            let mut dir_indices = Vec::with_capacity(list.len());
            for mut all in list.into_values() {
                // 次序相同的（几个封包里同名）按找到的先后。
                all.sort_by_key(|(rank, _)| *rank);
                let mut it = all.into_iter().map(|(_, s)| s);
                let Some(src) = it.next() else { continue };
                let over: Vec<Src> = it.collect();
                let place = src.place(&game.root);
                for o in &over {
                    notes.insert(o.key(), vnab_core::browse::prop("update", format!("{} → {place}", o.place(&game.root))));
                }
                let src_k = src.key();
                if !over.is_empty() {
                    let mut chain: Vec<String> = over.iter().rev().map(|o| o.place(&game.root)).collect();
                    chain.push(place);
                    notes.insert(src_k.clone(), vnab_core::browse::prop("update", chain.join(" → ")));
                }
                let idx = files.len();
                by_src.entry(src_k).or_insert(idx);
                dir_indices.push(idx);
                files.push(File { src, over });
            }
            dirs.insert(dir, dir_indices);
        }
        Ok(Self { root: game.root.clone(), game: game.clone(), files, dirs, by_src, same_as_base_cache: Mutex::default(), notes, merged_archives })
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// 该磁盘路径是否是已合并进虚拟树的 `.idx` / `.pak` 封包文件。
    pub fn is_merged_archive(&self, path: &Path) -> bool {
        self.merged_archives.contains(&norm_path(path))
    }

    /// 有 update 的有几份（散文件、同目录里先找到的封包成员是它们的 update）。
    #[cfg(test)]
    pub fn overridden(&self) -> usize {
        self.files.iter().map(|f| f.over.len()).sum()
    }

    /// 有 update 的封包成员：(`.idx` 的路径, 成员序号) → 它的 update 在哪（相对游戏目录，`/` 分隔）。
    pub fn updates(&self) -> HashMap<(PathBuf, usize), String> {
        let mut out = HashMap::new();
        for f in &self.files {
            for o in &f.over {
                if let Src::Member(a, i) = o {
                    out.insert((a.path.clone(), *i), f.src.place(&self.root));
                }
            }
        }
        out
    }

    /// 给预览的说明：有 update，或者是谁的 update。
    pub fn note(&self, loc: &Loc) -> Option<&String> {
        self.notes.get(&loc_key(loc)?)
    }

    /// 若 `loc` 替换了早期/原版同名文件，返回最早被替换的那一份位置和显示来源名（O(1) 索引）。
    pub fn overridden_base(&self, loc: &Loc) -> Option<(Loc, String)> {
        let k = loc_key(loc)?;
        let &idx = self.by_src.get(&k)?;
        let base = self.files.get(idx)?.over.last()?;
        Some((base.loc(), base.place(&self.root)))
    }

    /// 判断覆盖文件 `f` 与其最早被覆盖原版内容是否逐字节一致（按 `f.src.key()` 缓存；大小不同 O(1) 返回 `false`）。
    fn update_same_as_base(&self, f: &File) -> bool {
        let Some(base) = f.over.last() else { return false };
        let key = f.src.key();
        if let Some(&cached) = self.same_as_base_cache.lock().unwrap_or_else(PoisonError::into_inner).get(&key) {
            return cached;
        }
        let same = if f.src.size() != base.size() {
            false
        } else {
            match (f.src.read(), base.read()) {
                (Ok(a), Ok(b)) => a == b,
                _ => false,
            }
        };
        self.same_as_base_cache.lock().unwrap_or_else(PoisonError::into_inner).insert(key, same);
        same
    }

    /// 目录里的资源；`None` 是根：各合并资源目录、游戏目录本身的合并资源，以及游戏根目录里其余正常磁盘文件/目录（不屏蔽 exe/ini/存档等）。
    pub fn items(self: &Arc<Self>, dir: Option<&str>) -> Vec<Item> {
        let d = dir.unwrap_or_default();
        let dir_files = self.dirs.get(d).map(Vec::as_slice).unwrap_or_default();
        let mut out: Vec<Item> = Vec::with_capacity(dir_files.len());
        for &fi in dir_files {
            let f = &self.files[fi];
            let media = match &f.src {
                Src::Loose(p) => crate::browse::file_media(&self.game, p),
                Src::Member(a, i) => crate::browse::member_media(a, *i),
            };
            let mut tag = Tag::media(media);
            if let Some(base) = f.over.last() {
                let same = self.update_same_as_base(f);
                let detail =
                    trf!("来自 {}（覆盖 {} 中的同名成员）", "from {} (overrides same-name member in {})", f.src.place(&self.root), base.place(&self.root));
                tag.origin = Some(vnab_core::browse::Origin::update(detail, same));
            }
            let name = f.src.name();
            out.push(Item { name, kind: ItemKind::File, size: f.src.size(), count: None, time: 0, loc: f.src.loc(), tag });
        }
        if dir.is_none() {
            let group = |(name, indices): (&String, &Vec<usize>)| Item {
                name: name.clone(),
                kind: ItemKind::Group,
                size: indices.iter().map(|&fi| self.files[fi].src.size()).sum(),
                count: Some(indices.len()),
                time: 0,
                loc: Loc::Engine(Arc::new(MergedLoc { merged: self.clone(), dir: Some(name.clone()) })),
                tag: Tag::default(),
            };
            let mut groups: Vec<Item> = self.dirs.iter().filter(|(n, _)| !n.is_empty()).map(group).collect();
            let seen: HashSet<String> = groups.iter().chain(&out).map(|i| i.name.to_lowercase()).collect();
            let work_key = norm_path(&self.game.work);
            if let Ok(rd) = std::fs::read_dir(&self.root) {
                for e in rd.flatten() {
                    let p = e.path();
                    let name = e.file_name().to_string_lossy().into_owned();
                    let pk = norm_path(&p);
                    if pk == work_key || name.eq_ignore_ascii_case(".bk") || seen.contains(&name.to_lowercase()) {
                        continue;
                    }
                    let Ok(meta) = e.metadata() else { continue };
                    let time = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
                    if meta.is_dir() {
                        if is_pure_merged_archive_dir(&p, &self.merged_archives) {
                            continue;
                        }
                        groups.push(Item { name, kind: ItemKind::Dir, size: 0, count: None, time, loc: Loc::Path(p), tag: Tag::default() });
                    } else {
                        if self.merged_archives.contains(&pk) {
                            continue;
                        }
                        let media = crate::browse::file_media(&self.game, &p);
                        out.push(Item { name, kind: ItemKind::File, size: meta.len(), count: None, time, loc: Loc::Path(p), tag: Tag::media(media) });
                    }
                }
            }
            groups.sort_by_key(|i| i.name.to_lowercase());
            out.sort_by_key(|i| i.name.to_lowercase());
            groups.extend(out);
            return groups;
        }
        out.sort_by_key(|i| i.name.to_lowercase());
        out
    }
}

/// 合并视图里的目录（None = 根）。
pub struct MergedLoc {
    pub merged: Arc<Merged>,
    pub dir: Option<String>,
}

impl EngineLoc for MergedLoc {
    fn key(&self) -> String {
        format!("{}|merged|{:?}", self.merged.root.display(), self.dir)
    }

    fn name(&self) -> String {
        self.dir.clone().unwrap_or_else(|| tr!("虚拟路径", "virtual paths").to_owned())
    }

    fn file_name(&self) -> String {
        self.dir.as_deref().and_then(|d| d.rsplit('\\').next()).unwrap_or_default().to_owned()
    }

    fn is_container(&self) -> bool {
        true
    }

    fn game_root(&self) -> Option<PathBuf> {
        Some(self.merged.root.clone())
    }

    fn read(&self) -> Result<Vec<u8>> {
        anyhow::bail!("{}", tr!("这是目录", "This is a folder"))
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_order() {
        let rank = |n: &str, loose| slot(n, loose).1;
        assert!(rank("a.bmp", true) < rank("a.gr", true) && rank("a.gr", true) < rank("a.bmp", false) && rank("a.bmp", false) < rank("a.gr", false));
        assert!(rank("a.wav", true) < rank("a.wav", false) && rank("a.wav", false) < rank("a.ogg", true) && rank("a.ogg", true) < rank("a.ogg", false));
        assert_eq!(slot("Dir\\A.GR", true).0, slot("dir/a.bmp", false).0);
        assert_ne!(slot("a.dat", true).0, slot("a.txt", true).0);
    }

    /// 散文件覆盖封包成员：内容改动过标 `update`（`!is_update_same()`），与原版一致标 `update · 同原版`（`is_update_same() == true`）。
    #[test]
    fn update_badge_distinguishes_modified_and_identical() {
        let t = crate::browse::tests::make_game("eagls-update-same");
        let dir = &t.0;
        let keys = crate::crypt::Keys::default();
        let mod_bytes = b"modified content!!".to_vec();
        let same_bytes = b"identical_bytes".to_vec();
        crate::pak::create(
            &[("mod.dat".to_owned(), b"original".to_vec()), ("same.dat".to_owned(), same_bytes.clone()), ("base.dat".to_owned(), b"untouched".to_vec())],
            crate::pak::Layout::Long,
            10000,
            7,
            &dir.join("Script").join("SC.idx"),
            &keys.index,
        )
        .unwrap();
        // 散文件覆盖：mod.dat 改动过、same.dat 与原版一致。
        std::fs::write(dir.join("Script").join("mod.dat"), &mod_bytes).unwrap();
        std::fs::write(dir.join("Script").join("same.dat"), &same_bytes).unwrap();

        let g = crate::browse::EaglsGame::open(dir).unwrap();
        let m = Arc::new(Merged::build(&g.game, |p| g.open_archive(p)).unwrap());
        let items = m.items(Some("Script"));
        let find = |n: &str| items.iter().find(|i| i.name.eq_ignore_ascii_case(n)).unwrap_or_else(|| panic!("{n}"));

        let mod_origin = find("mod.dat").tag.origin.as_ref().unwrap();
        assert_eq!(mod_origin.label, "update");
        assert!(!mod_origin.is_update_same());

        let same_origin = find("same.dat").tag.origin.as_ref().unwrap();
        assert!(same_origin.is_update_same(), "{}", same_origin.label);

        assert!(find("base.dat").tag.origin.is_none());
    }

    /// 样本：每个封包成员、散文件都在合并视图里有一席之地（列出来，或者说明它的 update 在哪）。
    #[test]
    #[ignore = "需要样本游戏（VNAB_EAGLS_SAMPLES）"]
    fn samples_merge() {
        for root in crate::samples::games() {
            let g = crate::browse::EaglsGame::open(&root).unwrap();
            let m = Arc::new(Merged::build(&g.game, |p| g.open_archive(p)).unwrap());
            println!(
                "{}：{} 个资源，{} 份有 update；{:?}",
                root.display(),
                m.len(),
                m.overridden(),
                m.items(None).iter().map(|i| (i.name.clone(), i.count)).collect::<Vec<_>>()
            );
            let total: usize = g.game.archives().unwrap().iter().map(|p| g.open_archive(p).unwrap().index.entries.len()).sum();
            assert!(m.len() + m.overridden() >= total);
            for f in m.files.iter().filter(|f| !f.over.is_empty()).take(5) {
                println!("   {} 是 {:?} 的 update", f.src.place(&root), f.over.iter().map(|o| o.place(&root)).collect::<Vec<_>>());
                assert!(m.note(&f.src.loc()).is_some() && f.over.iter().all(|o| m.note(&o.loc()).is_some()));
            }
        }
    }
}
