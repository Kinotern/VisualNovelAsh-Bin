//! BISHOP 8 槽 9 前缀原生 VFS 四段链路与游戏全局元数据装载。
//!
//! 严格还原原引擎 exe（`sub_4737F0` / `sub_45ED80` / `sub_45F1E0` / `sub_45F460` /
//! `sub_45F740` / `sub_45F950` / `sub_4736F0`）：
//! - 8 槽 9 前缀：`graphics` (0)、`movie` (1)、`bgm` (2)、`bgs` (3)、`voice` (4)、`se` (5)、
//!   `anm` + `define` 共享槽 6、`embed` (7)；
//! - 三阶段注册：`Pass 0` `%s*.bsa` → `Pass 1` `%s*.mod` → `Pass 2` `%s*` 散目录递归遍历；
//! - 后注册无条件覆盖先注册（`散目录 > *.mod > *.bsa`），完整保留 `override_chain` 与同内容判定；
//! - 三阶段全部完成后统一迭代解析 `.link` 别名文件，使其自动指向最终生效的目标条目；
//! - 键名查找遵循引擎原生大小写敏感规则，封包内剥离首个 `.` 起扩展名，散目录内剥离末个 `.` 起扩展名。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result};
use vnab_core::Task;
use vnab_core::browse::Media;
use vnab_core::encoding::{self, Codepage};
use vnab_core::pe::PeImage;
use vnab_core::workplace;

use crate::bsa::{self, Archive};
use crate::bsg;
use crate::bsx::{self, BsxScript};
use crate::data::{self, BsxxCfg, BsxxIni, CgDat, SceneEntry};

/// 引擎硬编码的 8 个 VFS 槽位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VfsSlot {
    Graphics = 0,
    Movie = 1,
    Bgm = 2,
    Bgs = 3,
    Voice = 4,
    Se = 5,
    Define = 6,
    Embed = 7,
}

impl VfsSlot {
    /// 全部 8 个槽位（按引擎初始化顺序）。
    pub const ALL: [Self; 8] = [Self::Graphics, Self::Movie, Self::Bgm, Self::Bgs, Self::Voice, Self::Se, Self::Define, Self::Embed];

    /// 槽位对外显示的规范目录名（虚拟路径顶层目录名）。
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Graphics => "graphics",
            Self::Movie => "movie",
            Self::Bgm => "bgm",
            Self::Bgs => "bgs",
            Self::Voice => "voice",
            Self::Se => "se",
            Self::Define => "define",
            Self::Embed => "embed",
        }
    }

    /// 槽位扫描的文件名前缀列表（槽 6 同时匹配 `"anm"` 与 `"define"`）。
    #[must_use]
    pub const fn prefixes(self) -> &'static [&'static str] {
        match self {
            Self::Graphics => &["graphics"],
            Self::Movie => &["movie"],
            Self::Bgm => &["bgm"],
            Self::Bgs => &["bgs"],
            Self::Voice => &["voice"],
            Self::Se => &["se"],
            Self::Define => &["anm", "define"],
            Self::Embed => &["embed"],
        }
    }

    /// 按槽位名反查槽位枚举。
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.name().eq_ignore_ascii_case(name))
    }
}

/// 单次资源注册的来源描述。
#[derive(Debug, Clone)]
pub enum VfsOrigin {
    /// 来自 `.bsa` 或 `.mod` 封包。
    Archive { archive_idx: usize, member_idx: usize, archive_key: String, member_path: String, is_mod: bool },
    /// 来自散目录（最高优先级）。
    Loose { path: PathBuf, rel_path: String },
}

impl VfsOrigin {
    /// 人类可读的来源描述（如 `Graphics.bsa\bg\bg01001ab.bsg` 或 `bgm\bgm01.ogg`）。
    #[must_use]
    pub fn display_source(&self) -> String {
        match self {
            Self::Archive { archive_key, member_path, .. } => format!("{archive_key}\\{}", member_path.replace('/', "\\")),
            Self::Loose { rel_path, .. } => rel_path.replace('/', "\\"),
        }
    }

    /// 是否来自补丁源（`.mod` 或散目录）。
    #[must_use]
    pub fn is_patch_layer(&self) -> bool {
        match self {
            Self::Archive { is_mod, .. } => *is_mod,
            Self::Loose { .. } => true,
        }
    }

    /// 该来源下的逻辑展示路径（保留封包内目录结构以利编辑浏览）。
    #[must_use]
    pub fn tree_path(&self) -> String {
        match self {
            Self::Archive { member_path, .. } => member_path.clone(),
            Self::Loose { rel_path, .. } => {
                // 剥离顶层匹配槽目录名（如 `bgm/bgm01.ogg` → `bgm01.ogg`）
                match rel_path.split_once('/') {
                    Some((_, rest)) if !rest.is_empty() => rest.to_owned(),
                    _ => rel_path.clone(),
                }
            }
        }
    }

    /// 该来源的文件名（不含目录）。
    #[must_use]
    pub fn file_name(&self) -> String {
        match self {
            Self::Archive { member_path, .. } => member_path.rsplit('/').next().unwrap_or(member_path).to_owned(),
            Self::Loose { rel_path, .. } => rel_path.rsplit('/').next().unwrap_or(rel_path).to_owned(),
        }
    }
}

/// 单个 VFS 槽内已决议的最终资源条目。
#[derive(Debug, Clone)]
pub struct VfsEntry {
    /// 大小写敏感逻辑键名（已剥扩展名）。
    pub key: String,
    pub slot: VfsSlot,
    /// 当前生效的最高优先级来源。
    pub active: VfsOrigin,
    /// 被当前来源覆盖的早期来源链（按挂载先后排序，不含 `active`）。
    pub shadowed: Vec<VfsOrigin>,
    /// 若存在覆盖，当前来源与最初基线来源字节是否完全一致。
    pub update_same_as_base: bool,
    /// 若本条目经 `.link` 别名解析而成，记录目标逻辑键名与原始 `.link` 来源。
    pub link_target: Option<String>,
    pub link_origin: Option<VfsOrigin>,
    pub size: u64,
    pub media: Media,
}

impl VfsEntry {
    /// 是否有覆盖（包含 `.mod` 覆盖 `.bsa`、散目录覆盖 `.bsa`/`.mod` 或多卷覆盖）。
    #[must_use]
    pub fn is_overridden(&self) -> bool {
        !self.shadowed.is_empty()
    }
}

/// 游戏全局静态元数据摘要。
#[derive(Debug, Clone, Default)]
pub struct BishopMeta {
    pub exe_name: String,
    pub exe_arch: String,
    pub title: String,
    pub mutex_name: String,
    pub hero_surname: String,
    pub hero_given_name: String,
    pub screen: Option<(u32, u32)>,
    pub fontface: Option<String>,
    pub eudc_fontface: Option<String>,
    pub bg_signature: Option<String>,
    pub has_bsxx: bool,
    pub bsxx_version: String,
    pub bsxx_obfuscated: bool,
    pub bsxx_code_md5: String,
    pub bsxx_labels: usize,
    pub bsxx_speakers: usize,
    pub bsxx_messages: usize,
    pub cg_pages: usize,
    pub cg_groups: usize,
    pub cg_variations: usize,
    pub scene_replays: usize,
    pub link_count: usize,
    /// `define.bsa/scene_name.db` 中的标签 → 场景名映射。
    pub scene_names: BTreeMap<String, String>,
}

/// 已打开的 BISHOP 游戏完整只读数据模型。
pub struct BishopData {
    pub root: PathBuf,
    pub work: PathBuf,
    /// 根目录下全部可读 `.bsa` / `.mod` 封包：`(相对文件名, Archive)`。
    pub archives: Vec<(String, Arc<Archive>)>,
    /// 按小写文件名索引 `archives` 下标。
    pub archive_by_lower: HashMap<String, usize>,
    /// 8 个 VFS 槽（大小写敏感逻辑键 → 最终决议条目）。
    pub slots: [BTreeMap<String, VfsEntry>; 8],
    /// 已挂载进 VFS 槽的封包文件名（小写），供虚拟路径模式去重隐藏。
    pub merged_archives: HashSet<String>,
    /// 已挂载进 VFS 槽的散目录名（小写），供虚拟路径模式去重隐藏。
    pub merged_loose_dirs: HashSet<String>,
    /// 解析好的配置文件与鉴赏表（可选）。
    pub ini: Option<BsxxIni>,
    pub cfg: Option<BsxxCfg>,
    pub cg: Option<CgDat>,
    pub scenes: Vec<SceneEntry>,
    pub bsxx_path: Option<PathBuf>,
    pub save_files: Vec<PathBuf>,
    pub meta: BishopMeta,
}

impl std::fmt::Debug for BishopData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BishopData").field("root", &self.root).field("archives", &self.archives.len()).field("meta", &self.meta).finish()
    }
}

impl BishopData {
    /// 打开 BISHOP 游戏根目录，装载全部封包、8 槽 VFS 与配置/鉴赏/脚本元数据。
    pub fn open(root: PathBuf, task: Option<&Task>) -> Result<Self> {
        let work = workplace::default_for(&root);
        if let Some(t) = task {
            t.check()?;
        }

        // 1. 扫描根目录下的 .bsa / .mod 封包（按文件名排序保证确定性）
        let mut arc_paths: Vec<PathBuf> = Vec::new();
        let mut root_dirs: Vec<(String, PathBuf)> = Vec::new();
        let mut exe_candidates: Vec<PathBuf> = Vec::new();
        let rd = std::fs::read_dir(&root).with_context(|| root.display().to_string())?;
        for entry in rd {
            let entry = entry.with_context(|| root.display().to_string())?;
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if p.is_file() {
                if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                    if ext.eq_ignore_ascii_case("bsa") || ext.eq_ignore_ascii_case("mod") {
                        if bsa::probe_file(&p)?.is_some() {
                            arc_paths.push(p);
                        }
                    } else if ext.eq_ignore_ascii_case("exe") {
                        exe_candidates.push(p);
                    }
                }
            } else if p.is_dir() && !name.eq_ignore_ascii_case("workplace") && !name.starts_with('.') {
                root_dirs.push((name, p));
            }
        }
        arc_paths.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
        root_dirs.sort_by(|a, b| a.0.cmp(&b.0));
        exe_candidates.sort();

        if let Some(t) = task {
            t.stage(tr!("挂载 BISHOP 封包与 VFS", "Mounting BISHOP archives and VFS"), arc_paths.len() as u64);
        }

        let mut archives: Vec<(String, Arc<Archive>)> = Vec::with_capacity(arc_paths.len());
        let mut archive_by_lower: HashMap<String, usize> = HashMap::with_capacity(arc_paths.len());
        for p in &arc_paths {
            let key = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
            if let Some(t) = task {
                t.check()?;
                t.detail(key.clone());
            }
            let arc = Arc::new(Archive::open(p)?);
            let idx = archives.len();
            archive_by_lower.insert(key.to_ascii_lowercase(), idx);
            archives.push((key, arc));
            if let Some(t) = task {
                t.advance(1);
            }
        }

        // 2. 构建 8 槽 9 前缀 VFS（Pass 0: *.bsa -> Pass 1: *.mod -> Pass 2: 散目录 -> Deferred .link）
        let mut slots: [BTreeMap<String, VfsEntry>; 8] = std::array::from_fn(|_| BTreeMap::new());
        let mut merged_archives: HashSet<String> = HashSet::new();
        let mut merged_loose_dirs: HashSet<String> = HashSet::new();
        let mut total_links = 0usize;

        for slot in VfsSlot::ALL {
            let mut deferred_links: Vec<(String, String, VfsOrigin)> = Vec::new();
            let slot_map = &mut slots[slot as usize];

            for &prefix in slot.prefixes() {
                let prefix_low = prefix.to_ascii_lowercase();

                // Pass 0: %s*.bsa
                for (ai, (akey, arc)) in archives.iter().enumerate() {
                    let low = akey.to_ascii_lowercase();
                    if low.starts_with(&prefix_low) && low.ends_with(".bsa") {
                        merged_archives.insert(low);
                        register_archive_into_slot(slot, ai, akey, arc, false, &archives, slot_map, &mut deferred_links)?;
                    }
                }

                // Pass 1: %s*.mod
                for (ai, (akey, arc)) in archives.iter().enumerate() {
                    let low = akey.to_ascii_lowercase();
                    if low.starts_with(&prefix_low) && low.ends_with(".mod") {
                        merged_archives.insert(low);
                        register_archive_into_slot(slot, ai, akey, arc, true, &archives, slot_map, &mut deferred_links)?;
                    }
                }

                // Pass 2: %s* 散目录递归扫描
                for (dname, dpath) in &root_dirs {
                    let low = dname.to_ascii_lowercase();
                    if low.starts_with(&prefix_low) {
                        merged_loose_dirs.insert(low);
                        let mut loose_files = Vec::new();
                        collect_loose_files(dpath, dname, &mut loose_files)?;
                        for (rel_path, full_path, file_name, size) in loose_files {
                            let origin = VfsOrigin::Loose { path: full_path.clone(), rel_path };
                            if bsa::is_link_file(&file_name) {
                                if let Ok(raw) = std::fs::read(&full_path) {
                                    let target = encoding::decode(&raw, Codepage::Cp932).trim().to_owned();
                                    let key = loose_member_key(&file_name).to_owned();
                                    deferred_links.push((key, target, origin));
                                }
                            } else {
                                let key = loose_member_key(&file_name).to_owned();
                                let media = probe_loose_media(&full_path, &file_name);
                                register_entry(slot, key, origin, size, media, &archives, slot_map);
                            }
                        }
                    }
                }
            }

            // Deferred .link 解析（多轮迭代支持链式别名，最多 16 轮防环）
            total_links += deferred_links.len();
            resolve_deferred_links(slot, &deferred_links, slot_map);
        }

        // 3. 解析配置文件、脚本元信息、鉴赏表、场景名与存档列表
        let mut meta = BishopMeta { link_count: total_links, ..BishopMeta::default() };

        // 探测命中 BISHOP PE 特征的主程序
        for exe in &exe_candidates {
            if let Ok(Some(pe)) = PeImage::open(exe)
                && crate::engine::BishopEngine::matches_pe(&pe)
            {
                meta.exe_name = exe.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                let raw = vnab_core::fsx::read(exe)?;
                let pe_info = vnab_core::unpack::pe_util::PeInfo::parse(&raw).with_context(|| exe.display().to_string())?;
                meta.exe_arch = pe_info.arch_label();
                break;
            }
        }

        let ini = {
            let p = root.join("bsxx.ini");
            if p.is_file() {
                let bytes = vnab_core::fsx::read(&p)?;
                Some(BsxxIni::parse(&bytes).with_context(|| p.display().to_string())?)
            } else {
                None
            }
        };
        if let Some(ref i) = ini {
            meta.title.clone_from(&i.window_title);
            meta.mutex_name.clone_from(&i.mutex_name);
            meta.hero_surname.clone_from(&i.hero_surname);
            meta.hero_given_name.clone_from(&i.hero_given_name);
        }

        let cfg = {
            let p = root.join("bsxx.cfg");
            if p.is_file() {
                let bytes = vnab_core::fsx::read(&p)?;
                Some(BsxxCfg::parse(&bytes).with_context(|| p.display().to_string())?)
            } else {
                None
            }
        };
        if let Some(ref c) = cfg {
            if let (Some(w), Some(h)) = (c.screen_width, c.screen_height) {
                meta.screen = Some((w, h));
            }
            meta.fontface.clone_from(&c.fontface);
            meta.eudc_fontface.clone_from(&c.eudc_fontface);
            meta.bg_signature.clone_from(&c.bg_signature);
        }

        let cg = {
            let p = root.join("cg.dat");
            if p.is_file() {
                let bytes = vnab_core::fsx::read(&p)?;
                Some(CgDat::parse(&bytes).with_context(|| p.display().to_string())?)
            } else {
                None
            }
        };
        if let Some(ref g) = cg {
            meta.cg_pages = g.pages.len();
            meta.cg_groups = g.total_groups();
            meta.cg_variations = g.total_variations();
        }

        let scenes = {
            let p = root.join("scene.dat");
            if p.is_file() {
                let bytes = vnab_core::fsx::read(&p)?;
                data::parse_scene_dat(&bytes).with_context(|| p.display().to_string())?
            } else {
                Vec::new()
            }
        };
        meta.scene_replays = scenes.len();

        let bsxx_path = {
            let p = root.join("bsxx.dat");
            p.is_file().then_some(p)
        };
        if let Some(ref bp) = bsxx_path {
            let bytes = vnab_core::fsx::read(bp)?;
            let script = BsxScript::parse(&bytes).with_context(|| bp.display().to_string())?;
            meta.has_bsxx = true;
            meta.bsxx_version = script.magic_label();
            meta.bsxx_obfuscated = script.obfuscated;
            meta.bsxx_code_md5 = script.code_md5();
            meta.bsxx_labels = script.labels.len();
            meta.bsxx_speakers = script.speakers.len();
            meta.bsxx_messages = script.messages.len();
        }

        // 从 VFS Define 槽加载 scene_name.db
        if let Some(entry) = slots[VfsSlot::Define as usize].get("scene_name") {
            let bytes = read_origin_bytes(&entry.active, &archives)?;
            meta.scene_names = data::parse_scene_name_db(&bytes);
        }

        // 扫描 save/ 目录
        let mut save_files = Vec::new();
        let save_dir = root.join("save");
        if save_dir.is_dir()
            && let Ok(srd) = std::fs::read_dir(&save_dir)
        {
            for e in srd.flatten() {
                let p = e.path();
                if p.is_file() {
                    save_files.push(p);
                }
            }
            save_files.sort();
        }

        if let Some(t) = task {
            t.end_quiet();
        }

        Ok(Self { root, work, archives, archive_by_lower, slots, merged_archives, merged_loose_dirs, ini, cfg, cg, scenes, bsxx_path, save_files, meta })
    }

    /// 在指定 VFS 槽按精确大小写敏感键查找资源。
    #[must_use]
    pub fn lookup(&self, slot: VfsSlot, key: &str) -> Option<&VfsEntry> {
        self.slots[slot as usize].get(key)
    }

    /// 读取指定 VFS 槽中某个逻辑键的当前生效字节（优先返回 `workplace\pic\new` 汉化覆盖时由调用方控制）。
    pub fn read_vfs(&self, slot: VfsSlot, key: &str) -> Result<Option<Vec<u8>>> {
        let Some(entry) = self.lookup(slot, key) else { return Ok(None) };
        Ok(Some(self.read_origin(&entry.active)?))
    }

    /// 读取单个 [`VfsOrigin`] 的原始字节。
    pub fn read_origin(&self, origin: &VfsOrigin) -> Result<Vec<u8>> {
        read_origin_bytes(origin, &self.archives)
    }

    /// 按封包名（可省略扩展名，不分大小写）查找 `archives` 下标。
    #[must_use]
    pub fn find_archive(&self, name: &str) -> Option<usize> {
        let norm = name.replace('\\', "/");
        let base = norm.rsplit('/').next().unwrap_or(&norm).to_ascii_lowercase();
        if let Some(&idx) = self.archive_by_lower.get(&base) {
            return Some(idx);
        }
        for ext in [".bsa", ".mod"] {
            if let Some(&idx) = self.archive_by_lower.get(&format!("{base}{ext}")) {
                return Some(idx);
            }
        }
        None
    }

    /// 统计某个封包内被后续补丁/散目录覆盖的成员数。
    #[must_use]
    pub fn updated_count_for_archive(&self, archive_idx: usize) -> usize {
        let mut count = 0usize;
        for slot_map in &self.slots {
            for entry in slot_map.values() {
                if entry.link_target.is_none()
                    && entry.is_overridden()
                    && entry.shadowed.iter().any(|o| matches!(o, VfsOrigin::Archive { archive_idx: ai, .. } if *ai == archive_idx))
                {
                    count += 1;
                }
            }
        }
        count
    }

    /// 根据 `bsxx.cfg` 计算存档缩略图尺寸。
    #[must_use]
    pub fn save_thumb_dims(&self) -> Option<(u32, u32)> {
        self.cfg.as_ref().and_then(BsxxCfg::save_thumb_dims)
    }

    /// 统计全部封包内被后续补丁或散目录覆盖（存在 update）的成员总数。
    #[must_use]
    pub fn total_updated_members(&self) -> usize {
        (0..self.archives.len()).map(|i| self.updated_count_for_archive(i)).sum()
    }

    /// 返回某个封包内被后续补丁或散目录覆盖的成员下标 → 覆盖来源名称映射。
    #[must_use]
    pub fn shadowed_members_for_archive(&self, archive_idx: usize) -> HashMap<usize, String> {
        let mut out = HashMap::new();
        for slot_map in &self.slots {
            for entry in slot_map.values() {
                if entry.link_target.is_none() && entry.is_overridden() {
                    let active_name = match &entry.active {
                        VfsOrigin::Archive { archive_idx: ai, .. } => self.archives[*ai].0.clone(),
                        VfsOrigin::Loose { rel_path, .. } => rel_path.clone(),
                    };
                    for origin in &entry.shadowed {
                        if let VfsOrigin::Archive { archive_idx: ai, member_idx, .. } = origin
                            && *ai == archive_idx
                        {
                            out.insert(*member_idx, active_name.clone());
                        }
                    }
                }
            }
        }
        out
    }
}

fn read_origin_bytes(origin: &VfsOrigin, archives: &[(String, Arc<Archive>)]) -> Result<Vec<u8>> {
    match origin {
        VfsOrigin::Archive { archive_idx, member_idx, .. } => archives[*archive_idx].1.read_raw(*member_idx),
        VfsOrigin::Loose { path, .. } => vnab_core::fsx::read(path),
    }
}

fn loose_member_key(file_name: &str) -> &str {
    // 散目录按最后一个 `.` 截断扩展名（`sub_45F460`）
    match file_name.rfind('.') {
        Some(dot) if dot > 0 => &file_name[..dot],
        _ => file_name,
    }
}

fn collect_loose_files(dir: &Path, rel_prefix: &str, out: &mut Vec<(String, PathBuf, String, u64)>) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir).with_context(|| dir.display().to_string())?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = format!("{rel_prefix}/{name}");
        if p.is_dir() {
            collect_loose_files(&p, &rel, out)?;
        } else if p.is_file() {
            let size = entry.metadata().map_or(0, |m| m.len());
            out.push((rel, p, name, size));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn register_archive_into_slot(
    slot: VfsSlot, archive_idx: usize, archive_key: &str, arc: &Archive, is_mod: bool, archives: &[(String, Arc<Archive>)],
    slot_map: &mut BTreeMap<String, VfsEntry>, deferred_links: &mut Vec<(String, String, VfsOrigin)>,
) -> Result<()> {
    for (mi, entry) in arc.entries.iter().enumerate() {
        let origin = VfsOrigin::Archive { archive_idx, member_idx: mi, archive_key: archive_key.to_owned(), member_path: entry.path.clone(), is_mod };
        if bsa::is_link_file(&entry.file_name) {
            let slice = arc.raw_slice(mi)?;
            let target = encoding::decode(slice, Codepage::Cp932).trim().to_owned();
            let key = bsa::archive_member_key(&entry.file_name).to_owned();
            deferred_links.push((key, target, origin));
        } else {
            let key = bsa::archive_member_key(&entry.file_name).to_owned();
            let head = arc.raw_slice(mi).map(|s| &s[..s.len().min(32)]).unwrap_or(&[]);
            let media = quick_media(&entry.file_name, head);
            register_entry(slot, key, origin, entry.size, media, archives, slot_map);
        }
    }
    Ok(())
}

fn register_entry(
    slot: VfsSlot, key: String, origin: VfsOrigin, size: u64, media: Media, archives: &[(String, Arc<Archive>)], slot_map: &mut BTreeMap<String, VfsEntry>,
) {
    if let Some(prev) = slot_map.get_mut(&key) {
        let old_active = std::mem::replace(&mut prev.active, origin);
        prev.shadowed.push(old_active);
        prev.size = size;
        prev.media = media;
        prev.link_target = None;
        prev.link_origin = None;
        // 比较当前来源与最初基线来源字节是否一致
        let base = &prev.shadowed[0];
        prev.update_same_as_base = match (read_origin_bytes(base, archives), read_origin_bytes(&prev.active, archives)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        };
    } else {
        slot_map.insert(
            key.clone(),
            VfsEntry { key, slot, active: origin, shadowed: Vec::new(), update_same_as_base: false, link_target: None, link_origin: None, size, media },
        );
    }
}

fn resolve_deferred_links(slot: VfsSlot, links: &[(String, String, VfsOrigin)], slot_map: &mut BTreeMap<String, VfsEntry>) {
    // 遵循引擎 `sub_45F950`：多轮迭代解析链式 `.link`，指向当前最终生效目标
    let mut pending: Vec<usize> = (0..links.len()).collect();
    for _round in 0..16 {
        let mut progressed = false;
        let mut next_pending = Vec::new();
        for idx in pending {
            let (key, target, link_origin) = &links[idx];
            if let Some(tgt_entry) = slot_map.get(target).cloned() {
                slot_map.insert(
                    key.clone(),
                    VfsEntry {
                        key: key.clone(),
                        slot,
                        active: tgt_entry.active,
                        shadowed: tgt_entry.shadowed,
                        update_same_as_base: tgt_entry.update_same_as_base,
                        link_target: Some(target.clone()),
                        link_origin: Some(link_origin.clone()),
                        size: tgt_entry.size,
                        media: tgt_entry.media,
                    },
                );
                progressed = true;
            } else {
                next_pending.push(idx);
            }
        }
        pending = next_pending;
        if pending.is_empty() || !progressed {
            break;
        }
    }
}

/// 根据前 32 字节魔数优先判定媒体类型（仅对无魔数格式参考文件名）。
#[must_use]
pub fn quick_media(file_name: &str, head: &[u8]) -> Media {
    if bsg::is_bsg_magic(head)
        || head.starts_with(b"\x89PNG\r\n\x1A\n")
        || head.starts_with(b"BM")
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
        || head.get(4..8) == Some(b"ftyp")
    {
        return Media::Video;
    }
    if bsx::probe_head(head).is_some() {
        return Media::Script;
    }
    if head.starts_with(b"MZ") {
        return Media::Binary;
    }
    let low = file_name.to_ascii_lowercase();
    if low == "bsxx.dat" && head.is_empty() {
        return Media::Script;
    }
    if low == "cg.dat" || low == "bsxx.ini" || low == "common.dat" || is_save_slot_name(&low) {
        return Media::Data;
    }
    if low.ends_with(".txt")
        || low.ends_with(".cfg")
        || low.ends_with(".db")
        || low.ends_with(".layout")
        || low.ends_with(".link")
        || low == "scene.dat"
        || is_known_plain_text_name(&low)
    {
        return Media::Text;
    }
    if head.is_empty() && (low.ends_with(".ogg") || low.ends_with(".wav")) {
        return Media::Audio;
    }
    if head.is_empty() && (low.ends_with(".mpg") || low.ends_with(".mpeg") || low.ends_with(".wmv") || low.ends_with(".avi") || low.ends_with(".mp4")) {
        return Media::Video;
    }
    if low.ends_with(".exe") || low.ends_with(".dll") || low.ends_with(".ttf") {
        return Media::Binary;
    }
    Media::Unknown
}

/// 判断文件名是否为 BISHOP 存档槽（`no000`..`no999` / `no-01`）。
#[must_use]
pub fn is_save_slot_name(name_lower: &str) -> bool {
    if name_lower == "no-01" {
        return true;
    }
    name_lower.strip_prefix("no").is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

/// BISHOP 引擎无扩展名纯文本配置/布局文件名。
#[must_use]
pub(crate) fn is_known_plain_text_name(name_lower: &str) -> bool {
    matches!(name_lower, "bgm_select" | "bgv_layout" | "museum_buex_layout")
}

/// 读取本地文件前最多 32 字节（用于魔数探测；读失败返回空切片）。
pub(crate) fn read_head_32(path: &Path) -> Vec<u8> {
    let mut head = [0u8; 32];
    let n = std::fs::File::open(path).and_then(|mut f| std::io::Read::read(&mut f, &mut head)).unwrap_or(0);
    head[..n].to_vec()
}

fn probe_loose_media(path: &Path, file_name: &str) -> Media {
    let head = read_head_32(path);
    quick_media(file_name, &head)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vfs_precedence_loose_over_mod_over_bsa_and_deferred_link() {
        let tmp = std::env::temp_dir().join(format!("vnab_bishop_vfs_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("bgm")).unwrap();

        // Pass 0: bgm.bsa + Graphics.bsa（含 .link）
        bsa::pack(&tmp.join("bgm.bsa"), bsa::Version::V3, &[("bgm01.ogg", b"OggS_BASE"), ("bgm02.ogg", b"OggS_SAME")]).unwrap();
        // Pass 1: bgm_patch.mod 覆盖 bgm01
        bsa::pack(&tmp.join("bgm_patch.mod"), bsa::Version::V3, &[("bgm01.ogg", b"OggS_MOD")]).unwrap();
        // Pass 2: 散目录 bgm/ 覆盖 bgm01（不同内容）与 bgm02（相同内容）
        std::fs::write(tmp.join("bgm").join("bgm01.ogg"), b"OggS_LOOSE").unwrap();
        std::fs::write(tmp.join("bgm").join("bgm02.ogg"), b"OggS_SAME").unwrap();

        // Graphics.bsa + Graphics_chs.mod + .link 延迟解析应指向 .mod 胜出者
        let f1 = vnab_core::browse::Frame { width: 2, height: 2, channels: 4, pixels: vec![10; 16], delay_ms: 0 };
        let f2 = vnab_core::browse::Frame { width: 2, height: 2, channels: 4, pixels: vec![200; 16], delay_ms: 0 };
        let b1 = bsg::encode_bsg_mode1(&f1, None).unwrap();
        let b2 = bsg::encode_bsg_mode1(&f2, None).unwrap();
        bsa::pack(&tmp.join("Graphics.bsa"), bsa::Version::V3, &[("a/pic01.bsg", b1.as_slice()), ("a/pic02.link", b"pic01\r\n")]).unwrap();
        bsa::pack(&tmp.join("Graphics_chs.mod"), bsa::Version::V3, &[("a/pic01.bsg", b2.as_slice())]).unwrap();

        let data = BishopData::open(tmp.clone(), None).unwrap();

        // bgm01: loose > mod > bsa
        let e1 = data.lookup(VfsSlot::Bgm, "bgm01").unwrap();
        assert_eq!(data.read_origin(&e1.active).unwrap(), b"OggS_LOOSE");
        assert_eq!(e1.shadowed.len(), 2);
        assert!(!e1.update_same_as_base);

        // bgm02: loose == bsa -> update_same_as_base = true
        let e2 = data.lookup(VfsSlot::Bgm, "bgm02").unwrap();
        assert!(e2.is_overridden());
        assert!(e2.update_same_as_base);

        // pic02.link 自动解析到 Graphics_chs.mod 中的 pic01
        let l2 = data.lookup(VfsSlot::Graphics, "pic02").unwrap();
        assert_eq!(l2.link_target.as_deref(), Some("pic01"));
        assert_eq!(data.read_origin(&l2.active).unwrap(), b2);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
