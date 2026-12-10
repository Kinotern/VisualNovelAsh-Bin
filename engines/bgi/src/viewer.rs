//! BGI / Ethornell 图库与立绘合成后端：
//!
//! 依据（全部来自 BGI 运行时与游戏自身数据，不猜名字、不写死样本）：
//! 1. **官方 CG 鉴赏**：`setupforgallery` 中的 `f_SetInformationOfThumbnailOfCG (0x402)` → `CG` 页；
//! 2. **动画定义与差分集**（`sysprg/anmdef._bp`、`sysprg/anmmngrm._bp`、`sysprg/anmmngrs._bp`）：
//!    扫描全部封包中的 `BurikoAnimationDefinition`（40 个 `i32` 参数：`[0]=offset_x`, `[1]=offset_y`,
//!    `[2]=blend`, `[3]=transparency(0..100)`, `[4]=direction(0=横排,1=竖排)`, `[5]=frame_count`,
//!    `[7]=anim_type(4/5/7/8 嘴型同步静止帧为 frame_count-1，其余为 0)`）与
//!    `BurikoAnimationDefinitionSet`（16/20 个自下而上叠加槽位）；
//! 3. **剧本立绘合成**：
//!    - 现代 BGI（带 `framework._bs` 导出 `_DrawBS`）：直接从 `framework._bs` 读取 `_DrawBS` 的参数个数与槽位偏移，
//!      扫描全部 `v1` 剧本中的 `_DrawBS` 调用，还原每一次 `(底图, 动画集, 槽位覆写, 槽位透明度)` 的完整多层立绘，
//!      并从紧随其后的 `f_PrintMessage (0x140)` 归出角色显示名（仅当票数 ≥ 3 且占比 ≥ 60% 时采用，排除 `setup`
//!      中 `f_SetSubstitutionName (0x108)` / `f_SetDefaultName (0x109)` 登记的主角占位名）；
//!    - 尺寸筛选芯片（`facets`）：仅当底图尾部 `_<字母>` 与动画集尺寸字母一致时拆为同一服装条目的不同尺寸，
//!      默认按全立绘优先顺序（`M / L / N / K / S / F`）展示；
//!    - 表情零件封包（成员被动画定义/动画集/槽位覆写引用且从不作底图的封包）绝不单张扔进立绘页；
//!    - 不含 `_DrawBS` 与动画集的旧版 BGI 回退到 `f_DrawBustshot` / 立绘封包的单层展示。

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::browse::{Frame, LayerInfo, LayerSource, Layered, Media};
use vnab_core::cache::{self, Stamp};
use vnab_core::encoding::Codepage;
use vnab_core::engine::{Facet, Gallery, GalleryExport, GalleryGroup, GalleryInfo, GalleryItem, GalleryLayer, Shelf};
use vnab_core::log::{Cat, Line, path};
use vnab_core::workplace;
use vnab_kit::frame::{over_background, trimmed};

use crate::bm;
use crate::data::{self, ANMDEF_MAGIC, ANMSET_MAGIC};
use crate::game::BgiData;
use crate::images;
use crate::script::v1::{self, V1Script, V1Val};

const GALLERY_CACHE_SCOPE: cache::Scope<'static> = cache::Scope::engine("bgi", cache::kind::GALLERY);
const GALLERY_CACHE_MAGIC: &[u8; 16] = b"VNAB_BGI_GAL006\0";
const FACET_SIZE: &str = "size";
const EXTRA_CG_PAGE: i32 = i32::MAX;

/// 单个静态图引用（CG、背景、单层图等）。
#[derive(Debug, Clone)]
struct PicRef {
    archive_idx: usize,
    member_idx: usize,
    archive_key: String,
    member_name: String,
    label: String,
}

/// 合成方案中的单层定义（自下而上：第 0 层为底图，其后为按槽位顺序叠加的表情/配件层）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct LayerSpec {
    /// 成员名（小写，用于在 `BgiData::by_member` 查找）。
    member_low: String,
    /// 显示名（保留剧本/动画定义原始大小写）。
    display_name: String,
    /// 相对底图左上角的绘制偏移（像素，来自 `BurikoAnimationDefinition` `params[0..2]`）。
    offset_x: i32,
    offset_y: i32,
    /// 合并后的不透明度 `0..=255`（来自 `anmdef.transparency` 与 `_DrawBS` 槽位透明度）。
    opacity: u8,
    /// 精灵表排布方向：`0` = 水平分帧，`1` = 垂直分帧（`anmmngrm._bp` `params[4]`）。
    direction: u8,
    /// 总帧数（`>= 1`，`params[5]`）。
    frame_count: u16,
    /// 静态预览选取的帧下标（`anim_type ∈ {4,5,7,8}` 嘴型静止帧为 `frame_count - 1`，其余为 `0`）。
    frame_idx: u16,
    /// 槽位标签（`None` 为底图，`Some(k)` 为第 `k` 号动画槽）。
    slot: Option<u8>,
}

/// 一个立绘合成方案（唯一对应一个全局变体序号）。
#[derive(Debug, Clone)]
struct ComposedPlan {
    label: String,
    size: String,
    layers: Vec<LayerSpec>,
}

/// 二级条目内容：要么是按尺寸筛选的多层合成方案集合，要么是静态单图列表（CG / 背景 / 其他 / 旧版单层立绘）。
#[derive(Debug, Clone)]
enum EntryBody {
    Composed {
        /// 可选尺寸列表（按 `M / L / N / K / S / "" / ... / F` 排好序）。
        sizes: Vec<String>,
        /// 该条目包含的全部合成方案下标（指向 `BgiGallery::plans`）。
        plan_indices: Vec<usize>,
    },
    Pictures(Vec<PicRef>),
}

/// 一个二级条目（查看器左侧列表里的一项）。
#[derive(Debug, Clone)]
struct Entry {
    key: String,
    label: String,
    group_name: String,
    shelf: Shelf,
    body: EntryBody,
}

/// 缓存的图片头信息（避免后台批量 `info()` 重复读封包头）。
#[derive(Debug, Clone, Copy)]
struct PicHeader {
    width: u32,
    height: u32,
    frames: usize,
    origin: (i32, i32),
}

/// `BurikoAnimationDefinition` 中对静态合成有用的字段。
#[derive(Debug, Clone)]
struct AnimDefInfo {
    member_low: String,
    member_display: String,
    offset_x: i32,
    offset_y: i32,
    trans_pct: i32,
    direction: u8,
    frame_count: u16,
    anim_type: i32,
}

/// 从 `framework._bs` 的 `_DrawBS` 导出头动态解析出的调用约定。
#[derive(Debug, Clone, Copy)]
struct DrawBsSig {
    arg_count: usize,
    body_arg: usize,
    anim_set_arg: usize,
    slot_start_arg: usize,
    slot_count: usize,
    slot_trans_start_arg: Option<usize>,
}

/// 一次剧本立绘调用提取结果（可缓存到磁盘）。
#[derive(Debug, Clone)]
struct ScannedSprite {
    family: String,
    outfit: String,
    size: String,
    label: String,
    layers: Vec<LayerSpec>,
}

/// 剧本与动画表扫描的完整摘要（支持紧凑二进制磁盘缓存）。
#[derive(Debug, Clone, Default)]
struct SpriteScan {
    /// 多层合成方案（`layers.len() >= 2`）。
    composed: Vec<ScannedSprite>,
    /// 剧本 `_DrawBS` / `f_DrawBustshot` 画出的单层立绘（不含已归入 CG/BG 的图）。
    single_layer: Vec<(String, String)>, // (小写成员名, 显示名)
    /// 角色分组名：`family -> 角色显示名`。
    family_names: BTreeMap<String, String>,
    /// 所有被动画定义/动画集/槽位覆写引用的零件成员名（小写）。
    overlay_members: HashSet<String>,
    /// 所有被用作多层合成底图的成员名（小写）。
    composed_bodies: HashSet<String>,
}

const FRAME_CACHE_MAX_ENTRIES: usize = 64;
const FRAME_CACHE_MAX_BYTES: usize = 128 * 1024 * 1024;

/// 有限容量 LRU 已解码图层帧缓存（避免切换表情 / 批量导出立绘时重复解码同一底图和零件）。
struct FrameLru {
    entries: HashMap<(usize, usize), (Arc<Frame>, u64)>,
    order: VecDeque<((usize, usize), u64)>,
    tick: u64,
    total_bytes: usize,
}

impl FrameLru {
    fn new() -> Self {
        Self { entries: HashMap::new(), order: VecDeque::new(), tick: 0, total_bytes: 0 }
    }

    fn get(&mut self, key: (usize, usize)) -> Option<Arc<Frame>> {
        let frame = {
            let (frame, stamp) = self.entries.get_mut(&key)?;
            self.tick = self.tick.wrapping_add(1);
            *stamp = self.tick;
            frame.clone()
        };
        self.order.push_back((key, self.tick));
        if self.order.len() > FRAME_CACHE_MAX_ENTRIES * 4 {
            let entries = &self.entries;
            self.order.retain(|(k, t)| entries.get(k).is_some_and(|(_, cur)| *cur == *t));
        }
        Some(frame)
    }

    fn insert(&mut self, key: (usize, usize), frame: Arc<Frame>) {
        let bytes = frame.pixels.len();
        if bytes > FRAME_CACHE_MAX_BYTES {
            return;
        }
        if let Some((old, _)) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.pixels.len());
        }
        self.tick = self.tick.wrapping_add(1);
        self.entries.insert(key, (frame, self.tick));
        self.order.push_back((key, self.tick));
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        while self.entries.len() > FRAME_CACHE_MAX_ENTRIES || self.total_bytes > FRAME_CACHE_MAX_BYTES {
            let Some((old_k, old_t)) = self.order.pop_front() else { break };
            if self.entries.get(&old_k).is_some_and(|(_, t)| *t == old_t)
                && let Some((old_f, _)) = self.entries.remove(&old_k)
            {
                self.total_bytes = self.total_bytes.saturating_sub(old_f.pixels.len());
            }
        }
    }
}

/// BGI 图库实现。
pub struct BgiGallery {
    data: Arc<BgiData>,
    work: PathBuf,
    plans: Vec<ComposedPlan>,
    entries: Vec<Entry>,
    entry_index: HashMap<String, usize>,
    groups: Vec<GalleryGroup>,
    bgs: Vec<PicRef>,
    headers: Mutex<HashMap<(usize, usize), Option<PicHeader>>>,
    frame_cache: Mutex<FrameLru>,
    stamp: String,
}

#[derive(Default)]
pub(crate) struct ArchiveMediaSlot {
    media: std::sync::OnceLock<Arc<Vec<Media>>>,
    probe_lock: Mutex<()>,
}

impl ArchiveMediaSlot {
    pub(crate) fn get(&self) -> Option<Arc<Vec<Media>>> {
        self.media.get().cloned()
    }

    pub(crate) fn set(&self, media: Arc<Vec<Media>>) -> Arc<Vec<Media>> {
        self.media.get_or_init(|| media).clone()
    }

    pub(crate) fn lock_probe(&self) -> std::sync::MutexGuard<'_, ()> {
        self.probe_lock.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn get_or_probe(&self, arc: &crate::arc::Archive) -> Arc<Vec<Media>> {
        if let Some(hit) = self.media.get() {
            return hit.clone();
        }
        let _guard = self.lock_probe();
        if let Some(hit) = self.media.get() {
            return hit.clone();
        }
        let probed = Arc::new(crate::game::probe_archive_media(arc));
        self.set(probed)
    }
}

/// 进程内封包媒体分类单飞缓存：同一封包并发探测时共享单次扫描，避免重复抖动磁盘。
#[derive(Default)]
pub struct MediaCache {
    slots: Mutex<HashMap<PathBuf, Arc<ArchiveMediaSlot>>>,
}

impl MediaCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn slot(&self, path: &Path) -> Arc<ArchiveMediaSlot> {
        let mut guard = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        guard.entry(path.to_path_buf()).or_default().clone()
    }

    #[must_use]
    pub fn get_or_probe(&self, arc: &crate::arc::Archive) -> Arc<Vec<Media>> {
        self.slot(&arc.path).get_or_probe(arc)
    }
}

type PlanGeometry = ((u32, u32), Vec<(GalleryLayer, Option<String>)>);

impl BgiGallery {
    pub fn build(data: Arc<BgiData>, work: PathBuf) -> Result<Self> {
        Self::build_with_media(data, work, None)
    }

    pub fn build_with_media(data: Arc<BgiData>, work: PathBuf, media_cache: Option<&MediaCache>) -> Result<Self> {
        Self::build_with_media_task(data, work, media_cache, &Task::silent())
    }

    /// 同 [`Self::build_with_media`]，支持在封包媒体探测、动画表与剧本并行扫描阶段响应 [`Task`] 取消请求。
    pub fn build_with_media_task(data: Arc<BgiData>, work: PathBuf, media_cache: Option<&MediaCache>, task: &Task) -> Result<Self> {
        task.check()?;
        let archive_media = resolve_archive_media(&data, media_cache, task)?;
        task.check()?;
        let scan = load_or_scan_sprites(&data, &archive_media, task)?;
        task.check()?;
        task.stage(tr!("整理图库", "Organizing gallery"), 0);
        Ok(Self::assemble(data, work, archive_media, scan))
    }

    fn assemble(data: Arc<BgiData>, work: PathBuf, archive_media: Vec<Arc<Vec<Media>>>, scan: SpriteScan) -> Self {
        let mut entries: Vec<Entry> = Vec::new();
        let mut groups: Vec<GalleryGroup> = Vec::new();
        let mut plans: Vec<ComposedPlan> = Vec::new();
        let mut used_members: HashSet<String> = HashSet::new();

        // 1. 官方 CG 鉴赏表为主；同封包中的未登记剧情图和高清版本补回对应场景。
        let mut cg_specs = data.meta.cg_groups.clone();
        let mut cg_archives = HashSet::new();
        let mut scene_groups: HashMap<String, usize> = HashMap::new();
        for (idx, cg) in cg_specs.iter().enumerate() {
            for name in &cg.members {
                let low = name.to_ascii_lowercase();
                if let Some(&(ai, mi)) = data.by_member.get(&low)
                    && archive_media[ai].get(mi).copied() == Some(Media::Image)
                {
                    cg_archives.insert(ai);
                    if let Some(scene) = cg_scene_id(&low) {
                        scene_groups.entry(scene).or_insert(idx);
                    }
                }
            }
        }
        let mut extra_slot = 0i32;
        for (ai, (_, arc)) in data.archives.iter().enumerate() {
            if !cg_archives.contains(&ai) {
                continue;
            }
            for (mi, entry) in arc.entries.iter().enumerate() {
                if archive_media[ai].get(mi).copied() != Some(Media::Image) {
                    continue;
                }
                let low = entry.name.to_ascii_lowercase();
                let Some(scene) = cg_scene_id(&low) else { continue };
                let group_idx = if let Some(&idx) = scene_groups.get(&scene) {
                    idx
                } else {
                    let idx = cg_specs.len();
                    cg_specs.push(crate::game::CgGroup { page: EXTRA_CG_PAGE, slot: extra_slot, thumbnail: scene.clone(), members: Vec::new() });
                    scene_groups.insert(scene, idx);
                    extra_slot += 1;
                    idx
                };
                if !cg_specs[group_idx].members.iter().any(|name| name.eq_ignore_ascii_case(&entry.name)) {
                    cg_specs[group_idx].members.push(entry.name.clone());
                }
            }
        }
        if !cg_specs.is_empty() {
            let mut by_page: BTreeMap<i32, Vec<GalleryItem>> = BTreeMap::new();
            for cg in &cg_specs {
                let mut vars = Vec::new();
                for name in &cg.members {
                    let low = name.to_ascii_lowercase();
                    if let Some(&(ai, mi)) = data.by_member.get(&low) {
                        used_members.insert(low);
                        vars.push(PicRef {
                            archive_idx: ai,
                            member_idx: mi,
                            archive_key: data.archives[ai].0.clone(),
                            member_name: data.archives[ai].1.entries[mi].name.clone(),
                            label: name.clone(),
                        });
                    }
                }
                if vars.is_empty() {
                    continue;
                }
                // 该游戏的 ex_ev 是 2 倍分辨率版本，优先作为 CG 默认预览。
                vars.sort_by_key(|pic| !pic.member_name.to_ascii_lowercase().starts_with("ex_ev"));
                let item_key = format!("cg/{}/{}", cg.page, cg.slot);
                let label = if !cg.thumbnail.is_empty() { cg.thumbnail.clone() } else { vars[0].label.clone() };
                let group_name = cg_group_name(cg.page);
                by_page.entry(cg.page).or_default().push(GalleryItem::new(item_key.clone(), label.clone(), Some(vars.len())));
                entries.push(Entry { key: item_key, label, group_name, shelf: Shelf::Cg, body: EntryBody::Pictures(vars) });
            }
            for (page, items) in by_page {
                groups.push(GalleryGroup { name: cg_group_name(page), shelf: Shelf::Cg, items });
            }
        }

        // 2. 按角色 → 服装 → 尺寸组织多层合成立绘
        let has_composed = !scan.composed.is_empty();

        // 按角色 → 服装 → 尺寸组织多层合成立绘
        if has_composed {
            // 角色名 → 服装名 → Vec<plan_idx>
            let mut by_char: BTreeMap<String, BTreeMap<String, Vec<usize>>> = BTreeMap::new();
            for sp in &scan.composed {
                let char_name = scan.family_names.get(&sp.family).cloned().unwrap_or_else(|| sp.family.clone());
                let pidx = plans.len();
                if let Some(base) = sp.layers.first() {
                    used_members.insert(base.member_low.clone());
                }
                plans.push(ComposedPlan { label: sp.label.clone(), size: sp.size.clone(), layers: sp.layers.clone() });
                by_char.entry(char_name).or_default().entry(sp.outfit.clone()).or_default().push(pidx);
            }

            let mut item_seq = 0usize;
            for (char_name, outfits) in by_char {
                let mut g_items = Vec::new();
                for (outfit, mut plan_indices) in outfits {
                    // 同一服装内按尺寸顺序、方案标签排序
                    plan_indices.sort_by(|&a, &b| size_rank(&plans[a].size).cmp(&size_rank(&plans[b].size)).then_with(|| plans[a].label.cmp(&plans[b].label)));
                    let mut sizes: Vec<String> = Vec::new();
                    for &pi in &plan_indices {
                        if !sizes.contains(&plans[pi].size) {
                            sizes.push(plans[pi].size.clone());
                        }
                    }
                    sizes.sort_by(|a, b| size_rank(a).cmp(&size_rank(b)).then_with(|| a.cmp(b)));
                    let default_size = sizes.first().map_or("", String::as_str);
                    let default_count = plan_indices.iter().filter(|&&pi| plans[pi].size == default_size).count();
                    let key = format!("sprite/{item_seq}");
                    item_seq += 1;
                    g_items.push(GalleryItem::new(key.clone(), outfit.clone(), Some(default_count)));
                    entries.push(Entry {
                        key,
                        label: outfit,
                        group_name: char_name.clone(),
                        shelf: Shelf::Sprite,
                        body: EntryBody::Composed { sizes, plan_indices },
                    });
                }
                if !g_items.is_empty() {
                    groups.push(GalleryGroup { name: char_name, shelf: Shelf::Sprite, items: g_items });
                }
            }
        }

        // 数据驱动识别“纯表情零件封包”与“合成底图封包”（不写死 data02300/data02310）
        let mut overlay_archives: HashSet<usize> = HashSet::new();
        let mut composed_body_archives: HashSet<usize> = HashSet::new();
        for (ai, (_, arc)) in data.archives.iter().enumerate() {
            let media = &archive_media[ai];
            let mut img_count = 0usize;
            let mut overlay_hits = 0usize;
            let mut body_hits = 0usize;
            for (mi, e) in arc.entries.iter().enumerate() {
                if media.get(mi).copied() != Some(Media::Image) {
                    continue;
                }
                img_count += 1;
                let low = e.name.to_ascii_lowercase();
                if scan.overlay_members.contains(&low) {
                    overlay_hits += 1;
                }
                if scan.composed_bodies.contains(&low) {
                    body_hits += 1;
                }
            }
            if overlay_hits > 0 && body_hits == 0 && overlay_hits * 2 >= img_count {
                overlay_archives.insert(ai);
            }
            if body_hits > 0 {
                composed_body_archives.insert(ai);
            }
        }

        // 若存在剧本画出的单层立绘（来自 `f_DrawBustshot` 等剧本绘制调用），单独列为“单层立绘”（同页内按前缀折叠展示）
        if !scan.single_layer.is_empty() {
            let mut single_by_prefix: BTreeMap<String, Vec<PicRef>> = BTreeMap::new();
            for (low, disp) in &scan.single_layer {
                if used_members.contains(low) || scan.overlay_members.contains(low) {
                    continue;
                }
                let Some(&(ai, mi)) = data.by_member.get(low) else { continue };
                if overlay_archives.contains(&ai) {
                    continue;
                }
                let arc_key = &data.archives[ai].0;
                if archive_media[ai].get(mi).copied() != Some(Media::Image) {
                    continue;
                }
                used_members.insert(low.clone());
                let pref = PicRef {
                    archive_idx: ai,
                    member_idx: mi,
                    archive_key: arc_key.clone(),
                    member_name: data.archives[ai].1.entries[mi].name.clone(),
                    label: disp.clone(),
                };
                single_by_prefix.entry(prefix_group(disp)).or_default().push(pref);
            }
            if !single_by_prefix.is_empty() {
                let group_name =
                    if has_composed { tr!("单层立绘", "Single-layer sprites").to_owned() } else { tr!("角色立绘", "Character sprites").to_owned() };
                let mut g_items = Vec::new();
                for (prefix, vars) in single_by_prefix {
                    let key = format!("sprite_single/{prefix}");
                    g_items.push(GalleryItem::new(key.clone(), prefix.clone(), Some(vars.len())));
                    entries.push(Entry { key, label: prefix, group_name: group_name.clone(), shelf: Shelf::Sprite, body: EntryBody::Pictures(vars) });
                }
                groups.push(GalleryGroup { name: group_name, shelf: Shelf::Sprite, items: g_items });
            }
        }

        // 3. 封包中其余未被官方 CG 表 / 立绘调用引用的图像成员一律归入“其他”，按封包原样列出（不按封包名或成员名前缀猜测）。
        let mut others: BTreeMap<String, Vec<PicRef>> = BTreeMap::new();
        let bgs: Vec<PicRef> = Vec::new();

        for (ai, (arc_key, arc)) in data.archives.iter().enumerate() {
            // 纯表情零件封包：属于合成子图层，绝不以单张零件污染查看器
            if overlay_archives.contains(&ai) {
                continue;
            }
            let media = &archive_media[ai];
            for (mi, e) in arc.entries.iter().enumerate() {
                let low_name = e.name.to_ascii_lowercase();
                if used_members.contains(&low_name) || scan.overlay_members.contains(&low_name) || (cg_archives.contains(&ai) && low_name.contains("_tmb_")) {
                    continue;
                }
                if media.get(mi).copied() != Some(vnab_core::browse::Media::Image) {
                    continue;
                }
                let pref = PicRef { archive_idx: ai, member_idx: mi, archive_key: arc_key.clone(), member_name: e.name.clone(), label: e.name.clone() };
                let base = arc_key.rsplit('/').next().unwrap_or(arc_key);
                let cat = if has_composed && composed_body_archives.contains(&ai) {
                    trf!("{base}（未引用底图）", "{base} (unused base bodies)")
                } else {
                    base.to_owned()
                };
                others.entry(cat).or_default().push(pref);
            }
        }

        if !others.is_empty() {
            for (cat, vars) in others {
                let mut by_sub: BTreeMap<String, Vec<PicRef>> = BTreeMap::new();
                for p in vars {
                    by_sub.entry(prefix_group(&p.member_name)).or_default().push(p);
                }
                let mut items = Vec::new();
                for (sub, sub_vars) in by_sub {
                    let key = format!("other/{cat}/{sub}");
                    items.push(GalleryItem::new(key.clone(), sub.clone(), Some(sub_vars.len())));
                    entries.push(Entry { key, label: sub, group_name: cat.clone(), shelf: Shelf::Other, body: EntryBody::Pictures(sub_vars) });
                }
                groups.push(GalleryGroup { name: cat, shelf: Shelf::Other, items });
            }
        }

        let stamp = build_stamp(&data);
        let entry_index: HashMap<String, usize> = entries.iter().enumerate().map(|(i, e)| (e.key.clone(), i)).collect();
        Self { data, work, plans, entries, entry_index, groups, bgs, headers: Mutex::new(HashMap::new()), frame_cache: Mutex::new(FrameLru::new()), stamp }
    }

    fn find_entry(&self, item: &str) -> Result<&Entry> {
        self.entry_index.get(item).and_then(|&idx| self.entries.get(idx)).with_context(|| trf!("图库中不存在条目 {item}", "gallery item not found: {item}"))
    }

    fn find_variant<'a>(&'a self, item: &str, variant: &str) -> Result<(&'a Entry, VariantRef<'a>)> {
        let entry = self.find_entry(item)?;
        let idx: usize = variant.parse().ok().context(tr!("图库变体编号无效", "invalid gallery variant index"))?;
        match &entry.body {
            EntryBody::Composed { .. } => {
                let plan = self.plans.get(idx).with_context(|| trf!("图库中不存在合成方案 {item}/{variant}", "gallery plan not found: {item}/{variant}"))?;
                Ok((entry, VariantRef::Composed(plan)))
            }
            EntryBody::Pictures(pics) => {
                let pic = pics.get(idx).with_context(|| trf!("图库中不存在变体 {item}/{variant}", "gallery variant not found: {item}/{variant}"))?;
                Ok((entry, VariantRef::Picture(pic)))
            }
        }
    }

    fn decode_member_frames(&self, ai: usize, mi: usize) -> Result<Vec<Frame>> {
        let arc_key = &self.data.archives[ai].0;
        let member_name = &self.data.archives[ai].1.entries[mi].name;
        let localized = workplace::localized(&self.work, arc_key, member_name)?;
        let raw: &[u8] = match &localized {
            Some(bytes) => bytes.as_slice(),
            None => self.data.archives[ai].1.raw_slice(mi)?,
        };
        let unwrapped: Cow<'_, [u8]> = if crate::codec::is_wrapped_head(raw) { Cow::Owned(crate::codec::unwrap_layer(raw)?.0) } else { Cow::Borrowed(raw) };
        if bm::is_bm(&unwrapped) {
            return Ok(bm::decode_frames(&unwrapped, None)?.1);
        }
        let (frame, _) = images::decode_unwrapped(&unwrapped)?;
        Ok(vec![frame])
    }

    fn decode_pic(&self, pic: &PicRef) -> Result<Vec<Frame>> {
        self.decode_member_frames(pic.archive_idx, pic.member_idx)
    }

    fn probe_header(&self, ai: usize, mi: usize) -> Option<PicHeader> {
        let mut cache = self.headers.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(&hit) = cache.get(&(ai, mi)) {
            return hit;
        }
        let res = (|| -> Option<PicHeader> {
            let raw = self.data.archives[ai].1.raw_slice(mi).ok()?;
            let (head, full_size) = crate::codec::peek_unwrapped_head(raw, 64);
            if bm::is_bm(&head) {
                let (unwrapped, _) = crate::codec::unwrap_layer(raw).ok()?;
                let h = bm::parse_info(&unwrapped).ok()?;
                return Some(PicHeader { width: h.width, height: h.height, frames: h.frame_offsets.len().max(1), origin: (0, 0) });
            }
            let m = probe_head_dimensions(&head, full_size)?;
            let origin = m.origin.map_or((0, 0), |(x, y)| (i32::from(x), i32::from(y)));
            Some(PicHeader { width: m.width, height: m.height, frames: 1, origin })
        })();
        cache.insert((ai, mi), res);
        res
    }

    fn decode_layer_rgba(&self, spec: &LayerSpec) -> Result<(Arc<Frame>, (i32, i32))> {
        let &(ai, mi) =
            self.data.by_member.get(&spec.member_low).with_context(|| trf!("找不到立绘图层：{}", "sprite layer not found: {}", spec.display_name))?;
        let hdr = self.probe_header(ai, mi);
        let origin = hdr.map_or((0, 0), |h| h.origin);
        let full = if let Some(hit) = self.frame_cache.lock().unwrap_or_else(PoisonError::into_inner).get((ai, mi)) {
            hit
        } else {
            let frame =
                self.decode_member_frames(ai, mi)?.into_iter().next().with_context(|| trf!("立绘图层为空：{}", "empty sprite layer: {}", spec.display_name))?;
            let rgba = frame.to_rgba()?;
            let decoded = Arc::new(Frame { width: frame.width, height: frame.height, channels: 4, pixels: rgba, delay_ms: 0 });
            self.frame_cache.lock().unwrap_or_else(PoisonError::into_inner).insert((ai, mi), decoded.clone());
            decoded
        };
        let frame = if spec.frame_count > 1 { Arc::new(slice_strip_frame(&full, spec.direction, spec.frame_count, spec.frame_idx)?) } else { full };
        let pos = (spec.offset_x + origin.0, spec.offset_y + origin.1);
        Ok((frame, pos))
    }

    fn plan_geometry(&self, plan: &ComposedPlan) -> Result<PlanGeometry> {
        let mut canvas = (0u32, 0u32);
        let mut out = Vec::with_capacity(plan.layers.len());
        for spec in &plan.layers {
            let Some(&(ai, mi)) = self.data.by_member.get(&spec.member_low) else {
                let err = trf!("缺少图层：{}", "missing layer: {}", spec.display_name);
                out.push((
                    GalleryLayer {
                        name: spec.display_name.clone(),
                        offset: (spec.offset_x, spec.offset_y),
                        size: (0, 0),
                        label: layer_slot_label(spec),
                        note: err.clone(),
                        source: String::new(),
                    },
                    Some(err),
                ));
                continue;
            };
            let arc_key = self.data.archives[ai].0.clone();
            let member_name = self.data.archives[ai].1.entries[mi].name.clone();
            let Some(hdr) = self.probe_header(ai, mi) else {
                let err = trf!("图层不是有效图片：{}", "layer is not a valid image: {}", spec.display_name);
                out.push((
                    GalleryLayer {
                        name: member_name,
                        offset: (spec.offset_x, spec.offset_y),
                        size: (0, 0),
                        label: layer_slot_label(spec),
                        note: err.clone(),
                        source: arc_key,
                    },
                    Some(err),
                ));
                continue;
            };
            let (fw, fh) = sliced_dims(hdr.width, hdr.height, spec.direction, spec.frame_count);
            let ox = spec.offset_x + hdr.origin.0;
            let oy = spec.offset_y + hdr.origin.1;
            let right = u32::try_from(i64::from(ox) + i64::from(fw)).unwrap_or(fw);
            let bottom = u32::try_from(i64::from(oy) + i64::from(fh)).unwrap_or(fh);
            canvas = (canvas.0.max(right), canvas.1.max(bottom));
            let note = if spec.frame_count > 1 {
                trf!("精灵表 {}/{} 帧", "sprite sheet frame {}/{}", spec.frame_idx + 1, spec.frame_count)
            } else {
                String::new()
            };
            out.push((GalleryLayer { name: member_name, offset: (ox, oy), size: (fw, fh), label: layer_slot_label(spec), note, source: arc_key }, None));
        }
        Ok((canvas, out))
    }

    fn compose_plan(&self, plan: &ComposedPlan) -> Result<Frame> {
        let mut decoded = Vec::with_capacity(plan.layers.len());
        let mut canvas_w = 0u32;
        let mut canvas_h = 0u32;
        for spec in &plan.layers {
            let (frame, (ox, oy)) = self.decode_layer_rgba(spec)?;
            let right = u32::try_from(i64::from(ox) + i64::from(frame.width)).unwrap_or(frame.width);
            let bottom = u32::try_from(i64::from(oy) + i64::from(frame.height)).unwrap_or(frame.height);
            canvas_w = canvas_w.max(right);
            canvas_h = canvas_h.max(bottom);
            decoded.push((frame, ox, oy, spec.opacity));
        }
        ensure!(canvas_w > 0 && canvas_h > 0, "{}", tr!("合成画布为空", "composed canvas is empty"));
        let mut canvas = vec![0u8; (canvas_w as usize) * (canvas_h as usize) * 4];
        for (src, ox, oy, opacity) in &decoded {
            blit_over(&mut canvas, canvas_w, canvas_h, src, *ox, *oy, *opacity);
        }
        Ok(Frame { width: canvas_w, height: canvas_h, channels: 4, pixels: canvas, delay_ms: 0 })
    }
}

enum VariantRef<'a> {
    Composed(&'a ComposedPlan),
    Picture(&'a PicRef),
}

struct BgiLayerSource {
    width: u32,
    height: u32,
    /// `(frame_rgba, ox, oy, opacity)`，与 `Layered::layers` 下标一一对应。
    layers: Vec<(Arc<Frame>, i32, i32, u8)>,
}

impl LayerSource for BgiLayerSource {
    fn compose(&self, own: &[bool]) -> Result<Frame> {
        ensure!(own.len() == self.layers.len(), "{}", tr!("图层可见性列表长度不匹配", "layer visibility length mismatch"));
        let mut canvas = vec![0u8; (self.width as usize) * (self.height as usize) * 4];
        for ((src, ox, oy, opacity), &vis) in self.layers.iter().zip(own.iter()) {
            if vis {
                blit_over(&mut canvas, self.width, self.height, src, *ox, *oy, *opacity);
            }
        }
        Ok(Frame { width: self.width, height: self.height, channels: 4, pixels: canvas, delay_ms: 0 })
    }

    fn layer(&self, index: usize) -> Result<Frame> {
        self.layers.get(index).map(|(f, _, _, _)| (**f).clone()).with_context(|| trf!("不存在图层 #{index}", "layer #{index} not found"))
    }
}

impl Gallery for BgiGallery {
    fn index(&self) -> Vec<GalleryGroup> {
        self.groups.clone()
    }

    fn stamp(&self) -> Option<String> {
        Some(self.stamp.clone())
    }

    fn facets(&self, item: &str) -> Vec<Facet> {
        let Ok(entry) = self.find_entry(item) else { return Vec::new() };
        let EntryBody::Composed { sizes, .. } = &entry.body else { return Vec::new() };
        if sizes.len() <= 1 {
            return Vec::new();
        }
        let choices = sizes.iter().map(|s| (s.clone(), size_label(s))).collect();
        vec![(FACET_SIZE.to_owned(), tr!("尺寸", "Size").to_owned(), choices)]
    }

    fn variants(&self, item: &str) -> Vec<(String, String)> {
        self.variants_with(item, &BTreeMap::new())
    }

    fn variants_with(&self, item: &str, facets: &BTreeMap<String, String>) -> Vec<(String, String)> {
        let Ok(entry) = self.find_entry(item) else { return Vec::new() };
        match &entry.body {
            EntryBody::Composed { sizes, plan_indices } => {
                let want = facets.get(FACET_SIZE).filter(|s| sizes.iter().any(|x| x == *s)).or_else(|| sizes.first()).map_or("", String::as_str);
                plan_indices
                    .iter()
                    .copied()
                    .filter(|&pi| sizes.len() <= 1 || self.plans[pi].size == want)
                    .map(|pi| (pi.to_string(), self.plans[pi].label.clone()))
                    .collect()
            }
            EntryBody::Pictures(pics) => pics.iter().enumerate().map(|(i, p)| (i.to_string(), p.label.clone())).collect(),
        }
    }

    fn render(&self, item: &str, variant: &str, task: &Task) -> Result<Vec<Frame>> {
        task.check()?;
        match self.find_variant(item, variant)?.1 {
            VariantRef::Composed(plan) => Ok(vec![self.compose_plan(plan)?]),
            VariantRef::Picture(pic) => self.decode_pic(pic),
        }
    }

    fn layer_image(&self, item: &str, variant: &str, layer: usize) -> Result<Option<Frame>> {
        match self.find_variant(item, variant)?.1 {
            VariantRef::Composed(plan) => {
                let Some(spec) = plan.layers.get(layer) else { return Ok(None) };
                let ((cw, ch), _) = self.plan_geometry(plan)?;
                if cw == 0 || ch == 0 {
                    return Ok(None);
                }
                let (src, (ox, oy)) = self.decode_layer_rgba(spec)?;
                let mut canvas = vec![0u8; (cw as usize) * (ch as usize) * 4];
                blit_over(&mut canvas, cw, ch, &src, ox, oy, spec.opacity);
                Ok(Some(Frame { width: cw, height: ch, channels: 4, pixels: canvas, delay_ms: 0 }))
            }
            VariantRef::Picture(pic) if layer == 0 => Ok(self.decode_pic(pic)?.into_iter().next()),
            VariantRef::Picture(_) => Ok(None),
        }
    }

    fn layered(&self, item: &str, variant: &str) -> Result<Option<Layered>> {
        let VariantRef::Composed(plan) = self.find_variant(item, variant)?.1 else {
            return Ok(None);
        };
        if plan.layers.len() <= 1 {
            return Ok(None);
        }
        let mut decoded = Vec::with_capacity(plan.layers.len());
        let mut infos = Vec::with_capacity(plan.layers.len());
        let mut canvas_w = 0u32;
        let mut canvas_h = 0u32;
        for spec in &plan.layers {
            let (frame, (ox, oy)) = self.decode_layer_rgba(spec)?;
            let right = u32::try_from(i64::from(ox) + i64::from(frame.width)).unwrap_or(frame.width);
            let bottom = u32::try_from(i64::from(oy) + i64::from(frame.height)).unwrap_or(frame.height);
            canvas_w = canvas_w.max(right);
            canvas_h = canvas_h.max(bottom);
            let mut props = Vec::new();
            if let Some(&(ai, _)) = self.data.by_member.get(&spec.member_low) {
                props.push((tr!("封包", "Archive").to_owned(), self.data.archives[ai].0.clone()));
            }
            if let Some(slot) = spec.slot {
                props.push((tr!("动画槽", "Animation slot").to_owned(), slot.to_string()));
            }
            if spec.frame_count > 1 {
                props.push((tr!("精灵表", "Sprite sheet").to_owned(), trf!("第 {}/{} 帧", "frame {}/{}", spec.frame_idx + 1, spec.frame_count)));
            }
            infos.push(LayerInfo {
                name: spec.display_name.clone(),
                parent: None,
                group: false,
                left: i64::from(ox),
                top: i64::from(oy),
                width: i64::from(frame.width),
                height: i64::from(frame.height),
                opacity: spec.opacity,
                visible: true,
                blend: "normal".to_owned(),
                blend_title: tr!("正常", "Normal").to_owned(),
                pixels: true,
                note: None,
                label: Some(layer_slot_label(spec)).filter(|s| !s.is_empty()),
                exclusive: false,
                props,
                placeholder: false,
            });
            decoded.push((frame, ox, oy, spec.opacity));
        }
        ensure!(canvas_w > 0 && canvas_h > 0, "{}", tr!("合成画布为空", "composed canvas is empty"));
        let source = Arc::new(BgiLayerSource { width: canvas_w, height: canvas_h, layers: decoded });
        let own = vec![true; infos.len()];
        let composite = source.compose(&own)?;
        Ok(Some(Layered { width: canvas_w, height: canvas_h, layers: infos, composite, source, export_dir: None }))
    }

    fn backgrounds(&self) -> Vec<(String, String)> {
        self.bgs.iter().enumerate().map(|(i, p)| (i.to_string(), p.label.clone())).collect()
    }

    fn background(&self, key: &str) -> Result<Option<Frame>> {
        let Ok(idx) = key.parse::<usize>() else { return Ok(None) };
        let Some(pic) = self.bgs.get(idx) else { return Ok(None) };
        Ok(self.decode_pic(pic)?.into_iter().next())
    }

    fn info(&self, item: &str, variant: &str) -> Option<GalleryInfo> {
        let (entry, vref) = self.find_variant(item, variant).ok()?;
        let group = format!("{} · {}", entry.group_name, entry.label);
        match vref {
            VariantRef::Composed(plan) => {
                let (canvas, rows) = self.plan_geometry(plan).ok()?;
                let mut problems = Vec::new();
                let mut layers = Vec::with_capacity(rows.len());
                for (layer, err) in rows {
                    if let Some(e) = err {
                        problems.push(e);
                    }
                    layers.push(layer);
                }
                let kind = if plan.size.is_empty() { entry.shelf.title().to_owned() } else { format!("{} · {}", entry.shelf.title(), size_label(&plan.size)) };
                let problem = if !problems.is_empty() {
                    Some(problems.join("；"))
                } else if canvas.0 == 0 || canvas.1 == 0 {
                    Some(tr!("合成画布尺寸为 0", "composed canvas has zero size").to_owned())
                } else {
                    None
                };
                Some(GalleryInfo { group, kind, canvas, frames: 1, layers, problem })
            }
            VariantRef::Picture(pic) => {
                let hdr = self.probe_header(pic.archive_idx, pic.member_idx)?;
                let layer = GalleryLayer {
                    name: pic.member_name.clone(),
                    offset: hdr.origin,
                    size: (hdr.width, hdr.height),
                    label: pic.label.clone(),
                    note: String::new(),
                    source: pic.archive_key.clone(),
                };
                Some(GalleryInfo {
                    group,
                    kind: entry.shelf.title().to_owned(),
                    canvas: (hdr.width, hdr.height),
                    frames: hdr.frames,
                    layers: vec![layer],
                    problem: None,
                })
            }
        }
    }

    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        self.export_with(items, out, &GalleryExport { trim: false, background: None }, task)
    }

    fn export_with(&self, items: &[(String, String)], out: &Path, options: &GalleryExport, task: &Task) -> Result<usize> {
        task.stage(tr!("导出图库图片", "Exporting gallery images"), items.len() as u64);
        let results: Vec<Result<bool>> = items
            .par_iter()
            .map(|(item, variant)| {
                task.check()?;
                let r = task.each(format!("{item}/{variant}"), || -> Result<()> {
                    let (entry, vref) = self.find_variant(item, variant)?;
                    match vref {
                        VariantRef::Composed(plan) => {
                            let frame = self.compose_plan(plan)?;
                            let f = apply_export_options(frame, options)?;
                            let png_bytes = images::to_png(&f)?;
                            let dir = if plan.size.is_empty() {
                                out.join(safe_name(&entry.group_name)).join(safe_name(&entry.label))
                            } else {
                                out.join(safe_name(&entry.group_name)).join(safe_name(&entry.label)).join(safe_name(&plan.size))
                            };
                            vnab_core::fsx::write(&dir.join(format!("{}.png", safe_name(&plan.label))), &png_bytes)?;
                        }
                        VariantRef::Picture(pic) => {
                            let frames = self.decode_pic(pic)?;
                            let dir = out.join(safe_name(&entry.group_name)).join(safe_name(&entry.label));
                            if frames.len() <= 1 {
                                if let Some(frame) = frames.into_iter().next() {
                                    let f = apply_export_options(frame, options)?;
                                    let png_bytes = images::to_png(&f)?;
                                    vnab_core::fsx::write(&dir.join(format!("{}.png", safe_name(&pic.member_name))), &png_bytes)?;
                                }
                            } else {
                                let fdir = dir.join(safe_name(&pic.member_name));
                                for (fi, frame) in frames.into_iter().enumerate() {
                                    let f = apply_export_options(frame, options)?;
                                    let png_bytes = images::to_png(&f)?;
                                    vnab_core::fsx::write(&fdir.join(format!("frame_{fi:03}.png")), &png_bytes)?;
                                }
                            }
                        }
                    }
                    Ok(())
                })?;
                task.advance(1);
                Ok(r.is_some())
            })
            .collect();
        let mut done = 0usize;
        for r in results {
            done += usize::from(r?);
        }
        let line = Line::ok(Cat::Export, format!("→ {}", path(out, &[self.work.as_path()]))).full_path(out);
        task.end(line.value(crate::cmd::counted(done, "张图", "images")));
        Ok(done)
    }
}

// ============================================================================
// 剧本 + 动画表扫描与磁盘缓存
// ============================================================================

fn gallery_cache_key(data: &BgiData) -> String {
    let mut stamp = Stamp::for_scope(GALLERY_CACHE_SCOPE, 2);
    stamp.module();
    stamp.path(&data.root.canonicalize().unwrap_or_else(|_| data.root.clone()));
    for (key, arc) in &data.archives {
        stamp.str(key);
        stamp.file(&arc.path);
    }
    stamp.finish_hex()
}

/// 统一获取各封包的媒体分类：优先复用 `BgiGame::media_cache`，缺失项按封包单飞并行探测一次并回填缓存。
fn resolve_archive_media(data: &BgiData, media_cache: Option<&MediaCache>, task: &Task) -> Result<Vec<Arc<Vec<Media>>>> {
    let mut archive_media: Vec<Option<Arc<Vec<Media>>>> = vec![None; data.archives.len()];
    let mut missing: Vec<usize> = Vec::new();
    for (ai, (_, arc)) in data.archives.iter().enumerate() {
        if let Some(hit) = media_cache.and_then(|cache| cache.slot(&arc.path).get()) {
            archive_media[ai] = Some(hit);
        } else {
            missing.push(ai);
        }
    }
    if !missing.is_empty() {
        task.stage(tr!("检查封包内容", "Checking archives"), missing.len() as u64);
        let probed_res: Vec<Result<(usize, Arc<Vec<Media>>)>> = missing
            .par_iter()
            .map(|&ai| {
                task.check()?;
                let arc = &data.archives[ai].1;
                let media = match media_cache {
                    Some(cache) => cache.get_or_probe(arc),
                    None => Arc::new(crate::game::probe_archive_media(arc)),
                };
                task.advance(1);
                Ok((ai, media))
            })
            .collect();
        for res in probed_res {
            let (ai, m) = res?;
            archive_media[ai] = Some(m);
        }
    }
    Ok(archive_media.into_iter().map(|slot| slot.unwrap_or_else(|| Arc::new(Vec::new()))).collect())
}

fn load_or_scan_sprites(data: &BgiData, archive_media: &[Arc<Vec<Media>>], task: &Task) -> Result<SpriteScan> {
    task.check()?;
    let key = gallery_cache_key(data);
    if let Some(bytes) = cache::read_bytes(GALLERY_CACHE_SCOPE, &key, GALLERY_CACHE_MAGIC)
        && let Some(scan) = decode_scan(&bytes)
    {
        return Ok(scan);
    }
    task.stage(tr!("分析立绘", "Analyzing character art"), 0);
    let scan = scan_sprites(data, archive_media, task)?;
    let encoded = encode_scan(&scan);
    let _ = cache::write_bytes_for(GALLERY_CACHE_SCOPE, &key, GALLERY_CACHE_MAGIC, &encoded, &data.root);
    Ok(scan)
}

fn scan_sprites(data: &BgiData, archive_media: &[Arc<Vec<Media>>], task: &Task) -> Result<SpriteScan> {
    task.check()?;
    let mut out = SpriteScan::default();

    // 1. 并行收集并解析全部 `BurikoAnimationDefinition` 与 `BurikoAnimationDefinitionSet`（来自 data06* 等任意封包），按确定顺序归并
    let mut anim_defs: HashMap<String, AnimDefInfo> = HashMap::new();
    let mut anim_sets: HashMap<String, Vec<String>> = HashMap::new();

    let mut anm_candidates: Vec<(usize, usize)> = Vec::new();
    for (ai, (_, arc)) in data.archives.iter().enumerate() {
        let media = &archive_media[ai];
        let mut order: Vec<usize> = (0..arc.entries.len()).filter(|&mi| media.get(mi).copied() == Some(Media::Data)).collect();
        order.sort_unstable_by_key(|&mi| arc.entries[mi].offset);
        anm_candidates.extend(order.into_iter().map(|mi| (ai, mi)));
    }
    task.check()?;
    let parsed_anm: Vec<Result<Option<_>>> = anm_candidates
        .par_iter()
        .map(|&(ai, mi)| {
            task.check()?;
            let Ok(raw) = data.archives[ai].1.raw_slice(mi) else { return Ok(None) };
            let (head, _) = crate::codec::peek_unwrapped_head(raw, 64);
            if !head.starts_with(ANMSET_MAGIC) && !head.starts_with(ANMDEF_MAGIC) {
                return Ok(None);
            }
            let Ok((unwrapped, _)) = crate::codec::unwrap_layer(raw) else { return Ok(None) };
            Ok(data::parse_anmdef(&unwrapped, Codepage::Cp932).ok())
        })
        .collect();
    for doc_res in parsed_anm {
        let Some(doc) = doc_res? else { continue };
        for def in doc.definitions {
            let member_low = def.name.to_ascii_lowercase();
            if !member_low.is_empty() {
                out.overlay_members.insert(member_low.clone());
            }
            let p = &def.params;
            let info = AnimDefInfo {
                member_low,
                member_display: def.name,
                offset_x: p.first().copied().unwrap_or(0),
                offset_y: p.get(1).copied().unwrap_or(0),
                trans_pct: p.get(3).copied().unwrap_or(0).clamp(0, 100),
                direction: u8::from(p.get(4).copied().unwrap_or(0) == 1),
                frame_count: u16::try_from(p.get(5).copied().unwrap_or(1).max(1)).unwrap_or(1),
                anim_type: p.get(7).copied().unwrap_or(0),
            };
            anim_defs.insert(def.key.to_ascii_lowercase(), info);
        }
        for set in doc.sets {
            for s in &set.slots {
                if !s.is_empty() {
                    let low = s.to_ascii_lowercase();
                    out.overlay_members.insert(low.clone());
                    if let Some(def) = anim_defs.get(&low)
                        && !def.member_low.is_empty()
                    {
                        out.overlay_members.insert(def.member_low.clone());
                    }
                }
            }
            anim_sets.insert(set.key.to_ascii_lowercase(), set.slots);
        }
    }

    task.check()?;
    // 2. 从 `framework._bs` 解析 `_DrawBS` 导出参数布局（若存在）
    let draw_bs_sig = data.by_member.get("framework._bs").and_then(|&(ai, mi)| {
        let (bytes, _) = data.archives[ai].1.read_unwrapped(mi).ok()?;
        let parsed = v1::parse(&bytes, Codepage::Cp932).ok()?;
        inspect_draw_bs_sig(&parsed)
    });

    // 3. 从 `setup` 收集主角占位名与默认姓名（避免将“主人公（名）”错归为角色立绘名）
    let mut ignored_speakers: HashSet<String> = data.meta.player_names.iter().cloned().collect();
    if let Some(&(ai, mi)) = data.by_member.get("setup")
        && let Ok((bytes, _)) = data.archives[ai].1.read_unwrapped(mi)
        && let Ok(parsed) = v1::parse(&bytes, Codepage::Cp932)
    {
        collect_substitution_names(&parsed, &mut ignored_speakers);
    }

    task.check()?;
    // 4. 收集全部 v1 剧本候选，并行执行 DSC 解压（unwrap_layer）与字节码解析
    let mut script_candidates: Vec<(usize, usize)> = Vec::new();
    for (ai, (_, arc)) in data.archives.iter().enumerate() {
        let media = &archive_media[ai];
        let mut order: Vec<usize> = (0..arc.entries.len())
            .filter(|&mi| {
                if media.get(mi).copied() != Some(Media::Script) {
                    return false;
                }
                let low = arc.entries[mi].name.to_ascii_lowercase();
                !low.ends_with("._bp") && low != "framework._bs" && low != "setupforgallery"
            })
            .collect();
        order.sort_unstable_by_key(|&mi| arc.entries[mi].offset);
        script_candidates.extend(order.into_iter().map(|mi| (ai, mi)));
    }

    let script_results_res: Vec<Result<Option<ScriptCalls>>> = script_candidates
        .par_iter()
        .map(|&(ai, mi)| {
            task.check()?;
            let Ok(raw) = data.archives[ai].1.raw_slice(mi) else { return Ok(None) };
            let (head, _) = crate::codec::peek_unwrapped_head(raw, 32);
            if !v1::is_v1(&head) {
                return Ok(None);
            }
            let Ok((unwrapped, _)) = crate::codec::unwrap_layer(raw) else { return Ok(None) };
            let Ok(parsed) = v1::parse(&unwrapped, Codepage::Cp932) else { return Ok(None) };
            Ok(Some(extract_script_calls(&parsed, draw_bs_sig, &ignored_speakers)))
        })
        .collect();
    let script_results: Vec<ScriptCalls> = script_results_res
        .into_iter()
        .filter_map(|r| match r {
            Ok(Some(v)) => Some(Ok(v)),
            Ok(None) => None,
            Err(e) => Some(Err(e)),
        })
        .collect::<Result<_>>()?;
    task.check()?;

    // 5. 汇总全部调用，构建去重后的多层合成方案、单层立绘与角色名投票
    let mut seen_plans: HashSet<Vec<LayerSpec>> = HashSet::new();
    let mut seen_single: HashSet<String> = HashSet::new();
    let mut speaker_votes: HashMap<String, HashMap<String, usize>> = HashMap::new();
    let mut family_by_body4: HashMap<String, HashMap<String, usize>> = HashMap::new();

    // 先聚合每个 body 前缀对应的 anim_set family（如 na02 -> na01, na04 -> na03）
    for sr in &script_results {
        for call in &sr.calls {
            let body_low = call.body.to_ascii_lowercase();
            if let Some(fam) = anim_set_family(&call.anim_set) {
                *family_by_body4.entry(body_head4(&body_low)).or_default().entry(fam).or_default() += 1;
            }
        }
    }

    // 归并说话人投票：把同一 anim_set family 下的各个姿势（如 na01 + na02）统一到 family 上
    let resolve_family_for_body = |body_low: &str| -> String {
        let h4 = body_head4(body_low);
        if let Some(counts) = family_by_body4.get(&h4)
            && let Some((best, _)) = counts.iter().max_by_key(|&(_, &c)| c)
        {
            return best.clone();
        }
        h4
    };
    for sr in &script_results {
        for (body_low, spk) in &sr.speaker_obs {
            let fam = resolve_family_for_body(body_low);
            *speaker_votes.entry(fam).or_default().entry(spk.clone()).or_default() += 1;
        }
    }

    for (fam, votes) in &speaker_votes {
        let total: usize = votes.values().sum();
        if total < 3 {
            continue;
        }
        if let Some((top_name, &top_cnt)) = votes.iter().max_by_key(|&(_, &c)| c)
            && top_cnt >= 3
            && top_cnt * 5 >= total * 3
        {
            out.family_names.insert(fam.clone(), top_name.clone());
        }
    }

    for sr in script_results {
        for call in sr.calls {
            let body_low = call.body.to_ascii_lowercase();
            let aset_low = call.anim_set.to_ascii_lowercase();

            // 解析动画集默认槽位 + 剧本覆写槽位
            let base_slots = anim_sets.get(&aset_low);
            let slot_len = base_slots.map_or(0, Vec::len).max(call.slot_overrides.iter().map(|&(k, _)| k + 1).max().unwrap_or(0));
            let mut resolved_slots: Vec<String> = vec![String::new(); slot_len];
            if let Some(base) = base_slots {
                for (k, s) in base.iter().enumerate() {
                    resolved_slots[k] = s.clone();
                }
            }
            let mut diff_overrides: Vec<String> = Vec::new();
            for (k, v) in &call.slot_overrides {
                if v.eq_ignore_ascii_case("NULL") || v.is_empty() {
                    resolved_slots[*k].clear();
                } else {
                    if !resolved_slots[*k].eq_ignore_ascii_case(v) {
                        diff_overrides.push(v.clone());
                    }
                    resolved_slots[*k] = v.clone();
                    let low = v.to_ascii_lowercase();
                    out.overlay_members.insert(low.clone());
                    if let Some(def) = anim_defs.get(&low)
                        && !def.member_low.is_empty()
                    {
                        out.overlay_members.insert(def.member_low.clone());
                    }
                }
            }

            let mut layers = Vec::with_capacity(1 + resolved_slots.len());
            layers.push(LayerSpec {
                member_low: body_low.clone(),
                display_name: call.body.clone(),
                offset_x: 0,
                offset_y: 0,
                opacity: 255,
                direction: 0,
                frame_count: 1,
                frame_idx: 0,
                slot: None,
            });

            for (slot_idx, slot_key) in resolved_slots.iter().enumerate() {
                if slot_key.is_empty() {
                    continue;
                }
                let slot_low = slot_key.to_ascii_lowercase();
                let slot_trans = call.slot_trans.get(slot_idx).copied().unwrap_or(0).clamp(0, 100);
                let (member_low, display_name, ox, oy, def_trans, dir, frames, anim_type) = if let Some(def) = anim_defs.get(&slot_low) {
                    (
                        def.member_low.clone(),
                        def.member_display.clone(),
                        def.offset_x,
                        def.offset_y,
                        def.trans_pct,
                        def.direction,
                        def.frame_count.max(1),
                        def.anim_type,
                    )
                } else {
                    (slot_low, slot_key.clone(), 0, 0, 0, 0, 1, 0)
                };
                // 与 `anmmngrm._bp` 第 1365–1373 行一致：`(256 - def_trans_256) * (256 - slot_trans_256) >> 8`
                let a_def = 256 - (def_trans * 256 / 100);
                let a_slot = 256 - (slot_trans * 256 / 100);
                let alpha = ((a_def * a_slot) >> 8).clamp(0, 255) as u8;
                if alpha == 0 {
                    continue;
                }
                // 与 `anmmngrs._bp` 第 463–475 行一致：嘴型同步静止帧为末帧，眨眼与普通动画为第 0 帧
                let frame_idx = if frames > 1 && matches!(anim_type, 4 | 5 | 7 | 8) { frames - 1 } else { 0 };
                layers.push(LayerSpec {
                    member_low,
                    display_name,
                    offset_x: ox,
                    offset_y: oy,
                    opacity: alpha,
                    direction: dir,
                    frame_count: frames,
                    frame_idx,
                    slot: u8::try_from(slot_idx).ok(),
                });
            }

            if layers.len() <= 1 {
                // 早期 BGI 的单层 `_DrawBS` 也用于放大背景；仅由显式差分配对建立立绘。
                if draw_bs_sig.is_some_and(|sig| sig.slot_count == 0) {
                    continue;
                }
                if seen_single.insert(body_low.clone()) {
                    out.single_layer.push((body_low, call.body));
                }
                continue;
            }

            if seen_plans.contains(&layers) {
                continue;
            }
            seen_plans.insert(layers.clone());

            out.composed_bodies.insert(body_low.clone());
            let family = anim_set_family(&call.anim_set).unwrap_or_else(|| resolve_family_for_body(&body_low));
            let (outfit, size) = split_outfit_size(&body_low, &aset_low);
            let label = build_variant_label(&call.anim_set, &diff_overrides, &layers);
            out.composed.push(ScannedSprite { family, outfit, size, label, layers });
        }
    }

    // 早期 BGI 以 `stem_base` 为无脸底图、`stem_<差分>` 为完整画布上的透明表情。
    // 与脚本里的 f_DrawBustshotEx 配合；只接受同封包内能一一配对的图片，避免背景误入。
    if draw_bs_sig.is_some_and(|sig| sig.slot_count == 0) {
        for (ai, (_, arc)) in data.archives.iter().enumerate() {
            let image_names: HashSet<String> = arc
                .entries
                .iter()
                .enumerate()
                .filter(|&(mi, _)| archive_media[ai].get(mi).copied() == Some(Media::Image))
                .map(|(_, e)| e.name.to_ascii_lowercase())
                .collect();
            for base in &arc.entries {
                let base_low = base.name.to_ascii_lowercase();
                let base_pair_name = base_low.replace(' ', "");
                let Some(stem) = base_pair_name.strip_suffix("_base") else { continue };
                if stem.is_empty() || !image_names.contains(&base_low) || data.by_member.get(&base_low).map(|&(idx, _)| idx) != Some(ai) {
                    continue;
                }
                let prefix = format!("{stem}_");
                for diff in &arc.entries {
                    let diff_low = diff.name.to_ascii_lowercase();
                    let diff_pair_name = diff_low.replace(' ', "");
                    let Some(suffix) = diff_pair_name.strip_prefix(&prefix) else { continue };
                    if suffix.is_empty()
                        || suffix == "base"
                        || !image_names.contains(&diff_low)
                        || data.by_member.get(&diff_low).map(|&(idx, _)| idx) != Some(ai)
                    {
                        continue;
                    }
                    let layers = vec![
                        LayerSpec {
                            member_low: base_low.clone(),
                            display_name: base.name.clone(),
                            offset_x: 0,
                            offset_y: 0,
                            opacity: 255,
                            direction: 0,
                            frame_count: 1,
                            frame_idx: 0,
                            slot: None,
                        },
                        LayerSpec {
                            member_low: diff_low.clone(),
                            display_name: diff.name.clone(),
                            offset_x: 0,
                            offset_y: 0,
                            opacity: 255,
                            direction: 0,
                            frame_count: 1,
                            frame_idx: 0,
                            slot: Some(0),
                        },
                    ];
                    if seen_plans.insert(layers.clone()) {
                        out.overlay_members.insert(diff_low.clone());
                        out.composed_bodies.insert(base_low.clone());
                        out.composed.push(ScannedSprite {
                            family: body_head4(stem),
                            outfit: stem.to_owned(),
                            size: String::new(),
                            label: suffix.to_owned(),
                            layers,
                        });
                    }
                }
            }
        }
    }

    Ok(out)
}

/// 从 `framework._bs` 的 `_DrawBS` 导出函数体读取真实参数个数与动画集/槽位偏移（不写死常量）。
fn inspect_draw_bs_sig(fw: &V1Script) -> Option<DrawBsSig> {
    let (_, entry_off) = fw.header.exports.iter().find(|(name, _)| name == "_DrawBS")?;
    let start_idx = fw.insts.iter().position(|inst| inst.offset == *entry_off as usize)?;

    // 1. 跳过栈帧初始化（load_base / push_dword / add / store_base），收集连续的 `(push_base_offset, move_arg)`
    let mut i = start_idx;
    while i < fw.insts.len() && i < start_idx + 12 && fw.insts[i].op != 0x002 {
        i += 1;
    }
    let mut param_offs: Vec<i32> = Vec::new();
    while i + 1 < fw.insts.len() && fw.insts[i].op == 0x002 && fw.insts[i + 1].op == 0x00A {
        if let Some(V1Val::I32(off)) = fw.insts[i].args.first() {
            param_offs.push(*off);
        }
        i += 2;
    }
    if param_offs.len() < 10 {
        return None;
    }
    let arg_count = param_offs.len();
    let max_off = *param_offs.iter().max()?;
    let arg_of = |off: i32| -> Option<usize> {
        let diff = max_off.checked_sub(off)?;
        if diff < 0 || diff % 4 != 0 {
            return None;
        }
        let idx = (diff / 4) as usize;
        (idx < arg_count).then_some(idx)
    };

    // 2. 在 `_DrawBS` 函数体内查找第一组 `arr[k] = load(src_off)`（k = 0..slot_count）
    //    字节码形态：push_base_offset(arr), push_dword(k), push_dword(4), mul, add, push_base_offset(src), load(2), move(2)
    let next_export = fw.header.exports.iter().filter_map(|(_, off)| (*off > *entry_off).then_some(*off as usize)).min().unwrap_or(usize::MAX);
    let mut arrays: Vec<(i32, Vec<(i32, i32)>)> = Vec::new();
    let end = (i + 500).min(fw.insts.len());
    let mut j = i;
    while j + 7 < end && fw.insts[j + 7].offset < next_export {
        let a = &fw.insts[j..j + 8];
        if a[0].op == 0x002
            && a[1].op == 0x000
            && a[2].op == 0x000
            && a[3].op == 0x022
            && a[4].op == 0x020
            && a[5].op == 0x002
            && a[6].op == 0x008
            && a[7].op == 0x009
            && let (Some(V1Val::I32(arr_off)), Some(V1Val::I32(k)), Some(V1Val::I32(4)), Some(V1Val::I32(src_off))) =
                (a[0].args.first(), a[1].args.first(), a[2].args.first(), a[5].args.first())
        {
            if let Some((_, list)) = arrays.iter_mut().find(|(ao, _)| *ao == *arr_off) {
                list.push((*k, *src_off));
            } else {
                arrays.push((*arr_off, vec![(*k, *src_off)]));
            }
            j += 8;
            continue;
        }
        j += 1;
    }

    let Some((_, slot_pairs)) = arrays.iter().find(|(_, list)| list.len() >= 16) else {
        // Amairo Chocolate 2 等旧版 `_DrawBS` 没有动画槽数组，而是直接调用 f_DrawBustshotEx。
        // 参数 1 是资源名；`*_base` 与差分图片的配对在图库扫描阶段完成。
        if arg_count == 20 && fw.insts[start_idx..].iter().take_while(|inst| inst.offset < next_export).any(|inst| inst.op == 0x2C1) {
            return Some(DrawBsSig { arg_count, body_arg: 1, anim_set_arg: arg_count, slot_start_arg: arg_count, slot_count: 0, slot_trans_start_arg: None });
        }
        return None;
    };
    let slot_count = slot_pairs.len();
    let (_, src_off_0) = slot_pairs.iter().find(|&&(k, _)| k == 0)?;
    let slot_start_arg = arg_of(*src_off_0)?;
    if slot_start_arg < 2 || slot_start_arg + slot_count > arg_count {
        return None;
    }
    let anim_set_arg = slot_start_arg - 1;
    let slot_trans_start_arg = arrays.iter().skip(1).find(|(_, list)| list.len() == slot_count).and_then(|(_, list)| {
        let (_, trans_off_0) = list.iter().find(|&&(k, _)| k == 0)?;
        let idx = arg_of(*trans_off_0)?;
        (idx + slot_count <= arg_count).then_some(idx)
    });

    Some(DrawBsSig { arg_count, body_arg: 1, anim_set_arg, slot_start_arg, slot_count, slot_trans_start_arg })
}

fn collect_substitution_names(script: &V1Script, out: &mut HashSet<String>) {
    let mut recent_strs: Vec<String> = Vec::new();
    for inst in &script.insts {
        match inst.op {
            0x003 => {
                if let Some(V1Val::String { text, .. }) = inst.args.first() {
                    recent_strs.push(text.clone());
                }
            }
            0x108 | 0x109 => {
                for s in recent_strs.drain(..) {
                    if !s.is_empty() {
                        out.insert(s);
                    }
                }
            }
            0x000 | 0x03F | 0x07F => {}
            _ => recent_strs.clear(),
        }
    }
}

#[derive(Debug, Clone)]
enum StackVal {
    Int(i32),
    Str(String),
    Other,
}

#[derive(Debug, Clone)]
struct RawBustshotCall {
    body: String,
    anim_set: String,
    slot_overrides: Vec<(usize, String)>,
    slot_trans: Vec<i32>,
}

#[derive(Debug, Default)]
struct ScriptCalls {
    calls: Vec<RawBustshotCall>,
    /// `(body_low, speaker_name)` 观察记录（用于归出角色名）。
    speaker_obs: Vec<(String, String)>,
}

fn extract_script_calls(script: &V1Script, draw_bs: Option<DrawBsSig>, ignored_speakers: &HashSet<String>) -> ScriptCalls {
    let mut out = ScriptCalls::default();
    let mut stack: Vec<StackVal> = Vec::new();
    let mut pending_nargs: Option<usize> = None;
    let mut recent_body: Option<String> = None;

    for inst in &script.insts {
        if script.labels.contains(&(inst.offset as u32)) {
            stack.clear();
            pending_nargs = None;
            recent_body = None;
        }
        match inst.op {
            0x000 => {
                let v = match inst.args.first() {
                    Some(V1Val::I32(v)) => *v,
                    _ => 0,
                };
                stack.push(StackVal::Int(v));
            }
            0x001 | 0x002 => stack.push(StackVal::Other),
            0x003 => {
                if let Some(V1Val::String { text, .. }) = inst.args.first() {
                    stack.push(StackVal::Str(text.clone()));
                }
            }
            0x008 | 0x028 | 0x03A => {
                let _ = stack.pop();
                stack.push(StackVal::Other);
            }
            0x020..=0x027 | 0x029..=0x02B | 0x030..=0x035 | 0x038 | 0x039 => {
                let b = stack.pop();
                let a = stack.pop();
                let res = match (inst.op, a, b) {
                    (0x020, Some(StackVal::Int(x)), Some(StackVal::Int(y))) => StackVal::Int(x.wrapping_add(y)),
                    (0x021, Some(StackVal::Int(x)), Some(StackVal::Int(y))) => StackVal::Int(x.wrapping_sub(y)),
                    (0x022, Some(StackVal::Int(x)), Some(StackVal::Int(y))) => StackVal::Int(x.wrapping_mul(y)),
                    _ => StackVal::Other,
                };
                stack.push(res);
            }
            0x03F => {
                pending_nargs = match inst.args.first() {
                    Some(V1Val::I32(n)) if *n >= 0 => Some(*n as usize),
                    _ => None,
                };
            }
            0x07F => {}
            // 调试行号 / 函数名通知：按 nargs 精确弹出，不破坏外层参数栈
            0x0FB | 0x0FE | 0x0FD => {
                if let Some(n) = pending_nargs.take() {
                    let keep = stack.len().saturating_sub(n);
                    stack.truncate(keep);
                } else {
                    stack.clear();
                }
            }
            // f_PrintMessage (0x140)：提取紧跟立绘绘制的说话人名
            0x140 => {
                let take = pending_nargs.take().unwrap_or(5).min(stack.len());
                let slice = &stack[stack.len() - take..];
                let strs: Vec<&str> = slice
                    .iter()
                    .filter_map(|v| match v {
                        StackVal::Str(s) => Some(s.as_str()),
                        _ => None,
                    })
                    .collect();
                if strs.len() >= 2 {
                    let spk = strs[strs.len() - 2].trim();
                    if !spk.is_empty()
                        && !ignored_speakers.contains(spk)
                        && !spk.contains('・')
                        && spk != "？？？"
                        && let Some(body) = recent_body.take()
                    {
                        out.speaker_obs.push((body, spk.to_owned()));
                    }
                }
                stack.clear();
            }
            // 导出函数调用 `f_01c()`：识别 `_DrawBS`
            0x01C => {
                pending_nargs = None;
                let callee = match stack.pop() {
                    Some(StackVal::Str(s)) => Some(s),
                    _ => None,
                };
                if let (Some(fn_name), Some(sig)) = (callee.as_deref(), draw_bs)
                    && fn_name == "_DrawBS"
                    && stack.len() >= sig.arg_count
                {
                    let base = stack.len() - sig.arg_count;
                    let args = &stack[base..];
                    let body = match args.get(sig.body_arg) {
                        Some(StackVal::Str(s)) if !s.is_empty() && !s.eq_ignore_ascii_case("NULL") => Some(s.clone()),
                        _ => None,
                    };
                    if let Some(body) = body {
                        let anim_set = match args.get(sig.anim_set_arg) {
                            Some(StackVal::Str(s)) if !s.is_empty() && !s.eq_ignore_ascii_case("NULL") => s.clone(),
                            _ => String::new(),
                        };
                        let mut slot_overrides = Vec::new();
                        for k in 0..sig.slot_count {
                            if let Some(StackVal::Str(s)) = args.get(sig.slot_start_arg + k)
                                && !s.is_empty()
                            {
                                slot_overrides.push((k, s.clone()));
                            }
                        }
                        let mut slot_trans = vec![0i32; sig.slot_count];
                        if let Some(ts) = sig.slot_trans_start_arg {
                            for (k, slot) in slot_trans.iter_mut().enumerate() {
                                if let Some(StackVal::Int(v)) = args.get(ts + k) {
                                    *slot = *v;
                                }
                            }
                        }
                        recent_body = Some(body.to_ascii_lowercase());
                        out.calls.push(RawBustshotCall { body, anim_set, slot_overrides, slot_trans });
                    }
                    stack.truncate(base);
                } else {
                    stack.clear();
                }
            }
            // 旧版 BGI 直接系统调用 `f_DrawBustshot (0x2C0)` / `f_DrawBustshotEx (0x2C1)` / `f_DrawFace (0x2D0)`
            0x2C0 | 0x2C1 | 0x2D0 => {
                pending_nargs = None;
                if draw_bs.is_none() {
                    let strs: Vec<String> = stack
                        .iter()
                        .filter_map(|v| match v {
                            StackVal::Str(s) if !s.is_empty() && !s.eq_ignore_ascii_case("NULL") => Some(s.clone()),
                            _ => None,
                        })
                        .collect();
                    if let Some(body) = strs.first() {
                        recent_body = Some(body.to_ascii_lowercase());
                        out.calls.push(RawBustshotCall { body: body.clone(), anim_set: String::new(), slot_overrides: Vec::new(), slot_trans: Vec::new() });
                    }
                }
                stack.clear();
            }
            _ => {
                if let Some(n) = pending_nargs.take() {
                    let keep = stack.len().saturating_sub(n);
                    stack.truncate(keep);
                } else {
                    stack.clear();
                }
            }
        }
    }

    out
}

// ============================================================================
// 命名、尺寸、分组与像素合成辅助函数
// ============================================================================

fn anim_set_family(anim_set: &str) -> Option<String> {
    let (head, _) = anim_set.split_once('_')?;
    let low = head.trim().to_ascii_lowercase();
    (!low.is_empty()).then_some(low)
}

fn body_head4(body_low: &str) -> String {
    let base = body_low.split_once('_').map_or(body_low, |(h, _)| h);
    let mut end = 0usize;
    let mut saw_digit = false;
    for (i, c) in base.char_indices() {
        if c.is_ascii_digit() {
            saw_digit = true;
            end = i + c.len_utf8();
        } else if !saw_digit {
            end = i + c.len_utf8();
        } else {
            break;
        }
    }
    let slice = if end > 0 { &base[..end] } else { base };
    slice.to_owned()
}

/// 仅当底图尾部 `_<单字母>` 与动画集尺寸字母一致时拆分 `(服装名, 尺寸)`（例如 `az01pa_m` + `az01_m002` → `("az01pa", "M")`）。
fn split_outfit_size(body_low: &str, anim_set_low: &str) -> (String, String) {
    if let Some((stem, tail)) = body_low.rsplit_once('_')
        && !stem.is_empty()
        && tail.len() == 1
        && tail.as_bytes()[0].is_ascii_alphabetic()
    {
        let sz_ch = tail.as_bytes()[0];
        let set_matches = anim_set_low.split_once('_').is_some_and(|(_, rest)| rest.as_bytes().first().copied() == Some(sz_ch));
        if set_matches {
            return (stem.to_owned(), tail.to_ascii_uppercase());
        }
    }
    (body_low.to_owned(), String::new())
}

fn size_rank(size: &str) -> (u8, &str) {
    match size {
        "M" => (0, size),
        "L" => (1, size),
        "N" => (2, size),
        "K" => (3, size),
        "S" => (4, size),
        "" => (5, size),
        "F" => (9, size),
        _ => (6, size),
    }
}

fn size_label(size: &str) -> String {
    match size {
        "" => tr!("标准", "Normal").to_owned(),
        "F" => tr!("F（头像）", "F (Face)").to_owned(),
        other => other.to_owned(),
    }
}

fn build_variant_label(anim_set: &str, diff_overrides: &[String], layers: &[LayerSpec]) -> String {
    let strip_prefix = |s: &str| -> String {
        if let Some((fam, rest)) = anim_set.split_once('_')
            && let Some(sz) = rest.chars().next()
        {
            let prefix = format!("{fam}_{sz}_");
            if s.len() > prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(&prefix) {
                return s[prefix.len()..].to_owned();
            }
        }
        s.to_owned()
    };
    if !anim_set.is_empty() {
        if diff_overrides.is_empty() {
            return anim_set.to_owned();
        }
        let extra: Vec<String> = diff_overrides.iter().map(|s| strip_prefix(s)).collect();
        return format!("{anim_set} + {}", extra.join(" + "));
    }
    if layers.len() > 1 {
        return layers[1..].iter().map(|l| l.display_name.as_str()).collect::<Vec<_>>().join(" + ");
    }
    layers.first().map_or_else(String::new, |l| l.display_name.clone())
}

fn layer_slot_label(spec: &LayerSpec) -> String {
    match spec.slot {
        None => tr!("底图", "Base").to_owned(),
        Some(k) => trf!("槽位 {k}", "Slot {k}"),
    }
}

fn sliced_dims(w: u32, h: u32, dir: u8, frame_count: u16) -> (u32, u32) {
    let n = u32::from(frame_count.max(1));
    if n <= 1 {
        return (w, h);
    }
    if dir == 1 { (w, (h / n).max(1)) } else { ((w / n).max(1), h) }
}

fn slice_strip_frame(full: &Frame, dir: u8, frame_count: u16, frame_idx: u16) -> Result<Frame> {
    let n = u32::from(frame_count.max(1));
    let idx = u32::from(frame_idx).min(n - 1);
    let (fw, fh) = sliced_dims(full.width, full.height, dir, frame_count);
    let (sx, sy) = if dir == 1 { (0u32, idx * fh) } else { (idx * fw, 0u32) };
    ensure!(sx + fw <= full.width && sy + fh <= full.height, "{}", tr!("精灵表切帧越界", "sprite sheet frame slice out of bounds"));
    let src_w = full.width as usize;
    let dst_w = fw as usize;
    let mut pixels = Vec::with_capacity(dst_w * (fh as usize) * 4);
    for y in 0..fh as usize {
        let row_start = ((sy as usize + y) * src_w + sx as usize) * 4;
        pixels.extend_from_slice(&full.pixels[row_start..row_start + dst_w * 4]);
    }
    Ok(Frame { width: fw, height: fh, channels: 4, pixels, delay_ms: 0 })
}

/// 标准直通 Alpha 混合（Porter-Duff `src_over`），与 BGI `ext_90_18` 叠加行为一致。
fn blit_over(canvas: &mut [u8], canvas_w: u32, canvas_h: u32, src: &Frame, ox: i32, oy: i32, opacity: u8) {
    if opacity == 0 || src.width == 0 || src.height == 0 {
        return;
    }
    let cw = canvas_w as i64;
    let ch = canvas_h as i64;
    let sw = src.width as i64;
    let sh = src.height as i64;
    let x0 = i64::from(ox).max(0);
    let y0 = i64::from(oy).max(0);
    let x1 = (i64::from(ox) + sw).min(cw);
    let y1 = (i64::from(oy) + sh).min(ch);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let op = u32::from(opacity);
    let cw_u = canvas_w as usize;
    let sw_u = src.width as usize;
    for y in y0..y1 {
        let sy = (y - i64::from(oy)) as usize;
        let dy = y as usize;
        for x in x0..x1 {
            let sx = (x - i64::from(ox)) as usize;
            let dx = x as usize;
            let sp = (sy * sw_u + sx) * 4;
            let sa_raw = u32::from(src.pixels[sp + 3]);
            if sa_raw == 0 {
                continue;
            }
            let sa = if op == 255 { sa_raw } else { (sa_raw * op + 127) / 255 };
            if sa == 0 {
                continue;
            }
            let dp = (dy * cw_u + dx) * 4;
            if sa == 255 {
                canvas[dp] = src.pixels[sp];
                canvas[dp + 1] = src.pixels[sp + 1];
                canvas[dp + 2] = src.pixels[sp + 2];
                canvas[dp + 3] = 255;
                continue;
            }
            let da = u32::from(canvas[dp + 3]);
            let inv = 255 - sa;
            let out_a = sa + (da * inv + 127) / 255;
            if out_a == 0 {
                continue;
            }
            let da_inv = da * inv;
            for c in 0..3 {
                let num = u32::from(src.pixels[sp + c]) * sa * 255 + u32::from(canvas[dp + c]) * da_inv;
                canvas[dp + c] = ((num + out_a * 127) / (out_a * 255)).min(255) as u8;
            }
            canvas[dp + 3] = out_a.min(255) as u8;
        }
    }
}

/// 仅凭前 64 字节解封头与解封后总长探测图片宽高与原点（不解压整图）。
fn probe_head_dimensions(head: &[u8], full_size: usize) -> Option<images::ImageMeta> {
    if let Some(m) = images::probe_unwrapped(head) {
        return Some(m);
    }
    if full_size >= 16 && head.len() >= 16 {
        let w = u16::from_le_bytes([head[0], head[1]]) as usize;
        let h = u16::from_le_bytes([head[2], head[3]]) as usize;
        let bpp = u16::from_le_bytes([head[4], head[5]]);
        let fl = u16::from_le_bytes([head[6], head[7]]);
        if w > 0 && h > 0 && matches!(bpp, 8 | 24 | 32) && fl <= 1 && full_size == 16 + w * h * usize::from(bpp / 8) {
            let ox = u16::from_le_bytes([head[8], head[9]]);
            let oy = u16::from_le_bytes([head[10], head[11]]);
            return Some(images::ImageMeta {
                kind: images::ImageKind::RawBgi,
                width: w as u32,
                height: h as u32,
                bpp,
                origin: (ox != 0 || oy != 0).then_some((ox, oy)),
            });
        }
    }
    None
}

// ============================================================================
// 紧凑二进制缓存编解码（`cache/engine/bgi/gallery`）
// ============================================================================

fn put_str(buf: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    buf.extend_from_slice(&(b.len() as u32).to_le_bytes());
    buf.extend_from_slice(b);
}

fn get_str(data: &[u8], pos: &mut usize) -> Option<String> {
    let len = get_u32(data, pos)? as usize;
    let slice = data.get(*pos..*pos + len)?;
    *pos += len;
    String::from_utf8(slice.to_vec()).ok()
}

fn get_u32(data: &[u8], pos: &mut usize) -> Option<u32> {
    let b = data.get(*pos..*pos + 4)?;
    *pos += 4;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn get_i32(data: &[u8], pos: &mut usize) -> Option<i32> {
    Some(get_u32(data, pos)? as i32)
}

fn get_u16(data: &[u8], pos: &mut usize) -> Option<u16> {
    let b = data.get(*pos..*pos + 2)?;
    *pos += 2;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn get_u8(data: &[u8], pos: &mut usize) -> Option<u8> {
    let &b = data.get(*pos)?;
    *pos += 1;
    Some(b)
}

fn encode_scan(scan: &SpriteScan) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&(scan.composed.len() as u32).to_le_bytes());
    for sp in &scan.composed {
        put_str(&mut buf, &sp.family);
        put_str(&mut buf, &sp.outfit);
        put_str(&mut buf, &sp.size);
        put_str(&mut buf, &sp.label);
        buf.extend_from_slice(&(sp.layers.len() as u32).to_le_bytes());
        for l in &sp.layers {
            put_str(&mut buf, &l.member_low);
            put_str(&mut buf, &l.display_name);
            buf.extend_from_slice(&l.offset_x.to_le_bytes());
            buf.extend_from_slice(&l.offset_y.to_le_bytes());
            buf.push(l.opacity);
            buf.push(l.direction);
            buf.extend_from_slice(&l.frame_count.to_le_bytes());
            buf.extend_from_slice(&l.frame_idx.to_le_bytes());
            buf.push(l.slot.unwrap_or(0xFF));
        }
    }
    buf.extend_from_slice(&(scan.single_layer.len() as u32).to_le_bytes());
    for (low, disp) in &scan.single_layer {
        put_str(&mut buf, low);
        put_str(&mut buf, disp);
    }
    buf.extend_from_slice(&(scan.family_names.len() as u32).to_le_bytes());
    for (k, v) in &scan.family_names {
        put_str(&mut buf, k);
        put_str(&mut buf, v);
    }
    let mut ovs: Vec<&str> = scan.overlay_members.iter().map(String::as_str).collect();
    ovs.sort_unstable();
    buf.extend_from_slice(&(ovs.len() as u32).to_le_bytes());
    for s in ovs {
        put_str(&mut buf, s);
    }
    let mut bodies: Vec<&str> = scan.composed_bodies.iter().map(String::as_str).collect();
    bodies.sort_unstable();
    buf.extend_from_slice(&(bodies.len() as u32).to_le_bytes());
    for s in bodies {
        put_str(&mut buf, s);
    }
    buf
}

fn decode_scan(data: &[u8]) -> Option<SpriteScan> {
    let mut pos = 0usize;
    let comp_len = get_u32(data, &mut pos)? as usize;
    let mut composed = Vec::with_capacity(comp_len);
    for _ in 0..comp_len {
        let family = get_str(data, &mut pos)?;
        let outfit = get_str(data, &mut pos)?;
        let size = get_str(data, &mut pos)?;
        let label = get_str(data, &mut pos)?;
        let n_layers = get_u32(data, &mut pos)? as usize;
        let mut layers = Vec::with_capacity(n_layers);
        for _ in 0..n_layers {
            let member_low = get_str(data, &mut pos)?;
            let display_name = get_str(data, &mut pos)?;
            let offset_x = get_i32(data, &mut pos)?;
            let offset_y = get_i32(data, &mut pos)?;
            let opacity = get_u8(data, &mut pos)?;
            let direction = get_u8(data, &mut pos)?;
            let frame_count = get_u16(data, &mut pos)?;
            let frame_idx = get_u16(data, &mut pos)?;
            let slot_raw = get_u8(data, &mut pos)?;
            let slot = (slot_raw != 0xFF).then_some(slot_raw);
            layers.push(LayerSpec { member_low, display_name, offset_x, offset_y, opacity, direction, frame_count, frame_idx, slot });
        }
        composed.push(ScannedSprite { family, outfit, size, label, layers });
    }
    let single_len = get_u32(data, &mut pos)? as usize;
    let mut single_layer = Vec::with_capacity(single_len);
    for _ in 0..single_len {
        single_layer.push((get_str(data, &mut pos)?, get_str(data, &mut pos)?));
    }
    let fn_len = get_u32(data, &mut pos)? as usize;
    let mut family_names = BTreeMap::new();
    for _ in 0..fn_len {
        family_names.insert(get_str(data, &mut pos)?, get_str(data, &mut pos)?);
    }
    let ov_len = get_u32(data, &mut pos)? as usize;
    let mut overlay_members = HashSet::with_capacity(ov_len);
    for _ in 0..ov_len {
        overlay_members.insert(get_str(data, &mut pos)?);
    }
    let body_len = get_u32(data, &mut pos)? as usize;
    let mut composed_bodies = HashSet::with_capacity(body_len);
    for _ in 0..body_len {
        composed_bodies.insert(get_str(data, &mut pos)?);
    }
    (pos == data.len()).then_some(SpriteScan { composed, single_layer, family_names, overlay_members, composed_bodies })
}

fn apply_export_options(frame: Frame, options: &GalleryExport) -> Result<Frame> {
    Ok(match &options.background {
        Some(bg) => over_background(&frame, bg)?,
        None if options.trim => trimmed(&frame)?,
        None => frame,
    })
}

#[cfg(test)]
fn looks_like_picture(raw: &[u8]) -> bool {
    let (head, full_size) = crate::codec::peek_unwrapped_head(raw, 64);
    crate::game::is_unwrapped_image_head(&head, full_size)
}

/// 仅识别事件图的场景号；`ex_` 是同场景的高清图，不把 `mv` 等素材归入 CG。
fn cg_scene_id(low_name: &str) -> Option<String> {
    let name = low_name.strip_prefix("ex_").unwrap_or(low_name);
    if !(name.starts_with("ev") || name.starts_with("hv")) || name.len() < 6 {
        return None;
    }
    let id = name.get(..5)?;
    let digits = id.get(2..)?;
    (digits.bytes().all(|b| b.is_ascii_digit()) && name.as_bytes()[5].is_ascii_alphabetic()).then(|| id.to_owned())
}

fn cg_group_name(page: i32) -> String {
    if page == EXTRA_CG_PAGE { tr!("剧情补充", "Story CG extras").to_owned() } else { trf!("鉴赏第 {} 页", "Gallery page {}", page + 1) }
}

/// 仅用于查看器同页内折叠大量平铺成员（不跨页签分类，不影响移植包）。
fn prefix_group(name: &str) -> String {
    let base = name.rsplit_once('.').map_or(name, |(s, _)| s);
    if let Some((head, _)) = base.split_once('_')
        && head.len() >= 2
    {
        return head.to_owned();
    }
    let prefix: String = base.chars().take(6).collect();
    if prefix.is_empty() { "_".to_owned() } else { prefix }
}

fn safe_name(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() {
            out.push('_');
        } else {
            out.push(c);
        }
    }
    let trimmed = out.trim_end_matches(['.', ' ']);
    if trimmed.is_empty() { "_".to_owned() } else { trimmed.to_owned() }
}

fn build_stamp(data: &BgiData) -> String {
    let mut s = format!("bgi:v2:{}:{}", env!("CARGO_PKG_VERSION"), data.archives.len());
    for (key, arc) in &data.archives {
        let len = std::fs::metadata(&arc.path).map_or(0, |m| m.len());
        s.push('|');
        s.push_str(key);
        s.push(':');
        s.push_str(&len.to_string());
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arc;
    use crate::data::{AnmDefDoc, AnmDefRow, AnmSetRow, DataKind};

    fn solid_rgba(w: u32, h: u32, rgba: [u8; 4]) -> Frame {
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            pixels.extend_from_slice(&rgba);
        }
        Frame { width: w, height: h, channels: 4, pixels, delay_ms: 0 }
    }

    fn build_synthetic_framework_bs() -> Vec<u8> {
        let mut asm =
            String::from("#v1\n#encoding cp932\n#export \"_DrawBS\" L_drawbs\nL_drawbs:\n\tload_base();\n\tpush_dword(588);\n\tadd();\n\tstore_base();\n");
        // 从 base+324 ..= base+584（步长 4）弹出 66 个参数
        for k in 0..66 {
            let off = 324 + k * 4;
            asm.push_str(&format!("\tpush_base_offset({off});\n\tmove_arg(2);\n"));
        }
        // 复制 20 个槽位覆写（base+484 递减至 base+408，即参数 25..45）到 base+320 的 arr[0..20]
        for k in 0..20 {
            let src = 484 - k * 4;
            asm.push_str(&format!(
                "\tpush_base_offset(320);\n\tpush_dword({k});\n\tpush_dword(4);\n\tmul();\n\tadd();\n\tpush_base_offset({src});\n\tload(2);\n\tmove(2);\n"
            ));
        }
        // 复制 20 个槽位透明度（base+404 递减至 base+328，即参数 45..65）到 base+192 的 arr[0..20]
        for k in 0..20 {
            let src = 404 - k * 4;
            asm.push_str(&format!(
                "\tpush_base_offset(192);\n\tpush_dword({k});\n\tpush_dword(4);\n\tmul();\n\tadd();\n\tpush_base_offset({src});\n\tload(2);\n\tmove(2);\n"
            ));
        }
        asm.push_str("\tret();\n");
        v1::assemble(&asm, None).unwrap()
    }

    #[test]
    fn early_bgi_base_and_expression_are_composed_without_background_as_sprite() {
        let mut asm =
            String::from("#v1\n#encoding cp932\n#export \"_DrawBS\" L_drawbs\nL_drawbs:\n\tload_base();\n\tpush_dword(128);\n\tadd();\n\tstore_base();\n");
        for k in 0..20 {
            asm.push_str(&format!("\tpush_base_offset({});\n\tmove_arg(2);\n", 48 + k * 4));
        }
        asm.push_str("\tf_DrawBustshotEx();\n\tret();\n");
        let framework = v1::assemble(&asm, None).unwrap();
        let parsed = v1::parse(&framework, Codepage::Cp932).unwrap();
        let sig = inspect_draw_bs_sig(&parsed).unwrap();
        assert_eq!((sig.arg_count, sig.body_arg, sig.slot_count), (20, 1, 0));

        let tmp = std::env::temp_dir().join(format!("vnab-bgi-early-diff-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        arc::pack_new(&tmp.join("system.arc"), arc::Version::Arc2, &[("framework._bs", framework.as_slice())]).unwrap();
        let base = images::encode_cbg_v1(&solid_rgba(4, 4, [10, 20, 30, 255]), 32, None).unwrap();
        let mut expression = solid_rgba(4, 4, [0, 0, 0, 0]);
        expression.pixels[..4].copy_from_slice(&[200, 100, 50, 255]);
        let diff = images::encode_cbg_v1(&expression, 32, None).unwrap();
        let bg = images::encode_cbg_v1(&solid_rgba(4, 4, [5, 6, 7, 255]), 32, None).unwrap();
        arc::pack_new(
            &tmp.join("data02200.arc"),
            arc::Version::Arc2,
            &[
                ("mik12B_base", base.as_slice()),
                ("mik12B_601a", diff.as_slice()),
                ("ich11C_ base", base.as_slice()),
                ("ich11C_ 101", diff.as_slice()),
                ("bg01DAY_ex2", bg.as_slice()),
            ],
        )
        .unwrap();
        let data = Arc::new(BgiData::open(tmp.clone(), None).unwrap());
        let gallery = BgiGallery::build(data, tmp.join("workplace")).unwrap();
        let index = gallery.index();
        let sprites: Vec<&GalleryGroup> = index.iter().filter(|g| g.shelf == Shelf::Sprite).collect();
        assert_eq!(sprites.len(), 2);
        let item = &sprites.iter().flat_map(|group| &group.items).find(|item| item.label == "mik12b").unwrap().key;
        assert!(sprites.iter().flat_map(|group| &group.items).any(|item| item.label == "ich11c"));
        let variants = gallery.variants(item);
        let variant = &variants[0].0;
        let rendered = gallery.render(item, variant, &Task::silent()).unwrap();
        assert_eq!(&rendered[0].pixels[..4], &[200, 100, 50, 255]);
        assert_eq!(&rendered[0].pixels[4..8], &[10, 20, 30, 255]);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn event_archive_keeps_story_cg_and_hd_variants_out_of_other() {
        let tmp = std::env::temp_dir().join(format!("vnab-bgi-early-cg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let setup = v1::assemble(
            "#v1\n#encoding cp932\n\tpush_base_offset(140);\n\tpush_dword(0);\n\tmove(2);\n\
            \tpush_base_offset(396);\n\tpush_dword(0);\n\tpush_dword(4);\n\tmul();\n\tadd();\n\tpush_string(\"ev301a\");\n\tmove(2);\n\
            \tpush_base_offset(268);\n\tpush_base_offset(396);\n\tpush_dword(1);\n\tpush_string(\"AC2_tmb_ev301\");\n\tpush_dword(0);\n\tpush_base_offset(140);\n\tload(2);\n\tusr_::f_40a();\n\tret();\n",
            None,
        )
        .unwrap();
        arc::pack_new(&tmp.join("data01130.arc"), arc::Version::Arc2, &[("setupforgallery", setup.as_slice())]).unwrap();
        let picture = images::encode_cbg_v1(&solid_rgba(4, 4, [20, 40, 60, 255]), 32, None).unwrap();
        arc::pack_new(
            &tmp.join("data02270.arc"),
            arc::Version::Arc2,
            &[
                ("ev301a", picture.as_slice()),
                ("ex_ev301a", picture.as_slice()),
                ("ev104a", picture.as_slice()),
                ("AC2_tmb_ev301", picture.as_slice()),
                ("mv001", picture.as_slice()),
            ],
        )
        .unwrap();
        let data = Arc::new(BgiData::open(tmp.clone(), None).unwrap());
        let gallery = BgiGallery::build(data, tmp.join("workplace")).unwrap();
        let index = gallery.index();
        let cg_items: Vec<&GalleryItem> = index.iter().filter(|group| group.shelf == Shelf::Cg).flat_map(|group| &group.items).collect();
        assert_eq!(cg_items.len(), 2);
        let official = cg_items.iter().find(|item| item.label == "AC2_tmb_ev301").unwrap();
        let variants = gallery.variants(&official.key);
        assert_eq!(variants.len(), 2);
        assert_eq!(variants[0].1, "ex_ev301a");
        assert!(cg_items.iter().any(|item| item.label == "ev104"));
        let other_items: Vec<&GalleryItem> = index.iter().filter(|group| group.shelf == Shelf::Other).flat_map(|group| &group.items).collect();
        assert_eq!(other_items.len(), 1);
        assert_eq!(other_items[0].label, "mv001");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn push_draw_bs(asm: &mut String, body: &str, anim_set: &str, ov_slot: Option<(usize, &str)>) {
        // 参数 0：slot_id
        asm.push_str("\tpush_dword(4);\n");
        // 参数 1：底图 body
        asm.push_str(&format!("\tpush_string(\"{body}\");\n"));
        // 参数 2..24（22 个整数）
        for _ in 2..24 {
            asm.push_str("\tpush_dword(0);\n");
        }
        // 参数 24：动画集 anim_set
        asm.push_str(&format!("\tpush_string(\"{anim_set}\");\n"));
        // 参数 25..45：20 个槽位覆写
        for k in 0..20 {
            if let Some((sk, sv)) = ov_slot
                && sk == k
            {
                asm.push_str(&format!("\tpush_string(\"{sv}\");\n"));
            } else {
                asm.push_str("\tpush_dword(0);\n");
            }
        }
        // 参数 45..66：20 个槽位透明度 + 1 个尾部标志
        for _ in 45..66 {
            asm.push_str("\tpush_dword(0);\n");
        }
        asm.push_str("\tpush_string(\"_DrawBS\");\n\tf_01c();\n");
    }

    #[test]
    fn looks_like_picture_detects_bse_and_dsc_images_only() {
        let frame = Frame { width: 4, height: 4, channels: 4, pixels: vec![100; 64], delay_ms: 0 };
        let cbg = images::encode_cbg_v1(&frame, 32, None).unwrap();
        let dsc_img = crate::codec::encode_dsc(&cbg, None).unwrap();
        let mut bse_hdr = [0u8; 16];
        bse_hdr[..8].copy_from_slice(b"BSE 1.0\0");
        bse_hdr[8..10].copy_from_slice(&0x100u16.to_le_bytes());
        bse_hdr[12..16].copy_from_slice(&0x1122_3344u32.to_le_bytes());
        let bse_img = crate::codec::wrap_bse(&cbg, &bse_hdr).unwrap();

        assert!(looks_like_picture(&cbg));
        assert!(looks_like_picture(&dsc_img));
        assert!(looks_like_picture(&bse_img));

        let scr = crate::script::v1::assemble("#v1\n#encoding cp932\n\tf_01b();\n", None).unwrap();
        let dsc_scr = crate::codec::encode_dsc(&scr, None).unwrap();
        assert!(!looks_like_picture(&dsc_scr));
    }

    #[test]
    fn composes_drawbs_sprites_slices_vertical_blink_and_groups_by_speaker_and_size() {
        let tmp = std::env::temp_dir().join(format!("vnab-bgi-viewer-comp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Archive")).unwrap();

        // 1. system.arc：合成框架 framework._bs
        let fw = build_synthetic_framework_bs();
        arc::pack_new(&tmp.join("system.arc"), arc::Version::Arc2, &[("framework._bs", fw.as_slice())]).unwrap();

        // 2. data06000.arc：animation010（3 帧竖排眨眼动画）与 animationset010（M + F 尺寸）
        let mut blink_params = vec![0i32; 40];
        blink_params[4] = 1; // 竖排帧条
        blink_params[5] = 3; // 共 3 帧
        blink_params[7] = 3; // 眨眼动画，静止取第 0 帧
        let anm_def_toml = toml::to_string_pretty(&AnmDefDoc {
            format: "BurikoAnimationDefinition".into(),
            encoding: Some("cp932".into()),
            version_major: 1,
            version_minor: 0,
            mode: 0,
            reserved: [0; 5],
            definitions: vec![AnmDefRow { key: "AZ01_M_E_A01".into(), name: "AZ01_M_E_A01".into(), option: String::new(), params: blink_params }],
            sets: Vec::new(),
            trailing_hex: String::new(),
        })
        .unwrap();
        let anm_def_bin = data::import_from_toml(DataKind::AnmDef, &anm_def_toml).unwrap();

        let mut slots_m = vec![String::new(); 20];
        slots_m[1] = "AZ01_M_R_01".into();
        slots_m[3] = "AZ01_M_E_A01".into();
        let mut slots_f = vec![String::new(); 20];
        slots_f[3] = "AZ01_F_E_A01".into();
        let anm_set_toml = toml::to_string_pretty(&AnmDefDoc {
            format: "BurikoAnimationDefinitionSet".into(),
            encoding: Some("cp932".into()),
            version_major: 1,
            version_minor: 0,
            mode: 1,
            reserved: [0; 5],
            definitions: Vec::new(),
            sets: vec![AnmSetRow { key: "AZ01_M001".into(), slots: slots_m }, AnmSetRow { key: "AZ01_F001".into(), slots: slots_f }],
            trailing_hex: String::new(),
        })
        .unwrap();
        let anm_set_bin = data::import_from_toml(DataKind::AnmDef, &anm_set_toml).unwrap();
        arc::pack_new(
            &tmp.join("Archive").join("data06000.arc"),
            arc::Version::Arc2,
            &[("animation010", anm_def_bin.as_slice()), ("animationset010", anm_set_bin.as_slice())],
        )
        .unwrap();

        // 3. data02300.arc：底图（M / F 已引用，S 未引用）
        let body_m = images::encode_cbg_v1(&solid_rgba(4, 4, [10, 20, 30, 255]), 32, None).unwrap();
        let body_f = images::encode_cbg_v1(&solid_rgba(4, 4, [40, 50, 60, 255]), 32, None).unwrap();
        let body_s = images::encode_cbg_v1(&solid_rgba(4, 4, [70, 80, 90, 255]), 32, None).unwrap();
        arc::pack_new(
            &tmp.join("Archive").join("data02300.arc"),
            arc::Version::Arc2,
            &[("az01pa_m", body_m.as_slice()), ("az01pa_f", body_f.as_slice()), ("az01pa_s", body_s.as_slice())],
        )
        .unwrap();

        // 4. data02310.arc：叠加零件（(1,1) 处红晕、4x12 三帧竖排眨眼图：帧 0 在 (2,1) 为红像素、帧 1/2 为绿/蓝像素，另含未引用零件）
        let mut blush = Frame { width: 4, height: 4, channels: 4, pixels: vec![0; 4 * 4 * 4], delay_ms: 0 };
        blush.pixels[(4 + 1) * 4..(4 + 1) * 4 + 4].copy_from_slice(&[200, 100, 100, 255]);
        let blush_cbg = images::encode_cbg_v1(&blush, 32, None).unwrap();

        let mut blink_sheet = Frame { width: 4, height: 12, channels: 4, pixels: vec![0; 4 * 12 * 4], delay_ms: 0 };
        // 帧 0（y = 0..4）：在 (2, 1) 写入红像素
        blink_sheet.pixels[(4 + 2) * 4..(4 + 2) * 4 + 4].copy_from_slice(&[255, 0, 0, 255]);
        // 帧 1（y = 4..8）：在 (0, 0) 写入绿像素，绝不能串色到帧 0
        blink_sheet.pixels[(4 * 4) * 4..(4 * 4) * 4 + 4].copy_from_slice(&[0, 255, 0, 255]);
        let blink_cbg = images::encode_cbg_v1(&blink_sheet, 32, None).unwrap();

        let mut eye_f = Frame { width: 4, height: 4, channels: 4, pixels: vec![0; 4 * 4 * 4], delay_ms: 0 };
        eye_f.pixels[..4].copy_from_slice(&[0, 0, 255, 255]);
        let eye_f_cbg = images::encode_cbg_v1(&eye_f, 32, None).unwrap();

        let unused_part_cbg = images::encode_cbg_v1(&eye_f, 32, None).unwrap();
        arc::pack_new(
            &tmp.join("Archive").join("data02310.arc"),
            arc::Version::Arc2,
            &[
                ("az01_m_r_01", blush_cbg.as_slice()),
                ("az01_m_e_a01", blink_cbg.as_slice()),
                ("az01_f_e_a01", eye_f_cbg.as_slice()),
                ("az01_f_e_unused", unused_part_cbg.as_slice()),
            ],
        )
        .unwrap();

        // 5. data01500.arc：剧本为 M（3 次且说话人 "アズ"）和 F 调用 _DrawBS，并包含一个引用缺失零件的异常变体
        let mut sc_asm = String::from("#v1\n#encoding cp932\n");
        for _ in 0..3 {
            push_draw_bs(&mut sc_asm, "AZ01PA_M", "AZ01_M001", None);
            sc_asm.push_str("\tpush_string(\"アズ\");\n\tpush_string(\"テスト台詞\");\n\tf_PrintMessage();\n");
        }
        push_draw_bs(&mut sc_asm, "AZ01PA_F", "AZ01_F001", None);
        push_draw_bs(&mut sc_asm, "AZ01PA_M", "AZ01_M001", Some((5, "AZ01_M_MISSING")));
        sc_asm.push_str("\tret();\n");
        let sc_bin = v1::assemble(&sc_asm, None).unwrap();
        arc::pack_new(&tmp.join("Archive").join("data01500.arc"), arc::Version::Arc2, &[("sc01", sc_bin.as_slice())]).unwrap();

        let data = Arc::new(BgiData::open(tmp.clone(), None).unwrap());
        let gal = BgiGallery::build(data, tmp.join("workplace")).unwrap();

        // 1. 立绘页仅包含角色组 "アズ" 及服装 "az01pa"，不含孤立眼睛零件或未引用空白底图
        let idx = gal.index();
        let sg: Vec<&GalleryGroup> = idx.iter().filter(|g| g.shelf == Shelf::Sprite).collect();
        assert_eq!(sg.len(), 1);
        assert_eq!(sg[0].name, "アズ");
        assert_eq!(sg[0].items.len(), 1);
        assert_eq!(sg[0].items[0].label, "az01pa");
        let item_key = &sg[0].items[0].key;

        // 2. 纯零件封包（`data02310`）也不得泄漏到“其他”页
        let other_groups: Vec<&GalleryGroup> = idx.iter().filter(|g| g.shelf == Shelf::Other).collect();
        assert!(other_groups.iter().all(|g| !g.name.contains("data02310")));
        // 未引用空白底图 `az01pa_s` 归入“其他”页（"data02300（未引用底图）"）
        assert!(other_groups.iter().any(|g| g.name.contains("data02300")));

        // 3. 尺寸维度中 M 排在 F 之前
        let facets = gal.facets(item_key);
        assert_eq!(facets.len(), 1);
        assert_eq!(facets[0].0, FACET_SIZE);
        let size_keys: Vec<&str> = facets[0].2.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(size_keys, vec!["M", "F"]);

        // 4. 默认变体（尺寸 M）：正常变体 AZ01_M001 与缺失零件变体
        let m_vars = gal.variants(item_key);
        assert_eq!(m_vars.len(), 2);
        let ok_vk = &m_vars.iter().find(|(_, l)| l == "AZ01_M001").unwrap().0;
        let bad_vk = &m_vars.iter().find(|(_, l)| l.contains("MISSING")).unwrap().0;

        // 5. 渲染正确合成底图 + 红晕 + 三帧竖排眨眼图第 0 帧（画布为 4x4 而非 4x12）
        let rendered = gal.render(item_key, ok_vk, &Task::silent()).unwrap();
        assert_eq!(rendered.len(), 1);
        assert_eq!((rendered[0].width, rendered[0].height), (4, 4));
        // (0,0) 为底图 [10,20,30,255]（帧 1 的绿像素未串色）
        assert_eq!(&rendered[0].pixels[0..4], &[10, 20, 30, 255]);
        // (1,1) 为红晕 [200,100,100,255]
        assert_eq!(&rendered[0].pixels[(4 + 1) * 4..(4 + 1) * 4 + 4], &[200, 100, 100, 255]);
        // (2,1) 为第 0 帧眼睛 [255,0,0,255]
        assert_eq!(&rendered[0].pixels[(4 + 2) * 4..(4 + 2) * 4 + 4], &[255, 0, 0, 255]);

        // 6. Gallery::layered 返回 3 个可开关图层且合成结果与 render() 一致
        let layered = gal.layered(item_key, ok_vk).unwrap().unwrap();
        assert_eq!(layered.layers.len(), 3);
        assert_eq!(layered.composite.pixels, rendered[0].pixels);
        let no_eye = layered.source.compose(&[true, true, false]).unwrap();
        assert_eq!(&no_eye.pixels[(4 + 2) * 4..(4 + 2) * 4 + 4], &[10, 20, 30, 255]);

        // 7. GalleryInfo 对正常变体报告 3 个切分后的 4x4 图层，并对缺失图层报告问题
        let ok_info = gal.info(item_key, ok_vk).unwrap();
        assert!(ok_info.problem.is_none());
        assert_eq!(ok_info.canvas, (4, 4));
        assert_eq!(ok_info.layers.len(), 3);
        assert_eq!(ok_info.layers[2].size, (4, 4));

        let bad_info = gal.info(item_key, bad_vk).unwrap();
        assert!(bad_info.problem.is_some());

        // 8. 切换尺寸维度到 F 后返回 F 尺寸合成立绘
        let mut f_facet = BTreeMap::new();
        f_facet.insert(FACET_SIZE.to_owned(), "F".to_owned());
        let f_vars = gal.variants_with(item_key, &f_facet);
        assert_eq!(f_vars.len(), 1);
        assert_eq!(f_vars[0].1, "AZ01_F001");
        let f_frame = gal.render(item_key, &f_vars[0].0, &Task::silent()).unwrap();
        assert_eq!(&f_frame[0].pixels[0..4], &[0, 0, 255, 255]);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
