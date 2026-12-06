//! BGI / Ethornell 引擎原生虚拟路径树构建：
//!
//! 依据 `system.arc/ipl._bp` 与 `sysprg/anmmngrm._bp` 的真实运行时规则（不写死游戏名、不猜中文大类）：
//! 1. `ipl._bp` 注册 6 个原生英文资源命名空间，并通过 `DCArchiveComplex` 将 `Archive\data0????.arc`
//!    按千位序号合并到对应原生复合封包：
//!    - `data01???.arc` → `Script`（`Script\CVTD` / `data01xxx.arc`）
//!    - `data02???.arc` → `Graphic`（`Graphic\CVTD` / `data02xxx.arc`）
//!    - `data03???.arc` → `Sound`（`Sound\CVTD` / `data03xxx.arc`）
//!    - `data04???.arc` → `Voice`（`Voice\CVTD` / `data04xxx.arc`；配对的 `%s+` 口型同步数据归入独立 `lipsync` 子目录）
//!    - `data05???.arc` → `Stream`（`Stream\CVTD` / `data05xxx.arc`）
//!    - `data06???.arc` → `Definition`（`Definition\CVTD` / `data06xxx.arc`）
//! 2. 其余具名封包（如 `system.arc`、`sysprg.arc`、`sysgrp.arc` 或旧作的 `bgm.arc` / `voice.arc`）按原封包名建顶层命名空间。
//! 3. 所有同名覆盖（`update`）均保留生效版本并归回原版所在基准封包的虚拟位置，不产生重复或空补丁目录。
//! 4. 整棵树只读内存封包索引构建，冷启动零磁盘读盘、零全量媒体探测；成员媒体类型在展开叶目录时惰性探测。

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use vnab_kit::groups::{self, Node, Plan};

use crate::game::BgiData;

/// 小命名空间直接平铺阈值（例如 `Definition` 下 5 个小包共 9 个文件，不必多套一层）。
const FLATTEN_PACKS_MAX_FILES: usize = 30;
/// 当同一原生命名空间下序列化子包超过此数时，按百位段（如 `data021xx` / `data023xx` / `data024xx`）聚合。
const BAND_GROUP_PACK_THRESHOLD: usize = 16;

/// `ipl._bp` 定义的 6 个原生 `data0????.arc` 复合封包命名空间（保持 `ipl._bp` 顺序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NativeNamespace {
    Script = 1,
    Graphic = 2,
    Sound = 3,
    Voice = 4,
    Stream = 5,
    Definition = 6,
}

impl NativeNamespace {
    pub const ALL: [Self; 6] = [Self::Script, Self::Graphic, Self::Sound, Self::Voice, Self::Stream, Self::Definition];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Script => "Script",
            Self::Graphic => "Graphic",
            Self::Sound => "Sound",
            Self::Voice => "Voice",
            Self::Stream => "Stream",
            Self::Definition => "Definition",
        }
    }

    #[must_use]
    pub const fn digit(self) -> u8 {
        self as u8
    }
}

/// 封包在虚拟路径顶层的归属槽位。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchiveSlot {
    /// 符合 `ipl._bp` 通配规则 `data0<1..6><000..999>.arc` 的序列化封包。
    Native { ns: NativeNamespace, band: u8, minor: u16, stem: String },
    /// 其他具名封包（`system` / `sysprg` / `sysgrp` / `bgm` / `update` 等）。
    Named(String),
}

/// 缓存好的 BGI 虚拟路径根树。
pub struct VirtualRootTree {
    /// 全局扁平表：`Node::members` 中的下标即索引此处 `(生效封包下标, 生效成员下标)`。
    pub entries: Arc<Vec<(usize, usize)>>,
    /// 顶层虚拟文件夹（按原生命名空间顺序 + 具名封包字母序）。
    pub top_groups: Vec<(String, Arc<Node>, u64, usize)>,
}

/// 按 `ipl._bp` 规则识别封包名对应的原生命名空间或具名槽位。
#[must_use]
pub fn classify_archive_stem(raw_stem: &str) -> ArchiveSlot {
    // 兼容多目录重名封包键（如 `Archive__data01540` 或 `Archive/data01540`）：取最后一段真实文件名干。
    let stem = raw_stem.rsplit(['/', '\\']).next().unwrap_or(raw_stem);
    let stem = stem.rsplit("__").next().unwrap_or(stem);
    let b = stem.as_bytes();
    if b.len() == 9 && b[..5].eq_ignore_ascii_case(b"data0") && b[5..].iter().all(u8::is_ascii_digit) {
        let ns = match b[5] {
            b'1' => Some(NativeNamespace::Script),
            b'2' => Some(NativeNamespace::Graphic),
            b'3' => Some(NativeNamespace::Sound),
            b'4' => Some(NativeNamespace::Voice),
            b'5' => Some(NativeNamespace::Stream),
            b'6' => Some(NativeNamespace::Definition),
            _ => None,
        };
        if let Some(ns) = ns {
            let minor = u16::from(b[6] - b'0') * 100 + u16::from(b[7] - b'0') * 10 + u16::from(b[8] - b'0');
            let band = b[6] - b'0';
            return ArchiveSlot::Native { ns, band, minor, stem: stem.to_owned() };
        }
    }
    ArchiveSlot::Named(stem.to_owned())
}

/// 判断一个成员名是否为 `anmmngrm._bp` 使用的 `%s+` 语音口型伴随文件（对应基名存在于同一游戏的生效成员表）。
#[must_use]
pub fn is_lipsync_member(data: &BgiData, name: &str) -> bool {
    let Some(base) = name.strip_suffix('+') else { return false };
    if base.is_empty() {
        return false;
    }
    let norm = if base.contains('\\') { base.replace('\\', "/").to_ascii_lowercase() } else { base.to_ascii_lowercase() };
    data.by_member.contains_key(&norm)
}

/// 从已打开的 [`BgiData`] 索引构建引擎原生虚拟路径树（纯内存操作，零磁盘读盘）。
#[must_use]
pub fn build_virtual_root(data: &BgiData, cg_plan: &Plan) -> VirtualRootTree {
    // 1. 按基准封包归拢所有生效成员：update 覆盖项留在最早原版封包的槽位里并保留生效 `(active_ai, active_mi)`。
    let mut by_base_arc: Vec<Vec<(usize, usize)>> = vec![Vec::new(); data.archives.len()];
    for (norm, &(active_ai, active_mi)) in &data.by_member {
        let base_ai = data.occurrences.get(norm).and_then(|occ| occ.first().map(|&(oa, _)| oa)).unwrap_or(active_ai);
        if let Some(bucket) = by_base_arc.get_mut(base_ai) {
            bucket.push((active_ai, active_mi));
        }
    }

    struct PackBucket {
        band: u8,
        minor: u16,
        stem: String,
        members: Vec<(usize, usize)>,
    }

    let mut native_buckets: BTreeMap<NativeNamespace, Vec<PackBucket>> = BTreeMap::new();
    let mut named_buckets: BTreeMap<String, (String, Vec<(usize, usize)>)> = BTreeMap::new();

    for (ai, members) in by_base_arc.into_iter().enumerate() {
        if members.is_empty() {
            continue;
        }
        let raw_stem = data.archives[ai].1.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| data.archives[ai].0.clone());
        match classify_archive_stem(&raw_stem) {
            ArchiveSlot::Native { ns, band, minor, stem } => {
                native_buckets.entry(ns).or_default().push(PackBucket { band, minor, stem, members });
            }
            ArchiveSlot::Named(stem) => {
                let low = stem.to_ascii_lowercase();
                let entry = named_buckets.entry(low).or_insert_with(|| (stem, Vec::new()));
                entry.1.extend(members);
            }
        }
    }

    let mut entries: Vec<(usize, usize)> = Vec::with_capacity(data.by_member.len());
    let mut top_groups: Vec<(String, Arc<Node>, u64, usize)> = Vec::new();
    let cg_plan_opt = (!cg_plan.skel.children.is_empty()).then_some(cg_plan);

    let size_of = |idx: usize, entries: &[(usize, usize)]| -> u64 {
        entries.get(idx).and_then(|&(ai, mi)| data.archives.get(ai).and_then(|(_, a)| a.entries.get(mi))).map_or(0, |e| u64::from(e.size))
    };

    // 2. 构建 6 个原生 `data0????` 命名空间。
    for ns in NativeNamespace::ALL {
        let Some(mut packs) = native_buckets.remove(&ns) else { continue };
        packs.sort_by(|a, b| a.minor.cmp(&b.minor).then_with(|| a.stem.to_ascii_lowercase().cmp(&b.stem.to_ascii_lowercase())));
        let total: usize = packs.iter().map(|p| p.members.len()).sum();
        if total == 0 {
            continue;
        }
        let use_cg = if ns == NativeNamespace::Graphic { cg_plan_opt } else { None };
        let split_lipsync = ns == NativeNamespace::Voice;
        let title = ns.name().to_owned();

        let node = if packs.len() == 1 || total <= FLATTEN_PACKS_MAX_FILES {
            let mut merged: Vec<(usize, usize)> = Vec::with_capacity(total);
            for p in packs {
                merged.extend(p.members);
            }
            build_leaf_node(title.clone(), merged, &mut entries, data, use_cg, split_lipsync)
        } else if packs.len() > BAND_GROUP_PACK_THRESHOLD {
            let mut by_band: BTreeMap<u8, Vec<PackBucket>> = BTreeMap::new();
            for p in packs {
                by_band.entry(p.band).or_default().push(p);
            }
            let mut folders: Vec<Arc<Node>> = Vec::with_capacity(by_band.len());
            for (band, band_packs) in by_band {
                if band_packs.len() == 1 {
                    let Some(p) = band_packs.into_iter().next() else { continue };
                    let label = pack_label(data, &p.stem, &p.members);
                    folders.push(Arc::new(build_leaf_node(label, p.members, &mut entries, data, use_cg, split_lipsync)));
                } else {
                    let band_title = format!("data0{}{}xx", ns.digit(), band);
                    let mut sub_folders: Vec<Arc<Node>> = Vec::with_capacity(band_packs.len());
                    for p in band_packs {
                        let label = pack_label(data, &p.stem, &p.members);
                        sub_folders.push(Arc::new(build_leaf_node(label, p.members, &mut entries, data, use_cg, split_lipsync)));
                    }
                    folders.push(Arc::new(Node { title: band_title, page: None, folders: sub_folders, members: Vec::new() }));
                }
            }
            Node { title: title.clone(), page: None, folders, members: Vec::new() }
        } else {
            let mut folders: Vec<Arc<Node>> = Vec::with_capacity(packs.len());
            for p in packs {
                let label = pack_label(data, &p.stem, &p.members);
                folders.push(Arc::new(build_leaf_node(label, p.members, &mut entries, data, use_cg, split_lipsync)));
            }
            Node { title: title.clone(), page: None, folders, members: Vec::new() }
        };

        let (count, size) = node.sum_by(&|idx| size_of(idx, &entries));
        top_groups.push((title, Arc::new(node), size, count));
    }

    // 3. 构建具名封包命名空间（`sysgrp` / `sysprg` / `system` 及非序列化作品的具名 `.arc`）。
    for (_, (stem, members)) in named_buckets {
        if members.is_empty() {
            continue;
        }
        let node = build_leaf_node(stem.clone(), members, &mut entries, data, cg_plan_opt, true);
        let (count, size) = node.sum_by(&|idx| size_of(idx, &entries));
        top_groups.push((stem, Arc::new(node), size, count));
    }

    VirtualRootTree { entries: Arc::new(entries), top_groups }
}

/// 将一批成员构造成一个虚拟节点：保留成员自带的 `/` 子目录、自动分离 `%s+` 口型伴随文件，超 200 项走 `vnab_kit::groups`。
fn build_leaf_node(
    title: String, mut members: Vec<(usize, usize)>, entries: &mut Vec<(usize, usize)>, data: &BgiData, cg_plan: Option<&Plan>, split_lipsync: bool,
) -> Node {
    members.sort_by_cached_key(|&(ai, mi)| entry_name(data, ai, mi).to_lowercase());

    // 若成员名本身自带路径分隔符，先按原路径建真实目录层。
    if members.iter().any(|&(ai, mi)| entry_name(data, ai, mi).contains(['/', '\\'])) {
        return build_path_tree(title, members, entries, data, cg_plan);
    }

    let mut lipsync: Vec<(usize, usize)> = Vec::new();
    let mut main_list: Vec<(usize, usize)> = Vec::with_capacity(members.len());
    if split_lipsync {
        for (ai, mi) in members {
            let name = entry_name(data, ai, mi);
            if is_lipsync_member(data, name) {
                lipsync.push((ai, mi));
            } else {
                main_list.push((ai, mi));
            }
        }
    } else {
        main_list = members;
    }

    let mut node = build_flat_node(title, main_list, entries, data, cg_plan);
    if !lipsync.is_empty() {
        let lip_node = build_flat_node("lipsync".to_owned(), lipsync, entries, data, None);
        node.folders.insert(0, Arc::new(lip_node));
    }
    node
}

fn build_flat_node(title: String, members: Vec<(usize, usize)>, entries: &mut Vec<(usize, usize)>, data: &BgiData, cg_plan: Option<&Plan>) -> Node {
    if members.is_empty() {
        return Node { title, page: None, folders: Vec::new(), members: Vec::new() };
    }
    let base_idx = entries.len();
    let mut names: Vec<String> = Vec::with_capacity(members.len());
    for (ai, mi) in members {
        names.push(entry_name(data, ai, mi).to_owned());
        entries.push((ai, mi));
    }
    if let Some(tree) = groups::tree(&names, cg_plan, groups::LEVEL_MAX, groups::stem) {
        let shifted = shift_node(&tree, base_idx);
        Node { title, ..shifted }
    } else {
        Node { title, page: None, folders: Vec::new(), members: (base_idx..base_idx + names.len()).collect() }
    }
}

fn shift_node(node: &Node, offset: usize) -> Node {
    Node {
        title: node.title.clone(),
        page: node.page,
        folders: node.folders.iter().map(|f| Arc::new(shift_node(f, offset))).collect(),
        members: node.members.iter().map(|&i| i + offset).collect(),
    }
}

/// 成员名内含 `/` 或 `\` 时按真实路径段分层。
fn build_path_tree(title: String, members: Vec<(usize, usize)>, entries: &mut Vec<(usize, usize)>, data: &BgiData, cg_plan: Option<&Plan>) -> Node {
    #[derive(Default)]
    struct DirTmp {
        name: String,
        subs: BTreeMap<String, DirTmp>,
        files: Vec<(usize, usize)>,
    }

    fn finish(tmp: DirTmp, title: String, entries: &mut Vec<(usize, usize)>, data: &BgiData, cg_plan: Option<&Plan>) -> Node {
        let mut folders: Vec<Arc<Node>> = Vec::with_capacity(tmp.subs.len());
        for (_, sub) in tmp.subs {
            let sub_name = sub.name.clone();
            folders.push(Arc::new(finish(sub, sub_name, entries, data, cg_plan)));
        }
        let mut node = build_flat_node(title, tmp.files, entries, data, cg_plan);
        folders.extend(node.folders);
        node.folders = folders;
        node
    }

    let mut root = DirTmp::default();
    for (ai, mi) in members {
        let raw = entry_name(data, ai, mi);
        let norm = raw.replace('\\', "/");
        let segs: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
        if segs.len() <= 1 {
            root.files.push((ai, mi));
            continue;
        }
        let mut cur = &mut root;
        for &seg in &segs[..segs.len() - 1] {
            let key = seg.to_lowercase();
            cur = cur.subs.entry(key).or_insert_with(|| DirTmp { name: seg.to_owned(), ..DirTmp::default() });
        }
        cur.files.push((ai, mi));
    }
    finish(root, title, entries, data, cg_plan)
}

fn entry_name(data: &BgiData, ai: usize, mi: usize) -> &str {
    data.archives.get(ai).and_then(|(_, a)| a.entries.get(mi)).map_or("", |e| e.name.as_str())
}

/// 从序列化子包成员名里自动提取高频公共前缀作为显示提示（如 `data01540 (nana_b)`、`data04100 (tu)`）。
#[must_use]
pub fn pack_label(data: &BgiData, stem: &str, members: &[(usize, usize)]) -> String {
    let names: Vec<&str> = members.iter().map(|&(ai, mi)| entry_name(data, ai, mi)).filter(|n| !n.is_empty()).collect();
    match pack_hint(stem, &names) {
        Some(hint) => format!("{stem} ({hint})"),
        None => stem.to_owned(),
    }
}

/// 纯函数：从一组文件名提取占 ≥70% 的简短有意义前缀（跳过纯数字序段与 `+` 口型伴随项）。
#[must_use]
pub fn pack_hint(stem: &str, raw_names: &[&str]) -> Option<String> {
    let non_plus: Vec<&str> = raw_names.iter().copied().filter(|n| !n.ends_with('+')).collect();
    let names = if non_plus.is_empty() { raw_names } else { non_plus.as_slice() };
    if names.is_empty() {
        return None;
    }
    if names.len() == 1 {
        let one = names[0].rsplit(['/', '\\']).next().unwrap_or(names[0]);
        let clean = one.trim();
        if !clean.is_empty() && clean.chars().count() <= 24 && !clean.eq_ignore_ascii_case(stem) && !clean.bytes().all(|b| b.is_ascii_digit()) {
            return Some(clean.to_owned());
        }
        return None;
    }

    let tokenized: Vec<Vec<String>> = names
        .iter()
        .map(|&n| {
            let leaf = n.rsplit(['/', '\\']).next().unwrap_or(n);
            let base = leaf.split('.').next().unwrap_or(leaf);
            base.split('_').filter(|s| !s.is_empty()).map(str::to_lowercase).collect()
        })
        .collect();

    let total = tokenized.len();
    let min_hits = (total * 7).div_ceil(10).max(2);

    // 若 ≥70% 文件名以纯数字序段开头（如 `101_yuki_com_01`），从第 1 段起提取主题词。
    let leading_digits = tokenized.iter().filter(|ts| ts.first().is_some_and(|t| t.bytes().all(|b| b.is_ascii_digit()))).count();
    let start_idx = usize::from(leading_digits >= min_hits);

    let mut chosen: Vec<String> = Vec::new();
    for depth in 0..2 {
        let idx = start_idx + depth;
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for ts in &tokenized {
            let matches_prev = chosen.iter().enumerate().all(|(k, prev)| ts.get(start_idx + k).is_some_and(|t| t == prev));
            if !matches_prev {
                continue;
            }
            if let Some(tok) = ts.get(idx) {
                *counts.entry(tok.as_str()).or_default() += 1;
            }
        }
        let best = counts.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)));
        let Some((tok, cnt)) = best else { break };
        if cnt < min_hits {
            break;
        }
        // 首段不接受纯数字，二段也不接受纯数字（避免 `nana_01` 误取数字）。
        if tok.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        chosen.push(tok.to_owned());
    }

    if chosen.is_empty() {
        return None;
    }
    let hint = chosen.join("_");
    let chars = hint.chars().count();
    if !(2..=20).contains(&chars) || hint.eq_ignore_ascii_case(stem) {
        return None;
    }
    Some(hint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_bgi_native_data_series_and_named_archives() {
        assert_eq!(classify_archive_stem("data01540"), ArchiveSlot::Native { ns: NativeNamespace::Script, band: 5, minor: 540, stem: "data01540".into() });
        assert_eq!(
            classify_archive_stem("Archive/data02400"),
            ArchiveSlot::Native { ns: NativeNamespace::Graphic, band: 4, minor: 400, stem: "data02400".into() }
        );
        assert_eq!(classify_archive_stem("data03400"), ArchiveSlot::Native { ns: NativeNamespace::Sound, band: 4, minor: 400, stem: "data03400".into() });
        assert_eq!(classify_archive_stem("data04100"), ArchiveSlot::Native { ns: NativeNamespace::Voice, band: 1, minor: 100, stem: "data04100".into() });
        assert_eq!(classify_archive_stem("data05000"), ArchiveSlot::Native { ns: NativeNamespace::Stream, band: 0, minor: 0, stem: "data05000".into() });
        assert_eq!(classify_archive_stem("data06040"), ArchiveSlot::Native { ns: NativeNamespace::Definition, band: 0, minor: 40, stem: "data06040".into() });
        assert_eq!(classify_archive_stem("sysgrp"), ArchiveSlot::Named("sysgrp".into()));
        assert_eq!(classify_archive_stem("system"), ArchiveSlot::Named("system".into()));
        assert_eq!(classify_archive_stem("update01"), ArchiveSlot::Named("update01".into()));
    }

    #[test]
    fn extracts_meaningful_pack_hints() {
        // 16 个 nana_b_* 与 2 个 nana_ore_* → 提炼前缀 nana_b
        let mut nana = vec!["nana_b_01", "nana_b_02", "nana_b_03", "nana_b_04", "nana_b_05", "nana_b_06", "nana_b_07", "nana_b_cp"];
        nana.extend(["nana_ore_h01", "nana_ore_h02"]);
        assert_eq!(pack_hint("data01540", &nana).as_deref(), Some("nana_b"));

        // HOOKSOFT 编号前缀脚本名 → 跳过前导数字
        let yuki = ["101_yuki_com_01", "102_yuki_com_02", "103_yuki_com_03", "104_yuki_end_01"];
        assert_eq!(pack_hint("data01610", &yuki).as_deref(), Some("yuki_com"));
        let yuki_mix = ["101_yuki_com_01", "102_yuki_com_02", "103_yuki_h_01", "104_yuki_end_01"];
        assert_eq!(pack_hint("data01610", &yuki_mix).as_deref(), Some("yuki"));

        // 含 + 口型同步配对文件的语音封包
        let tu = ["tu_0001", "tu_0001+", "tu_0002", "tu_0002+", "tu_0003", "tu_0003+"];
        assert_eq!(pack_hint("data04100", &tu).as_deref(), Some("tu"));

        // 混杂无关名称时不强行生成提示
        let mixed = ["flow", "function", "function2", "main", "setupforgallery"];
        assert_eq!(pack_hint("data01000", &mixed), None);

        // 单文件封包
        assert_eq!(pack_hint("data01420", &["myroom"]).as_deref(), Some("myroom"));
    }
}
