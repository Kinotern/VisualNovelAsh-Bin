//! BGI / Ethornell 资源浏览与预览后端：实现 [`vnab_core::engine::Game`]。

pub(crate) mod vfs;

use std::any::Any;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::browse::{
    Body, Content, Edit, EngineLoc, EngineSettings, ExportAction, ImportAction, Item, ItemKind, Loc, Media, MovieSource, Produces, Table, TableKind, Tag, Tool,
    action_id, info_line, prop, setting_str, virtual_paths, words,
};
use vnab_core::encoding::Codepage;
use vnab_core::engine::{Engine, Gallery, Game};
use vnab_core::log::{Cat, Line, items, path, secs, size};
use vnab_core::workplace::{self, ARCHIVE_OUT, ARCHIVE_UNPACK, AUDIO_NEW, AUDIO_RAW, PIC_FIX_FINISH, PIC_NEW, PIC_PNG, SAVE_OUT, Text};
use vnab_kit::incremental::atomic_write;
use vnab_kit::preview::{kv_rows, video_body_inspect};

use crate::arc::{self, Archive};
use crate::audio;
use crate::bm;
use crate::codec::{self, SDC_MAGIC, Wrapper, unwrap_layer, wrap_layer};
use crate::data::{self, DataKind};
use crate::game::{BgiData, MemberKind, classify_unwrapped, quick_media, quick_media_unwrapped, read_cached_archive_media, write_cached_archive_media};
use crate::images;
use crate::script::{self, ScriptKind, bp, v1};
use crate::viewer::{BgiGallery, MediaCache};

pub const SET_READ_ENCODING: &str = "read_encoding";
pub const SET_WRITE_ENCODING: &str = "write_encoding";

fn read_codepage(settings: &EngineSettings) -> Result<Codepage> {
    let v = setting_str(settings, SET_READ_ENCODING, "");
    if v.is_empty() || v.eq_ignore_ascii_case("auto") { Ok(Codepage::Cp932) } else { Codepage::parse(v) }
}

fn write_codepage(settings: &EngineSettings) -> Result<Option<Codepage>> {
    let v = setting_str(settings, SET_WRITE_ENCODING, "");
    if v.is_empty() || v.eq_ignore_ascii_case("auto") { Ok(None) } else { Codepage::parse(v).map(Some) }
}

fn codepage_arg<'a>(settings: &'a EngineSettings, key: &str) -> Option<&'a str> {
    Some(setting_str(settings, key, "")).filter(|v| !v.is_empty())
}

/// 封包成员位置。
#[derive(Debug)]
pub struct BgiLoc {
    pub root: PathBuf,
    pub archive_key: String,
    pub archive: Arc<Archive>,
    pub index: usize,
}

impl BgiLoc {
    fn entry_name(&self) -> &str {
        self.archive.entries.get(self.index).map_or("", |e| e.name.as_str())
    }
}

impl EngineLoc for BgiLoc {
    fn key(&self) -> String {
        format!("bgi:{}::{}::{}", self.archive.path.display(), self.index, self.entry_name())
    }

    fn name(&self) -> String {
        format!("{}\\{}", self.archive_key.replace('/', "\\"), self.entry_name())
    }

    fn file_name(&self) -> String {
        self.entry_name().to_owned()
    }

    fn is_container(&self) -> bool {
        false
    }

    fn game_root(&self) -> Option<PathBuf> {
        Some(self.root.clone())
    }

    fn read(&self) -> Result<Vec<u8>> {
        self.archive.read_raw(self.index)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// 浏览用虚拟分组节点（平铺封包或合并虚拟路径超过 200 项时按原生命名空间 / 图库 / 名字前缀分组，仅用于浏览，不改变任何输出结构）。
#[derive(Debug)]
pub enum BgiGroupLoc {
    /// 虚拟路径模式下的分类或前缀分组：`entries` 保存该虚拟树索引对应的 `(封包下标, 成员下标)`。
    Virtual { root: PathBuf, entries: Arc<Vec<(usize, usize)>>, node: Arc<vnab_kit::groups::Node>, path: String },
    /// 单个平铺封包内的虚拟分组（成员超过 200 时启用）。
    Archive { root: PathBuf, archive_key: String, archive: Arc<Archive>, node: Arc<vnab_kit::groups::Node>, path: String },
}

impl EngineLoc for BgiGroupLoc {
    fn key(&self) -> String {
        match self {
            Self::Virtual { root, path, .. } => format!("bgi:vgrp:{}::{}", root.display(), path),
            Self::Archive { archive, path, .. } => format!("bgi:agrp:{}::{}", archive.path.display(), path),
        }
    }

    fn name(&self) -> String {
        match self {
            Self::Virtual { path, .. } => path.replace('/', "\\"),
            Self::Archive { archive_key, path, .. } => format!("{}\\{}", archive_key.replace('/', "\\"), path.replace('/', "\\")),
        }
    }

    fn file_name(&self) -> String {
        match self {
            Self::Virtual { node, .. } | Self::Archive { node, .. } => node.label(),
        }
    }

    fn is_container(&self) -> bool {
        true
    }

    fn game_root(&self) -> Option<PathBuf> {
        Some(match self {
            Self::Virtual { root, .. } | Self::Archive { root, .. } => root.clone(),
        })
    }

    fn read(&self) -> Result<Vec<u8>> {
        bail!("{}", tr!("虚拟文件夹不能作为文件读取", "virtual folder cannot be read as a file"))
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// 已打开的 BGI 游戏。
pub struct BgiGame {
    pub data: Arc<BgiData>,
    extra_archives: Mutex<HashMap<PathBuf, Arc<Archive>>>,
    media_cache: MediaCache,
    archive_kinds_cache: Mutex<HashMap<PathBuf, ArchiveKinds>>,
    archive_trees: Mutex<HashMap<PathBuf, Option<Arc<vnab_kit::groups::Node>>>>,
    virtual_root: Mutex<HashMap<bool, Arc<vfs::VirtualRootTree>>>,
    same_as_base_cache: Mutex<HashMap<(usize, usize), bool>>,
    cg_plan: std::sync::OnceLock<Arc<vnab_kit::groups::Plan>>,
}

/// 构造打开游戏后的 `读取` 汇总行：`N 封包 · M 成员[（x64 · K update）]`。
#[must_use]
pub fn opened_line(data: &BgiData) -> Line {
    let members: usize = data.archives.iter().map(|(_, a)| a.entries.len()).sum();
    let updates = data.total_updated_members();
    let base = format!("{} · {}", crate::cmd::qty(data.archives.len(), "封包", "archives"), crate::cmd::qty(members, "成员", "members"));
    let mut extras: Vec<String> = Vec::new();
    if !data.meta.exe_arch.is_empty() {
        extras.push(data.meta.exe_arch.clone());
    }
    if updates > 0 {
        extras.push(crate::cmd::qty(updates, "update", "updates"));
    }
    let text = if extras.is_empty() { base } else { trf!("{base}（{}）", "{base} ({})", extras.join(" · ")) };
    if data.archives.is_empty() { Line::warn(Cat::Read, text) } else { Line::ok(Cat::Read, text) }
}

impl BgiGame {
    pub fn open(root: &Path) -> Result<Self> {
        Self::open_task(root, &Task::silent())
    }

    pub fn open_task(root: &Path, task: &Task) -> Result<Self> {
        let started = std::time::Instant::now();
        task.check()?;
        task.stage(tr!("读取 BGI 封包索引", "Reading BGI archive indexes"), 0);
        let data = Arc::new(BgiData::open(root.to_path_buf(), None)?);
        task.end_quiet();
        task.put(opened_line(&data).value(secs(started.elapsed().as_secs_f64())));
        Ok(Self {
            data,
            extra_archives: Mutex::new(HashMap::new()),
            media_cache: MediaCache::new(),
            archive_kinds_cache: Mutex::new(HashMap::new()),
            archive_trees: Mutex::new(HashMap::new()),
            virtual_root: Mutex::new(HashMap::new()),
            same_as_base_cache: Mutex::new(HashMap::new()),
            cg_plan: std::sync::OnceLock::new(),
        })
    }

    fn cg_plan(&self) -> &vnab_kit::groups::Plan {
        self.cg_plan.get_or_init(|| {
            let mut plan = vnab_kit::groups::Plan::default();
            if !self.data.meta.cg_groups.is_empty() {
                let cg_idx = plan.skel.children.len();
                plan.skel.children.push(vnab_kit::groups::Skel { title: String::new(), page: Some(vnab_kit::groups::Page::Cg), children: Vec::new() });
                for grp in &self.data.meta.cg_groups {
                    let page_title = trf!("第 {} 页", "Page {}", grp.page + 1);
                    let p_idx = plan.skel.children[cg_idx].child(&page_title);
                    let slot_title = if grp.thumbnail.is_empty() { trf!("槽位 {:02}", "Slot {:02}", grp.slot + 1) } else { grp.thumbnail.clone() };
                    let s_idx = plan.skel.children[cg_idx].children[p_idx].child(&slot_title);
                    for m in &grp.members {
                        plan.place(vnab_kit::groups::stem(m), &[cg_idx, p_idx, s_idx]);
                    }
                    if !grp.thumbnail.is_empty() {
                        plan.place(vnab_kit::groups::stem(&grp.thumbnail), &[cg_idx, p_idx, s_idx]);
                    }
                }
            }
            Arc::new(plan)
        })
    }

    /// 比较 update 封包成员与最早原版封包成员的内容是否一致（先做 mmap 原始字节、解封后声明大小与 64 字节前缀 O(1) 排除，再按需解封比对，结果按 `(ai, mi)` 缓存）。
    fn update_same_as_base(&self, ai: usize, mi: usize, oa: usize, oi: usize) -> bool {
        if let Some(&hit) = self.same_as_base_cache.lock().unwrap_or_else(PoisonError::into_inner).get(&(ai, mi)) {
            return hit;
        }
        let same = (|| -> bool {
            let Some((_, arc)) = self.data.archives.get(ai) else { return false };
            let Some((_, old_arc)) = self.data.archives.get(oa) else { return false };
            let (Ok(raw_new), Ok(raw_old)) = (arc.raw_slice(mi), old_arc.raw_slice(oi)) else { return false };
            if raw_new == raw_old {
                return true;
            }
            let new_wrapped = codec::is_wrapped_head(raw_new);
            let old_wrapped = codec::is_wrapped_head(raw_old);
            if !new_wrapped && !old_wrapped {
                return false;
            }
            let (h1, n1, s1) = if new_wrapped {
                codec::peek_unwrapped_head_64(raw_new)
            } else {
                let n = raw_new.len().min(64);
                let mut buf = [0u8; 64];
                buf[..n].copy_from_slice(&raw_new[..n]);
                (buf, n, raw_new.len())
            };
            let (h2, n2, s2) = if old_wrapped {
                codec::peek_unwrapped_head_64(raw_old)
            } else {
                let n = raw_old.len().min(64);
                let mut buf = [0u8; 64];
                buf[..n].copy_from_slice(&raw_old[..n]);
                (buf, n, raw_old.len())
            };
            if s1 != s2 || n1 != n2 || h1[..n1] != h2[..n2] {
                return false;
            }
            let u1 = if new_wrapped {
                let Ok((u, _)) = unwrap_layer(raw_new) else { return false };
                Cow::Owned(u)
            } else {
                Cow::Borrowed(raw_new)
            };
            let u2 = if old_wrapped {
                let Ok((u, _)) = unwrap_layer(raw_old) else { return false };
                Cow::Owned(u)
            } else {
                Cow::Borrowed(raw_old)
            };
            u1.as_ref() == u2.as_ref()
        })();
        self.same_as_base_cache.lock().unwrap_or_else(PoisonError::into_inner).insert((ai, mi), same);
        same
    }

    fn member_item(&self, ai: usize, mi: usize, display_name: Option<String>, media: Media) -> Item {
        let (arc_key, arc) = &self.data.archives[ai];
        let entry = &arc.entries[mi];
        let name = display_name.unwrap_or_else(|| entry.name.clone());
        let loc = Loc::Engine(Arc::new(BgiLoc { root: self.data.root.clone(), archive_key: arc_key.clone(), archive: arc.clone(), index: mi }));
        let mut tag = Tag::media(media);
        if let Some((oa, oi, base_name)) = self.data.overridden_base(&entry.name, ai) {
            let detail = trf!("来自 {arc_key}（覆盖 {base_name} 中的同名成员）", "from {arc_key} (overrides same-name member in {base_name})");
            let same = self.update_same_as_base(ai, mi, oa, oi);
            tag.origin = Some(vnab_core::browse::Origin::update(detail, same));
        }
        Item { name, kind: ItemKind::File, size: u64::from(entry.size), count: None, time: 0, loc, tag }
    }

    fn virtual_group_items(&self, entries: &Arc<Vec<(usize, usize)>>, node: &vnab_kit::groups::Node, path: &str) -> Vec<Item> {
        let mut out = Vec::with_capacity(node.folders.len() + node.members.len());
        let lookup = |idx: usize| {
            entries.get(idx).and_then(|&(ai, mi)| self.data.archives.get(ai).and_then(|(_, a)| a.entries.get(mi))).map_or(0, |e| u64::from(e.size))
        };
        for sub in &node.folders {
            let label = sub.label();
            let sub_path = if path.is_empty() { label.clone() } else { format!("{path}/{label}") };
            let (count, size) = sub.sum_by(&lookup);
            let loc = Loc::Engine(Arc::new(BgiGroupLoc::Virtual { root: self.data.root.clone(), entries: entries.clone(), node: sub.clone(), path: sub_path }));
            out.push(Item { name: label, kind: ItemKind::Group, size, count: Some(count), time: 0, loc, tag: Tag::default() });
        }
        if !node.members.is_empty() {
            let mut files = Vec::with_capacity(node.members.len());
            let mut media_by_arc: HashMap<usize, Arc<Vec<Media>>> = HashMap::new();
            for &idx in &node.members {
                let Some(&(ai, mi)) = entries.get(idx) else { continue };
                let media_list = media_by_arc.entry(ai).or_insert_with(|| self.archive_media(&self.data.archives[ai].1));
                let entry_name = &self.data.archives[ai].1.entries[mi].name;
                let media = media_list.get(mi).copied().unwrap_or(Media::Binary);
                let display = entry_name.rsplit(['/', '\\']).next().unwrap_or(entry_name).to_owned();
                files.push(self.member_item(ai, mi, Some(display), media));
            }
            files.sort_by_cached_key(|a| a.name.to_lowercase());
            out.extend(files);
        }
        out
    }

    fn archive_group_items(&self, archive_key: &str, arc: &Arc<Archive>, node: &vnab_kit::groups::Node, path: &str) -> Vec<Item> {
        let mut out = Vec::with_capacity(node.folders.len() + node.members.len());
        let lookup = |mi: usize| arc.entries.get(mi).map_or(0, |e| u64::from(e.size));
        for sub in &node.folders {
            let label = sub.label();
            let sub_path = if path.is_empty() { label.clone() } else { format!("{path}/{label}") };
            let (count, size) = sub.sum_by(&lookup);
            let loc = Loc::Engine(Arc::new(BgiGroupLoc::Archive {
                root: self.data.root.clone(),
                archive_key: archive_key.to_owned(),
                archive: arc.clone(),
                node: sub.clone(),
                path: sub_path,
            }));
            out.push(Item { name: label, kind: ItemKind::Group, size, count: Some(count), time: 0, loc, tag: Tag::default() });
        }
        if !node.members.is_empty() {
            let media_list = self.archive_media(arc);
            let mut files = Vec::with_capacity(node.members.len());
            for &mi in &node.members {
                let Some(e) = arc.entries.get(mi) else { continue };
                let media = media_list.get(mi).copied().unwrap_or(Media::Binary);
                let loc = Loc::Engine(Arc::new(BgiLoc { root: self.data.root.clone(), archive_key: archive_key.to_owned(), archive: arc.clone(), index: mi }));
                files.push(Item { name: e.name.clone(), kind: ItemKind::File, size: u64::from(e.size), count: None, time: 0, loc, tag: Tag::media(media) });
            }
            files.sort_by_cached_key(|a| a.name.to_lowercase());
            out.extend(files);
        }
        out
    }

    fn archive_media(&self, arc: &Archive) -> Arc<Vec<Media>> {
        self.media_cache.get_or_probe(arc)
    }

    /// 探测封包包含的 4 类工具媒体标记：优先复用内存与磁盘缓存；缺失时在单飞锁内分块扫描并在集齐 4 类后提前终止。
    fn archive_kinds(&self, arc: &Archive) -> ArchiveKinds {
        if let Some(&hit) = self.archive_kinds_cache.lock().unwrap_or_else(PoisonError::into_inner).get(&arc.path) {
            return hit;
        }
        let slot = self.media_cache.slot(&arc.path);
        let kinds = if let Some(media) = slot.get() {
            ArchiveKinds::from_media(&media)
        } else {
            let _guard = slot.lock_probe();
            if let Some(media) = slot.get() {
                ArchiveKinds::from_media(&media)
            } else if let Some(cached) = read_cached_archive_media(arc) {
                let arc_media = slot.set(Arc::new(cached));
                ArchiveKinds::from_media(&arc_media)
            } else {
                let mut order: Vec<usize> = (0..arc.entries.len()).collect();
                order.sort_unstable_by_key(|&mi| arc.entries[mi].offset);
                let mut media = vec![Media::Binary; arc.entries.len()];
                let mut out = ArchiveKinds::default();
                let mut early_exit = false;
                for chunk in order.chunks(64) {
                    let pairs: Vec<(usize, Media)> = chunk
                        .par_iter()
                        .map(|&mi| {
                            let e = &arc.entries[mi];
                            let m = match arc.raw_slice(mi) {
                                Ok(raw) => quick_media("", &e.name, raw, e.size as usize),
                                Err(_) => Media::Binary,
                            };
                            (mi, m)
                        })
                        .collect();
                    for (mi, m) in pairs {
                        media[mi] = m;
                        out.record(m);
                    }
                    if out.all_found() {
                        early_exit = true;
                        break;
                    }
                }
                if !early_exit {
                    write_cached_archive_media(arc, &media);
                    let _ = slot.set(Arc::new(media));
                }
                out
            }
        };
        self.archive_kinds_cache.lock().unwrap_or_else(PoisonError::into_inner).insert(arc.path.clone(), kinds);
        kinds
    }

    fn archive_out_path_for(&self, arc_path: &Path) -> Result<PathBuf> {
        let rel = arc_path.strip_prefix(&self.data.root).unwrap_or(arc_path).to_string_lossy().replace('\\', "/");
        workplace::join_member(&ARCHIVE_OUT.under(&self.data.work), &rel)
    }

    fn open_archive(&self, p: &Path) -> Result<(String, Arc<Archive>)> {
        for (key, arc) in &self.data.archives {
            if arc.path == p {
                return Ok((key.clone(), arc.clone()));
            }
        }
        let mut cache = self.extra_archives.lock().unwrap_or_else(PoisonError::into_inner);
        let key = p.strip_prefix(&self.data.root).unwrap_or(p).with_extension("").to_string_lossy().replace('\\', "/");
        if let Some(a) = cache.get(p) {
            return Ok((key, a.clone()));
        }
        let a = Arc::new(Archive::open(p)?);
        cache.insert(p.to_path_buf(), a.clone());
        Ok((key, a))
    }

    fn is_merged_archive(&self, p: &Path) -> bool {
        self.data.archives.iter().any(|(_, a)| a.path == p)
    }

    fn list_dir(&self, dir: &Path, hide_merged: bool) -> Result<Vec<Item>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).with_context(|| trf!("无法读取 {}", "Cannot read {}", dir.display()))? {
            let entry = entry.with_context(|| dir.display().to_string())?;
            let p = entry.path();
            if hide_merged && self.is_merged_archive(&p) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let meta = entry.metadata().with_context(|| p.display().to_string())?;
            let time =
                meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
            if meta.is_dir() {
                out.push(Item { name, kind: ItemKind::Dir, size: 0, count: None, time, loc: Loc::Path(p), tag: Tag::default() });
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("arc")) && arc::probe_file(&p).ok().flatten().is_some() {
                let count = self.data.archives.iter().find(|(_, a)| a.path == p).map(|(_, a)| a.entries.len());
                out.push(Item { name, kind: ItemKind::Archive, size: meta.len(), count, time, loc: Loc::Path(p), tag: Tag::default() });
            } else {
                let media = loose_file_media(&p, &name);
                out.push(Item { name, kind: ItemKind::File, size: meta.len(), count: None, time, loc: Loc::Path(p), tag: Tag::media(media) });
            }
        }
        out.sort_by_cached_key(|a| (a.kind != ItemKind::Dir, a.name.to_lowercase()));
        Ok(out)
    }

    fn archive_tree(&self, arc: &Archive) -> Option<Arc<vnab_kit::groups::Node>> {
        if let Some(hit) = self.archive_trees.lock().unwrap_or_else(PoisonError::into_inner).get(&arc.path).cloned() {
            return hit;
        }
        let built = if arc.entries.len() > vnab_kit::groups::LEVEL_MAX && arc.entries.iter().all(|e| !e.name.contains(['/', '\\'])) {
            let names: Vec<String> = arc.entries.iter().map(|e| e.name.clone()).collect();
            let plan = self.cg_plan();
            let plan_opt = (!plan.skel.children.is_empty()).then_some(plan);
            vnab_kit::groups::tree(&names, plan_opt, vnab_kit::groups::LEVEL_MAX, vnab_kit::groups::stem).map(Arc::new)
        } else {
            None
        };
        self.archive_trees.lock().unwrap_or_else(PoisonError::into_inner).insert(arc.path.clone(), built.clone());
        built
    }

    fn list_archive(&self, arc_path: &Path) -> Result<Vec<Item>> {
        let (key, arc) = self.open_archive(arc_path)?;
        if let Some(root_node) = self.archive_tree(&arc) {
            return Ok(self.archive_group_items(&key, &arc, &root_node, ""));
        }
        let media_list = self.archive_media(&arc);
        let mut out = Vec::with_capacity(arc.entries.len());
        for (i, e) in arc.entries.iter().enumerate() {
            let media = media_list.get(i).copied().unwrap_or(Media::Binary);
            let loc = Loc::Engine(Arc::new(BgiLoc { root: self.data.root.clone(), archive_key: key.clone(), archive: arc.clone(), index: i }));
            out.push(Item { name: e.name.clone(), kind: ItemKind::File, size: u64::from(e.size), count: None, time: 0, loc, tag: Tag::media(media) });
        }
        Ok(out)
    }

    fn virtual_root_tree(&self) -> Arc<vfs::VirtualRootTree> {
        let lang = vnab_core::i18n::zh();
        if let Some(hit) = self.virtual_root.lock().unwrap_or_else(PoisonError::into_inner).get(&lang).cloned() {
            return hit;
        }
        let built = Arc::new(vfs::build_virtual_root(&self.data, self.cg_plan()));
        self.virtual_root.lock().unwrap_or_else(PoisonError::into_inner).insert(lang, built.clone());
        built
    }

    fn list_virtual_root(&self, task: &Task) -> Result<Vec<Item>> {
        task.check()?;
        let tree = self.virtual_root_tree();
        let mut out = Vec::with_capacity(tree.top_groups.len() + self.data.saves.len() + 16);
        for (title, node, size, count) in &tree.top_groups {
            let loc = Loc::Engine(Arc::new(BgiGroupLoc::Virtual {
                root: self.data.root.clone(),
                entries: tree.entries.clone(),
                node: node.clone(),
                path: title.clone(),
            }));
            out.push(Item { name: title.clone(), kind: ItemKind::Group, size: *size, count: Some(*count), time: 0, loc, tag: Tag::default() });
        }

        let mut files: Vec<Item> = Vec::with_capacity(self.data.saves.len() + 8);
        let mut seen_names: std::collections::HashSet<String> = out.iter().map(|i| i.name.to_lowercase()).collect();
        let mut seen_paths: std::collections::HashSet<PathBuf> = self.data.archives.iter().map(|(_, a)| a.path.clone()).collect();
        for save_path in &self.data.saves {
            seen_paths.insert(save_path.clone());
            let name = save_path.file_name().map_or_else(|| save_path.display().to_string(), |n| n.to_string_lossy().into_owned());
            seen_names.insert(name.to_lowercase());
            let meta = std::fs::metadata(save_path).ok();
            let fsize = meta.as_ref().map_or(0, std::fs::Metadata::len);
            let time = meta
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
            files.push(Item { name, kind: ItemKind::File, size: fsize, count: None, time, loc: Loc::Path(save_path.clone()), tag: Tag::media(Media::Data) });
        }
        // 虚拟路径仅整理封包资源，不屏蔽游戏根目录的正常文件与文件夹（如 exe / dll / ini / 存档目录等）。
        let mut extra_dirs: Vec<Item> = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&self.data.root) {
            for e in rd.flatten() {
                let p = e.path();
                if p == self.data.work || seen_paths.contains(&p) {
                    continue;
                }
                let name = e.file_name().to_string_lossy().into_owned();
                let low = name.to_lowercase();
                if low == ".bk" || seen_names.contains(&low) {
                    continue;
                }
                let Ok(meta) = e.metadata() else { continue };
                let time = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
                if meta.is_dir() {
                    // 若目录仅包含已被合并进虚拟树的封包文件（如 Archive/ 下全是 .arc），跳过纯封包壳目录；其余正常保留。
                    let only_merged_archives = std::fs::read_dir(&p).ok().is_some_and(|sub| {
                        let mut any = false;
                        for se in sub.flatten() {
                            any = true;
                            if !seen_paths.contains(&se.path()) {
                                return false;
                            }
                        }
                        any
                    });
                    if only_merged_archives {
                        continue;
                    }
                    extra_dirs.push(Item { name, kind: ItemKind::Dir, size: 0, count: None, time, loc: Loc::Path(p), tag: Tag::default() });
                } else {
                    let media = loose_file_media(&p, &name);
                    files.push(Item { name, kind: ItemKind::File, size: meta.len(), count: None, time, loc: Loc::Path(p), tag: Tag::media(media) });
                }
            }
        }
        if !extra_dirs.is_empty() {
            extra_dirs.sort_by_cached_key(|a| a.name.to_lowercase());
            out.extend(extra_dirs);
        }
        files.sort_by_cached_key(|a| a.name.to_lowercase());
        out.extend(files);
        Ok(out)
    }

    fn archive_index(&self, archive_key: &str) -> Option<usize> {
        self.data.archives.iter().position(|(k, _)| k.eq_ignore_ascii_case(archive_key))
    }

    /// 文本 / 脚本 / 数据表 update 相对最早原版封包成员的行级差异。
    fn update_diff(&self, archive_key: &str, member_name: &str, new_lines: &[String], cp: Codepage) -> Option<Box<vnab_core::diff::TextDiff>> {
        let active_ai = self.archive_index(archive_key)?;
        let (oa, oi, base_name) = self.data.overridden_base(member_name, active_ai)?;
        let old_arc = &self.data.archives.get(oa)?.1;
        let old_raw = old_arc.raw_slice(oi).ok()?;
        let old_unwrapped: Cow<'_, [u8]> = if codec::is_wrapped_head(old_raw) { Cow::Owned(unwrap_layer(old_raw).ok()?.0) } else { Cow::Borrowed(old_raw) };
        let old_text = match classify_unwrapped(member_name, &old_unwrapped) {
            MemberKind::Script(_) => script::disassemble_to_text(&old_unwrapped, cp).ok()?.1,
            MemberKind::Data(dk) => data::export_to_toml_with(dk, &old_unwrapped, cp).ok()?,
            MemberKind::Binary => {
                if !is_plain_text_ext(member_name) {
                    return None;
                }
                vnab_core::encoding::decode(&old_unwrapped, cp)
            }
            _ => return None,
        };
        let old_lines: Vec<String> = old_text.lines().map(str::to_owned).collect();
        Some(Box::new(vnab_core::diff::diff_lines(&old_lines, new_lines, base_name)))
    }

    fn is_bm_loc(&self, loc: &BgiLoc) -> bool {
        loc.archive.raw_slice(loc.index).map(|raw| codec::peek_unwrapped_head(raw, 16).0.starts_with(bm::BM_MAGIC)).unwrap_or(false)
    }

    fn localized_audio(&self, archive_key: &str, member_name: &str) -> Result<Option<Vec<u8>>> {
        let dir = workplace::join_member(&AUDIO_NEW.under(&self.data.work), archive_key)?;
        for candidate in [member_name.to_owned(), format!("{member_name}.ogg"), format!("{member_name}.wav")] {
            let p = workplace::join_member(&dir, &candidate)?;
            if p.is_file() {
                return Ok(Some(vnab_core::fsx::read(&p)?));
            }
        }
        Ok(None)
    }
}

fn is_plain_text_ext(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low.ends_with(".txt") || low.ends_with(".ini") || low.ends_with(".toml") || low.ends_with(".log") || low.ends_with(".cfg")
}

fn loose_file_media(path: &Path, name: &str) -> Media {
    let mut buf = [0u8; 64];
    let n = std::fs::File::open(path).and_then(|mut f| std::io::Read::read(&mut f, &mut buf)).unwrap_or(0);
    let head = &buf[..n];
    let fsize = std::fs::metadata(path).map_or(n, |m| m.len() as usize);
    if head.starts_with(b"MZ") {
        return Media::Binary;
    }
    if head.starts_with(b"\x89PNG\r\n\x1A\n")
        || (fsize >= 54 && head.starts_with(b"BM"))
        || head.starts_with(&[0xFF, 0xD8, 0xFF])
        || head.starts_with(b"GIF87a")
        || head.starts_with(b"GIF89a")
        || (head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP"))
    {
        return Media::Image;
    }
    if head.starts_with(b"OggS") {
        return if vnab_core::media::is_ogg_video(head) { Media::Video } else { Media::Audio };
    }
    if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WAVE") {
        return Media::Audio;
    }
    if (head.starts_with(b"RIFF") && head.get(8..12) == Some(b"AVI "))
        || head.starts_with(b"\x30\x26\xB2\x75")
        || head.starts_with(&[0x00, 0x00, 0x01, 0xBA])
        || head.starts_with(&[0x00, 0x00, 0x01, 0xB3])
        || head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
        || head.get(4..8) == Some(b"ftyp")
    {
        return Media::Video;
    }
    let m = quick_media("", name, head, fsize);
    if m != Media::Binary {
        return m;
    }
    let low = name.to_ascii_lowercase();
    if is_plain_text_ext(&low) {
        return Media::Text;
    }
    if low.ends_with(".gdb") || low.ends_with("._bsi") || low.ends_with(".bsi") {
        return Media::Data;
    }
    Media::Binary
}

impl Game for BgiGame {
    fn engine(&self) -> &'static dyn Engine {
        &crate::engine::BgiEngine
    }

    fn root(&self) -> &Path {
        &self.data.root
    }

    fn work(&self) -> PathBuf {
        self.data.work.clone()
    }

    fn children(&self, loc: &Loc, settings: &EngineSettings) -> Result<Vec<Item>> {
        self.children_task(loc, settings, &Task::silent())
    }

    fn children_task(&self, loc: &Loc, settings: &EngineSettings, task: &Task) -> Result<Vec<Item>> {
        task.check()?;
        match loc {
            Loc::Path(p) if virtual_paths(settings) && p == &self.data.root => self.list_virtual_root(task),
            Loc::Path(p) if p.is_dir() => self.list_dir(p, virtual_paths(settings) && !p.starts_with(&self.data.work)),
            Loc::Path(p) if self.is_archive(p) => self.list_archive(p),
            Loc::Engine(_) => {
                if let Some(grp) = loc.engine::<BgiGroupLoc>() {
                    match grp {
                        BgiGroupLoc::Virtual { entries, node, path, .. } => Ok(self.virtual_group_items(entries, node, path)),
                        BgiGroupLoc::Archive { archive_key, archive, node, path, .. } => Ok(self.archive_group_items(archive_key, archive, node, path)),
                    }
                } else {
                    Ok(Vec::new())
                }
            }
            Loc::Path(_) => Ok(Vec::new()),
        }
    }

    fn is_archive(&self, path: &Path) -> bool {
        path.extension().is_some_and(|x| x.eq_ignore_ascii_case("arc")) && arc::probe_file(path).ok().flatten().is_some()
    }

    fn load(&self, loc: &Loc, settings: &EngineSettings, task: &Task) -> Result<Content> {
        task.check()?;
        let cp = read_codepage(settings)?;
        match loc {
            Loc::Engine(_) => {
                let entry = loc.engine::<BgiLoc>().context(tr!("无效的 BGI 成员位置", "invalid BGI member location"))?;
                let member_name = entry.entry_name().to_owned();
                let mut notes = vec![prop(tr!("封包格式", "Archive format"), entry.archive.version.label())];
                let (member_offset, member_len) = entry.archive.entries.get(entry.index).map_or((0, 0), |e| (e.offset, u64::from(e.size)));
                if entry.archive.entries.get(entry.index).is_some() {
                    notes.push(prop(tr!("偏移", "Offset"), format!("0x{member_offset:X}")));
                }
                if let Some(cur_ai) = self.archive_index(&entry.archive_key)
                    && let Some((chain, cur)) = self.data.override_chain(&member_name, cur_ai)
                {
                    let last = chain.len().saturating_sub(1);
                    let parts: Vec<String> = chain
                        .into_iter()
                        .enumerate()
                        .map(|(idx, arc_name)| if cur != last && idx == cur { trf!("{arc_name}（当前）", "{arc_name} (viewing)") } else { arc_name })
                        .collect();
                    notes.push(prop("update", parts.join(" → ")));
                } else {
                    notes.push(prop(tr!("封包", "Archive"), &entry.archive_key));
                }
                let localized = workplace::localized(&self.data.work, &entry.archive_key, &member_name)?;
                let (raw_use, unwrapped, wrap, kind) = if let Some(b) = localized {
                    notes.push(workplace::localized_note());
                    let (u, w) = unwrap_layer(&b)?;
                    let k = classify_unwrapped(&member_name, &u);
                    (b, u, w, k)
                } else {
                    let raw_slice = entry.archive.raw_slice(entry.index)?;
                    if !codec::is_wrapped_head(raw_slice) {
                        let head = &raw_slice[..raw_slice.len().min(512)];
                        if quick_media_unwrapped(&member_name, head, raw_slice.len()) == Media::Video {
                            let movie = MovieSource::Range { path: entry.archive.path.clone(), offset: member_offset, len: member_len };
                            let (info, body, inspect) = video_body_inspect(movie, member_len);
                            return Ok(Content {
                                key: loc.key(),
                                name: member_name,
                                bytes: Arc::new(Vec::new()),
                                info,
                                notes,
                                body,
                                edit: None,
                                merged: None,
                                diff: None,
                                inspect: inspect.map(Box::new),
                            });
                        }
                        let kind = classify_unwrapped(&member_name, raw_slice);
                        let raw_vec = raw_slice.to_vec();
                        let unwrapped = raw_vec.clone();
                        (raw_vec, unwrapped, Wrapper::None, kind)
                    } else {
                        let (unwrapped, wrap) = unwrap_layer(raw_slice)?;
                        let kind = classify_unwrapped(&member_name, &unwrapped);
                        if kind == MemberKind::Video {
                            let wrap_str = wrap.label();
                            if !wrap_str.is_empty() {
                                notes.push(prop(tr!("外层封装", "Outer wrapper"), &wrap_str));
                            }
                            let (info, body, inspect) = video_body_inspect(MovieSource::Bytes(Arc::new(unwrapped)), member_len);
                            return Ok(Content {
                                key: loc.key(),
                                name: member_name,
                                bytes: Arc::new(Vec::new()),
                                info,
                                notes,
                                body,
                                edit: None,
                                merged: None,
                                diff: None,
                                inspect: inspect.map(Box::new),
                            });
                        }
                        (raw_slice.to_vec(), unwrapped, wrap, kind)
                    }
                };
                let source = SourceCtx::Archive {
                    archive_key: entry.archive_key.clone(),
                    archive_path: entry.archive.path.clone(),
                    member_name: member_name.clone(),
                    member_offset,
                    member_len,
                };
                build_content(self, loc.key(), member_name, raw_use, unwrapped, wrap, kind, cp, notes, source)
            }
            Loc::Path(p) => {
                let name = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
                let mut notes = vec![prop(tr!("文件", "File"), path(p, &[self.data.root.as_path()]))];
                if let Ok(mut f) = std::fs::File::open(p)
                    && let Ok(meta) = f.metadata()
                {
                    use std::io::Read as _;
                    let file_len = meta.len();
                    let mut head_buf = Vec::with_capacity(544.min(file_len as usize));
                    if (&mut f).take(544).read_to_end(&mut head_buf).is_ok()
                        && !codec::is_wrapped_head(&head_buf)
                        && quick_media_unwrapped(&name, &head_buf, usize::try_from(file_len).unwrap_or(usize::MAX)) == Media::Video
                    {
                        let (info, body, inspect) = video_body_inspect(MovieSource::File(p.clone()), file_len);
                        return Ok(Content {
                            key: loc.key(),
                            name,
                            bytes: Arc::new(Vec::new()),
                            info,
                            notes,
                            body,
                            edit: None,
                            merged: None,
                            diff: None,
                            inspect: inspect.map(Box::new),
                        });
                    }
                }
                let raw = vnab_core::fsx::read(p)?;
                let (unwrapped, wrap, kind) = if name.to_ascii_lowercase().ends_with(".gdb") && raw.starts_with(SDC_MAGIC) {
                    // 散装 .gdb 存档保留 SDC 外层给 data::export_to_toml_with 自行记录 sdc_wrapped / sdc_seed，避免回写重复包裹。
                    notes.push(prop(tr!("外层封装", "Outer wrapper"), "SDC 1.00"));
                    (raw.clone(), Wrapper::None, MemberKind::Data(DataKind::Gdb))
                } else {
                    let (u, w) = unwrap_layer(&raw)?;
                    let k = classify_unwrapped(&name, &u);
                    (u, w, k)
                };
                let source = SourceCtx::File(p.clone());
                build_content(self, loc.key(), name, raw, unwrapped, wrap, kind, cp, notes, source)
            }
        }
    }

    fn tools(&self, settings: &EngineSettings) -> Vec<Tool> {
        game_tools(self, settings)
    }

    fn item_tools(&self, item: &Item, settings: &EngineSettings) -> Vec<Tool> {
        build_item_tools(self, item, settings)
    }

    fn search_text(&self, item: &Item, settings: &EngineSettings, task: &Task) -> Result<Option<Vec<String>>> {
        task.check()?;
        if matches!(item.tag.media, Media::Image | Media::Audio | Media::Video | Media::Binary) {
            return Ok(None);
        }
        let cp = read_codepage(settings)?;
        let is_plain_text = is_plain_text_ext;
        let to_lines = |text: String| Ok(Some(text.lines().map(str::to_owned).collect()));
        match &item.loc {
            Loc::Engine(_) => {
                let Some(entry) = item.loc.engine::<BgiLoc>() else { return Ok(None) };
                let member_name = entry.entry_name();
                let raw: Cow<'_, [u8]> = match workplace::localized(&self.data.work, &entry.archive_key, member_name)? {
                    Some(b) => Cow::Owned(b),
                    None => Cow::Borrowed(entry.archive.raw_slice(entry.index)?),
                };
                let unwrapped: Cow<'_, [u8]> = if codec::is_wrapped_head(&raw) { Cow::Owned(unwrap_layer(&raw)?.0) } else { raw };
                match classify_unwrapped(member_name, &unwrapped) {
                    MemberKind::Script(_) => {
                        let wk_p = workplace::join_member(&Text::Scr.wk().under(&self.data.work), &format!("{}/{member_name}.txt", entry.archive_key))?;
                        if wk_p.is_file()
                            && let Ok(wk_text) = vnab_core::fsx::read_text(&wk_p)
                        {
                            return to_lines(wk_text);
                        }
                        let (_, text) = script::disassemble_to_text(&unwrapped, cp)?;
                        to_lines(text)
                    }
                    MemberKind::Data(dk) => {
                        let wk_p = workplace::join_member(&Text::Data.wk().under(&self.data.work), &format!("{}/{member_name}.toml", entry.archive_key))?;
                        if wk_p.is_file()
                            && let Ok(wk_text) = vnab_core::fsx::read_text(&wk_p)
                        {
                            return to_lines(wk_text);
                        }
                        to_lines(data::export_to_toml_with(dk, &unwrapped, cp)?)
                    }
                    MemberKind::Binary if is_plain_text(member_name) => to_lines(vnab_core::encoding::decode(&unwrapped, cp)),
                    _ => Ok(None),
                }
            }
            Loc::Path(p) => {
                if !p.is_file() || self.is_archive(p) {
                    return Ok(None);
                }
                let name = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
                let raw = vnab_core::fsx::read(p)?;
                let (unwrapped, kind): (Cow<'_, [u8]>, MemberKind) = if name.to_ascii_lowercase().ends_with(".gdb") && raw.starts_with(SDC_MAGIC) {
                    (Cow::Borrowed(&raw), MemberKind::Data(DataKind::Gdb))
                } else {
                    let u: Cow<'_, [u8]> = if codec::is_wrapped_head(&raw) { Cow::Owned(unwrap_layer(&raw)?.0) } else { Cow::Borrowed(&raw) };
                    let k = classify_unwrapped(&name, &u);
                    (u, k)
                };
                match kind {
                    MemberKind::Script(_) => {
                        if p.starts_with(&self.data.root) && !p.starts_with(&self.data.work) {
                            let rel = p.strip_prefix(&self.data.root).unwrap_or(p).to_string_lossy().replace('\\', "/");
                            let wk_p = workplace::join_member(&Text::Scr.wk().under(&self.data.work), &format!("_loose/{rel}.txt"))?;
                            if wk_p.is_file()
                                && let Ok(wk_text) = vnab_core::fsx::read_text(&wk_p)
                            {
                                return to_lines(wk_text);
                            }
                        }
                        let (_, text) = script::disassemble_to_text(&unwrapped, cp)?;
                        to_lines(text)
                    }
                    MemberKind::Data(dk) => {
                        let wk_p = if dk == DataKind::Gdb {
                            Some(workplace::join_member(&Text::Save.wk().under(&self.data.work), &format!("{name}.toml"))?)
                        } else if p.starts_with(&self.data.root) && !p.starts_with(&self.data.work) {
                            let rel = p.strip_prefix(&self.data.root).unwrap_or(p).to_string_lossy().replace('\\', "/");
                            Some(workplace::join_member(&Text::Data.wk().under(&self.data.work), &format!("_loose/{rel}.toml"))?)
                        } else {
                            None
                        };
                        if let Some(ref wk_p) = wk_p
                            && wk_p.is_file()
                            && let Ok(wk_text) = vnab_core::fsx::read_text(wk_p)
                        {
                            return to_lines(wk_text);
                        }
                        to_lines(data::export_to_toml_with(dk, &unwrapped, cp)?)
                    }
                    MemberKind::Binary if is_plain_text(&name) => {
                        if p.starts_with(&self.data.root) && !p.starts_with(&self.data.work) {
                            let rel = p.strip_prefix(&self.data.root).unwrap_or(p).to_string_lossy().replace('\\', "/");
                            let saved = workplace::join_member(&ARCHIVE_OUT.under(&self.data.work), &rel)?;
                            if saved.is_file()
                                && p != &saved
                                && let Ok(wk_text) = vnab_core::fsx::read_text(&saved)
                            {
                                return to_lines(wk_text);
                            }
                        }
                        to_lines(vnab_core::encoding::decode(&unwrapped, cp))
                    }
                    _ => Ok(None),
                }
            }
        }
    }

    fn analyze(&self) -> Vec<(String, String)> {
        crate::cmd::analysis_with_media(&self.data, Some(&self.media_cache))
    }

    fn menu_choices(&self, source: &str, _work: &Path) -> Result<Vec<(String, String)>> {
        match source {
            "archives" => Ok(self
                .data
                .archives
                .iter()
                .map(|(k, a)| (k.clone(), format!("{k} ({}, {})", a.version.label(), items(a.entries.len(), "个成员", "members"))))
                .collect()),
            "saves" => Ok(self
                .data
                .saves
                .iter()
                .map(|p| {
                    let n = p.file_name().map_or_else(|| p.display().to_string(), |s| s.to_string_lossy().into_owned());
                    (n.clone(), n)
                })
                .collect()),
            _ => Ok(Vec::new()),
        }
    }

    fn rebuild(&self, edit: &Edit, text: &str, settings: &EngineSettings, task: &Task) -> Result<String> {
        task.check()?;
        let write_cp = write_codepage(settings)?;
        if let Some(rest) = edit.kind.strip_prefix("v1:").or_else(|| edit.kind.strip_prefix("bp:")) {
            let is_bp_kind = edit.kind.starts_with("bp:");
            let (arc_key, member) = rest.split_once('\t').context(tr!("脚本回编参数格式无效", "invalid script rebuild descriptor"))?;
            let ai = self
                .data
                .archives
                .iter()
                .position(|(k, _)| k.eq_ignore_ascii_case(arc_key))
                .with_context(|| trf!("找不到封包：{arc_key}", "archive not found: {arc_key}"))?;
            let (_, arc) = &self.data.archives[ai];
            let mi = arc.find(member).with_context(|| trf!("封包 {arc_key} 中找不到成员 {member}", "member {member} not found in archive {arc_key}"))?;
            let member_name = arc.entries[mi].name.clone();
            let (_, orig_wrap) = arc.read_unwrapped(mi)?;
            let assembled = if is_bp_kind { bp::assemble(text, write_cp)? } else { v1::assemble(text, write_cp)? };
            let wrapped = wrap_layer(&assembled, &orig_wrap)?;
            vnab_core::fsx::write(&edit.saved, text.as_bytes())?;
            let out_arc = self.data.archive_out_path(ai)?;
            let changes = HashMap::from([(member_name, wrapped)]);
            arc::repack_incremental(&arc.path, &out_arc, &changes, &HashSet::new(), &[])?;
            return Ok(trf!("{arc_key}/{member} → {}", "{arc_key}/{member} → {}", path(&out_arc, &[self.data.work.as_path()])));
        }
        if let Some(rest) = edit.kind.strip_prefix("data_arc:") {
            let (arc_key, member) = rest.split_once('\t').context(tr!("数据表回编参数格式无效", "invalid data rebuild descriptor"))?;
            let ai = self
                .data
                .archives
                .iter()
                .position(|(k, _)| k.eq_ignore_ascii_case(arc_key))
                .with_context(|| trf!("找不到封包：{arc_key}", "archive not found: {arc_key}"))?;
            let (_, arc) = &self.data.archives[ai];
            let mi = arc.find(member).with_context(|| trf!("封包 {arc_key} 中找不到成员 {member}", "member {member} not found in archive {arc_key}"))?;
            let member_name = arc.entries[mi].name.clone();
            let (orig_unwrapped, orig_wrap) = arc.read_unwrapped(mi)?;
            let dk = data::detect(&member_name, &orig_unwrapped).context(tr!("无法识别原数据表类型", "cannot detect original data table kind"))?;
            let encoded = data::import_from_toml_with(dk, text, write_cp)?;
            let wrapped = wrap_layer(&encoded, &orig_wrap)?;
            vnab_core::fsx::write(&edit.saved, text.as_bytes())?;
            let out_arc = self.data.archive_out_path(ai)?;
            let changes = HashMap::from([(member_name, wrapped)]);
            arc::repack_incremental(&arc.path, &out_arc, &changes, &HashSet::new(), &[])?;
            return Ok(trf!("{arc_key}/{member} → {}", "{arc_key}/{member} → {}", path(&out_arc, &[self.data.work.as_path()])));
        }
        if let Some(save_name) = edit.kind.strip_prefix("save:") {
            let final_bytes = data::import_from_toml_with(DataKind::Gdb, text, write_cp)?;
            vnab_core::fsx::write(&edit.saved, text.as_bytes())?;
            let out = workplace::join_member(&SAVE_OUT.under(&self.data.work), save_name)?;
            atomic_write(&out, |tmp| std::fs::write(tmp, &final_bytes).with_context(|| tmp.display().to_string()))?;
            return Ok(format!("→ {}", path(&out, &[self.data.work.as_path()])));
        }
        if let Some(rel) = edit.kind.strip_prefix("v1_file:").or_else(|| edit.kind.strip_prefix("bp_file:")) {
            let is_bp_kind = edit.kind.starts_with("bp_file:");
            let assembled = if is_bp_kind { bp::assemble(text, write_cp)? } else { v1::assemble(text, write_cp)? };
            let orig_path = self.data.root.join(rel);
            let final_bytes = if orig_path.is_file() {
                let orig_raw = vnab_core::fsx::read(&orig_path)?;
                let (_, orig_wrap) = unwrap_layer(&orig_raw)?;
                wrap_layer(&assembled, &orig_wrap)?
            } else {
                assembled
            };
            vnab_core::fsx::write(&edit.saved, text.as_bytes())?;
            let out = workplace::join_member(&ARCHIVE_OUT.under(&self.data.work), rel)?;
            atomic_write(&out, |tmp| std::fs::write(tmp, &final_bytes).with_context(|| tmp.display().to_string()))?;
            return Ok(format!("→ {}", path(&out, &[self.data.work.as_path()])));
        }
        if let Some(rest) = edit.kind.strip_prefix("data_file:") {
            let (kind_tag, rel) = rest.split_once('\t').context(tr!("数据表回编参数格式无效", "invalid data rebuild descriptor"))?;
            let dk = match kind_tag {
                "bsi" => DataKind::Bsi,
                "anmdef" => DataKind::AnmDef,
                "scenariodb" => DataKind::ScenarioDb,
                "stringsdb" => DataKind::StringsDb,
                "bwef" => DataKind::Bwef,
                "sud" => DataKind::Sud,
                _ => DataKind::Gdb,
            };
            let encoded = data::import_from_toml_with(dk, text, write_cp)?;
            let orig_path = self.data.root.join(rel);
            let final_bytes = if orig_path.is_file() && dk != DataKind::Gdb {
                let orig_raw = vnab_core::fsx::read(&orig_path)?;
                let (_, orig_wrap) = unwrap_layer(&orig_raw)?;
                wrap_layer(&encoded, &orig_wrap)?
            } else {
                encoded
            };
            vnab_core::fsx::write(&edit.saved, text.as_bytes())?;
            let out = workplace::join_member(&ARCHIVE_OUT.under(&self.data.work), rel)?;
            atomic_write(&out, |tmp| std::fs::write(tmp, &final_bytes).with_context(|| tmp.display().to_string()))?;
            return Ok(format!("→ {}", path(&out, &[self.data.work.as_path()])));
        }
        vnab_core::fsx::write(&edit.saved, text.as_bytes())?;
        Ok(format!("→ {}", path(&edit.saved, &[self.data.work.as_path()])))
    }

    fn gallery(&self, _settings: &EngineSettings, task: &Task) -> Result<Option<Arc<dyn Gallery>>> {
        task.check()?;
        Ok(Some(Arc::new(BgiGallery::build_with_media_task(self.data.clone(), self.data.work.clone(), Some(&self.media_cache), task)?)))
    }

    fn export_port(&self, out: &Path, options: &vnab_core::port::PortOptions, settings: &EngineSettings, task: &Task) -> Result<String> {
        let cp = read_codepage(settings)?;
        crate::port::export(&self.data, out, options, cp, task)
    }

    fn export_actions(&self, item: &Item, _settings: &EngineSettings) -> Vec<ExportAction> {
        if is_missing(item) || is_container(item) || item.tag.media == Media::Binary {
            return Vec::new();
        }
        match &item.loc {
            Loc::Engine(_) => {
                let Some(loc) = item.loc.engine::<BgiLoc>() else { return Vec::new() };
                let leaf = suggested_leaf(loc.entry_name());
                let mut out = Vec::new();
                match item.tag.media {
                    Media::Script => out.push(
                        ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_disasm_as(), format!("{leaf}.txt"))
                            .note(".txt")
                            .produces(Produces::Text),
                    ),
                    Media::Data => out.push(
                        ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_editable_text(), format!("{leaf}.toml"))
                            .note(".toml")
                            .produces(Produces::Text),
                    ),
                    Media::Image => {
                        if self.is_bm_loc(loc) {
                            out.push(
                                ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_frames_dir(), leaf.clone())
                                    .note("frames.toml + PNG")
                                    .dir()
                                    .produces(Produces::Png),
                            );
                        } else {
                            out.push(
                                ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_png_as(), png_suggested(&leaf))
                                    .note(".png")
                                    .produces(Produces::Png),
                            );
                        }
                    }
                    Media::Audio => {
                        let ext = loc.archive.raw_slice(loc.index).ok().and_then(|raw| {
                            let (head, _) = codec::peek_unwrapped_head(raw, 68);
                            audio::peek_standard_ext(&head)
                        });
                        let suggested = match ext {
                            Some(ext) if !leaf.to_ascii_lowercase().ends_with(&format!(".{ext}")) => format!("{leaf}.{ext}"),
                            _ => leaf.clone(),
                        };
                        out.push(
                            ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_audio_as(), suggested).note("OGG / WAV").produces(Produces::Wav),
                        );
                    }
                    _ => {}
                }
                out.push(ExportAction::raw(leaf));
                out
            }
            Loc::Path(p) if p.is_file() && !self.is_archive(p) => {
                let fname = p.file_name().map_or_else(|| "file".to_owned(), |n| n.to_string_lossy().into_owned());
                let leaf = suggested_leaf(&fname);
                if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("gdb")) {
                    return vec![
                        ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_save_as(), format!("{leaf}.toml"))
                            .note(".toml")
                            .produces(Produces::Text),
                        ExportAction::raw(leaf),
                    ];
                }
                let mut out = Vec::new();
                match item.tag.media {
                    Media::Script => out.push(
                        ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_disasm_as(), format!("{leaf}.txt"))
                            .note(".txt")
                            .produces(Produces::Text),
                    ),
                    Media::Data => out.push(
                        ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_editable_text(), format!("{leaf}.toml"))
                            .note(".toml")
                            .produces(Produces::Text),
                    ),
                    Media::Image => {
                        if is_bm_path(p) {
                            out.push(
                                ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_frames_dir(), leaf.clone())
                                    .note("frames.toml + PNG")
                                    .dir()
                                    .produces(Produces::Png),
                            );
                        } else if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("jpg") || x.eq_ignore_ascii_case("jpeg")) {
                            out.push(
                                ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_png_as(), png_suggested(&leaf))
                                    .note(".png")
                                    .produces(Produces::Png),
                            );
                        }
                    }
                    Media::Audio => {
                        let ext = peek_file_head(p, 68).and_then(|h| audio::peek_standard_ext(&h));
                        let suggested = match ext {
                            Some(ext) if !leaf.to_ascii_lowercase().ends_with(&format!(".{ext}")) => format!("{leaf}.{ext}"),
                            _ => leaf.clone(),
                        };
                        out.push(
                            ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_audio_as(), suggested).note("OGG / WAV").produces(Produces::Wav),
                        );
                    }
                    _ => return Vec::new(),
                }
                out.push(ExportAction::raw(leaf));
                out
            }
            Loc::Path(_) => Vec::new(),
        }
    }

    fn export_item(&self, loc: &Loc, id: &str, dest: &Path, settings: &EngineSettings, task: &Task) -> Result<String> {
        task.check()?;
        let cp = read_codepage(settings)?;
        match (loc, id) {
            (Loc::Engine(_), action_id::EXPORT_RAW) => {
                let entry = loc.engine::<BgiLoc>().context(tr!("无效的 BGI 成员位置", "invalid BGI member location"))?;
                let bytes = entry.archive.read_raw(entry.index)?;
                vnab_core::fsx::write(dest, &bytes)?;
                Ok(format!("→ {}", dest.display()))
            }
            (Loc::Engine(_), action_id::EXPORT_EDITABLE) => {
                let entry = loc.engine::<BgiLoc>().context(tr!("无效的 BGI 成员位置", "invalid BGI member location"))?;
                let member = entry.entry_name();
                let (unwrapped, _) = entry.archive.read_unwrapped(entry.index)?;
                match classify_unwrapped(member, &unwrapped) {
                    MemberKind::Script(_) => {
                        let (_, text) = script::disassemble_to_text(&unwrapped, cp)?;
                        vnab_core::fsx::write(dest, text.as_bytes())?;
                    }
                    MemberKind::Data(dk) => {
                        let toml_text = data::export_to_toml_with(dk, &unwrapped, cp)?;
                        vnab_core::fsx::write(dest, toml_text.as_bytes())?;
                    }
                    MemberKind::BmMovie => {
                        bm::export_to_dir(&unwrapped, dest)?;
                    }
                    MemberKind::Image(_) => {
                        let (frame, meta) = images::decode_unwrapped(&unwrapped)?;
                        let png = images::to_png(&frame)?;
                        vnab_core::fsx::write(dest, &png)?;
                        if let Some((ox, oy)) = meta.origin
                            && let Some(meta_dest) = sidecar_meta_for(dest)
                        {
                            let meta_text = images::format_origin_meta(ox, oy)?;
                            vnab_core::fsx::write(&meta_dest, meta_text.as_bytes())?;
                        }
                    }
                    MemberKind::Audio => {
                        let (bytes, _, _) = audio::unwrap_to_standard(&unwrapped)?;
                        vnab_core::fsx::write(dest, &bytes)?;
                    }
                    _ => bail!("{}", tr!("此成员没有可编辑导出格式", "this member has no editable export format")),
                }
                Ok(format!("→ {}", dest.display()))
            }
            (Loc::Path(p), action_id::EXPORT_RAW) => {
                let bytes = vnab_core::fsx::read(p)?;
                vnab_core::fsx::write(dest, &bytes)?;
                Ok(format!("→ {}", dest.display()))
            }
            (Loc::Path(p), action_id::EXPORT_EDITABLE) => {
                let raw = vnab_core::fsx::read(p)?;
                let name = p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                if name.to_ascii_lowercase().ends_with(".gdb") {
                    let toml_text = data::export_to_toml_with(DataKind::Gdb, &raw, cp)?;
                    vnab_core::fsx::write(dest, toml_text.as_bytes())?;
                    return Ok(format!("→ {}", dest.display()));
                }
                let (unwrapped, _) = unwrap_layer(&raw)?;
                match classify_unwrapped(&name, &unwrapped) {
                    MemberKind::Script(_) => {
                        let (_, text) = script::disassemble_to_text(&unwrapped, cp)?;
                        vnab_core::fsx::write(dest, text.as_bytes())?;
                    }
                    MemberKind::Data(dk) => {
                        let toml_text = data::export_to_toml_with(dk, &unwrapped, cp)?;
                        vnab_core::fsx::write(dest, toml_text.as_bytes())?;
                    }
                    MemberKind::BmMovie => {
                        bm::export_to_dir(&unwrapped, dest)?;
                    }
                    MemberKind::Image(_) => {
                        let (frame, _) = images::decode_unwrapped(&unwrapped)?;
                        vnab_core::fsx::write(dest, &images::to_png(&frame)?)?;
                    }
                    MemberKind::Audio => {
                        let (bytes, _, _) = audio::unwrap_to_standard(&unwrapped)?;
                        vnab_core::fsx::write(dest, &bytes)?;
                    }
                    _ => bail!("{}", tr!("此文件没有可编辑导出格式", "this file has no editable export format")),
                }
                Ok(format!("→ {}", dest.display()))
            }
            _ => bail!("{}", trf!("不支持的导出动作：{id}", "unsupported export action: {id}")),
        }
    }

    fn import_actions(&self, item: &Item, _settings: &EngineSettings) -> Vec<ImportAction> {
        if is_missing(item) {
            return Vec::new();
        }
        let own = |p: &Path| p.starts_with(&self.data.root) && !p.starts_with(&self.data.work);
        match &item.loc {
            Loc::Path(p) if self.is_archive(p) && own(p) => vec![ImportAction::add(words::add_member(), words::into_archive_out_dir())],
            Loc::Path(p) if p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("gdb")) && own(p) && item.tag.media != Media::Binary => {
                vec![ImportAction::replace_raw(words::into_save_out()).extensions(["gdb"])]
            }
            Loc::Engine(_) => {
                let Some(loc) = item.loc.engine::<BgiLoc>() else { return Vec::new() };
                if !own(&loc.archive.path) {
                    return Vec::new();
                }
                let mut out = Vec::new();
                match item.tag.media {
                    Media::Image => {
                        if self.is_bm_loc(loc) {
                            out.push(ImportAction::replace(action_id::IMPORT_FRAMES, words::import_frames_dir(), words::into_archive_out_dir()).dir());
                        } else {
                            out.push(
                                ImportAction::replace(action_id::REPLACE_IMAGE, words::replace_image(), words::into_archive_out_dir()).extensions(["png"]),
                            );
                        }
                    }
                    Media::Audio => out
                        .push(ImportAction::replace(action_id::IMPORT_AUDIO, words::replace_audio(), words::into_archive_out_dir()).extensions(["ogg", "wav"])),
                    _ => {}
                }
                if item.tag.media != Media::Binary {
                    out.push(ImportAction::replace_raw(words::into_archive_out_dir()));
                }
                out.push(ImportAction::delete(words::into_archive_out_dir()));
                out
            }
            Loc::Path(_) => Vec::new(),
        }
    }

    fn import_item(&self, loc: &Loc, id: &str, source: Option<&Path>, settings: &EngineSettings, task: &Task) -> Result<String> {
        task.check()?;
        let _ = settings;
        match id {
            action_id::ADD_MEMBER => {
                let src = source.context(tr!("缺少要添加的文件路径", "missing source file path to add"))?;
                let member_name = src
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|n| !n.is_empty())
                    .context(tr!("无法获取成员文件名", "cannot determine member file name"))?;
                let bytes = vnab_core::fsx::read(src)?;
                let orig_arc = match loc {
                    Loc::Path(p) if self.is_archive(p) => p.clone(),
                    Loc::Engine(_) => loc.engine::<BgiLoc>().context(tr!("无效的 BGI 封包位置", "invalid BGI archive location"))?.archive.path.clone(),
                    _ => bail!("{}", tr!("目标不是 BGI 封包", "target is not a BGI archive")),
                };
                let out_arc = self.archive_out_path_for(&orig_arc)?;
                arc::repack_incremental(&orig_arc, &out_arc, &HashMap::new(), &HashSet::new(), &[(member_name.clone(), bytes)])?;
                Ok(trf!("已添加 {member_name} → {}", "Added {member_name} → {}", path(&out_arc, &[self.data.work.as_path()])))
            }
            action_id::DELETE_MEMBER => {
                let entry = loc.engine::<BgiLoc>().context(tr!("无效的 BGI 成员位置", "invalid BGI member location"))?;
                let member_name = entry.entry_name().to_owned();
                let out_arc = self.archive_out_path_for(&entry.archive.path)?;
                let removed = HashSet::from([member_name.clone()]);
                arc::repack_incremental(&entry.archive.path, &out_arc, &HashMap::new(), &removed, &[])?;
                Ok(trf!("已删除 {member_name} → {}", "Deleted {member_name} → {}", path(&out_arc, &[self.data.work.as_path()])))
            }
            action_id::REPLACE_RAW => {
                let src = source.context(tr!("缺少替换文件路径", "missing replacement file path"))?;
                let bytes = vnab_core::fsx::read(src)?;
                self.write_item(loc, action_id::REPLACE_RAW, &bytes, settings, task)
            }
            action_id::REPLACE_IMAGE => {
                let src = source.context(tr!("缺少替换 PNG 图片路径", "missing replacement PNG path"))?;
                let entry = loc.engine::<BgiLoc>().context(tr!("无效的 BGI 成员位置", "invalid BGI member location"))?;
                let member_name = entry.entry_name().to_owned();
                let orig_raw = entry.archive.read_raw(entry.index)?;
                let png_bytes = vnab_core::fsx::read(src)?;
                let origin_meta = if let Some(meta_p) = sidecar_meta_for(src)
                    && meta_p.is_file()
                {
                    Some(images::parse_origin_meta(&vnab_core::fsx::read_text(&meta_p)?)?)
                } else {
                    None
                };
                let encoded = images::encode_matching_original_with_meta(&png_bytes, &orig_raw, origin_meta.as_ref())?;
                let pic_new_path = workplace::pic_new(&self.data.work, &entry.archive_key, &member_name)?;
                vnab_core::fsx::write(&pic_new_path, &encoded)?;
                let out_arc = self.archive_out_path_for(&entry.archive.path)?;
                let changes = HashMap::from([(member_name.clone(), encoded)]);
                arc::repack_incremental(&entry.archive.path, &out_arc, &changes, &HashSet::new(), &[])?;
                Ok(trf!("{}/{} → {}", "{}/{} → {}", entry.archive_key, member_name, path(&out_arc, &[self.data.work.as_path()])))
            }
            action_id::IMPORT_FRAMES => {
                let src_dir = source.context(tr!("缺少动画帧目录路径", "missing frames folder path"))?;
                let entry = loc.engine::<BgiLoc>().context(tr!("无效的 BGI 成员位置", "invalid BGI member location"))?;
                let member_name = entry.entry_name().to_owned();
                let orig_raw = entry.archive.read_raw(entry.index)?;
                let encoded = bm::encode_from_dir(src_dir, Some(&orig_raw))?;
                let pic_new_path = workplace::pic_new(&self.data.work, &entry.archive_key, &member_name)?;
                vnab_core::fsx::write(&pic_new_path, &encoded)?;
                let out_arc = self.archive_out_path_for(&entry.archive.path)?;
                let changes = HashMap::from([(member_name.clone(), encoded)]);
                arc::repack_incremental(&entry.archive.path, &out_arc, &changes, &HashSet::new(), &[])?;
                Ok(trf!("{}/{} → {}", "{}/{} → {}", entry.archive_key, member_name, path(&out_arc, &[self.data.work.as_path()])))
            }
            action_id::IMPORT_AUDIO => {
                let src = source.context(tr!("缺少替换音频路径", "missing replacement audio path"))?;
                let bytes = vnab_core::fsx::read(src)?;
                self.write_item(loc, action_id::IMPORT_AUDIO, &bytes, settings, task)
            }
            _ => bail!("{}", trf!("不支持的导入动作：{id}", "unsupported import action: {id}")),
        }
    }

    fn write_item(&self, loc: &Loc, id: &str, payload: &[u8], _settings: &EngineSettings, task: &Task) -> Result<String> {
        task.check()?;
        match (loc, id) {
            (Loc::Engine(_), action_id::REPLACE_RAW) => {
                let entry = loc.engine::<BgiLoc>().context(tr!("无效的 BGI 成员位置", "invalid BGI member location"))?;
                let member_name = entry.entry_name().to_owned();
                let out_arc = self.archive_out_path_for(&entry.archive.path)?;
                let changes = HashMap::from([(member_name.clone(), payload.to_vec())]);
                arc::repack_incremental(&entry.archive.path, &out_arc, &changes, &HashSet::new(), &[])?;
                Ok(trf!("{}/{} → {}", "{}/{} → {}", entry.archive_key, member_name, path(&out_arc, &[self.data.work.as_path()])))
            }
            (Loc::Engine(_), action_id::REPLACE_IMAGE) => {
                let entry = loc.engine::<BgiLoc>().context(tr!("无效的 BGI 成员位置", "invalid BGI member location"))?;
                let member_name = entry.entry_name().to_owned();
                let orig_raw = entry.archive.read_raw(entry.index)?;
                let encoded = images::encode_matching_original(payload, &orig_raw)?;
                let pic_new_path = workplace::pic_new(&self.data.work, &entry.archive_key, &member_name)?;
                vnab_core::fsx::write(&pic_new_path, &encoded)?;
                let out_arc = self.archive_out_path_for(&entry.archive.path)?;
                let changes = HashMap::from([(member_name.clone(), encoded)]);
                arc::repack_incremental(&entry.archive.path, &out_arc, &changes, &HashSet::new(), &[])?;
                Ok(trf!("{}/{} → {}", "{}/{} → {}", entry.archive_key, member_name, path(&out_arc, &[self.data.work.as_path()])))
            }
            (Loc::Engine(_), action_id::IMPORT_AUDIO) => {
                let entry = loc.engine::<BgiLoc>().context(tr!("无效的 BGI 成员位置", "invalid BGI member location"))?;
                let member_name = entry.entry_name().to_owned();
                let orig_raw = entry.archive.read_raw(entry.index)?;
                let encoded = audio::encode_matching_original(payload, &orig_raw)?;
                let audio_new_path = workplace::join_member(&workplace::join_member(&AUDIO_NEW.under(&self.data.work), &entry.archive_key)?, &member_name)?;
                vnab_core::fsx::write(&audio_new_path, &encoded)?;
                let out_arc = self.archive_out_path_for(&entry.archive.path)?;
                let changes = HashMap::from([(member_name.clone(), encoded)]);
                arc::repack_incremental(&entry.archive.path, &out_arc, &changes, &HashSet::new(), &[])?;
                Ok(trf!("{}/{} → {}", "{}/{} → {}", entry.archive_key, member_name, path(&out_arc, &[self.data.work.as_path()])))
            }
            (Loc::Engine(_), action_id::DELETE_MEMBER) => {
                let entry = loc.engine::<BgiLoc>().context(tr!("无效的 BGI 成员位置", "invalid BGI member location"))?;
                let member_name = entry.entry_name().to_owned();
                let out_arc = self.archive_out_path_for(&entry.archive.path)?;
                let removed = HashSet::from([member_name.clone()]);
                arc::repack_incremental(&entry.archive.path, &out_arc, &HashMap::new(), &removed, &[])?;
                Ok(trf!("已删除 {member_name} → {}", "Deleted {member_name} → {}", path(&out_arc, &[self.data.work.as_path()])))
            }
            (Loc::Path(p), action_id::REPLACE_RAW) if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("gdb")) => {
                let fname = p.file_name().map_or_else(|| "BGI.gdb".to_owned(), |n| n.to_string_lossy().into_owned());
                let out = workplace::join_member(&SAVE_OUT.under(&self.data.work), &fname)?;
                atomic_write(&out, |tmp| std::fs::write(tmp, payload).with_context(|| tmp.display().to_string()))?;
                Ok(format!("→ {}", path(&out, &[self.data.work.as_path()])))
            }
            _ => bail!("{}", trf!("此项不支持直接写回动作：{id}", "this item does not support direct write action: {id}")),
        }
    }
}

fn is_missing(item: &Item) -> bool {
    item.tag.origin.as_ref().is_some_and(|o| o.missing)
}

fn is_container(item: &Item) -> bool {
    matches!(item.kind, ItemKind::Archive | ItemKind::Dir | ItemKind::Group)
}

fn suggested_leaf(name: &str) -> String {
    let leaf = name.rsplit(['/', '\\']).next().filter(|s| !s.is_empty()).unwrap_or(name);
    let clean: String =
        leaf.chars().map(|c| if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() { '_' } else { c }).collect();
    if clean.trim().is_empty() { "file".to_owned() } else { clean }
}

fn png_suggested(leaf: &str) -> String {
    if leaf.to_ascii_lowercase().ends_with(".png") { leaf.to_owned() } else { format!("{leaf}.png") }
}

fn peek_file_head(p: &Path, max_out: usize) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let mut f = std::fs::File::open(p).ok()?;
    let mut raw = Vec::with_capacity(1024);
    (&mut f).take(1024).read_to_end(&mut raw).ok()?;
    Some(codec::peek_unwrapped_head(&raw, max_out).0)
}

fn is_bm_path(p: &Path) -> bool {
    peek_file_head(p, 16).is_some_and(|h| h.starts_with(bm::BM_MAGIC))
}

fn sidecar_meta_for(png_path: &Path) -> Option<PathBuf> {
    let fname = png_path.file_name()?.to_string_lossy();
    let stem = if fname.len() >= 4 && fname[fname.len() - 4..].eq_ignore_ascii_case(".png") {
        &fname[..fname.len() - 4]
    } else {
        return None;
    };
    Some(png_path.with_file_name(format!("{stem}.meta.toml")))
}

enum SourceCtx {
    Archive { archive_key: String, archive_path: PathBuf, member_name: String, member_offset: u64, member_len: u64 },
    File(PathBuf),
}

#[allow(clippy::too_many_arguments)]
fn build_content(
    game: &BgiGame, key: String, name: String, raw: Vec<u8>, unwrapped: Vec<u8>, wrap: Wrapper, kind: MemberKind, cp: Codepage, mut notes: Vec<String>,
    source: SourceCtx,
) -> Result<Content> {
    let wrap_str = wrap.label();
    if !wrap_str.is_empty() {
        notes.push(prop(tr!("外层封装", "Outer wrapper"), &wrap_str));
    }

    match kind {
        MemberKind::Image(ik) => {
            let (frame, meta) = images::decode_unwrapped(&unwrapped)?;
            let mut extra = vec![format!("{}×{}", frame.width, frame.height), format!("{}bpp", meta.bpp)];
            if let Some((ox, oy)) = meta.origin {
                extra.push(format!("({ox}, {oy})"));
                notes.push(prop(tr!("原点偏移", "Origin offset"), format!("({ox}, {oy})")));
            }
            let inspect = images::inspect_unwrapped(&name, &unwrapped, meta);
            let info = info_line(ik.label(), "", "", &wrap_str, Some(raw.len() as u64), &extra);
            Ok(Content {
                key,
                name,
                bytes: Arc::new(raw),
                info,
                notes,
                body: Body::Image(vec![frame]),
                edit: None,
                merged: None,
                diff: None,
                inspect: inspect.map(Box::new),
            })
        }
        MemberKind::BmMovie => {
            const PREVIEW_MAX_FRAMES: usize = 120;
            let (hdr, frames) = bm::decode_frames(&unwrapped, Some(PREVIEW_MAX_FRAMES))?;
            let delay_ms = (1000u32 / hdr.fps.max(1)).max(1);
            let extra = vec![format!("{}×{}", hdr.width, hdr.height), trf!("{} 帧", "{} frames", hdr.frame_offsets.len()), format!("{delay_ms} ms/f")];
            if hdr.frame_offsets.len() > PREVIEW_MAX_FRAMES || hdr.declared_frames as usize > PREVIEW_MAX_FRAMES {
                let total = hdr.frame_offsets.len().max(hdr.declared_frames as usize);
                notes.push(prop(tr!("预览上限", "Preview cap"), trf!("前 {PREVIEW_MAX_FRAMES} / {total} 帧", "first {PREVIEW_MAX_FRAMES} of {total} frames")));
            }
            let inspect = bm::inspect(&unwrapped, &hdr, Some(PREVIEW_MAX_FRAMES));
            let info = info_line("BF_Movie", "", "", &wrap_str, Some(raw.len() as u64), &extra);
            Ok(Content {
                key,
                name,
                bytes: Arc::new(raw),
                info,
                notes,
                body: Body::Image(frames),
                edit: None,
                merged: None,
                diff: None,
                inspect: Some(Box::new(inspect)),
            })
        }
        MemberKind::Audio => {
            let audio_src = match &source {
                SourceCtx::Archive { archive_key, member_name, .. } => {
                    if let Some(loc_audio) = game.localized_audio(archive_key, member_name)? {
                        notes.push(prop(tr!("显示", "Shown"), tr!("工作稿（audio\\new）", "working copy (audio\\new)")));
                        unwrap_layer(&loc_audio)?.0
                    } else {
                        unwrapped
                    }
                }
                SourceCtx::File(_) => unwrapped,
            };
            let (std_bytes, codec_desc, bw_hdr) = if audio::is_bw(&audio_src) {
                let (b, ext, hdr_opt) = audio::unwrap_to_standard(&audio_src)?;
                let tag = if let Some(ref hdr) = hdr_opt {
                    notes.push(prop(tr!("音频声道", "Channels"), hdr.channels));
                    notes.push(prop(tr!("采样率", "Sample rate"), format!("{} Hz", hdr.sample_rate)));
                    let magic_tag = std::str::from_utf8(&hdr.magic).unwrap_or("bw").trim().to_ascii_uppercase();
                    format!("{magic_tag} ({})", ext.to_ascii_uppercase())
                } else {
                    format!("BW ({})", ext.to_ascii_uppercase())
                };
                (b, tag, hdr_opt)
            } else {
                let desc = if audio_src.starts_with(b"OggS") { "OGG" } else { "WAV" };
                (audio_src.clone(), desc.to_owned(), None)
            };
            let (mut decoded, fmt_name, inner_inspect) = vnab_core::media::decode_audio_inspect(&std_bytes)?;
            let mut inspect = None;
            if let Some(ref hdr) = bw_hdr {
                let total_frames = decoded.frames() as u64;
                if hdr.loop_enabled && u64::from(hdr.loop_start) < total_frames {
                    let s = u64::from(hdr.loop_start);
                    decoded.loop_range = Some((s, total_frames));
                    let rate = f64::from(decoded.rate.max(1));
                    notes.push(prop(tr!("循环", "Loop"), format!("{s}..{total_frames} ({:.2} s – {:.2} s)", s as f64 / rate, total_frames as f64 / rate)));
                }
                inspect = audio::inspect_bw(&audio_src, Some(total_frames), Some(decoded.rate));
            }
            if let Some(inner) = inner_inspect {
                match &mut inspect {
                    Some(rep) => rep.merge(inner),
                    None => inspect = Some(inner),
                }
            }
            let extra = vec![format!("{} Hz", decoded.rate), format!("{:.1} s", decoded.seconds()), fmt_name];
            let info = info_line(&codec_desc, "", "", &wrap_str, Some(raw.len() as u64), &extra);
            Ok(Content {
                key,
                name,
                bytes: Arc::new(raw),
                info,
                notes,
                body: Body::Audio(Arc::new(decoded)),
                edit: None,
                merged: None,
                diff: None,
                inspect: inspect.map(Box::new),
            })
        }
        MemberKind::Video => {
            let movie = match source {
                SourceCtx::File(p) if wrap == Wrapper::None => MovieSource::File(p),
                SourceCtx::Archive { archive_path, member_offset, member_len, .. } if wrap == Wrapper::None => {
                    MovieSource::Range { path: archive_path, offset: member_offset, len: member_len }
                }
                _ => MovieSource::Bytes(Arc::new(unwrapped)),
            };
            let (info, body, inspect) = video_body_inspect(movie, raw.len() as u64);
            Ok(Content { key, name, bytes: Arc::new(Vec::new()), info, notes, body, edit: None, merged: None, diff: None, inspect: inspect.map(Box::new) })
        }
        MemberKind::Script(sk) => {
            let (edit, wk_candidate) = match (&source, sk) {
                (SourceCtx::Archive { archive_key, member_name, .. }, ScriptKind::CompiledV1) => {
                    let saved = workplace::join_member(&Text::Scr.wk().under(&game.data.work), &format!("{archive_key}/{member_name}.txt"))?;
                    let e = Edit { saved: saved.clone(), kind: format!("v1:{archive_key}\t{member_name}"), game: Some(game.data.root.clone()) };
                    (Some(e), Some(saved))
                }
                (SourceCtx::Archive { archive_key, member_name, .. }, ScriptKind::CompactBp) => {
                    let saved = workplace::join_member(&Text::Scr.wk().under(&game.data.work), &format!("{archive_key}/{member_name}.txt"))?;
                    let e = Edit { saved: saved.clone(), kind: format!("bp:{archive_key}\t{member_name}"), game: Some(game.data.root.clone()) };
                    (Some(e), Some(saved))
                }
                (SourceCtx::File(p), sk) if p.starts_with(&game.data.root) && !p.starts_with(&game.data.work) => {
                    let rel = p.strip_prefix(&game.data.root).unwrap_or(p).to_string_lossy().replace('\\', "/");
                    let saved = workplace::join_member(&Text::Scr.wk().under(&game.data.work), &format!("_loose/{rel}.txt"))?;
                    let prefix = if sk == ScriptKind::CompactBp { "bp_file" } else { "v1_file" };
                    let e = Edit { saved: saved.clone(), kind: format!("{prefix}:{rel}"), game: Some(game.data.root.clone()) };
                    (Some(e), Some(saved))
                }
                _ => (None, None),
            };
            let (text, table) = if let Some(ref wk_p) = wk_candidate
                && wk_p.is_file()
                && let Ok(wk_text) = vnab_core::fsx::read_text(wk_p)
            {
                notes.push(prop(tr!("显示", "Shown"), tr!("工作稿（scr\\wk）", "working copy (scr\\wk)")));
                let tbl = script::build_asm_table(&wk_text);
                (wk_text, tbl)
            } else {
                let (_, t, tbl) = script::disassemble_to_text_and_table(&unwrapped, cp)?;
                (t, tbl)
            };
            let lines: Vec<String> = text.lines().map(str::to_owned).collect();
            let diff = match &source {
                SourceCtx::Archive { archive_key, member_name, .. } => game.update_diff(archive_key, member_name, &lines, cp),
                SourceCtx::File(_) => None,
            };
            let extra = vec![trf!("{} 行", "{} lines", lines.len())];
            let info = info_line(sk.label(), cp.name(), "", &wrap_str, Some(raw.len() as u64), &extra);
            let body = Body::text(lines, Some(table));
            Ok(Content { key, name, bytes: Arc::new(raw), info, notes, body, edit, merged: None, diff, inspect: None })
        }
        MemberKind::Data(dk) => {
            let (edit, wk_candidate, wk_label) = match (&source, dk) {
                (_, DataKind::Sud) => (None, None, ""),
                (SourceCtx::File(p), DataKind::Gdb) => {
                    let fname = p.file_name().map_or_else(|| "BGI.gdb".to_owned(), |n| n.to_string_lossy().into_owned());
                    let saved = workplace::join_member(&Text::Save.wk().under(&game.data.work), &format!("{fname}.toml"))?;
                    let e = Edit { saved: saved.clone(), kind: format!("save:{fname}"), game: Some(game.data.root.clone()) };
                    (Some(e), Some(saved), tr!("工作稿（save\\wk）", "working copy (save\\wk)"))
                }
                (SourceCtx::Archive { archive_key, member_name, .. }, _) => {
                    let saved = workplace::join_member(&Text::Data.wk().under(&game.data.work), &format!("{archive_key}/{member_name}.toml"))?;
                    let e = Edit { saved: saved.clone(), kind: format!("data_arc:{archive_key}\t{member_name}"), game: Some(game.data.root.clone()) };
                    (Some(e), Some(saved), tr!("工作稿（data\\wk）", "working copy (data\\wk)"))
                }
                (SourceCtx::File(p), dk) if p.starts_with(&game.data.root) && !p.starts_with(&game.data.work) => {
                    let rel = p.strip_prefix(&game.data.root).unwrap_or(p).to_string_lossy().replace('\\', "/");
                    let saved = workplace::join_member(&Text::Data.wk().under(&game.data.work), &format!("_loose/{rel}.toml"))?;
                    let tag = match dk {
                        DataKind::Gdb => "gdb",
                        DataKind::Bsi => "bsi",
                        DataKind::AnmDef => "anmdef",
                        DataKind::ScenarioDb => "scenariodb",
                        DataKind::StringsDb => "stringsdb",
                        DataKind::Bwef => "bwef",
                        DataKind::Sud => "sud",
                    };
                    let e = Edit { saved: saved.clone(), kind: format!("data_file:{tag}\t{rel}"), game: Some(game.data.root.clone()) };
                    (Some(e), Some(saved), tr!("工作稿（data\\wk）", "working copy (data\\wk)"))
                }
                _ => (None, None, ""),
            };
            let toml_text = if let Some(ref wk_p) = wk_candidate
                && wk_p.is_file()
                && let Ok(wk_text) = vnab_core::fsx::read_text(wk_p)
            {
                notes.push(prop(tr!("显示", "Shown"), wk_label));
                wk_text
            } else {
                data::export_to_toml_with(dk, &unwrapped, cp)?
            };
            let lines: Vec<String> = toml_text.lines().map(str::to_owned).collect();
            let diff = match &source {
                SourceCtx::Archive { archive_key, member_name, .. } => game.update_diff(archive_key, member_name, &lines, cp),
                SourceCtx::File(_) => None,
            };
            let table = match dk {
                DataKind::Bwef => {
                    if let Ok(doc) = toml::from_str::<data::BwefDoc>(&toml_text).or_else(|_| data::parse_bwef(&unwrapped, cp)) {
                        if !doc.voice.is_empty() {
                            notes.push(prop(tr!("配对语音", "Paired voice"), &doc.voice));
                        }
                        let dur_s = (doc.frames.len() as u64 * u64::from(doc.frame_ms)) as f64 / 1000.0;
                        notes.push(prop(
                            tr!("口型帧", "Lipsync frames"),
                            trf!("{} 帧 · {} ms/帧 · {:.2} s", "{} frames · {} ms/frame · {:.2} s", doc.frames.len(), doc.frame_ms, dur_s),
                        ));
                        let mut hist = std::collections::BTreeMap::<u32, usize>::new();
                        for &lv in &doc.frames {
                            *hist.entry(lv).or_insert(0) += 1;
                        }
                        if !hist.is_empty() {
                            let dist: Vec<String> = hist.iter().map(|(lv, cnt)| format!("{lv}: {cnt}")).collect();
                            notes.push(prop(tr!("口型分布", "Level counts"), dist.join(" · ")));
                        }
                        let frames_hdr = lines.iter().position(|l| l.starts_with("frames =")).unwrap_or(0);
                        let rows: Vec<(usize, Vec<String>)> = doc
                            .frames
                            .iter()
                            .enumerate()
                            .map(|(idx, &lv)| {
                                let t_ms = idx as u64 * u64::from(doc.frame_ms);
                                let state = match lv {
                                    0 => tr!("闭口", "Closed").to_owned(),
                                    1 => tr!("半开", "Half").to_owned(),
                                    2 => tr!("张口", "Open").to_owned(),
                                    n => trf!("扩展 ({n})", "Extra ({n})"),
                                };
                                let line_no = (frames_hdr + 1 + idx / 20).min(lines.len().saturating_sub(1));
                                (line_no, vec![idx.to_string(), t_ms.to_string(), lv.to_string(), state])
                            })
                            .collect();
                        Table::grid(
                            vec![
                                tr!("帧号", "Frame").to_owned(),
                                tr!("时间 (ms)", "Time (ms)").to_owned(),
                                tr!("口型值", "Level").to_owned(),
                                tr!("状态", "State").to_owned(),
                            ],
                            rows,
                        )
                    } else {
                        Table::new(TableKind::Kv, kv_rows(&lines, '#'))
                    }
                }
                DataKind::Sud => {
                    if let Ok(doc) = data::parse_sud(&unwrapped, cp) {
                        notes.push(prop(tr!("保存时间", "Saved at"), &doc.saved_at));
                        if !doc.title.is_empty() {
                            notes.push(prop(tr!("章节", "Chapter"), &doc.title));
                        }
                        notes.push(prop(tr!("调用栈", "Call stack"), trf!("{} 层", "{} frames", doc.scripts.len())));
                        notes.push(prop(tr!("缩略图", "Thumbnail"), size(doc.thumbnail_bytes as u64)));
                        notes.push(prop(
                            tr!("VM 快照", "VM snapshot"),
                            trf!("DCFS {} 帧 × {}", "DCFS {} frames × {}", doc.dcfs_frame_count, size(u64::from(doc.dcfs_frame_size))),
                        ));
                        if !doc.preload_graphics.is_empty() {
                            notes.push(prop(tr!("预加载图形", "Preload graphics"), items(doc.preload_graphics.len(), "项", "items")));
                        }
                    }
                    Table::new(TableKind::Kv, kv_rows(&lines, '#'))
                }
                _ => Table::new(TableKind::Kv, kv_rows(&lines, '#')),
            };
            let info = info_line(dk.label(), cp.name(), "", &wrap_str, Some(raw.len() as u64), &[]);
            let body = Body::text(lines, Some(table));
            Ok(Content { key, name, bytes: Arc::new(raw), info, notes, body, edit, merged: None, diff, inspect: None })
        }
        MemberKind::Binary => {
            if is_plain_text_ext(&name) {
                let low = name.to_ascii_lowercase();
                let edit = match &source {
                    SourceCtx::File(p) if p.starts_with(&game.data.work) => {
                        Some(Edit { saved: p.clone(), kind: "plain_text".to_owned(), game: Some(game.data.root.clone()) })
                    }
                    SourceCtx::File(p) if p.starts_with(&game.data.root) => {
                        let rel = p.strip_prefix(&game.data.root).unwrap_or(p).to_string_lossy().replace('\\', "/");
                        let saved = workplace::join_member(&ARCHIVE_OUT.under(&game.data.work), &rel)?;
                        Some(Edit { saved, kind: "plain_text".to_owned(), game: Some(game.data.root.clone()) })
                    }
                    _ => None,
                };
                let decoded = if let Some(ref e) = edit
                    && e.saved.is_file()
                    && matches!(&source, SourceCtx::File(p) if p != &e.saved)
                    && let Ok(wk_text) = vnab_core::fsx::read_text(&e.saved)
                {
                    notes.push(prop(tr!("显示", "Shown"), tr!("工作稿", "working copy")));
                    wk_text
                } else {
                    vnab_core::encoding::decode(&unwrapped, cp)
                };
                let lines: Vec<String> = decoded.lines().map(str::to_owned).collect();
                let diff = match &source {
                    SourceCtx::Archive { archive_key, member_name, .. } => game.update_diff(archive_key, member_name, &lines, cp),
                    SourceCtx::File(_) => None,
                };
                let tbl = if low.ends_with(".ini") || low.ends_with(".toml") || low.ends_with(".cfg") {
                    let mark = if low.ends_with(".toml") { '#' } else { ';' };
                    Some(Table::new(TableKind::Kv, kv_rows(&lines, mark)))
                } else {
                    None
                };
                let info = info_line(tr!("文本", "Text"), cp.name(), "", &wrap_str, Some(raw.len() as u64), &[]);
                return Ok(Content { key, name, bytes: Arc::new(raw), info, notes, body: Body::text(lines, tbl), edit, merged: None, diff, inspect: None });
            }
            let info = info_line(tr!("二进制", "Binary"), "", "", &wrap_str, Some(raw.len() as u64), &[]);
            let mut msgs = vec![trf!("大小：{}", "Size: {}", size(raw.len() as u64))];
            if !wrap.is_none() {
                msgs.push(trf!("解压后大小：{}", "Unwrapped size: {}", size(unwrapped.len() as u64)));
            }
            Ok(Content { key, name, bytes: Arc::new(raw), info, notes, body: Body::Info(msgs), edit: None, merged: None, diff: None, inspect: None })
        }
    }
}

fn cli_args(head: &[&str], arcs: &[String], only: &[String], settings: &EngineSettings) -> Vec<String> {
    let mut v: Vec<String> = head.iter().map(|s| (*s).to_owned()).collect();
    v.extend(arcs.iter().cloned());
    for o in only {
        v.extend(["--only".to_owned(), o.clone()]);
    }
    let read = codepage_arg(settings, SET_READ_ENCODING);
    let write = codepage_arg(settings, SET_WRITE_ENCODING);
    let mut push_opt = |flag: &str, val: Option<&str>| {
        if let Some(val) = val {
            v.extend([flag.to_owned(), val.to_owned()]);
        }
    };
    match head {
        ["scr" | "msg" | "save" | "data", "export"] => push_opt("--encoding", read),
        ["scr" | "save" | "data", "import"] => push_opt("--encoding", write),
        ["msg", "import"] => {
            push_opt("--read", read);
            push_opt("--encoding", write);
        }
        _ => {}
    }
    v
}

#[derive(Clone, Copy, Default)]
struct ArchiveKinds {
    script: bool,
    image: bool,
    audio: bool,
    data: bool,
}

impl ArchiveKinds {
    fn record(&mut self, m: Media) {
        match m {
            Media::Script => self.script = true,
            Media::Image => self.image = true,
            Media::Audio => self.audio = true,
            Media::Data => self.data = true,
            _ => {}
        }
    }

    const fn all_found(self) -> bool {
        self.script && self.image && self.audio && self.data
    }

    fn from_media(media: &[Media]) -> Self {
        let mut out = Self::default();
        for &m in media {
            out.record(m);
            if out.all_found() {
                break;
            }
        }
        out
    }
}

fn archive_tools(key: &str, group: Option<&str>, kinds: ArchiveKinds, settings: &EngineSettings) -> Vec<Tool> {
    let arcs = [key.to_owned()];
    let under = |d: vnab_core::workplace::Dir| format!("{}\\{}", d.note(), key.replace('/', "\\"));
    let a = |head: &[&str]| cli_args(head, &arcs, &[], settings);
    let mut list = vec![Tool::new(words::unpack_all(), format!("→ {}", under(ARCHIVE_UNPACK)), a(&["pak", "extract"])).produces(Produces::Original)];
    if kinds.script {
        list.push(Tool::new(words::export_all_disasm(), format!("→ {}", under(Text::Scr.txt())), a(&["scr", "export"])).produces(Produces::Text));
        list.push(Tool::new(words::export_all_pairs(), format!("→ {}", under(Text::Msg.txt())), a(&["msg", "export"])).produces(Produces::Pairs));
    }
    if kinds.image {
        list.push(Tool::new(words::export_all_png(), format!("→ {}", under(PIC_PNG)), a(&["pic", "export"])).produces(Produces::Png));
    }
    if kinds.audio {
        list.push(Tool::new(tr!("导出全部音频", "Export all audio"), format!("→ {}", under(AUDIO_RAW)), a(&["audio", "export"])).produces(Produces::Wav));
    }
    if kinds.data {
        list.push(Tool::new(words::export_all_data(), format!("→ {}", under(Text::Data.txt())), a(&["data", "export"])).produces(Produces::Text));
    }
    if kinds.script {
        list.push(Tool::new(words::build_scripts(), words::into_archive_out(&under(Text::Scr.wk())), a(&["scr", "import"])).write());
        list.push(Tool::new(words::import_pairs(), words::into_archive_out(&under(Text::Msg.wk())), a(&["msg", "import"])).write());
    }
    if kinds.image {
        list.push(Tool::new(words::convert_png(), format!("{} → {}", under(PIC_FIX_FINISH), under(PIC_NEW)), a(&["pic", "convert"])).write());
        list.push(Tool::new(words::import_png(), words::into_archive_out(&under(PIC_NEW)), a(&["pic", "import"])).write());
    }
    if kinds.audio {
        list.push(Tool::new(tr!("回封音频", "Repack audio"), words::into_archive_out(&under(AUDIO_NEW)), a(&["audio", "import"])).write());
    }
    if kinds.data {
        list.push(Tool::new(words::build_data(), words::into_archive_out(&under(Text::Data.wk())), a(&["data", "import"])).write());
    }
    list.push(Tool::new(words::repack(), words::into_archive_out(&under(ARCHIVE_UNPACK)), a(&["pak", "pack"])).write());
    if let Some(g) = group {
        for t in &mut list {
            t.group = g.to_owned();
        }
    }
    list
}

fn game_tools(game: &BgiGame, settings: &EngineSettings) -> Vec<Tool> {
    let whole = tr!("整个游戏", "Whole game");
    let a = |head: &[&str]| cli_args(head, &[], &[], settings);
    let t = |title: &str, note: &str, head: &[&str]| Tool::new(title, note, a(head)).group(whole);
    let mut out = vec![
        t(words::unpack_all(), &words::into(ARCHIVE_UNPACK), &["pak", "extract"]).produces(Produces::Original),
        t(words::export_all_disasm(), &words::into(Text::Scr.txt()), &["scr", "export"]).produces(Produces::Text),
        t(words::export_all_pairs(), &words::into(Text::Msg.txt()), &["msg", "export"]).produces(Produces::Pairs),
        t(words::export_all_png(), &words::into(PIC_PNG), &["pic", "export"]).produces(Produces::Png),
        t(tr!("导出全部音频", "Export all audio"), &words::into(AUDIO_RAW), &["audio", "export"]).produces(Produces::Wav),
        t(words::export_all_data(), &words::into(Text::Data.txt()), &["data", "export"]).produces(Produces::Text),
        t(words::save_export_all(), &words::into(Text::Save.txt()), &["save", "export"]).produces(Produces::Text),
        t(words::build_scripts(), &words::into_archive_out(&Text::Scr.wk().note()), &["scr", "import"]).write(),
        t(words::import_pairs(), &words::into_archive_out(&Text::Msg.wk().note()), &["msg", "import"]).write(),
        t(words::convert_png(), &format!("{} → {}", PIC_FIX_FINISH.note(), PIC_NEW.note()), &["pic", "convert"]).write(),
        t(words::import_png(), &words::into_archive_out(&PIC_NEW.note()), &["pic", "import"]).write(),
        t(tr!("回封音频", "Repack audio"), &words::into_archive_out(&AUDIO_NEW.note()), &["audio", "import"]).write(),
        t(words::build_data(), &words::into_archive_out(&Text::Data.wk().note()), &["data", "import"]).write(),
        t(words::repack(), &words::into_archive_out(&ARCHIVE_UNPACK.note()), &["pak", "pack"]).write(),
        t(words::save_import_all(), &format!("{} → {}", Text::Save.wk().note(), SAVE_OUT.note()), &["save", "import"]).write(),
        t(words::gallery_list(), "", &["pic", "gallery"]).info(),
        t(tr!("虚拟机与扩展指令", "VMs & custom opcodes"), "", &["scr", "vm"]).info(),
        t(words::game_info(), "", &["info"]).info(),
    ];
    for (key, arc) in &game.data.archives {
        let kinds = game.archive_kinds(arc);
        out.extend(archive_tools(key, Some(key), kinds, settings));
    }
    out
}

fn build_item_tools(game: &BgiGame, item: &Item, settings: &EngineSettings) -> Vec<Tool> {
    if is_missing(item) {
        return Vec::new();
    }
    let own = |p: &Path| p.starts_with(&game.data.root) && !p.starts_with(&game.data.work);
    match &item.loc {
        Loc::Path(p) if game.is_archive(p) && own(p) => {
            let Ok((key, arc)) = game.open_archive(p) else { return Vec::new() };
            let kinds = game.archive_kinds(&arc);
            archive_tools(&key, None, kinds, settings)
        }
        Loc::Path(p) if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("gdb")) && own(p) => {
            let name = p.file_name().map_or_else(|| "BGI.gdb".to_owned(), |n| n.to_string_lossy().into_owned());
            let only = [name.clone()];
            vec![
                Tool::new(words::save_export(), format!("→ {}\\{name}.toml", Text::Save.txt().note()), cli_args(&["save", "export"], &[], &only, settings))
                    .produces(Produces::Text),
                Tool::new(
                    words::save_import(),
                    format!("{}\\{name}.toml → {}", Text::Save.wk().note(), SAVE_OUT.note()),
                    cli_args(&["save", "import"], &[], &only, settings),
                )
                .write(),
            ]
        }
        Loc::Engine(_) => {
            let Some(loc) = item.loc.engine::<BgiLoc>() else { return Vec::new() };
            if !own(&loc.archive.path) {
                return Vec::new();
            }
            let member = loc.entry_name().to_owned();
            let arcs = [loc.archive_key.clone()];
            let only = [member];
            let under = |d: vnab_core::workplace::Dir| format!("{}\\{}", d.note(), loc.archive_key.replace('/', "\\"));
            let a = |head: &[&str]| cli_args(head, &arcs, &only, settings);
            match item.tag.media {
                Media::Script => vec![
                    Tool::new(words::export_disasm(), format!("→ {}", under(Text::Scr.txt())), a(&["scr", "export"])).produces(Produces::Text),
                    Tool::new(words::export_pairs(), format!("→ {}", under(Text::Msg.txt())), a(&["msg", "export"])).produces(Produces::Pairs),
                ],
                Media::Data => vec![Tool::new(words::export_data(), format!("→ {}", under(Text::Data.txt())), a(&["data", "export"])).produces(Produces::Text)],
                _ => Vec::new(),
            }
        }
        Loc::Path(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vnab_core::browse::{ExportRole, ImportKind, check_item_menu_bilingual, check_tools};

    fn check_menu_all(g: &BgiGame, item: &Item, settings: &EngineSettings) {
        check_item_menu_bilingual(item, || (g.item_tools(item, settings), g.export_actions(item, settings), g.import_actions(item, settings))).unwrap();
    }

    #[test]
    fn item_tools_follow_menu_conventions() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let tmp = std::env::temp_dir().join(format!("vnab_bgi_tools_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Archive")).unwrap();

        let v1_bytes = v1::assemble("#v1\n#encoding cp932\n\tpush_string(\"A\");\n\tf_01b();\n", None).unwrap();
        let img_frame = vnab_core::browse::Frame { width: 4, height: 4, channels: 4, pixels: vec![80; 4 * 4 * 4], delay_ms: 0 };
        let cbg_bytes = images::encode_cbg_v1(&img_frame, 32, None).unwrap();
        let bm_bytes = bm::encode_frames(std::slice::from_ref(&img_frame), 30, 32, None).unwrap();
        let wav_bytes = audio::wrap_pcm16_wav(&[0u8; 32], 44100, 2);
        let bw_bytes = audio::wrap_pcm_bw(&wav_bytes, None).unwrap();
        let mut stringsdb = vec![0u8; 4 + 32];
        stringsdb[0..4].copy_from_slice(&1u32.to_le_bytes());
        stringsdb[4..9].copy_from_slice(b"hello");

        let arc_si = tmp.join("Archive").join("data01000.arc");
        arc::pack_new(&arc_si, arc::Version::Arc2, &[("main", v1_bytes.as_slice()), ("sub/bg01", cbg_bytes.as_slice())]).unwrap();

        let arc_full = tmp.join("Archive").join("data02000.arc");
        arc::pack_new(
            &arc_full,
            arc::Version::Arc2,
            &[
                ("main2", v1_bytes.as_slice()),
                ("pic01", cbg_bytes.as_slice()),
                ("op.bm", bm_bytes.as_slice()),
                ("bgm01", bw_bytes.as_slice()),
                ("stringsdb", stringsdb.as_slice()),
                ("op.mp4", b"\0\0\0\x18ftypisom\0\0\x02\0"),
                ("raw.bin", &[0x01, 0x02, 0x03, 0x04]),
            ],
        )
        .unwrap();

        std::fs::write(tmp.join("BGI.gdb"), b"BURIKO GDB 3.00\0").unwrap();
        std::fs::write(tmp.join("loose.v1"), &v1_bytes).unwrap();
        std::fs::write(tmp.join("loose.cbg"), &cbg_bytes).unwrap();
        std::fs::write(tmp.join("loose.bm"), &bm_bytes).unwrap();
        std::fs::write(tmp.join("loose.wav"), &wav_bytes).unwrap();
        std::fs::write(tmp.join("loose._bsi"), b"dummy").unwrap();
        std::fs::write(tmp.join("game.exe"), b"MZ\x90\0").unwrap();

        let g = BgiGame::open(&tmp).unwrap();
        let settings = EngineSettings::default();
        let mut by_group: std::collections::BTreeMap<String, Vec<Tool>> = std::collections::BTreeMap::new();
        for t in g.tools(&settings) {
            by_group.entry(t.group.clone()).or_default().push(t);
        }
        for (grp, list) in &by_group {
            check_tools(grp, list).unwrap();
        }

        // 仅含脚本和图片的封包不应暴露音频或数据表批量工具。
        let arc_si_item =
            Item { name: "data01000.arc".into(), kind: ItemKind::Archive, size: 100, count: Some(2), time: 0, loc: Loc::Path(arc_si), tag: Tag::default() };
        check_menu_all(&g, &arc_si_item, &settings);
        let si_heads: Vec<String> = g.item_tools(&arc_si_item, &settings).iter().map(|t| t.args[..2].join(" ")).collect();
        assert_eq!(si_heads, ["pak extract", "scr export", "msg export", "pic export", "scr import", "msg import", "pic convert", "pic import", "pak pack"]);
        assert!(g.export_actions(&arc_si_item, &settings).is_empty());
        assert_eq!(
            g.import_actions(&arc_si_item, &settings).iter().map(|a| (a.id.as_str(), a.kind)).collect::<Vec<_>>(),
            [(action_id::ADD_MEMBER, ImportKind::Add)]
        );

        // 包含四类资源的封包应同时暴露脚本 / 图片 / 音频 / 数据表批量工具。
        let arc_full_item = Item {
            name: "data02000.arc".into(),
            kind: ItemKind::Archive,
            size: 100,
            count: Some(7),
            time: 0,
            loc: Loc::Path(arc_full.clone()),
            tag: Tag::default(),
        };
        check_menu_all(&g, &arc_full_item, &settings);
        let full_heads: Vec<String> = g.item_tools(&arc_full_item, &settings).iter().map(|t| t.args[..2].join(" ")).collect();
        assert!(full_heads.contains(&"audio export".to_owned()) && full_heads.contains(&"audio import".to_owned()));
        assert!(full_heads.contains(&"data export".to_owned()) && full_heads.contains(&"data import".to_owned()));

        // 覆盖所有封包成员类型：脚本、图片、.bm 动画、音频、数据表、视频、二进制。
        for it in g.list_archive(&g.data.archives[0].1.path).unwrap() {
            check_menu_all(&g, &it, &settings);
        }
        for it in g.list_archive(&arc_full).unwrap() {
            check_menu_all(&g, &it, &settings);
            match it.name.as_str() {
                "pic01" | "op.bm" | "bgm01" => {
                    assert!(g.item_tools(&it, &settings).is_empty(), "{} should not have colliding single-item tool", it.name);
                    let exp = g.export_actions(&it, &settings);
                    assert_eq!(exp.len(), 2);
                    assert_eq!(exp[0].role, ExportRole::Canonical);
                    assert_eq!(exp[1].role, ExportRole::Raw);
                }
                "main2" => {
                    assert_eq!(g.item_tools(&it, &settings).len(), 2);
                    assert_eq!(g.export_actions(&it, &settings).len(), 2);
                }
                "stringsdb" => {
                    assert_eq!(g.item_tools(&it, &settings).len(), 1);
                    assert_eq!(g.export_actions(&it, &settings).len(), 2);
                }
                "op.mp4" => {
                    assert!(g.item_tools(&it, &settings).is_empty());
                    assert_eq!(g.export_actions(&it, &settings).len(), 1);
                    assert_eq!(g.export_actions(&it, &settings)[0].role, ExportRole::Raw);
                }
                "raw.bin" => {
                    assert_eq!(it.tag.media, Media::Binary);
                    assert!(g.item_tools(&it, &settings).is_empty());
                    assert!(g.export_actions(&it, &settings).is_empty());
                    assert_eq!(g.import_actions(&it, &settings).iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), [action_id::DELETE_MEMBER]);
                }
                _ => {}
            }
        }

        // 磁盘散文件：.gdb 存档、脚本、图片、.bm 动画、音频、数据表、.exe 可执行文件及缺失占位项。
        let root_items = g.children(&Loc::Path(tmp.clone()), &settings).unwrap();
        for it in &root_items {
            check_menu_all(&g, it, &settings);
        }
        let by_name = |n: &str| root_items.iter().find(|i| i.name == n).expect(n);
        let gdb_item = by_name("BGI.gdb");
        assert_eq!(g.export_actions(gdb_item, &settings).len(), 2);
        let gdb_imp = g.import_actions(gdb_item, &settings);
        assert_eq!(gdb_imp.len(), 1);
        assert_eq!(gdb_imp[0].id, action_id::REPLACE_RAW);
        assert_eq!(gdb_imp[0].extensions, ["gdb"]);
        for loose in ["loose.v1", "loose.cbg", "loose.bm", "loose.wav", "loose._bsi"] {
            let it = by_name(loose);
            let exp = g.export_actions(it, &settings);
            assert_eq!(exp.len(), 2, "loose file {loose} should expose canonical + raw export");
            assert_eq!(exp[0].id, action_id::EXPORT_EDITABLE);
            assert_eq!(exp[1].id, action_id::EXPORT_RAW);
        }
        let exe_item = by_name("game.exe");
        assert_eq!(exe_item.tag.media, Media::Binary);
        assert!(g.item_tools(exe_item, &settings).is_empty());
        assert!(g.export_actions(exe_item, &settings).is_empty());
        assert!(g.import_actions(exe_item, &settings).is_empty());

        let mut missing_item = gdb_item.clone();
        missing_item.tag.origin = Some(vnab_core::browse::Origin { label: "missing".into(), detail: "test".into(), missing: true });
        check_menu_all(&g, &missing_item, &settings);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn browse_virtual_paths_wk_priority_bp_rebuild_and_abi9_actions() {
        let tmp = std::env::temp_dir().join(format!("vnab_bgi_abi9_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Archive")).unwrap();

        let v1_bytes = v1::assemble("#v1\n#encoding cp932\n\tpush_string(\"A\");\n\tf_01b();\n", None).unwrap();
        let bp_bytes = bp::assemble("#bp\n#encoding cp932\n\tpushx(1, 640, 360);\n\tgrp1_current_surface_size_set();\n\tret();\n", None).unwrap();
        let img_frame = vnab_core::browse::Frame { width: 8, height: 8, channels: 4, pixels: vec![120; 8 * 8 * 4], delay_ms: 0 };
        let cbg_bytes = images::encode_cbg_v1(&img_frame, 32, None).unwrap();
        let bm_bytes = bm::encode_frames(std::slice::from_ref(&img_frame), 30, 32, None).unwrap();
        let wav_bytes = audio::wrap_pcm16_wav(&[0u8; 32], 44100, 2);
        let bw_bytes = audio::wrap_pcm_bw(&wav_bytes, None).unwrap();

        let arc1 = tmp.join("Archive").join("data01000.arc");
        let arc2 = tmp.join("Archive").join("data02000.arc");
        arc::pack_new(
            &arc1,
            arc::Version::Arc2,
            &[
                ("main", v1_bytes.as_slice()),
                ("ipl._bp", bp_bytes.as_slice()),
                ("sub/bg01", cbg_bytes.as_slice()),
                ("op.bm", bm_bytes.as_slice()),
                ("bgm01", bw_bytes.as_slice()),
            ],
        )
        .unwrap();
        arc::pack_new(&arc2, arc::Version::Arc2, &[("main", v1_bytes.as_slice())]).unwrap();
        std::fs::write(tmp.join("readme.txt"), "hello world").unwrap();

        let game = BgiGame::open(&tmp).unwrap();
        let mut settings = EngineSettings::default();
        settings.insert(vnab_core::browse::VIRTUAL_PATHS.to_owned(), toml::Value::Boolean(true));

        // 虚拟路径将封包合并到原生 ipl._bp 命名空间并展开嵌套目录
        let vroot = game.children(&Loc::Path(tmp.clone()), &settings).unwrap();
        let script_ns = vroot.iter().find(|i| i.kind == ItemKind::Group && i.name == "Script").expect("Script native namespace");
        let script_items = game.children(&script_ns.loc, &settings).unwrap();
        assert!(script_items.iter().any(|i| i.kind == ItemKind::Group && i.name == "sub"));
        assert!(script_items.iter().any(|i| i.kind == ItemKind::File && i.name == "ipl._bp"));

        // 散文本文件原地编辑
        let loose_content = game.load(&Loc::Path(tmp.join("readme.txt")), &settings, &Task::silent()).unwrap();
        assert!(loose_content.edit.is_some());

        // 检查封包 1 中的成员项
        let items1 = game.list_archive(&arc1).unwrap();
        let main_item = items1.iter().find(|i| i.name == "main").unwrap();
        let bp_item = items1.iter().find(|i| i.name == "ipl._bp").unwrap();
        let bg_item = items1.iter().find(|i| i.name == "sub/bg01").unwrap();
        let bm_item = items1.iter().find(|i| i.name == "op.bm").unwrap();
        let bw_item = items1.iter().find(|i| i.name == "bgm01").unwrap();

        // 增量回封：先编辑 main (v1)，再编辑 ipl._bp，两处修改均保留在 archive\out 中
        let main_c = game.load(&main_item.loc, &settings, &Task::silent()).unwrap();
        let main_edit = main_c.edit.unwrap();
        game.rebuild(&main_edit, "#v1\n#encoding cp932\n\tpush_string(\"EDITED\");\n\tf_01b();\n", &settings, &Task::silent()).unwrap();

        // 预览此时优先读取 wk 工作稿
        let main_c2 = game.load(&main_item.loc, &settings, &Task::silent()).unwrap();
        assert!(main_c2.notes.iter().any(|n| n.contains("scr\\wk")));

        let bp_c = game.load(&bp_item.loc, &settings, &Task::silent()).unwrap();
        let bp_edit = bp_c.edit.unwrap();
        assert!(bp_edit.kind.starts_with("bp:"));
        game.rebuild(&bp_edit, "#bp\n#encoding cp932\n\tpushx(1, 960, 540);\n\tgrp1_current_surface_size_set();\n\tret();\n", &settings, &Task::silent())
            .unwrap();

        // ABI 11 导出动作与单文件导出（export_actions / export_item）
        let exp_dir = tmp.join("workplace").join("abi11_test");
        std::fs::create_dir_all(&exp_dir).unwrap();
        assert!(game.export_actions(bg_item, &settings).iter().any(|a| a.id == action_id::EXPORT_EDITABLE && a.suggested_name == "bg01.png"));
        assert!(game.export_actions(bg_item, &settings).iter().any(|a| a.id == action_id::EXPORT_RAW && a.suggested_name == "bg01"));
        let png_out = exp_dir.join("bg01.png");
        game.export_item(&bg_item.loc, action_id::EXPORT_EDITABLE, &png_out, &settings, &Task::silent()).unwrap();
        assert!(png_out.is_file());
        let bm_dir = exp_dir.join("op_frames");
        game.export_item(&bm_item.loc, action_id::EXPORT_EDITABLE, &bm_dir, &settings, &Task::silent()).unwrap();
        assert!(bm_dir.join(bm::FRAMES_TOML).is_file());
        let wav_out = exp_dir.join("bgm01.wav");
        game.export_item(&bw_item.loc, action_id::EXPORT_EDITABLE, &wav_out, &settings, &Task::silent()).unwrap();
        assert!(wav_out.is_file());

        // ABI 11 导入动作与写回接口（import_actions / import_item / write_item）
        assert!(game.import_actions(bg_item, &settings).iter().any(|a| a.id == action_id::REPLACE_IMAGE));
        assert!(game.import_actions(bm_item, &settings).iter().any(|a| a.id == action_id::IMPORT_FRAMES));
        assert!(game.import_actions(bw_item, &settings).iter().any(|a| a.id == action_id::IMPORT_AUDIO));
        assert!(game.import_actions(bw_item, &settings).iter().any(|a| a.id == action_id::DELETE_MEMBER));

        game.import_item(&bg_item.loc, action_id::REPLACE_IMAGE, Some(&png_out), &settings, &Task::silent()).unwrap();
        game.import_item(&bm_item.loc, action_id::IMPORT_FRAMES, Some(&bm_dir), &settings, &Task::silent()).unwrap();
        game.import_item(&bw_item.loc, action_id::IMPORT_AUDIO, Some(&wav_out), &settings, &Task::silent()).unwrap();

        let extra_file = exp_dir.join("added.bin");
        std::fs::write(&extra_file, b"EXTRA123").unwrap();
        game.import_item(&Loc::Path(arc1.clone()), action_id::ADD_MEMBER, Some(&extra_file), &settings, &Task::silent()).unwrap();
        game.write_item(&bp_item.loc, action_id::REPLACE_RAW, b"RAW_OVERRIDE", &settings, &Task::silent()).unwrap();
        game.import_item(&bw_item.loc, action_id::DELETE_MEMBER, None, &settings, &Task::silent()).unwrap();

        // 验证所有增量改动都已完整累积到 archive\out
        let out_arc = game.data.archive_out_path(0).unwrap();
        let reopened = Archive::open(&out_arc).unwrap();
        assert!(reopened.find("bgm01").is_none());
        assert_eq!(reopened.raw_slice(reopened.find("added.bin").unwrap()).unwrap(), b"EXTRA123");
        assert_eq!(reopened.raw_slice(reopened.find("ipl._bp").unwrap()).unwrap(), b"RAW_OVERRIDE");
        let main_parsed = v1::parse(reopened.raw_slice(reopened.find("main").unwrap()).unwrap(), Codepage::Cp932).unwrap();
        assert!(matches!(&main_parsed.insts[0].args[0], v1::V1Val::String { text, .. } if text == "EDITED"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn virtual_paths_groups_large_flat_archives_and_marks_script_update_diff() {
        let tmp = std::env::temp_dir().join(format!("vnab_bgi_vgrp_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Archive")).unwrap();

        let v1_old = v1::assemble("#v1\n#encoding cp932\n\tpush_string(\"OLD\");\n\tf_01b();\n", None).unwrap();
        let v1_new = v1::assemble("#v1\n#encoding cp932\n\tpush_string(\"NEW\");\n\tf_01b();\n", None).unwrap();
        let mut owned: Vec<(String, Vec<u8>)> = Vec::new();
        owned.push(("main".to_owned(), v1_old));
        for i in 0..220 {
            owned.push((format!("vo_{:02}_{:03}", i / 30, i % 30), b"OggS\0\0\0\0\0\0\0\0".to_vec()));
        }
        let refs: Vec<(&str, &[u8])> = owned.iter().map(|(k, v)| (k.as_str(), v.as_slice())).collect();
        arc::pack_new(&tmp.join("Archive").join("data01000.arc"), arc::Version::Arc2, &refs).unwrap();
        arc::pack_new(&tmp.join("Archive").join("data02000.arc"), arc::Version::Arc2, &[("main", v1_new.as_slice())]).unwrap();

        let game = BgiGame::open(&tmp).unwrap();
        let mut settings = EngineSettings::default();
        settings.insert(vnab_core::browse::VIRTUAL_PATHS.to_owned(), toml::Value::Boolean(true));

        // 按 ipl._bp 原生命名空间归整，超过 200 成员自动按前缀分组，不裸扔根目录。
        let vroot = game.children(&Loc::Path(tmp.clone()), &settings).unwrap();
        assert!(vroot.len() <= 10, "root should be grouped into native namespaces, got {}", vroot.len());
        let scripts_dir = vroot.iter().find(|i| i.kind == ItemKind::Group && i.name == "Script").expect("Script namespace");

        // 221 项经 vnab_kit::groups 自动按前缀分虚拟子目录；main 由 data02000 覆盖 data01000，留在基准槽位并带 update 标签与差异！
        let script_children = game.children(&scripts_dir.loc, &settings).unwrap();
        assert!(script_children.iter().any(|i| i.kind == ItemKind::Group), "entries > 200 should split into virtual subgroups");
        let main_it = script_children.iter().find(|i| i.name == "main").expect("main script");
        assert_eq!(main_it.tag.origin.as_ref().map(|o| o.label.as_str()), Some("update"));
        let content = game.load(&main_it.loc, &settings, &Task::silent()).unwrap();
        assert!(content.notes.iter().any(|n| n.contains("data01000") && n.contains("data02000")), "{:?}", content.notes);
        let diff = content.diff.as_ref().expect("BGI update script must produce Content::diff");
        assert!(!diff.is_empty(), "diff must contain OLD -> NEW change");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn update_badge_distinguishes_modified_and_identical_overrides() {
        let tmp = std::env::temp_dir().join(format!("vnab_bgi_upd_same_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Archive")).unwrap();

        let v1_old = v1::assemble("#v1\n#encoding cp932\n\tpush_string(\"OLD\");\n\tf_01b();\n", None).unwrap();
        let v1_new = v1::assemble("#v1\n#encoding cp932\n\tpush_string(\"NEW\");\n\tf_01b();\n", None).unwrap();
        let v1_same_dsc = codec::encode_dsc(&v1_old, None).unwrap();

        arc::pack_new(
            &tmp.join("Archive").join("data01000.arc"),
            arc::Version::Arc2,
            &[("changed", v1_old.as_slice()), ("same_raw", v1_old.as_slice()), ("same_wrap", v1_old.as_slice()), ("base_only", v1_old.as_slice())],
        )
        .unwrap();
        arc::pack_new(
            &tmp.join("Archive").join("data02000.arc"),
            arc::Version::Arc2,
            &[("changed", v1_new.as_slice()), ("same_raw", v1_old.as_slice()), ("same_wrap", v1_same_dsc.as_slice())],
        )
        .unwrap();

        let game = BgiGame::open(&tmp).unwrap();
        let mut settings = EngineSettings::default();
        settings.insert(vnab_core::browse::VIRTUAL_PATHS.to_owned(), toml::Value::Boolean(true));

        let vroot = game.children(&Loc::Path(tmp.clone()), &settings).unwrap();
        let script_ns = vroot.iter().find(|i| i.kind == ItemKind::Group && i.name == "Script").expect("Script namespace");
        let items = game.children(&script_ns.loc, &settings).unwrap();
        let find = |n: &str| items.iter().find(|i| i.name == n).expect(n);

        let changed_o = find("changed").tag.origin.as_ref().expect("changed update origin");
        assert_eq!(changed_o.label, "update");
        assert!(!changed_o.is_update_same());

        let same_raw_o = find("same_raw").tag.origin.as_ref().expect("same_raw update origin");
        assert!(same_raw_o.is_update_same(), "same_raw label: {}", same_raw_o.label);

        let same_wrap_o = find("same_wrap").tag.origin.as_ref().expect("same_wrap update origin");
        assert!(same_wrap_o.is_update_same(), "same_wrap label: {}", same_wrap_o.label);

        assert!(find("base_only").tag.origin.is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn virtual_paths_regularizes_serialized_archives_lipsync_and_archive_dir_dedup() {
        let tmp = std::env::temp_dir().join(format!("vnab_bgi_serial_vfs_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Archive")).unwrap();

        let v1_a = v1::assemble("#v1\n#encoding cp932\n\tpush_string(\"A\");\n\tf_01b();\n", None).unwrap();
        let v1_b = v1::assemble("#v1\n#encoding cp932\n\tpush_string(\"B\");\n\tf_01b();\n", None).unwrap();
        let bp_bytes = bp::assemble("#bp\n#encoding cp932\n\tret();\n", None).unwrap();

        arc::pack_new(&tmp.join("system.arc"), arc::Version::Arc2, &[("ipl._bp", bp_bytes.as_slice())]).unwrap();
        // 两个封包共超过 30 个脚本，使 Script 展示带自动提示后缀的封包目录
        let mut p1000: Vec<(String, Vec<u8>)> = (0..18).map(|i| (format!("sys_{i:02}"), v1_a.clone())).collect();
        p1000.push(("flow".into(), v1_a.clone()));
        let p1540: Vec<(String, Vec<u8>)> = (1..=15).map(|i| (format!("nana_b_{i:02}"), v1_a.clone())).collect();
        let r1000: Vec<(&str, &[u8])> = p1000.iter().map(|(k, v)| (k.as_str(), v.as_slice())).collect();
        let r1540: Vec<(&str, &[u8])> = p1540.iter().map(|(k, v)| (k.as_str(), v.as_slice())).collect();
        arc::pack_new(&tmp.join("Archive").join("data01000.arc"), arc::Version::Arc2, &r1000).unwrap();
        arc::pack_new(&tmp.join("Archive").join("data01540.arc"), arc::Version::Arc2, &r1540).unwrap();
        // 含配对 %s+ 口型同步文件（真实 DSC 封装 BWEF 格式）的语音封包
        let ogg = b"OggS\0\0\0\0\0\0\0\0";
        let make_lip = |voice: &str| {
            let bwef = data::encode_bwef(
                &data::BwefDoc {
                    format: "bwef".into(),
                    encoding: Some("cp932".into()),
                    version: 1,
                    reserved: 0,
                    header_size: data::BWEF_DEFAULT_HEADER_SIZE,
                    frame_ms: 40,
                    voice: voice.into(),
                    frames: vec![0, 1, 2, 1, 0],
                    header_tail_hex: String::new(),
                },
                None,
            )
            .unwrap();
            codec::encode_dsc(&bwef, None).unwrap()
        };
        let lip1 = make_lip("tu_0001");
        let lip2 = make_lip("tu_0002");
        arc::pack_new(
            &tmp.join("Archive").join("data04100.arc"),
            arc::Version::Arc2,
            &[("tu_0001", ogg.as_slice()), ("tu_0001+", lip1.as_slice()), ("tu_0002", ogg.as_slice()), ("tu_0002+", lip2.as_slice())],
        )
        .unwrap();
        // 成员较少的 Definition 封包直接平铺在 Definition 下
        arc::pack_new(&tmp.join("Archive").join("data06000.arc"), arc::Version::Arc2, &[("animation000", b"BurikoAnimationDefinition")]).unwrap();
        arc::pack_new(&tmp.join("Archive").join("data06010.arc"), arc::Version::Arc2, &[("animation010", b"BurikoAnimationDefinition")]).unwrap();
        // 补丁封包覆盖 nana_b_01，应保留在 Script/data01540 (nana_b) 并带 update 标记，不生成空 update01 目录
        arc::pack_new(&tmp.join("Archive").join("update01.arc"), arc::Version::Arc2, &[("nana_b_01", v1_b.as_slice())]).unwrap();
        // Archive/ 内存在散文件时目录保持可见，但已合并的 .arc 封包在其中隐藏
        std::fs::write(tmp.join("Archive").join("loose.png"), b"\x89PNG\r\n\x1a\n").unwrap();

        let game = BgiGame::open(&tmp).unwrap();
        let mut vp = EngineSettings::default();
        vp.insert(vnab_core::browse::VIRTUAL_PATHS.to_owned(), toml::Value::Boolean(true));

        let vroot = game.children(&Loc::Path(tmp.clone()), &vp).unwrap();
        let top_names: Vec<&str> = vroot.iter().map(|i| i.name.as_str()).collect();
        for want in ["Script", "Voice", "Definition", "system", "Archive"] {
            assert!(top_names.contains(&want), "missing {want} in {top_names:?}");
        }
        assert!(!top_names.contains(&"update01"), "empty override-only update archive must not create folder: {top_names:?}");

        // 虚拟路径下 Archive/ 隐藏所有已合并 .arc 封包，仅保留 loose.png
        let arc_dir = game.children(&Loc::Path(tmp.join("Archive")), &vp).unwrap();
        assert_eq!(arc_dir.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["loose.png"]);

        // Script → data01540 (nana_b) → nana_b_01 带有 update 标记
        let script_ns = vroot.iter().find(|i| i.name == "Script").unwrap();
        let script_packs = game.children(&script_ns.loc, &vp).unwrap();
        let nana_pack = script_packs.iter().find(|i| i.name == "data01540 (nana_b)").expect("data01540 (nana_b)");
        let nana_files = game.children(&nana_pack.loc, &vp).unwrap();
        let nana01 = nana_files.iter().find(|i| i.name == "nana_b_01").unwrap();
        assert_eq!(nana01.tag.origin.as_ref().map(|o| o.label.as_str()), Some("update"));

        // Voice → lipsync 子目录收纳配对的 + 文件，语音音频仍直接列出，且 + 文件可解析为 BWEF 文本与帧表
        let voice_ns = vroot.iter().find(|i| i.name == "Voice").unwrap();
        let voice_children = game.children(&voice_ns.loc, &vp).unwrap();
        let lip_dir = voice_children.iter().find(|i| i.kind == ItemKind::Group && i.name == "lipsync").expect("lipsync group");
        assert_eq!(lip_dir.count, Some(2));
        let lip_files = game.children(&lip_dir.loc, &vp).unwrap();
        let lip_item = lip_files.iter().find(|i| i.name == "tu_0002+").expect("tu_0002+");
        assert_eq!(lip_item.tag.media, Media::Data);
        let lip_content = game.load(&lip_item.loc, &vp, &Task::silent()).unwrap();
        match &lip_content.body {
            Body::Text { lines, table: Some(tbl), .. } => {
                assert!(lines.iter().any(|l| l.contains("voice = \"tu_0002\"")));
                assert_eq!(tbl.kind, TableKind::Grid);
                assert_eq!(tbl.rows.len(), 5);
            }
            other => panic!("expected parsed BWEF text + grid table, got {other:?}"),
        }
        assert!(voice_children.iter().any(|i| i.kind == ItemKind::File && i.name == "tu_0001"));
        assert!(!voice_children.iter().any(|i| i.name == "tu_0001+"));

        // Definition 成员总数较少，直接平铺列出
        let def_ns = vroot.iter().find(|i| i.name == "Definition").unwrap();
        let def_files = game.children(&def_ns.loc, &vp).unwrap();
        assert_eq!(def_files.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["animation000", "animation010"]);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn overview_analysis_and_open_task_match_protocol() {
        struct CaptureSink(Arc<Mutex<Vec<vnab_core::log::Record>>>);
        impl vnab_core::task::Sink for CaptureSink {
            fn record(&self, r: &vnab_core::log::Record) {
                self.0.lock().unwrap_or_else(PoisonError::into_inner).push(r.clone());
            }
        }

        let tmp = std::env::temp_dir().join(format!("vnab_bgi_overview_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Archive")).unwrap();
        std::fs::create_dir_all(tmp.join("Save")).unwrap();

        let v1_a = v1::assemble("#v1\n#encoding cp932\n\tpush_string(\"A\");\n\tf_01b();\n", None).unwrap();
        let v1_b = v1::assemble("#v1\n#encoding cp932\n\tpush_string(\"B\");\n\tf_01b();\n", None).unwrap();
        arc::pack_new(&tmp.join("Archive").join("data01000.arc"), arc::Version::Arc2, &[("main", v1_a.as_slice()), ("sub01", v1_a.as_slice())]).unwrap();
        arc::pack_new(&tmp.join("Archive").join("update01.arc"), arc::Version::Arc2, &[("main", v1_b.as_slice())]).unwrap();
        std::fs::write(tmp.join("Save").join("BGI.gdb"), b"dummy").unwrap();

        vnab_core::i18n::with_zh(true, || {
            let captured = Arc::new(Mutex::new(Vec::new()));
            let task = Task::new(CaptureSink(captured.clone()));
            let game = BgiGame::open_task(&tmp, &task).unwrap();

            let recs = captured.lock().unwrap_or_else(PoisonError::into_inner);
            let read_lines: Vec<&Line> = recs
                .iter()
                .filter_map(|r| match r {
                    vnab_core::log::Record::Line(l) if l.cat == Cat::Read.name() => Some(l),
                    _ => None,
                })
                .collect();
            assert_eq!(read_lines.len(), 1, "{read_lines:?}");
            assert_eq!(read_lines[0].level, vnab_core::task::Level::Ok);
            assert!(
                read_lines[0].text.contains("2 封包") && read_lines[0].text.contains("3 成员") && read_lines[0].text.contains("1 update"),
                "{}",
                read_lines[0].text
            );
            assert!(!read_lines[0].value.is_empty());

            let (meta, grp) = vnab_core::log::overview::parse("BGI / Ethornell", game.analyze());
            assert_eq!(meta.badge.as_deref(), Some("BGI / Ethornell"));
            assert_eq!(meta.title.as_deref(), Some("BGI / Ethornell"));
            assert_eq!(meta.summary.as_deref(), Some("BURIKO ARC20 · 2 封包 · 1 update"));
            assert!(!meta.warn);
            let tip = meta.tip.as_deref().unwrap();
            assert!(tip.contains("BGI / Ethornell") && tip.contains("封包：2 封包 · 3 成员"), "{tip}");

            let pairs = match &grp.body[0] {
                vnab_core::log::Record::Pairs(p) => p,
                other => panic!("expected Pairs, got {other:?}"),
            };
            assert!(pairs.rows.iter().all(|r| r.key != "概览" && r.key != "Overview" && r.key != "存档" && r.key != "Saves"), "{pairs:?}");
            assert!(pairs.rows.iter().all(|r| r.key != "标题"));

            let table = match &grp.body[1] {
                vnab_core::log::Record::Table(t) => t,
                other => panic!("expected Table, got {other:?}"),
            };
            assert_eq!(table.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["封包", "成员", "update", "大小", "压缩"]);
            assert_eq!(table.rows.len(), 2);
            assert_eq!(table.rows[0][0], "Archive/data01000.arc");
            assert_eq!(table.rows[0][2], "1");
            assert_eq!(table.rows[0][4], "无");
        });

        // 含完整 x64 元信息与英文界面校验
        let mut rich = BgiData::open(tmp.clone(), None).unwrap();
        rich.meta.title = "テスト作品".to_owned();
        rich.meta.exe_name = "game64.exe".to_owned();
        rich.meta.exe_arch = "x64".to_owned();
        rich.meta.screen = Some((1920, 1080));
        rich.meta.player_names = vec!["主人公".to_owned()];
        rich.meta.cg_groups = vec![crate::game::CgGroup { page: 0, slot: 0, thumbnail: "th01".into(), members: vec!["cg01a".into(), "cg01b".into()] }];
        vnab_core::i18n::with_zh(false, || {
            let line = opened_line(&rich);
            assert!(line.text.contains("x64") && line.text.contains("1 update"), "{}", line.text);

            let (meta, grp) = vnab_core::log::overview::parse("BGI / Ethornell", crate::cmd::analysis(&rich));
            assert_eq!(meta.badge.as_deref(), Some("BGI · x64"));
            assert_eq!(meta.title.as_deref(), Some("BGI / Ethornell (x64)"));
            assert_eq!(meta.summary.as_deref(), Some("BURIKO ARC20 · 2 archives · 1 update"));
            let tip = meta.tip.as_deref().unwrap();
            assert!(tip.contains("BGI · x64") && tip.contains("1920×1080") && tip.contains("1 CG group"), "{tip}");

            let pairs = match &grp.body[0] {
                vnab_core::log::Record::Pairs(p) => p,
                other => panic!("expected Pairs, got {other:?}"),
            };
            let keys: Vec<&str> = pairs.rows.iter().map(|r| r.key.as_str()).collect();
            assert_eq!(keys, ["Title", "Executable", "Resolution", "Default names", "Gallery", "Scripts"]);
        });

        // 无 update 时自动隐藏 update 列并省略 summary 中的 update 段
        std::fs::remove_file(tmp.join("Archive").join("update01.arc")).unwrap();
        vnab_core::i18n::with_zh(true, || {
            let plain = BgiGame::open(&tmp).unwrap();
            let (meta, grp) = vnab_core::log::overview::parse("BGI / Ethornell", plain.analyze());
            assert_eq!(meta.summary.as_deref(), Some("BURIKO ARC20 · 1 封包"));
            let table = grp
                .body
                .iter()
                .find_map(|r| match r {
                    vnab_core::log::Record::Table(t) => Some(t),
                    _ => None,
                })
                .unwrap();
            assert_eq!(table.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["封包", "成员", "大小", "压缩"]);
        });

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
