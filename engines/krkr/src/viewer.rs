//! 立绘 / CG 查看器的数据部分（界面由 vnab 的 GUI 画）。分类只用引擎框架和游戏自身的数据：
//!
//! * KAG 框架资源目录（`fgimage` / `stimage`、`evimage`、`bgimage`、`face`）与自动搜索路径挂载的同名封包；
//! * 游戏配置表与立绘定义：`cglist*`、`movielist*`、`charlist`、`imagemulti`、`.stand`、`.sinfo`、`envinit.tjs`；
//! * 其余未登记的图按所在目录/封包原样归入“其他”，不按文件名前缀/后缀猜测分类或拆组。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};
use vnab_core::Task;
use vnab_core::browse::{AnimStep, Animation, Frame, Live2d, MovieSource};
use vnab_core::engine::{Gallery, GalleryExport, GalleryGroup, GalleryInfo, GalleryItem, GalleryLayer, GalleryMedia, Shelf};

use vnab_kit::frame::{over_background, trimmed};

use crate::compose::{self, Cache, Plan};
use crate::game::{Game, ext_of, stem};
use crate::images::{self, Image};
use crate::sinfo::{Sinfo, stand_entries};
use crate::{emote, fsx, live2d, sheet, text};

mod face_controls;
mod ousama;

/// 动作的画面一边最大多少像素。
const MOTION_SIDE: u32 = 1280;
/// 动作文件至少多大。
const MOTION_BYTES: u64 = 64 << 10;

/// 一张图。
#[derive(Debug, Clone)]
enum Shape {
    CharacterComposite(ousama::State),
    /// 一个成员。
    Member(usize, usize),
    /// KAG 身体图和同目录的脸部差分 PNG。
    FaceComposite {
        body: (usize, usize),
        face: (usize, usize),
    },
    /// 立绘：PIMG 成员、服装、差分、表情。
    Stand {
        at: (usize, usize),
        sinfo: Arc<Sinfo>,
        dress: String,
        diff: String,
        face: String,
    },
    /// 动态模型：成员、动作（没有的是默认姿势）。
    Model {
        at: (usize, usize),
        motion: Option<String>,
    },
    /// E-mote、动作：成员、放什么（没有的是第一项）。
    Emote {
        at: (usize, usize),
        play: Option<emote::Play>,
    },
    /// 按单套服装声明的多个 PSB 与一个表情/姿势状态。
    MotionSet(crate::motion_preview::State),
    Scene(Box<crate::motion_scene::Scene>),
    /// AlphaMovie 透明通道序列帧影片（`.amv`）。
    Amv(usize, usize),
    /// 流式视频 CG / 影片（`.mpg`/`.mp4`/`.webm`/`.wmv`/`.avi`/`.mkv`/`.mov`/`.ogv` 等）。
    Video(usize, usize),
    /// KAG `.asd` 序列帧动画（附带 `.asd` 成员索引与伴生精灵图索引）。
    Asd {
        asd: (usize, usize),
        image: (usize, usize),
    },
    /// 分层 CG 变体（如 `k01.pimg` 的多张全画幅互斥差分或 `cglist.csv` 组合）：启用 `visible` 并隐藏 `exclusive` 中的其余互斥层。
    PimgVariant {
        at: (usize, usize),
        visible: Vec<String>,
        exclusive: Vec<String>,
        overlays: Vec<PimgOverlay>,
    },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PimgOverlay {
    at: (usize, usize),
    visible: Vec<String>,
    exclusive: Vec<String>,
}

#[derive(Debug, Clone)]
struct Picture {
    name: String,
    shape: Shape,
}

/// 各动态模型（成员）的动作。
type Motions = HashMap<(usize, usize), Arc<Vec<Picture>>>;

/// 二级分组。
#[derive(Debug, Clone)]
struct Item {
    title: String,
    pictures: Vec<Picture>,
}

/// 一级分组。
#[derive(Debug, Clone)]
struct Group {
    /// 页名（立绘、CG……）。
    kind: String,
    title: String,
    items: Vec<Item>,
    /// 查看器的哪一页（[`Kind::shelf`]）。
    shelf: Shelf,
}

pub struct Viewer {
    game: Arc<Game>,
    cache: Cache,
    groups: Vec<Group>,
    motions: Mutex<Motions>,
}

/// E-mote、Live2D 的人物模型自成的类名。
const EMOTE: &str = "E-mote";
const LIVE2D: &str = "Live2D";

/// 图片所在的类别。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Kind {
    Stand,
    Event,
    Face,
    Back,
    /// E-mote、Live2D 的模型（类名）；true 是事件 CG 的动画（见 [`motion_alts`]）。
    Model(String, bool),
    /// 有人物定义的存储中，未被任何服装/事件引用的原始模型部件。
    ModelOther(String),
    /// 事件动画 / 视频 CG（`.amv`、CG 影片、事件 `.asd`）。
    MovieCg,
    /// 其他影片 / 过场动画。
    MovieOther,
    Other,
}

impl Kind {
    fn of(top: &str) -> Self {
        let t = top.to_lowercase();
        let is = |n: &str| t == n || t.strip_prefix(n).is_some_and(|r| r.starts_with('_'));
        if is("fgimage") || is("stimage") {
            Kind::Stand
        } else if is("evimage") {
            Kind::Event
        } else if is("bgimage") {
            Kind::Back
        } else if is("face") {
            Kind::Face
        } else {
            Kind::Other
        }
    }

    /// 查看器的页：`fgimage`（KAG 的立绘目录）→ 立绘，`evimage`（事件 CG）→ CG；E-mote、Live2D 的模型按游戏的数据分：
    /// `envinit.tjs` 的 `motions`（KAGEX 事件层的动画图，`altStorage` 是替代的事件 CG）里有它的 → CG（事件 CG 的动画），
    /// 别的 → 立绘（人物模型）；背景、头像、界面零件和别的目录 → 其他。
    fn shelf(&self) -> Shelf {
        match self {
            Kind::Stand | Kind::Model(_, false) => Shelf::Sprite,
            Kind::Event | Kind::Model(_, true) | Kind::MovieCg => Shelf::Cg,
            _ => Shelf::Other,
        }
    }

    fn title(&self) -> String {
        match self {
            Kind::Stand => tr!("立绘", "Sprites").to_owned(),
            Kind::Event => "CG".to_owned(),
            Kind::Face => tr!("头像", "Faces").to_owned(),
            Kind::Back => tr!("背景", "Backgrounds").to_owned(),
            Kind::Model(n, _) | Kind::ModelOther(n) => n.clone(),
            Kind::MovieCg => tr!("动画 CG", "Animated CG").to_owned(),
            Kind::MovieOther => tr!("影片", "Videos").to_owned(),
            Kind::Other => tr!("其他", "Other").to_owned(),
        }
    }
}

/// A declared framework directory wins; otherwise use the source archive role.
/// Numbered character subdirectories (for example stimage.xp3>0/) keep their scope.
fn storage_place(archive: &str, name: &str) -> (Kind, String) {
    let dir = name.rsplit_once('/').map_or("", |x| x.0);
    match name.split_once('/').map(|(first, _)| (first, Kind::of(first))) {
        Some((first, kind)) if kind != Kind::Other => (kind, dir.get(first.len() + 1..).unwrap_or_default().to_owned()),
        _ => (Kind::of(archive), dir.to_owned()),
    }
}

pub(crate) fn is_image(name: &str) -> bool {
    matches!(
        ext_of(name).as_str(),
        "tlg" | "png" | "apng" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" | "tif" | "tiff" | "tga" | "dds" | "qoi" | "psd" | "pimg" | "dref" | "l2d"
    )
}

fn is_video(name: &str) -> bool {
    matches!(ext_of(name).as_str(), "mpg" | "mpeg" | "m1v" | "m2v" | "mp4" | "m4v" | "webm" | "wmv" | "asf" | "avi" | "mkv" | "mov" | "ogv" | "flv" | "vob")
}

/// 从 `cglist*` / `movielist*` 汇总的事件 CG 索引：差分组合、登记的 CG 图像基名/家族、行级场景归属，以及登记的缩略图基名。
#[derive(Debug, Default)]
struct CgIndex {
    /// 多差分行（供 [`expand_cg_pimg_variants`] 展开分层 CG 差分）。
    variants: Vec<Vec<String>>,
    /// `cglist*` 登记的所有 CG 基名（含原始名与去掉 `ev` 前缀的基名，小写）。
    stems: HashSet<String>,
    /// `cglist*` 登记的带数字家族前缀（长度 >= 2 且含数字，小写），用于识别同组扩展差分。
    families: HashSet<String>,
    /// `cglist*` 同一行内的各差分基名 → 该场景的代表组名。
    stem_to_group: HashMap<String, String>,
    /// `cglist*` / `movielist*` 第 0 列登记的缩略图基名（小写）。
    thumbs: HashSet<String>,
}

impl CgIndex {
    fn is_thumb(&self, name: &str) -> bool {
        self.thumbs.contains(name)
    }

    /// 查找 `cglist*` 中与该 CG 基名对应的场景组名（把同一 CG 行的 `r*`/`u*`/`w*` 差分归到同一组）。
    fn group_of(&self, name: &str) -> Option<&str> {
        let low = name.to_ascii_lowercase();
        if let Some(g) = self.stem_to_group.get(&low) {
            return Some(g.as_str());
        }
        if let Some(root) = strip_cg_diff_suffix(&low)
            && let Some(g) = self.stem_to_group.get(root)
        {
            return Some(g.as_str());
        }
        None
    }

    fn is_cg_stem(&self, name: &str) -> bool {
        if self.stems.contains(name) {
            return true;
        }
        let fam = family(name);
        if fam.len() >= 2 && fam.bytes().any(|b| b.is_ascii_digit()) && self.families.contains(&fam) {
            return true;
        }
        if let Some(base) = strip_cg_diff_suffix(name)
            && self.stems.contains(base)
        {
            return true;
        }
        false
    }
}

/// 从带尾缀差分的 CG 基名（如 `b01w1` / `a30w2` / `cg021_40h` / `ev01a`）提取主基名（`b01` / `a30` / `cg021_40` / `ev01`）。
/// 仅在剥离后仍以数字结尾时返回，避免误匹配无关的纯字母前缀。
fn strip_cg_diff_suffix(name: &str) -> Option<&str> {
    let trimmed_digits = name.trim_end_matches(|c: char| c.is_ascii_digit());
    let trimmed_alpha = trimmed_digits.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    if trimmed_alpha.len() < name.len() && trimmed_alpha.len() >= 2 && trimmed_alpha.as_bytes().last().is_some_and(u8::is_ascii_digit) {
        return Some(trimmed_alpha);
    }
    None
}

/// 从 `movielist.{csv,txt}` 及其追加表（`movielist_<n>.{csv,txt}`）提取动画 CG 关联键。
fn load_movie_cg_names(game: &Game) -> HashSet<String> {
    let mut out = HashSet::new();
    let Ok(rows) = config_rows(game, "movielist") else { return out };
    for row in rows {
        let first = row.first().map(|s| s.trim()).unwrap_or_default();
        if first.is_empty() || first.starts_with(':') {
            continue;
        }
        for cell in row.iter().skip(1) {
            let s = cell.trim();
            if s.is_empty() || s.starts_with(':') || s.starts_with('@') {
                continue;
            }
            for part in s.split(['*', '|', ' ', '\t']) {
                let raw = leaf(part.trim()).to_ascii_lowercase();
                if raw.is_empty() || raw == "animation" || raw.starts_with("animation_") {
                    continue;
                }
                if raw.len() >= 3 {
                    out.insert(raw.clone());
                }
                for stripped in [raw.strip_prefix("ev"), raw.strip_prefix("mv_")].into_iter().flatten() {
                    if stripped.len() >= 3 {
                        out.insert(stripped.to_owned());
                    }
                }
            }
        }
    }
    out
}

/// 从 `cglist*` 与 `movielist*` 提取 CG 差分组合、CG 图像名集合及缩略图名集合。
fn load_cg_index(game: &Game) -> CgIndex {
    let mut idx = CgIndex::default();
    let push_cg = |idx: &mut CgIndex, s: &str| {
        if s.len() < 2 {
            return;
        }
        idx.stems.insert(s.to_owned());
        let fam = family(s);
        if fam.len() >= 2 && fam.bytes().any(|b| b.is_ascii_digit()) {
            idx.families.insert(fam);
        }
    };
    if let Ok(rows) = config_rows(game, "cglist") {
        for row in rows {
            let first = row.first().map(|s| s.trim()).unwrap_or_default();
            if first.is_empty() || first.starts_with(':') {
                continue;
            }
            let thumb = leaf(first).to_ascii_lowercase();
            if !thumb.is_empty() {
                idx.thumbs.insert(thumb);
            }
            let mut variants = Vec::new();
            let mut row_stems: Vec<String> = Vec::new();
            for cell in row.iter().skip(1) {
                let s = cell.trim();
                if s.is_empty() {
                    continue;
                }
                variants.push(s.to_owned());
                for part in s.split('|') {
                    let clean = leaf(part.trim().trim_start_matches('*')).to_ascii_lowercase();
                    if clean.is_empty() || clean.starts_with(':') || clean.starts_with('@') {
                        continue;
                    }
                    push_cg(&mut idx, &clean);
                    row_stems.push(clean.clone());
                    if let Some(no_ev) = clean.strip_prefix("ev") {
                        push_cg(&mut idx, no_ev);
                        row_stems.push(no_ev.to_owned());
                    }
                }
            }
            if !row_stems.is_empty() {
                let group = row_stems.iter().min_by_key(|s| (s.starts_with("ev"), s.len())).cloned().unwrap_or_else(|| row_stems[0].clone());
                for st in row_stems {
                    idx.stem_to_group.entry(st).or_insert_with(|| group.clone());
                }
            }
            if variants.len() > 1 {
                idx.variants.push(variants);
            }
        }
    }
    if let Ok(rows) = config_rows(game, "movielist") {
        for row in rows {
            let first = row.first().map(|s| s.trim()).unwrap_or_default();
            if first.is_empty() || first.starts_with(':') {
                continue;
            }
            let thumb = leaf(first).to_ascii_lowercase();
            if !thumb.is_empty() {
                idx.thumbs.insert(thumb);
            }
        }
    }
    idx
}

fn movie_key_matches(stem: &str, key: &str) -> bool {
    stem == key || stem.strip_prefix(key).is_some_and(|rest| !rest.as_bytes().first().is_some_and(u8::is_ascii_digit))
}

/// 判断影片 / `.amv` 是否属于事件动画 CG（严格按 `movielist*` / `cglist*` 登记或位于 `evimage` 框架目录，不按封包名或 `mv_` 盲猜）。
fn is_cg_movie(game: &Game, a: usize, path: &str, cg_movies: &HashSet<String>, cg_index: &CgIndex) -> bool {
    let arc_stem = game.archives.get(a).map(|x| stem(&x.path)).unwrap_or_default();
    let top = path.split('/').next().unwrap_or_default();
    let name = leaf(path).to_ascii_lowercase();
    let base = strip_movie_dash(&name);
    let no_mv = base.strip_prefix("mv_").or_else(|| base.strip_prefix("mv").filter(|r| r.as_bytes().first().is_some_and(u8::is_ascii_digit))).unwrap_or(base);
    cg_movies.iter().any(|k| movie_key_matches(base, k) || movie_key_matches(no_mv, k))
        || cg_index.is_cg_stem(base)
        || cg_index.is_cg_stem(no_mv)
        || Kind::of(top) == Kind::Event
        || Kind::of(&arc_stem) == Kind::Event
}

/// 去掉影片常见帧率/画质连字符后缀（如 `mv_x02r1-30` → `mv_x02r1`）。
fn strip_movie_dash(name: &str) -> &str {
    if let Some((head, _)) = name.rsplit_once('-')
        && head.len() >= 3
        && head.bytes().any(|b| b.is_ascii_digit())
    {
        return head;
    }
    name
}

/// 为事件动画 CG 按 `movielist*` 配置表归并场景组名（仅用于查看器同页归组）。
fn movie_scene_key(name: &str, cg_movies: &HashSet<String>) -> String {
    let base = strip_movie_dash(name);
    let low = base.to_ascii_lowercase();
    let has_mv_under = low.starts_with("mv_");
    let no_mv = low.strip_prefix("mv_").or_else(|| low.strip_prefix("mv").filter(|r| r.as_bytes().first().is_some_and(u8::is_ascii_digit))).unwrap_or(&low);
    let best_key = cg_movies
        .iter()
        .filter(|k| {
            let has_digit = k.bytes().any(|b| b.is_ascii_digit());
            let has_alpha_or_sep = k.bytes().any(|b| b.is_ascii_alphabetic() || b == b'_');
            has_digit && has_alpha_or_sep && (movie_key_matches(&low, k) || movie_key_matches(no_mv, k))
        })
        .max_by_key(|k| (k.starts_with("mv_"), k.len()));
    if let Some(k) = best_key {
        if low.starts_with(k.as_str()) {
            return base.get(..k.len()).unwrap_or(base).to_owned();
        }
        if has_mv_under && !k.starts_with("mv_") {
            return format!("mv_{k}");
        }
        if low.starts_with("mv") && !has_mv_under && !k.starts_with("mv") {
            return format!("mv{k}");
        }
        return k.clone();
    }
    let matched_num_key = cg_movies.iter().any(|k| !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()) && movie_key_matches(no_mv, k));
    if matched_num_key && let Some((head, tail)) = base.rsplit_once('_').filter(|x| !x.0.is_empty()) {
        if head.contains('_') && head.bytes().any(|b| b.is_ascii_digit()) {
            return head.to_owned();
        }
        let digits = tail.find(|c: char| !c.is_ascii_digit()).unwrap_or(tail.len());
        if digits > 0 {
            return format!("{head}_{}", tail.get(..digits).unwrap_or_default());
        }
    }
    base.to_owned()
}

/// 仅用于查看器同页内折叠同系列差分（如 `st01a`/`st01b` → `st01`、`cg01_02r1` → `cg01_02`），不用于跨页签分类。
fn family(name: &str) -> String {
    if let Some((head, tail)) = name.rsplit_once('_').filter(|x| !x.0.is_empty()) {
        let digits = tail.find(|c: char| !c.is_ascii_digit()).unwrap_or(tail.len());
        let body = tail.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        if digits > 0 && digits < tail.len() {
            return format!("{head}_{}", tail.get(..digits).unwrap_or_default());
        }
        let alpha = tail.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(tail.len());
        if alpha > 0 && alpha < tail.len() {
            let num_len = tail.get(alpha..).unwrap_or_default().find(|c: char| !c.is_ascii_digit()).unwrap_or(tail.len() - alpha);
            if num_len > 0 && alpha + num_len < tail.len() {
                return format!("{head}_{}", tail.get(..alpha + num_len).unwrap_or_default());
            }
        }
        return if body.len() < tail.len() && body.chars().any(|c| c.is_ascii_digit()) { format!("{head}_{body}") } else { head.to_owned() };
    }
    for digits in [false, true] {
        let t = name.trim_end_matches(|c: char| if digits { c.is_ascii_digit() } else { c.is_ascii_alphabetic() });
        if !t.is_empty() && t.len() != name.len() {
            return t.to_owned();
        }
    }
    name.to_owned()
}

/// 文件名去掉目录（含 VFS `>` 分隔符）与扩展名。
fn leaf(name: &str) -> &str {
    let l = file_leaf(name);
    l.rsplit_once('.').map_or(l, |x| x.0)
}

/// 文件名去掉目录（含 VFS `>` 分隔符），保留扩展名。
fn file_leaf(name: &str) -> &str {
    name.rsplit(['/', '>']).next().unwrap_or(name)
}

/// 读一个成员的文本。
fn read_text(game: &Game, (a, i): (usize, usize)) -> Result<String> {
    Ok(text::decode(&game.archive(a)?.read(i)?, game.encoding)?.text)
}

/// 配置文件（`loadConfigFile` + `AppendDataConfig`）：统一经 [`crate::override_rules::read_config_tables`] 读取 `<名字>.{csv,txt}` 及 `<名字>_<数字>.{csv,txt}`。
fn config_rows(game: &Game, name: &str) -> Result<Vec<Vec<String>>> {
    let tables = crate::override_rules::read_config_tables(&game.archives, game.active_map(), game.encoding, name)?;
    Ok(tables.into_iter().flat_map(|(_, _, rows)| rows).collect())
}

/// 立绘的图和定义（照游戏的 `standinformation.tjs`、`multiresolution.tjs`、`kagenvironment.tjs` 的 `loadCharlist`）：
///
/// * `.stand` 的每一项是一个姿势：图 `filename`、定义文件（写了 `sinfo` 的用它，否则 `<filename>.sinfo`，再否则 `<filename>_info.txt`）；
/// * 同一张图的别的解像度（`imagemulti` 里 `原图 [比例:]图…`）用同一份定义；
/// * 直接给 `.sinfo` 的是事件图：图和定义同名（`getEventStandInfo`）；
/// * 人：`charlist` 的一行是 `人名,立绘文件(.stand),…`。
#[derive(Debug, Default)]
pub struct Stands {
    /// 图（小写，不带扩展名）→ 定义文件、姿势的图。
    by_image: HashMap<String, (String, String)>,
    /// 姿势的图 → 人名。
    people: HashMap<String, String>,
    /// 姿势的图 → 列着它的 `.stand`（只供浏览：没有人名的按它分组）。
    files: HashMap<String, String>,
}

impl Stands {
    pub fn load(game: &Game) -> Result<Self> {
        Self::load_task(game, &Task::silent())
    }

    pub(crate) fn load_task(game: &Game, task: &Task) -> Result<Self> {
        use rayon::prelude::*;
        task.check()?;
        let mut out = Self::default();
        // 别的解像度。
        let mut multi: HashMap<String, Vec<String>> = HashMap::new();
        let strip = |s: &str| {
            let s = s.trim().to_lowercase();
            s.split_once(':').map_or(s.clone(), |x| x.1.to_owned())
        };
        for row in config_rows(game, "imagemulti")?.into_iter().filter(|r| r.len() >= 2) {
            let key = strip(&row[0]);
            if !key.is_empty() {
                multi.entry(key).or_default().extend(row.iter().map(|c| strip(c)).filter(|f| !f.is_empty()));
            }
        }
        let stand_members: Vec<(&str, (usize, usize))> = game.members().into_iter().filter(|x| ext_of(x.0) == "stand").collect();
        let zh = vnab_core::i18n::zh();
        let parsed_stands: Vec<(&str, Vec<crate::sinfo::StandEntry>)> = stand_members
            .par_iter()
            .map(|&(name, at)| -> Result<(&str, Vec<crate::sinfo::StandEntry>)> {
                task.check()?;
                vnab_core::i18n::with_zh(zh, || {
                    let entries = stand_entries(&read_text(game, at)?).with_context(|| name.to_owned())?;
                    Ok((name, entries))
                })
            })
            .collect::<Result<_>>()?;
        let mut stand_of: HashMap<String, Vec<String>> = HashMap::new();
        for (name, entries) in parsed_stands {
            let stand = leaf(name).to_lowercase();
            for e in entries {
                let sinfo = match &e.sinfo {
                    Some(s) if ext_of(s).is_empty() => format!("{s}.sinfo"),
                    Some(s) => s.clone(),
                    None if game.find(&format!("{}.sinfo", e.filename)).is_some() => format!("{}.sinfo", e.filename),
                    None => format!("{}_info.txt", e.filename),
                };
                ensure!(
                    game.find(&sinfo).is_some(),
                    "{}",
                    trf!("{name}：{} 的定义文件 {sinfo} 不存在", "{name}: definition file {sinfo} of {} does not exist", e.filename)
                );
                let images = std::iter::once(e.filename.clone()).chain(multi.get(&e.filename).into_iter().flatten().cloned());
                for image in images {
                    out.by_image.insert(image, (sinfo.clone(), e.filename.clone()));
                }
                out.files.insert(e.filename.clone(), stand.clone());
                stand_of.entry(stand.clone()).or_default().push(e.filename);
            }
        }
        for row in config_rows(game, "charlist")? {
            let (who, file) = (row.first().map_or("", |s| s.trim()), row.get(1).map_or("", |s| s.trim()));
            if who.is_empty() || file.is_empty() {
                continue;
            }
            for image in stand_of.get(leaf(&file.to_lowercase())).into_iter().flatten() {
                out.people.entry(image.clone()).or_insert_with(|| who.to_owned());
            }
        }
        Ok(out)
    }

    fn has_stand_entry(&self, name: &str) -> bool {
        self.by_image.contains_key(&leaf(name).to_lowercase())
    }

    fn resolve(&self, game: &Game, name: &str) -> Option<(String, String)> {
        let image = leaf(name).to_lowercase();
        match self.by_image.get(&image) {
            Some((f, b)) => Some((f.clone(), b.clone())),
            None if game.find(&format!("{image}.sinfo")).is_some() => Some((format!("{image}.sinfo"), image)),
            None => None,
        }
    }

    /// 一张图的立绘定义和姿势的图；不是立绘的给 None。
    pub fn info(&self, game: &Game, name: &str) -> Result<Option<(Sinfo, String)>> {
        let Some((file, base)) = self.resolve(game, name) else { return Ok(None) };
        let at = game.find(&file).with_context(|| trf!("找不到 {file}", "{file} not found"))?;
        let mut s = Sinfo::parse(&read_text(game, at)?).with_context(|| file.clone())?;
        s.init_action_defaults(&stand_action_defaults(game)?);
        Ok((!s.is_empty()).then_some((s, base)))
    }

    /// 姿势的图 → 人名（`charlist` 里有的）。
    pub fn people(&self) -> &HashMap<String, String> {
        &self.people
    }
}

/// 立绘的图 → 人名（只有 `charlist` 里写了的）。
pub fn characters(game: &Game) -> Result<HashMap<String, String>> {
    Ok(Stands::load(game)?.people)
}

/// 一张图的立绘定义和姿势的图（见 [`Stands`]）。
pub fn stand_info(game: &Game, name: &str) -> Result<Option<(Sinfo, String)>> {
    Stands::load(game)?.info(game, name)
}

/// `envinit.tjs` 的 `motions`（KAGEX 的动画图：`storage` 是模型或影片，`altStorage` 是不能播放时替代它的静止图）：
/// 模型的文件名（小写，不带扩展名）→ 替代图的名字（小写，不带扩展名）。没有 `envinit.tjs`、没有 `motions` 的是空的。
fn motion_alts(game: &Game) -> Result<HashMap<String, Vec<String>>> {
    use crate::tjs::ast::{Expr, Stmt, Value as T};
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    let Some(code) = crate::port::tjs(game, "envinit.tjs", true)? else { return Ok(out) };
    let [Stmt::Expr(root) | Stmt::Return(Some(root))] = code.as_slice() else {
        anyhow::bail!("{}", tr!("envinit.tjs 应当是一个字典的式子", "envinit.tjs should be one dictionary expression"))
    };
    let root = crate::port::items(root).context(tr!("envinit.tjs 应当是一个字典", "envinit.tjs should be a dictionary"))?;
    let Some((_, motions)) = root.iter().find(|(k, _)| k.as_deref() == Some("motions")) else { return Ok(out) };
    let motions = crate::port::items(motions).context(tr!("envinit.tjs 的 motions 应当是字典", "motions in envinit.tjs should be a dictionary"))?;
    for (_, m) in motions {
        let Some(fields) = crate::port::items(m) else { continue };
        let text = |k: &str| match fields.iter().find(|f| f.0.as_deref() == Some(k)).map(|f| f.1) {
            Some(Expr::Const(T::Str(v))) => Some(leaf(v).to_lowercase()),
            _ => None,
        };
        if let Some(storage) = text("storage") {
            out.entry(storage).or_default().extend(text("altStorage"));
        }
    }
    Ok(out)
}

/// Static rest values declared by native FlipAction/RandomFlipAction patterns.
fn stand_action_defaults(game: &Game) -> Result<BTreeMap<String, i64>> {
    use crate::tjs::ast::{Expr, Stmt, Value as V};
    fn walk(e: &Expr, out: &mut BTreeMap<String, Option<i64>>) {
        let Some(items) = crate::port::items(e) else { return };
        for (key, value) in items {
            if let Some(name) = key.as_deref().and_then(|s| s.strip_prefix('$'))
                && let Some(fields) = crate::port::items(value)
            {
                let text = |key: &str| {
                    fields.iter().rev().find(|(k, _)| k.as_deref() == Some(key)).and_then(|(_, v)| match v {
                        Expr::Const(V::Str(s)) => Some(s.as_str()),
                        _ => None,
                    })
                };
                if matches!(text("handler"), Some("FlipAction" | "RandomFlipAction")) {
                    let rest = match text("pattern") {
                        Some("eye") => Some(2),
                        Some("lip") => Some(0),
                        Some(s) if s.contains(',') => s.rsplit(',').next().and_then(|s| s.trim().parse().ok()),
                        _ => None,
                    };
                    if let Some(rest) = rest {
                        out.entry(name.to_owned())
                            .and_modify(|old| {
                                if *old != Some(rest) {
                                    *old = None
                                }
                            })
                            .or_insert(Some(rest));
                    }
                }
            }
            walk(value, out);
        }
    }
    let mut out = BTreeMap::new();
    if let Some(code) = crate::port::tjs(game, "envinit.tjs", true)? {
        for stmt in &code {
            if let Stmt::Expr(e) | Stmt::Return(Some(e)) = stmt {
                walk(e, &mut out);
            }
        }
    }
    Ok(out.into_iter().filter_map(|(k, v)| v.map(|v| (k, v))).collect())
}

/// 其他图按封包和目录列。
fn other_dir(game: &Game, a: usize, name: &str) -> String {
    let arc = game.archives.get(a).map(|x| stem(&x.path)).unwrap_or_default();
    name.rsplit_once('/').map_or(arc.clone(), |x| format!("{arc}/{}", x.0))
}

/// 一个类别里的图：（类别里的子目录, 名字, 成员）。
type Listed = (String, String, (usize, usize));

const GALLERY_CACHE_MAGIC: &[u8] = b"VGAL0016";

#[derive(serde::Serialize, serde::Deserialize)]
enum CachedShape {
    CharacterComposite(ousama::State),
    Member(usize, usize),
    FaceComposite { body: (usize, usize), face: (usize, usize) },
    Stand { at: (usize, usize), sinfo_idx: usize, dress: String, diff: String, face: String },
    Model { at: (usize, usize), motion: Option<String> },
    Emote { at: (usize, usize), play: Option<emote::Play> },
    MotionSet(crate::motion_preview::State),
    Scene { source: usize, canvas: [u32; 2], raw_pixels: bool, selection: Option<(usize, String)> },
    Amv(usize, usize),
    Video(usize, usize),
    Asd { asd: (usize, usize), image: (usize, usize) },
    PimgVariant { at: (usize, usize), visible: Vec<String>, exclusive: Vec<String>, overlays: Vec<PimgOverlay> },
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CachedPicture {
    name: String,
    shape: CachedShape,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CachedItem {
    title: String,
    pictures: Vec<CachedPicture>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CachedGroup {
    kind: String,
    title: String,
    items: Vec<CachedItem>,
    shelf: Shelf,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ViewerCache {
    scenes: Vec<crate::motion_catalog::CgScene>,
    sinfos: Vec<Sinfo>,
    groups: Vec<CachedGroup>,
}

impl ViewerCache {
    fn from_groups(groups: &[Group]) -> Self {
        let mut sinfos: Vec<Sinfo> = Vec::new();
        let mut by_ptr: HashMap<usize, usize> = HashMap::new();
        let mut intern = |s: &Arc<Sinfo>| -> usize {
            let ptr = Arc::as_ptr(s) as usize;
            *by_ptr.entry(ptr).or_insert_with(|| {
                let idx = sinfos.len();
                sinfos.push((**s).clone());
                idx
            })
        };
        let mut scenes = Vec::new();
        let mut scene_ptrs = HashMap::new();
        let groups = groups
            .iter()
            .map(|g| CachedGroup {
                kind: g.kind.clone(),
                title: g.title.clone(),
                shelf: g.shelf,
                items: g
                    .items
                    .iter()
                    .map(|it| CachedItem {
                        title: it.title.clone(),
                        pictures: it
                            .pictures
                            .iter()
                            .map(|p| CachedPicture {
                                name: p.name.clone(),
                                shape: match &p.shape {
                                    Shape::CharacterComposite(state) => CachedShape::CharacterComposite(state.clone()),
                                    Shape::Member(a, i) => CachedShape::Member(*a, *i),
                                    Shape::FaceComposite { body, face } => CachedShape::FaceComposite { body: *body, face: *face },
                                    Shape::Stand { at, sinfo, dress, diff, face } => {
                                        CachedShape::Stand { at: *at, sinfo_idx: intern(sinfo), dress: dress.clone(), diff: diff.clone(), face: face.clone() }
                                    }
                                    Shape::Model { at, motion } => CachedShape::Model { at: *at, motion: motion.clone() },
                                    Shape::Emote { at, play } => CachedShape::Emote { at: *at, play: play.clone() },
                                    Shape::MotionSet(state) => CachedShape::MotionSet(state.clone()),
                                    Shape::Scene(scene) => {
                                        let ptr = Arc::as_ptr(&scene.source) as usize;
                                        let source = *scene_ptrs.entry(ptr).or_insert_with(|| {
                                            let n = scenes.len();
                                            scenes.push((*scene.source).clone());
                                            n
                                        });
                                        CachedShape::Scene { source, canvas: scene.canvas, raw_pixels: scene.raw_pixels, selection: scene.selection.clone() }
                                    }
                                    Shape::Amv(a, i) => CachedShape::Amv(*a, *i),
                                    Shape::Video(a, i) => CachedShape::Video(*a, *i),
                                    Shape::Asd { asd, image } => CachedShape::Asd { asd: *asd, image: *image },
                                    Shape::PimgVariant { at, visible, exclusive, overlays } => {
                                        CachedShape::PimgVariant { at: *at, visible: visible.clone(), exclusive: exclusive.clone(), overlays: overlays.clone() }
                                    }
                                },
                            })
                            .collect(),
                    })
                    .collect(),
            })
            .collect();
        Self { scenes, sinfos, groups }
    }

    fn into_groups(self) -> Option<Vec<Group>> {
        let scenes: Vec<_> = self.scenes.into_iter().map(Arc::new).collect();
        let sinfos: Vec<Arc<Sinfo>> = self.sinfos.into_iter().map(Arc::new).collect();
        let mut out = Vec::with_capacity(self.groups.len());
        for g in self.groups {
            let mut items = Vec::with_capacity(g.items.len());
            for it in g.items {
                let mut pictures = Vec::with_capacity(it.pictures.len());
                for p in it.pictures {
                    let shape = match p.shape {
                        CachedShape::CharacterComposite(state) => Shape::CharacterComposite(state),
                        CachedShape::Member(a, i) => Shape::Member(a, i),
                        CachedShape::FaceComposite { body, face } => Shape::FaceComposite { body, face },
                        CachedShape::Stand { at, sinfo_idx, dress, diff, face } => {
                            let sinfo = sinfos.get(sinfo_idx)?.clone();
                            Shape::Stand { at, sinfo, dress, diff, face }
                        }
                        CachedShape::Model { at, motion } => Shape::Model { at, motion },
                        CachedShape::Emote { at, play } => Shape::Emote { at, play },
                        CachedShape::MotionSet(state) => Shape::MotionSet(state),
                        CachedShape::Scene { source, canvas, raw_pixels, selection } => {
                            Shape::Scene(Box::new(crate::motion_scene::Scene { source: scenes.get(source)?.clone(), canvas, raw_pixels, selection }))
                        }
                        CachedShape::Amv(a, i) => Shape::Amv(a, i),
                        CachedShape::Video(a, i) => Shape::Video(a, i),
                        CachedShape::Asd { asd, image } => Shape::Asd { asd, image },
                        CachedShape::PimgVariant { at, visible, exclusive, overlays } => Shape::PimgVariant { at, visible, exclusive, overlays },
                    };
                    pictures.push(Picture { name: p.name, shape });
                }
                items.push(Item { title: it.title, pictures });
            }
            out.push(Group { kind: g.kind, title: g.title, items, shelf: g.shelf });
        }
        Some(out)
    }

    fn to_bytes(&self) -> Result<Vec<u8>> {
        use std::io::Write as _;
        let raw = rmp_serde::to_vec(self)?;
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(&raw)?;
        Ok(enc.finish()?)
    }

    fn from_bytes(bytes: &[u8]) -> Result<Self> {
        use std::io::Read as _;
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(bytes).read_to_end(&mut raw)?;
        Ok(rmp_serde::from_slice(&raw)?)
    }
}

fn gallery_cache_key(game: &Game) -> String {
    let mut stamp = vnab_core::cache::Stamp::new("krkr-gallery", 16);
    stamp.path(&game.root);
    stamp.str(vnab_core::i18n::lang_code());
    stamp.str(game.encoding.map_or("none", vnab_core::encoding::Codepage::name));
    stamp.bool(vnab_core::workplace::originals_only());
    stamp.u64(game.psb_key.map_or(u64::MAX, u64::from));
    stamp.u64(game.archives.len() as u64);
    for a in &game.archives {
        stamp.file(&a.path);
        stamp.u64(a.entries.len() as u64);
        stamp.str(&a.scheme.as_ref().map_or_else(String::new, |s| s.detail()));
    }
    stamp.u64(game.mounts.len() as u64);
    stamp.bool(game.override_rules.append_replace_enabled);
    stamp.bool(game.override_rules.image_diff_map_enabled);
    stamp.bool(game.override_rules.image_name_map_enabled);
    stamp.u64(game.override_rules.scene_prefixes.len() as u64);
    stamp.u64(game.override_rules.image_prefixes.len() as u64);
    let (nf, nd) = game.names.counts();
    stamp.u64(nf as u64);
    stamp.u64(nd as u64);
    stamp.finish_hex()
}

impl Viewer {
    /// 界面零件、动画小格图等其他图也列出：它们在“其他”一类里，排在最后（[`Kind::Other`] 排序最后），
    /// 不会和立绘、CG 混在一起，所以不要开关（原来的“显示其他图”设置去掉了）。
    pub fn new(game: &Arc<Game>) -> Result<Self> {
        Self::new_task(game, &Task::silent())
    }

    /// 带取消句柄与磁盘索引缓存的图库构建器：图层表探测、动作 PSB 探查、`.stand` / `.sinfo` 解析均并行执行。
    pub fn new_task(game: &Arc<Game>, task: &Task) -> Result<Self> {
        use rayon::prelude::*;
        task.check()?;
        let cache = Cache::default();
        task.stage(tr!("读取图库索引", "Reading gallery index"), 0);
        let cache_key = gallery_cache_key(game);
        let scope = vnab_core::cache::Scope::engine("krkr", vnab_core::cache::kind::GALLERY);
        if let Some(raw) = vnab_core::cache::read_bytes(scope, &cache_key, GALLERY_CACHE_MAGIC)
            && let Ok(decoded) = ViewerCache::from_bytes(&raw)
            && let Some(groups) = decoded.into_groups()
        {
            return Ok(Self { game: game.clone(), cache, groups, motions: Mutex::default() });
        }
        let tricolour =
            game.archives.iter().any(|arc| stem(&arc.path).eq_ignore_ascii_case("fgimage") && arc.entries.iter().any(|e| e.name.ends_with("/faces.tjs")));
        // 此游戏的 bgimage 封包混放 bg/ 与 cgNN/；编号封包沿用同一布局。
        let top_of = |a: usize, name: &str| -> (Kind, String) {
            let arc = game.archives.get(a).map(|x| stem(&x.path)).unwrap_or_default();
            let (dir, first) = (name.rsplit_once('/').map_or("", |x| x.0), name.split_once('/').map(|x| x.0));
            if tricolour {
                let archive = arc.to_ascii_lowercase();
                let prefix = first.unwrap_or_default().to_ascii_lowercase();
                let leaf_name = leaf(name).to_ascii_lowercase();
                if archive.starts_with("bgimage") {
                    if prefix == "bg" {
                        return (Kind::Back, dir.strip_prefix("bg/").unwrap_or_default().to_owned());
                    }
                    if prefix.strip_prefix("cg").is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit())) {
                        return (Kind::Event, dir.to_owned());
                    }
                    return (Kind::Other, dir.to_owned());
                }
                if archive.starts_with("append") {
                    if prefix == "bg" && leaf_name.starts_with("vn_bg") {
                        return (Kind::Back, dir.to_owned());
                    }
                    if (prefix == "bg" && leaf_name.starts_with("vn_ev")) || (prefix == "cg" && !leaf_name.starts_with("thum")) {
                        return (Kind::Event, dir.to_owned());
                    }
                }
                if archive.starts_with("patch") && dir.is_empty() {
                    if leaf_name.strip_prefix("bg").is_some_and(|rest| rest.as_bytes().first().is_some_and(u8::is_ascii_digit)) {
                        return (Kind::Back, String::new());
                    }
                    if leaf_name.strip_prefix("ev").is_some_and(|rest| rest.as_bytes().first().is_some_and(u8::is_ascii_digit)) {
                        return (Kind::Event, String::new());
                    }
                }
            }
            storage_place(&arc, name)
        };
        let mut place: HashMap<String, (Kind, String)> = HashMap::new();
        for (a, arc) in game.archives.iter().enumerate() {
            for e in arc.entries.iter().filter(|e| !e.notice && is_image(&e.name)) {
                let (kind, dir) = top_of(a, &e.name);
                if kind == Kind::Other {
                    continue;
                }
                let name = leaf(&e.name).to_lowercase();
                place.entry(name).or_insert((kind, dir));
            }
        }
        task.check()?;
        let alts = motion_alts(game)?;
        let mut kinds: BTreeMap<Kind, Vec<Listed>> = BTreeMap::new();
        let members: Vec<(&str, (usize, usize))> = game.members().into_iter().collect();
        let catalog = game.motion_catalog(task)?;
        let (defined_groups, defined_members) = motion_groups(&catalog, crate::motion_scene::layout::canvas(game).ok());
        let defined_archives: HashSet<_> = defined_members.iter().map(|&(a, _)| a).collect();
        let event_images: HashSet<_> =
            catalog.entries.iter().filter_map(|e| e.scene.as_ref()).flat_map(|s| s.images.iter().map(|m| (m.archive, m.index))).collect();
        let zh = vnab_core::i18n::zh();
        // 1. 并行识别图层表（.pbd / .txt）并一次性提取其引用的图层部件名，避免重复读盘解码。
        type TableProbe = ((usize, usize), crate::pimg::Pimg);
        let table_cands: Vec<(usize, usize)> = members.iter().filter(|(path, _)| matches!(ext_of(path).as_str(), "pbd" | "txt")).map(|&(_, at)| at).collect();
        task.stage(tr!("读取图层信息", "Reading layer information"), table_cands.len() as u64);
        let probed_tables: Vec<Option<TableProbe>> = table_cands
            .par_iter()
            .map(|&(a, i)| -> Result<Option<TableProbe>> {
                task.check()?;
                let found = vnab_core::i18n::with_zh(zh, || Ok(sheet::probe_table(game, a, i)?.map(|pimg| ((a, i), pimg))));
                task.advance(1);
                found
            })
            .collect::<Result<_>>()?;
        let mut tables: HashSet<(usize, usize)> = HashSet::new();
        let mut pieces: HashSet<String> = HashSet::new();
        let mut table_metadata = HashMap::new();
        for (at, pimg) in probed_tables.into_iter().flatten() {
            tables.insert(at);
            pieces.extend(pimg.layers.iter().filter_map(|l| l.resource.as_deref()).map(|n| leaf(n).to_lowercase()));
            table_metadata.insert(at, pimg);
        }
        // 2. 并行探测大体积 `.psb` / `.mtn` 动作模型，避免逐个串行解析 PSB。
        let motion_cands: Vec<(usize, usize)> = members
            .iter()
            .filter_map(|&(path, at @ (a, i))| {
                let e = game.archives.get(a)?.entries.get(i)?;
                if !defined_members.contains(&at)
                    && !tables.contains(&at)
                    && matches!(ext_of(&e.name).as_str(), "psb" | "mtn")
                    && e.size >= MOTION_BYTES
                    && !pieces.contains(&leaf(path).to_lowercase())
                {
                    Some(at)
                } else {
                    None
                }
            })
            .collect();
        task.stage(tr!("识别动画资源", "Identifying animations"), motion_cands.len() as u64);
        let motion_hits: HashSet<(usize, usize)> = motion_cands
            .par_iter()
            .map(|&(a, i)| -> Result<Option<(usize, usize)>> {
                task.check()?;
                let found = vnab_core::i18n::with_zh(zh, || Ok(probe_motion_member(game, a, i)?.then_some((a, i))));
                task.advance(1);
                found
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect();
        // 3. 提前加载 `.stand` / `charlist*` / `cglist*` / `movielist*`，让非传统补丁包（如 adult / omake / uncensored / patch_append*）
        //    内的立绘、事件 CG 与动画 CG 都能精准归位，不再落入 Other。
        task.stage(tr!("读取立绘定义", "Reading sprite definitions"), 0);
        let index = Stands::load_task(game, task)?;
        let cg_movies = load_movie_cg_names(game);
        let cg_index = load_cg_index(game);
        let (character_groups, character_raw) = ousama::groups(game, task)?;
        let fmt_prio = |ext: &str| -> u8 {
            match ext {
                "pimg" => 4,
                "pbd" | "txt" => 3,
                "dref" => 2,
                _ => 1,
            }
        };
        let mut slots: HashMap<(Kind, String, String), (usize, usize, u8)> = HashMap::new();
        let mut push_listed = |kind: Kind, dir: String, display: String, at @ (a, i): (usize, usize), ext: &str, dedup_key: String| {
            let rank = game.mount_rank(a, i);
            let prio = fmt_prio(ext);
            let key = (kind.clone(), dir.clone(), dedup_key);
            if let Some(slot) = slots.get_mut(&key) {
                if (rank, prio) > (slot.1, slot.2) {
                    if let Some(list) = kinds.get_mut(&kind)
                        && let Some(item) = list.get_mut(slot.0)
                    {
                        *item = (dir, display, at);
                    }
                    slot.1 = rank;
                    slot.2 = prio;
                }
            } else {
                let list = kinds.entry(kind).or_default();
                let pos = list.len();
                list.push((dir, display, at));
                slots.insert(key, (pos, rank, prio));
            }
        };
        for &(path, at @ (a, i)) in &members {
            if defined_members.contains(&at) {
                continue;
            }
            let Some(e) = game.archives.get(a).and_then(|x| x.entries.get(i)) else { continue };
            let ext = ext_of(&e.name);
            let table = tables.contains(&at);
            if ext == "amv" || is_video(&e.name) {
                let kind = if is_cg_movie(game, a, &e.name, &cg_movies, &cg_index) { Kind::MovieCg } else { Kind::MovieOther };
                let dir = if kind == Kind::MovieCg { String::new() } else { other_dir(game, a, &e.name) };
                let display = leaf(&e.name).to_owned();
                let dedup = display.to_lowercase();
                push_listed(kind, dir, display, at, &ext, dedup);
                continue;
            }
            if !(table || is_image(path) || matches!(ext.as_str(), "psb" | "mtn")) || (!table && pieces.contains(&leaf(path).to_lowercase())) {
                continue;
            }
            let name = leaf(&e.name).to_lowercase();
            let cg = || alts.contains_key(&name) || cg_index.is_cg_stem(&name);
            if matches!(ext.as_str(), "psb" | "mtn") {
                if motion_hits.contains(&at) {
                    let unclaimed = defined_archives.contains(&a) && !cg();
                    let kind = if unclaimed {
                        Kind::ModelOther(tr!("未关联模型部件", "Unassigned model parts").into())
                    } else {
                        Kind::Model(EMOTE.to_owned(), cg())
                    };
                    push_listed(kind, String::new(), leaf(&e.name).to_owned(), at, &ext, name);
                }
                continue;
            }
            if ext == "l2d" {
                push_listed(Kind::Model(LIVE2D.to_owned(), cg()), String::new(), leaf(&e.name).to_owned(), at, &ext, name);
                continue;
            }
            let raw = top_of(a, &e.name);
            let is_thumb = cg_index.is_thumb(&name);
            let inherited = || -> Option<(Kind, String)> {
                let (oa, oi, _) = game.overridden_base(a, i)?;
                let orig = &game.archives.get(oa)?.entries.get(oi)?.name;
                let got = top_of(oa, orig);
                (got.0 != Kind::Other).then_some(got)
            };
            let (kind, dir) = if character_raw.contains(&at) {
                (Kind::Other, String::new())
            } else if event_images.contains(&at) {
                (Kind::Event, String::new())
            } else if (ext == "pimg" || table) && index.has_stand_entry(&name) {
                (Kind::Stand, String::new())
            } else if raw.0 != Kind::Other {
                raw
            } else if is_thumb {
                (Kind::Other, String::new())
            } else if cg_index.is_cg_stem(&name) {
                (Kind::Event, String::new())
            } else if let Some(base) = inherited() {
                base
            } else if let Some(k) = place.get(&name).cloned() {
                k
            } else {
                (Kind::Other, String::new())
            };
            let has_asd = game.find(&format!("{}.asd", leaf(&e.name))).is_some();
            let kind = if has_asd && !matches!(kind, Kind::Event | Kind::Stand) { Kind::Other } else { kind };
            let dir = if kind == Kind::Other { other_dir(game, a, &e.name) } else { dir };
            let dedup = if kind == Kind::Other { file_leaf(&e.name).to_lowercase() } else { name };
            push_listed(kind, dir, leaf(&e.name).to_owned(), at, &ext, dedup);
        }
        task.check()?;
        let mut groups = defined_groups;
        groups.extend(character_groups);
        for (kind, list) in kinds {
            task.check()?;
            let title = kind.title();
            let start = groups.len();
            let mut used = HashSet::new();
            if matches!(kind, Kind::Stand | Kind::Event) {
                let (list, done) = stands(game, &index, &tables, &title, &list, task, kind == Kind::Event, tricolour)?;
                groups.extend(list);
                used = done;
            }
            groups.extend(families(
                &used,
                game,
                &tables,
                &table_metadata,
                &cg_index,
                &cg_movies,
                kind == Kind::Event,
                kind == Kind::MovieCg,
                &title,
                &list,
                task,
            )?);
            for g in &mut groups[start..] {
                g.shelf = kind.shelf();
            }
        }
        // 合并 (shelf, kind, title) 相同的分组（如 `.sinfo` 事件 CG 与普通事件 CG 共用同一 CG 组）。
        let mut merged: Vec<Group> = Vec::with_capacity(groups.len());
        let mut group_pos: HashMap<(Shelf, String, String), usize> = HashMap::new();
        for g in groups {
            let key = (g.shelf, g.kind.clone(), g.title.clone());
            if let Some(&pos) = group_pos.get(&key) {
                merged[pos].items.extend(g.items);
            } else {
                group_pos.insert(key, merged.len());
                merged.push(g);
            }
        }
        let groups = merged;
        task.check()?;
        task.stage(tr!("保存图库索引", "Saving gallery index"), 0);
        if let Ok(encoded) = ViewerCache::from_groups(&groups).to_bytes() {
            let _ = vnab_core::cache::write_bytes_for(scope, &cache_key, GALLERY_CACHE_MAGIC, &encoded, &game.root);
        }
        Ok(Self { game: game.clone(), cache, groups, motions: Mutex::default() })
    }

    fn group_title(g: &Group) -> String {
        if g.title.is_empty() { g.kind.clone() } else { format!("{} · {}", g.kind, g.title) }
    }

    fn item(&self, key: &str) -> Option<(&Group, &Item)> {
        let (g, i) = key.split_once('/')?;
        let g = self.groups.get(g.parse::<usize>().ok()?)?;
        Some((g, g.items.get(i.parse::<usize>().ok()?)?))
    }

    fn picture(&self, item: &str, variant: &str) -> Result<(&Group, &Item, Picture)> {
        if variant.starts_with("sinfo:") || variant.starts_with("sinfo-preset:") {
            return self.face_picture(item, variant);
        }
        let n = variant.parse::<usize>().ok();
        let found = self.item(item).and_then(|(g, i)| {
            let one = i.pictures.get(n?).cloned();
            Some((g, i, one.or_else(|| self.pictures(i).into_iter().nth(n?))?))
        });
        found.with_context(|| trf!("图库里没有 {item} {variant}", "no {item} {variant} in the gallery"))
    }

    /// 一项里静止的图有几张（动作排在后面）。
    pub fn stills(&self, item: &str) -> usize {
        self.item(item).map_or(0, |(_, i)| i.pictures.len())
    }

    fn pimg_variant_own(&self, pimg: &crate::pimg::Pimg, visible: &[String], exclusive: &[String]) -> Result<Vec<bool>> {
        variant_own(&self.game, pimg, visible, exclusive)
    }

    fn movie_source(&self, a: usize, i: usize) -> Result<MovieSource> {
        let arc = self.game.archive(a)?;
        Ok(match arc.plain_range(i) {
            Some((offset, len)) => MovieSource::Range { path: arc.path.clone(), offset, len },
            None => MovieSource::Bytes(Arc::new(arc.read(i)?)),
        })
    }

    fn plan(&self, p: &Picture) -> Result<Plan> {
        match &p.shape {
            Shape::Model { .. } | Shape::Emote { .. } | Shape::MotionSet(_) | Shape::Scene(_) | Shape::Amv(..) | Shape::Video(..) | Shape::Asd { .. } => {
                anyhow::bail!("{}", p.name)
            }
            Shape::Member(a, i) => compose::plan(&self.game, &self.cache, *a, *i)?.with_context(|| trf!("{} 不是图", "{} is not a picture", p.name)),
            Shape::CharacterComposite(state) => state.plan(&self.game),
            Shape::FaceComposite { body, face } => compose::face_plan(&self.game, *body, *face),
            Shape::Stand { at, sinfo, dress, diff, face } => {
                let sheet = sheet::open(&self.game, &self.cache, at.0, at.1)?.with_context(|| trf!("{} 不是图", "{} is not a picture", p.name))?;
                sheet.plan(&self.game, &sinfo.shown(&sheet.pimg, dress, diff, face)?)
            }
            Shape::PimgVariant { at, visible, exclusive, overlays } => {
                let sheet = sheet::open(&self.game, &self.cache, at.0, at.1)?.with_context(|| trf!("{} 不是图", "{} is not a picture", p.name))?;
                let own = self.pimg_variant_own(&sheet.pimg, visible, exclusive)?;
                let mut plan = sheet.plan(&self.game, &sheet.pimg.shown_with(&own))?;
                for overlay in overlays {
                    let extra = sheet::open(&self.game, &self.cache, overlay.at.0, overlay.at.1)?
                        .with_context(|| trf!("{} 的叠加图不是 PIMG", "{} overlay is not PIMG", p.name))?;
                    let own = self.pimg_variant_own(&extra.pimg, &overlay.visible, &overlay.exclusive)?;
                    let shown = extra.pimg.shown_with(&own);
                    let first_blend = extra.pimg.painted(&shown).first().map(|&i| extra.pimg.layers[i].blend);
                    let mut overlay_plan = extra.plan(&self.game, &shown)?;
                    if let (Some(first), Some(blend)) = (overlay_plan.parts.first_mut(), first_blend) {
                        if first.blend == compose::COPY {
                            first.blend = blend;
                        }
                    }
                    plan.parts.extend(overlay_plan.parts);
                }
                Ok(plan)
            }
        }
    }

    fn package(&self, at: (usize, usize)) -> Result<Arc<live2d::Package>> {
        let arc = self.game.archive(at.0)?;
        let tag = self.game.picture_tag(at.0, at.1);
        live2d::cached(&format!("{}|{}|{tag:?}", arc.path.display(), at.1), || self.game.picture(at.0, at.1))
    }

    fn motion_file(&self, at: (usize, usize)) -> Result<Arc<emote::Package>> {
        crate::motion_preview::member_package(&self.game, &self.cache, at, &Task::silent())
    }

    /// 动态模型的各个动作（打开了才知道，记下来）。
    fn motions(&self, at: (usize, usize)) -> Arc<Vec<Picture>> {
        let lock = || self.motions.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(v) = lock().get(&at) {
            return v.clone();
        }
        let list: Vec<Picture> = if member_ext(&self.game, at) == "l2d" {
            let list = self.package(at).and_then(|p| p.model()).map(|m| m.motions).unwrap_or_default();
            list.into_iter().map(|(name, file)| Picture { name, shape: Shape::Model { at, motion: Some(file) } }).collect()
        } else {
            let list = self.motion_file(at).map(|p| p.model.plays()).unwrap_or_default();
            list.into_iter().skip(1).map(|(name, play)| Picture { name, shape: Shape::Emote { at, play: Some(play) } }).collect()
        };
        let v = Arc::new(list);
        lock().insert(at, v.clone());
        v
    }

    /// 一项的全部图：动态模型的后面接上各个动作。
    fn pictures(&self, i: &Item) -> Vec<Picture> {
        let mut out = i.pictures.clone();
        if let [Picture { shape: Shape::Model { at, .. } | Shape::Emote { at, .. }, .. }] = i.pictures.as_slice() {
            out.extend(self.motions(*at).iter().cloned());
        }
        out
    }

    /// 全部帧。
    fn frames(&self, p: &Picture, task: &Task) -> Result<Vec<Frame>> {
        match &p.shape {
            Shape::Scene(scene) => {
                let (list, delay) = scene.render(&self.game, &self.cache, MOTION_SIDE, true, task)?;
                Ok(list.into_iter().map(|i| Frame { delay_ms: delay, ..frame(i) }).collect())
            }
            Shape::MotionSet(state) if state.has_timeline() => {
                let package = state.package(&self.game, &self.cache, task)?;
                let play = state.play(&package)?;
                let (list, delay) = package.frames_with_values(&play, &state.values, MOTION_SIDE, task)?;
                Ok(list.into_iter().map(|i| Frame { delay_ms: delay, ..frame(i) }).collect())
            }
            Shape::Model { at, motion: Some(m) } => {
                let (list, delay) = live2d::frames(&*self.package(*at)?, m, MOTION_SIDE, task)?;
                Ok(list.into_iter().map(|i| Frame { delay_ms: delay, ..frame(i) }).collect())
            }
            Shape::Emote { at, play: Some(play) } => {
                let (list, delay) = self.motion_file(*at)?.frames(play, MOTION_SIDE, task)?;
                Ok(list.into_iter().map(|i| Frame { delay_ms: delay, ..frame(i) }).collect())
            }
            Shape::Amv(a, i) => {
                let raw = self.game.picture(*a, *i)?;
                let m = crate::amv::Amv::parse(&raw)?;
                Ok(m.preview(&raw, task)?.0)
            }
            Shape::Asd { asd, .. } => {
                let raw = self.game.archive(asd.0)?.read(asd.1)?;
                let dec = text::decode(&raw, self.game.encoding)?;
                let name = self.game.archive(asd.0)?.entries.get(asd.1).map(|e| e.name.clone()).unwrap_or_default();
                Ok(crate::asd::load_in_game(&self.game, &dec.text, &name)?.0)
            }
            Shape::Video(a, i) => {
                let src = self.movie_source(*a, *i)?;
                Ok(vec![vnab_core::media::video_frame(&src, 0)?])
            }
            Shape::Member(a, i) if matches!(member_ext(&self.game, (*a, *i)).as_str(), "gif" | "webp" | "png" | "apng") => {
                let raw = self.game.picture(*a, *i)?;
                let decoded = images::decode_frames(&raw)?;
                if decoded.len() > 1 {
                    return Ok(decoded);
                }
                Ok(vec![self.frame(p)?])
            }
            _ => Ok(vec![self.frame(p)?]),
        }
    }

    fn frame(&self, p: &Picture) -> Result<Frame> {
        match &p.shape {
            Shape::Scene(scene) => Ok(frame(scene.still(&self.game, &self.cache, MOTION_SIDE, &Task::silent())?)),
            Shape::MotionSet(state) => {
                let package = state.package(&self.game, &self.cache, &Task::silent())?;
                let play = state.play(&package)?;
                Ok(frame(package.still_with_values(&play, &state.values, u32::MAX, &Task::silent())?))
            }
            Shape::Emote { at, play } => {
                let file = self.motion_file(*at)?;
                let first = || file.model.plays().into_iter().next().map(|x| x.1);
                let play = play.clone().or_else(first).context(tr!("没有画面", "nothing to draw"))?;
                Ok(frame(file.still(&play, u32::MAX, &Task::silent())?))
            }
            Shape::Model { at, motion } => {
                let motion = motion.as_deref().map(|m| (m, 0.0));
                Ok(frame(live2d::still(&*self.package(*at)?, motion, u32::MAX)?))
            }
            Shape::Amv(a, i) => {
                let raw = self.game.picture(*a, *i)?;
                let m = crate::amv::Amv::parse(&raw)?;
                m.frame(&raw, 0)
            }
            Shape::Video(a, i) => {
                let src = self.movie_source(*a, *i)?;
                vnab_core::media::video_frame(&src, 0)
            }
            Shape::Asd { asd, .. } => {
                let raw = self.game.archive(asd.0)?.read(asd.1)?;
                let dec = text::decode(&raw, self.game.encoding)?;
                let name = self.game.archive(asd.0)?.entries.get(asd.1).map(|e| e.name.clone()).unwrap_or_default();
                let (mut frames, _, _) = crate::asd::load_in_game(&self.game, &dec.text, &name)?;
                frames.drain(..1).next().context(tr!("没有动画帧", "no animation frames"))
            }
            _ => Ok(frame(compose::render(&self.game, &self.cache, &self.plan(p)?)?)),
        }
    }
}

fn frame(i: Image) -> Frame {
    Frame { width: i.width, height: i.height, channels: 4, pixels: i.rgba, delay_ms: 0 }
}

/// 立绘用掉的成员。
type Used = HashSet<(usize, usize)>;

fn motion_groups(catalog: &crate::motion_catalog::Catalog, canvas: Option<[u32; 2]>) -> (Vec<Group>, Used) {
    let mut groups = BTreeMap::<(u8, String), (Shelf, Vec<Item>)>::new();
    let mut used = HashSet::new();
    for entry in &catalog.entries {
        let files: Vec<_> = entry.files.iter().map(|file| (file.archive, file.index)).collect();
        used.extend(files.iter().copied());
        let mut pictures = Vec::new();
        if entry.scene.is_none() {
            let base = crate::motion_preview::State {
                files,
                values: entry.values.clone(),
                timeline: entry.timeline.clone(),
                initial_timeline: None,
                problem: (!entry.problem.is_empty()).then(|| entry.problem.join("；")),
            };
            pictures.push(Picture { name: tr!("默认", "Default").into(), shape: Shape::MotionSet(base.clone()) });
            for variant in &entry.variants {
                let mut state = base.clone();
                state.values.extend(variant.values.clone());
                if !variant.files.is_empty() {
                    state.files = variant.files.iter().map(|file| (file.archive, file.index)).collect();
                    used.extend(state.files.iter().copied());
                }
                if variant.timeline.is_some() {
                    state.timeline = variant.timeline.clone();
                }
                if !variant.problem.is_empty() {
                    state.problem = Some(variant.problem.join("；"));
                }
                pictures.push(Picture { name: variant.label.clone(), shape: Shape::MotionSet(state) });
            }
        } else {
            // 场景的各演员保留为该场景下的独立素材状态；没有已核实布局时不伪造完整 CG。
            let scene = entry.scene.as_ref().unwrap();
            if let Some(canvas) = canvas {
                let full = crate::motion_scene::Scene { source: Arc::new(scene.clone()), canvas, raw_pixels: false, selection: None };
                pictures.push(Picture { name: tr!("完整场景", "Full scene").into(), shape: Shape::Scene(Box::new(full.clone())) });
                let mut raw = full.clone();
                raw.raw_pixels = true;
                pictures.push(Picture { name: tr!("完整场景 · 原始像素", "Full scene · raw pixels").into(), shape: Shape::Scene(Box::new(raw)) });
                for (i, actor) in scene.actors.iter().enumerate() {
                    for timeline in &actor.timelines {
                        let mut chosen = full.clone();
                        chosen.selection = Some((i, timeline.clone()));
                        pictures.push(Picture {
                            name: format!("{} · {} · {timeline}", tr!("完整场景", "Full scene"), actor.person),
                            shape: Shape::Scene(Box::new(chosen)),
                        });
                        let mut raw = full.clone();
                        raw.raw_pixels = true;
                        raw.selection = Some((i, timeline.clone()));
                        pictures.push(Picture {
                            name: format!("{} · {} · {timeline}", tr!("原始像素", "Raw pixels"), actor.person),
                            shape: Shape::Scene(Box::new(raw)),
                        });
                    }
                }
            }
            for actor in &scene.actors {
                let files: Vec<_> = actor.files.iter().map(|file| (file.archive, file.index)).collect();
                used.extend(files.iter().copied());
                let state = crate::motion_preview::State {
                    files,
                    values: actor.values.clone(),
                    timeline: None,
                    initial_timeline: actor.timeline.clone(),
                    problem: (!actor.problem.is_empty()).then(|| actor.problem.join("；")),
                };
                pictures
                    .push(Picture { name: format!("{} · {}", tr!("角色素材", "Character asset"), actor.person), shape: Shape::MotionSet(state.clone()) });
                for timeline in &actor.timelines {
                    let mut variant = state.clone();
                    variant.timeline = Some(timeline.clone());
                    pictures.push(Picture { name: format!("{} · {timeline}", actor.person), shape: Shape::MotionSet(variant) });
                }
            }
        }
        if !pictures.is_empty() {
            groups
                .entry((entry.shelf as u8, entry.group.clone()))
                .or_insert_with(|| (entry.shelf, Vec::new()))
                .1
                .push(Item { title: entry.title.clone(), pictures });
        }
    }
    let groups = groups
        .into_iter()
        .map(|((_, title), (shelf, items))| Group {
            kind: if shelf == Shelf::Cg { tr!("E-mote CG", "E-mote CG").into() } else { "E-mote".into() },
            title,
            items,
            shelf,
        })
        .collect();
    (groups, used)
}

/// 有立绘定义的 PIMG、图层表：一个人一组，一个文件的一套服装、差分一项，变体是表情。返回分组和用掉的成员。
/// 人名只有 `charlist` 写了的；没写的按列着它的 `.stand` 分组（只供浏览）。
/// 复用已算好的 `tables` 集合，并对去重后的 `.sinfo` 文件并行解析与共享缓存。
fn stands(
    game: &Game, index: &Stands, tables: &HashSet<(usize, usize)>, kind: &str, list: &[Listed], task: &Task, flat_group: bool, tricolour: bool,
) -> Result<(Vec<Group>, Used)> {
    use rayon::prelude::*;
    let (mut groups, mut used) = if tricolour && !flat_group { tricolour_stands(game, kind, list, task)? } else { (Vec::new(), HashSet::new()) };
    let mut matched: Vec<(&str, (usize, usize), String, String)> = Vec::new();
    let mut unique_files: BTreeSet<String> = BTreeSet::new();
    for (_, name, at) in list {
        if member_ext(game, *at) != "pimg" && !tables.contains(at) {
            continue;
        }
        if let Some((file, base)) = index.resolve(game, name) {
            unique_files.insert(file.clone());
            matched.push((name.as_str(), *at, file, base));
        }
    }
    if matched.is_empty() {
        return Ok((groups, used));
    }
    let files_vec: Vec<String> = unique_files.into_iter().collect();
    let action_defaults = stand_action_defaults(game)?;
    let zh = vnab_core::i18n::zh();
    task.stage(tr!("读取表情与服装", "Reading expressions and outfits"), files_vec.len() as u64);
    let parsed_list: Vec<(String, Option<Arc<Sinfo>>)> = files_vec
        .par_iter()
        .map(|file| -> Result<(String, Option<Arc<Sinfo>>)> {
            task.check()?;
            let found = vnab_core::i18n::with_zh(zh, || {
                let at = game.find(file).with_context(|| trf!("找不到 {file}", "{file} not found"))?;
                let mut s = Sinfo::parse(&read_text(game, at)?).with_context(|| file.clone())?;
                s.init_action_defaults(&action_defaults);
                Ok((file.clone(), (!s.is_empty()).then(|| Arc::new(s))))
            });
            task.advance(1);
            found
        })
        .collect::<Result<_>>()?;
    let sinfo_map: HashMap<String, Option<Arc<Sinfo>>> = parsed_list.into_iter().collect();
    let mut by: BTreeMap<String, Vec<Item>> = BTreeMap::new();
    for (name, at, file, base) in matched {
        let Some(Some(sinfo)) = sinfo_map.get(&file) else { continue };
        used.insert(at);
        let who = if flat_group { String::new() } else { index.people.get(&base).or_else(|| index.files.get(&base)).cloned().unwrap_or_else(|| base.clone()) };
        for (dress, diff) in sinfo.dresses() {
            let grouped = sinfo.default_grouped_face();
            let faces = match &grouped {
                Some(face) => vec![face.clone()],
                None => match sinfo.faces(&dress, &diff) {
                    f if f.is_empty() => vec![String::new()],
                    f => f,
                },
            };
            let pictures = faces.iter().map(|face| Picture {
                name: if grouped.is_some() {
                    tr!("默认组合", "Default combination").to_owned()
                } else if face.is_empty() {
                    name.to_owned()
                } else {
                    face.clone()
                },
                shape: Shape::Stand { at, sinfo: sinfo.clone(), dress: dress.clone(), diff: diff.clone(), face: face.clone() },
            });
            let parts = [name, &dress, &diff];
            let title = parts.iter().copied().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
            by.entry(who.clone()).or_default().push(Item { title, pictures: pictures.collect() });
        }
    }
    groups.extend(by.into_iter().map(|(title, items)| Group { kind: kind.to_owned(), title, items, shelf: Shelf::Other }));
    Ok((groups, used))
}

/// 《三色绘恋》的立绘由同目录完整身体图和独立脸图组成。按目录配对，
/// 一套身体图是一项，脸图是它的可选表情；不读取图片即可建索引。
fn tricolour_stands(game: &Game, kind: &str, list: &[Listed], task: &Task) -> Result<(Vec<Group>, Used)> {
    let mut dirs: BTreeMap<String, (Vec<(String, (usize, usize))>, Vec<(String, (usize, usize))>)> = BTreeMap::new();
    for (dir, name, at) in list {
        task.check()?;
        if dir.is_empty() || member_ext(game, *at) != "png" || !game.archives.get(at.0).is_some_and(|arc| stem(&arc.path).eq_ignore_ascii_case("fgimage")) {
            continue;
        }
        let pair = dirs.entry(dir.clone()).or_default();
        if name.contains("_face_") {
            pair.1.push((name.clone(), *at));
        } else {
            pair.0.push((name.clone(), *at));
        }
    }
    let mut groups = Vec::new();
    let mut used = HashSet::new();
    for (dir, (mut bodies, mut faces)) in dirs {
        if bodies.is_empty() || faces.is_empty() {
            continue;
        }
        bodies.sort_by(|a, b| a.0.cmp(&b.0));
        faces.sort_by(|a, b| a.0.cmp(&b.0));
        let mut items = Vec::new();
        for (body_name, body) in bodies {
            used.insert(body);
            let pictures =
                faces.iter().map(|(face_name, face)| Picture { name: face_name.clone(), shape: Shape::FaceComposite { body, face: *face } }).collect();
            items.push(Item { title: body_name, pictures });
        }
        used.extend(faces.iter().map(|(_, at)| *at));
        groups.push(Group { kind: kind.to_owned(), title: dir, items, shelf: Shelf::Other });
    }
    Ok((groups, used))
}

/// 动作文件（里面有图，小的不会是）。先流式判 PSB 魔数，再解析 PSB 并传播真实读错（不污染共享小 LRU）。
fn probe_motion_member(game: &Game, a: usize, i: usize) -> Result<bool> {
    let arc = game.archive(a)?;
    if arc.scheme.is_none() {
        return Ok(false);
    }
    if !crate::psb::is_psb(&game.picture_head(a, i, 64)?) {
        return Ok(false);
    }
    if let Some(metadata) = sheet::psb_metadata(game, a, i)? {
        return Ok(emote::is_motion(&metadata));
    }
    let psb = game.parse_psb(&game.picture(a, i)?).with_context(|| arc.entries.get(i).map_or_else(String::new, |e| e.name.clone()))?;
    Ok(emote::is_motion(&psb))
}

fn member_ext(game: &Game, at: (usize, usize)) -> String {
    game.archives.get(at.0).and_then(|x| x.entries.get(at.1)).map(|e| ext_of(&e.name)).unwrap_or_default()
}

/// 有图层的（PIMG、图层表）。
fn is_sheet(game: &Game, at: (usize, usize)) -> Result<bool> {
    Ok(member_ext(game, at) == "pimg" || sheet::is_table(game, at.0, at.1)?)
}

/// `cglist` 的 `ev101ab` 对应 `ev101a.pimg` 的 Ab 层；只对主场景文件启用。
fn cg_scene(member: &str) -> Option<String> {
    let low = leaf(member).to_ascii_lowercase();
    let rest = low.strip_prefix("ev")?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits < 2 || !matches!(&rest[digits..], "a" | "a_c") {
        return None;
    }
    Some(format!("ev{}", &rest[..digits]))
}

/// 游戏登记的场景变体，返回 (登记名、应显示的层、互斥层)。
/// 只有场景名、PIMG 层名、全画幅底图都能对上时才启用，避免误拆其他游戏的 PIMG。
fn named_cg_variants(pimg: &crate::pimg::Pimg, member: &str, cglist: &[Vec<String>]) -> Option<Vec<(String, Vec<String>, Vec<String>)>> {
    let scene = cg_scene(member)?;
    let full = |l: &crate::pimg::Layer| l.paints() && l.left == 0 && l.top == 0 && l.width == i64::from(pimg.width) && l.height == i64::from(pimg.height);
    let layers: HashMap<String, &crate::pimg::Layer> = pimg.layers.iter().filter(|l| l.paints()).map(|l| (l.name.to_ascii_lowercase(), l)).collect();
    let is_variant_name = |name: &str| name.len() == 2 && name.bytes().all(|b| b.is_ascii_alphabetic());
    let exclusive: Vec<String> = pimg
        .layers
        .iter()
        .filter(|l| {
            let low = l.name.to_ascii_lowercase();
            if !l.paints() || !is_variant_name(&low) {
                return false;
            }
            let base = format!("{}a", &low[..1]);
            layers.get(&base).is_some_and(|base| full(base))
        })
        .map(|l| l.name.clone())
        .collect();
    for row in cglist {
        let mut matched = Vec::new();
        for raw in row {
            let primary = raw.split('|').next().unwrap_or(raw).trim().trim_start_matches('*');
            let low = primary.to_ascii_lowercase();
            let Some(suffix) = low.strip_prefix(&scene).filter(|suffix| is_variant_name(suffix)) else { continue };
            let Some(layer) = layers.get(suffix) else { continue };
            let base_name = format!("{}a", &suffix[..1]);
            let Some(base) = layers.get(&base_name).filter(|base| full(base)) else { continue };
            // 游戏 imagediffmap.csv 的 seton 项按图层名指定：Xa 只开自身，
            // Xb… 即使覆盖整张画布，也要同时开 Xa。尺寸不能代替差分语义。
            let visible = if suffix.ends_with('a') { vec![base.name.clone()] } else { vec![base.name.clone(), layer.name.clone()] };
            matched.push((raw.clone(), visible, exclusive.clone()));
        }
        if matched.len() >= 2 {
            return Some(matched);
        }
    }
    None
}

/// cglist 中的叠加项指向另一个 PIMG。缺文件或缺层时不展示残缺的组合。
fn cg_overlay(game: &Game, cache: &Cache, raw: &str, scene: &str) -> Option<PimgOverlay> {
    let clean = raw.trim().trim_start_matches('*').to_ascii_lowercase();
    let suffix = clean.strip_prefix(&format!("{scene}_"))?;
    if suffix.len() != 2 || !suffix.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let at = game.find(&format!("{scene}_a.pimg"))?;
    let sheet = sheet::open(game, cache, at.0, at.1).ok()??;
    let pimg = &sheet.pimg;
    let full = |l: &crate::pimg::Layer| l.paints() && l.left == 0 && l.top == 0 && l.width == i64::from(pimg.width) && l.height == i64::from(pimg.height);
    let layer = pimg.layers.iter().find(|l| l.paints() && l.name.eq_ignore_ascii_case(suffix))?;
    let base = format!("{}a", &suffix[..1]);
    let base = pimg.layers.iter().find(|l| l.paints() && l.name.eq_ignore_ascii_case(&base) && full(l))?;
    let visible = if suffix.ends_with('a') { vec![base.name.clone()] } else { vec![base.name.clone(), layer.name.clone()] };
    let exclusive =
        pimg.layers.iter().filter(|l| l.paints() && l.name.len() == 2 && l.name.bytes().all(|b| b.is_ascii_alphabetic())).map(|l| l.name.clone()).collect();
    Some(PimgOverlay { at, visible, exclusive })
}

/// 游戏 `imagediffmap` 的 `seton`：一个名字只对应一组实际绘制层。
/// 预览里点亮另一张差分时，按游戏规则替换整组，而不是继续叠加旧表情。
pub(crate) struct CgSetOn {
    choices: HashMap<usize, Vec<usize>>,
    painted: Vec<usize>,
    first: usize,
    pub(crate) variants: Vec<vnab_core::browse::LayerVariant>,
}

impl CgSetOn {
    pub(crate) fn choose(&self, own: &[bool], index: usize, on: bool) -> Option<Vec<bool>> {
        if !on || own.len() <= index {
            return None;
        }
        let chosen = self.choices.get(&index)?;
        let mut out = own.to_vec();
        for &i in &self.painted {
            out[i] = false;
        }
        for &i in chosen {
            out[i] = true;
        }
        Some(out)
    }

    pub(crate) fn initial(&self, own: &[bool]) -> Vec<bool> {
        self.choose(own, self.first, true).unwrap_or_else(|| own.to_vec())
    }
}

fn cg_seton_rows(pimg: &crate::pimg::Pimg, member: &str, rows: &[Vec<String>]) -> Option<CgSetOn> {
    let stem = leaf(member).to_ascii_lowercase();
    let canonical = stem.strip_suffix("_c").unwrap_or(&stem);
    if !canonical.starts_with("ev") {
        return None;
    }
    let by_name: HashMap<String, usize> = pimg.layers.iter().enumerate().filter(|(_, l)| l.paints()).map(|(i, l)| (l.name.to_ascii_lowercase(), i)).collect();
    let mut choices = HashMap::new();
    let mut first = None;
    let mut variants = Vec::new();
    for row in rows {
        if row.len() < 4 || !row[1].eq_ignore_ascii_case(canonical) || !row[2].eq_ignore_ascii_case("seton") {
            continue;
        }
        let selected: Option<Vec<usize>> = row[3].split(':').map(|name| by_name.get(&name.trim().to_ascii_lowercase()).copied()).collect();
        let Some(selected) = selected.filter(|v| !v.is_empty()) else { continue };
        let trigger = selected[0];
        if selected.len() == 1 && first.is_none() {
            first = Some(trigger);
        }
        let mut with_parents = selected;
        for &i in with_parents.clone().iter() {
            let mut parent = pimg.parent(i);
            while let Some(p) = parent.filter(|p| !with_parents.contains(p)) {
                with_parents.push(p);
                parent = pimg.parent(p);
            }
        }
        if choices.insert(trigger, with_parents).is_none() {
            variants.push(vnab_core::browse::LayerVariant { key: row[0].clone(), label: pimg.layers[trigger].name.clone(), index: trigger });
        }
    }
    if choices.len() < 2 {
        return None;
    }
    Some(CgSetOn { choices, painted: pimg.layers.iter().enumerate().filter_map(|(i, l)| l.paints().then_some(i)).collect(), first: first?, variants })
}

pub(crate) fn cg_seton(game: &Game, pimg: &crate::pimg::Pimg, member: &str) -> Option<CgSetOn> {
    if !leaf(member).to_ascii_lowercase().starts_with("ev") {
        return None;
    }
    cg_seton_rows(pimg, member, &config_rows(game, "imagediffmap").ok()?)
}

/// 单个 PIMG 直接预览时沿用该场景在游戏 CG 表中的第一种有效显隐组合。
pub(crate) fn default_cg_own(game: &Game, pimg: &crate::pimg::Pimg, member: &str) -> Option<Vec<bool>> {
    if let Some(rule) = cg_seton(game, pimg, member) {
        return Some(rule.initial(&crate::layered::default_own(game, pimg).ok()?));
    }
    cg_scene(member)?;
    let index = load_cg_index(game);
    let (_, visible, exclusive) = named_cg_variants(pimg, member, &index.variants)?.into_iter().next()?;
    variant_own(game, pimg, &visible, &exclusive).ok()
}

fn variant_own(game: &Game, pimg: &crate::pimg::Pimg, visible: &[String], exclusive: &[String]) -> Result<Vec<bool>> {
    let mut own = crate::layered::default_own(game, pimg)?;
    let ex: HashSet<String> = exclusive.iter().map(|s| s.to_ascii_lowercase()).collect();
    let vis: HashSet<String> = visible.iter().map(|s| s.to_ascii_lowercase()).collect();
    for (idx, l) in pimg.layers.iter().enumerate() {
        if ex.contains(&l.name.to_ascii_lowercase()) {
            own[idx] = false;
        }
    }
    for (idx, l) in pimg.layers.iter().enumerate() {
        if vis.contains(&l.name.to_ascii_lowercase()) {
            own[idx] = true;
            let mut parent = pimg.parent(idx);
            let mut guard = 0usize;
            while let Some(pg) = parent.filter(|_| guard < pimg.layers.len()) {
                own[pg] = true;
                parent = pimg.parent(pg);
                guard += 1;
            }
        }
    }
    Ok(own)
}

/// 若事件 CG 的 `.pimg` 包含多张全画幅可见互斥层（如 `k01.pimg` 内的 `k01`/`k01r1`/`k01u1`…），
/// 或被 `cglist.csv` 显式列出差分组合，将其展开为多个可选差分，同时保留完整图层面板。
fn expand_cg_pimg_variants(
    game: &Game, cache: &Cache, at: (usize, usize), cglist: &[Vec<String>], metadata: Option<&crate::pimg::Pimg>,
) -> Option<Vec<Picture>> {
    let loaded = if metadata.is_none() { sheet::pimg_metadata(game, cache, at.0, at.1).ok()? } else { None };
    let pimg = metadata.or(loaded.as_ref())?;
    let member = &game.archives.get(at.0)?.entries.get(at.1)?.name;
    if let Some(variants) = named_cg_variants(pimg, member, cglist) {
        let mut out = Vec::new();
        for (name, visible, exclusive) in variants {
            let mut overlays = Vec::new();
            let mut valid = true;
            for raw in name.split('|').skip(1) {
                match cg_overlay(game, cache, raw, &cg_scene(member)?) {
                    Some(overlay) => overlays.push(overlay),
                    None => {
                        valid = false;
                        break;
                    }
                }
            }
            if valid {
                out.push(Picture { name, shape: Shape::PimgVariant { at, visible, exclusive, overlays } });
            }
        }
        return Some(out);
    }
    let w = i64::from(pimg.width);
    let h = i64::from(pimg.height);
    if w <= 0 || h <= 0 {
        return None;
    }
    let layer_names: HashSet<String> = pimg.layers.iter().filter(|l| l.paints()).map(|l| l.name.to_ascii_lowercase()).collect();
    let full_layers: Vec<String> = pimg
        .layers
        .iter()
        .enumerate()
        .filter(|(idx, l)| {
            l.paints()
                && !crate::layered::is_placeholder(pimg, *idx)
                && l.visible
                && l.left == 0
                && l.top == 0
                && l.width == w
                && l.height == h
                && !l.name.is_empty()
        })
        .map(|(_, l)| l.name.clone())
        .collect();
    let exclusive: Vec<String> = if full_layers.len() >= 2 { full_layers.clone() } else { Vec::new() };

    for row in cglist {
        let mut matched: Vec<Picture> = Vec::new();
        for raw_entry in row {
            let parts: Vec<String> = raw_entry
                .split('|')
                .filter_map(|part| {
                    let clean = part.trim().trim_start_matches('*');
                    let low = clean.to_ascii_lowercase();
                    if layer_names.contains(&low) {
                        Some(clean.to_owned())
                    } else if let Some(stripped) = low.strip_prefix("ev")
                        && layer_names.contains(stripped)
                    {
                        clean.get(2..).map(str::to_owned)
                    } else {
                        None
                    }
                })
                .collect();
            if !parts.is_empty() {
                let label = parts.join(" + ");
                let mut ex = exclusive.clone();
                if ex.is_empty() {
                    ex = row
                        .iter()
                        .filter_map(|r| {
                            let base = r.split('|').next().unwrap_or(r).trim().trim_start_matches('*');
                            let low = base.to_ascii_lowercase();
                            if layer_names.contains(&low) {
                                Some(base.to_owned())
                            } else if let Some(st) = low.strip_prefix("ev")
                                && layer_names.contains(st)
                            {
                                base.get(2..).map(str::to_owned)
                            } else {
                                None
                            }
                        })
                        .collect();
                }
                matched.push(Picture { name: label, shape: Shape::PimgVariant { at, visible: parts, exclusive: ex, overlays: Vec::new() } });
            }
        }
        if matched.len() >= 2 {
            return Some(matched);
        }
    }

    if full_layers.len() >= 2 {
        return Some(
            full_layers
                .iter()
                .map(|name| Picture {
                    name: name.clone(),
                    shape: Shape::PimgVariant { at, visible: vec![name.clone()], exclusive: full_layers.clone(), overlays: Vec::new() },
                })
                .collect(),
        );
    }
    None
}

/// 其余的图：按所在子目录归组，同页内按 `family()` 折叠差分；事件 CG 优先按 `cglist*` 行归并并展开 `.pimg` / 图层表差分；
/// 动画 CG 按 `movielist*` 场景键归并（仅用于查看器浏览展示）。
#[allow(clippy::too_many_arguments)]
fn families(
    used: &HashSet<(usize, usize)>, game: &Game, tables: &HashSet<(usize, usize)>, table_metadata: &HashMap<(usize, usize), crate::pimg::Pimg>,
    cg_index: &CgIndex, cg_movies: &HashSet<String>, is_event: bool, is_movie_cg: bool, title: &str, list: &[Listed], task: &Task,
) -> Result<Vec<Group>> {
    use rayon::prelude::*;
    let expanded_map: HashMap<(usize, usize), Vec<Picture>> = if is_event {
        let cands: Vec<(usize, usize)> =
            list.iter().filter_map(|(_, _, at)| (!used.contains(at) && (member_ext(game, *at) == "pimg" || tables.contains(at))).then_some(*at)).collect();
        let zh = vnab_core::i18n::zh();
        type ExpandedCg = ((usize, usize), Vec<Picture>);
        task.stage(tr!("整理 CG 差分", "Organizing CG variants"), cands.len() as u64);
        let found: Vec<Option<ExpandedCg>> = cands
            .par_iter()
            .map(|&at| -> Result<Option<ExpandedCg>> {
                task.check()?;
                let found = vnab_core::i18n::with_zh(zh, || {
                    let local = Cache::default();
                    Ok(expand_cg_pimg_variants(game, &local, at, &cg_index.variants, table_metadata.get(&at)).map(|pics| (at, pics)))
                });
                task.advance(1);
                found
            })
            .collect::<Result<_>>()?;
        found.into_iter().flatten().collect()
    } else {
        HashMap::new()
    };
    let mut tree: BTreeMap<String, BTreeMap<String, Vec<Picture>>> = BTreeMap::new();
    let heads: HashSet<String> = list.iter().map(|(_, n, _)| family(n)).collect();
    for (dir, name, at) in list {
        if used.contains(at) {
            continue;
        }
        let ext = member_ext(game, *at);
        if matches!(ext.as_str(), "psb" | "mtn") {
            let p = Picture { name: tr!("默认姿势", "default pose").to_owned(), shape: Shape::Emote { at: *at, play: None } };
            tree.entry(dir.clone()).or_default().insert(name.clone(), vec![p]);
            continue;
        }
        if ext == "l2d" {
            let p = Picture { name: tr!("默认姿势", "default pose").to_owned(), shape: Shape::Model { at: *at, motion: None } };
            tree.entry(dir.clone()).or_default().insert(name.clone(), vec![p]);
            continue;
        }
        if ext == "amv" {
            let key = if is_movie_cg {
                movie_scene_key(name, cg_movies)
            } else {
                let base_name = strip_movie_dash(name);
                if heads.contains(base_name) { base_name.to_owned() } else { family(base_name) }
            };
            let p = Picture { name: name.clone(), shape: Shape::Amv(at.0, at.1) };
            tree.entry(dir.clone()).or_default().entry(key).or_default().push(p);
            continue;
        }
        if is_video(&format!("x.{ext}")) {
            let key = if is_movie_cg {
                movie_scene_key(name, cg_movies)
            } else if heads.contains(name.as_str()) {
                name.clone()
            } else {
                family(name)
            };
            let p = Picture { name: name.clone(), shape: Shape::Video(at.0, at.1) };
            tree.entry(dir.clone()).or_default().entry(key).or_default().push(p);
            continue;
        }
        if let Some(asd_at) = game.find(&format!("{name}.asd")) {
            let key = if is_event && !cg_index.stem_to_group.is_empty() {
                cg_index.group_of(name).unwrap_or(name).to_owned()
            } else if heads.contains(name.as_str()) {
                name.clone()
            } else {
                family(name)
            };
            let p = Picture { name: format!("{name} (ASD)"), shape: Shape::Asd { asd: asd_at, image: *at } };
            tree.entry(dir.clone()).or_default().entry(key).or_default().push(p);
            continue;
        }
        if let Some(expanded) = expanded_map.get(at) {
            tree.entry(dir.clone()).or_default().entry(name.clone()).or_default().extend(expanded.iter().cloned());
            continue;
        }
        let p = Picture { name: name.clone(), shape: Shape::Member(at.0, at.1) };
        let key = if is_event && !cg_index.stem_to_group.is_empty() {
            cg_index.group_of(name).unwrap_or(name).to_owned()
        } else if heads.contains(name.as_str()) {
            name.clone()
        } else {
            family(name)
        };
        tree.entry(dir.clone()).or_default().entry(key).or_default().push(p);
    }
    Ok(tree
        .into_iter()
        .map(|(dir, items)| Group {
            kind: title.to_owned(),
            title: dir,
            items: items.into_iter().map(|(title, pictures)| Item { title, pictures }).collect(),
            shelf: Shelf::Other,
        })
        .collect())
}

impl Gallery for Viewer {
    /// 动态模型的动作要打开模型才知道有几个（一个包几十 MB）：没打开过的给 None，查看器在后台问 [`Gallery::variants`]。
    fn index(&self) -> Vec<GalleryGroup> {
        let opened = self.motions.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.groups
            .iter()
            .enumerate()
            .map(|(g, group)| {
                let count = |it: &Item| match it.pictures.as_slice() {
                    [Picture { shape: Shape::Model { at, .. } | Shape::Emote { at, .. }, .. }] => opened.get(at).map(|m| 1 + m.len()),
                    list if list.iter().any(|p| matches!(&p.shape, Shape::MotionSet(state) if state.has_timeline())) => None,
                    list => Some(list.len()),
                };
                let items = group.items.iter().enumerate().map(|(i, it)| GalleryItem::new(format!("{g}/{i}"), it.title.clone(), count(it))).collect();
                GalleryGroup { name: vnab_kit::gallery::group_name(&group.kind, &group.title, group.shelf), shelf: group.shelf, items }
            })
            .collect()
    }

    /// 图库照封包与 `pic\new` 建：各封包的路径、大小、修改时间、`--orig` 开关与 `pic\new` 下全部文件，加上插件的版本。
    fn stamp(&self) -> Option<String> {
        let orig = vnab_core::workplace::originals_only();
        let mut s = format!("krkr-gallery-v14 {} orig={}", env!("CARGO_PKG_VERSION"), u8::from(orig));
        for a in &self.game.archives {
            let m = std::fs::metadata(&a.path).ok()?;
            let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
            s.push_str(&format!("\n{}\t{}\t{t}\tfilter={}", a.path.display(), m.len(), a.scheme.as_ref().map_or_else(String::new, |s| s.detail())));
        }
        if !orig {
            let root = vnab_core::workplace::PIC_NEW.under(&self.game.work);
            for rel in vnab_core::workplace::files_under(&root).ok()? {
                let p = root.join(&rel);
                let m = std::fs::metadata(&p).ok()?;
                let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
                s.push_str(&format!("\nnew:{}\t{}\t{t}", rel.display(), m.len()));
            }
        }
        Some(s)
    }

    fn layered(&self, item: &str, variant: &str) -> Result<Option<vnab_core::browse::Layered>> {
        let p = self.picture(item, variant)?.2;
        let (at, own) = match &p.shape {
            Shape::Member(a, i) if is_sheet(&self.game, (*a, *i))? => ((*a, *i), None),
            Shape::Stand { at, sinfo, dress, diff, face } => {
                let sheet = sheet::open(&self.game, &self.cache, at.0, at.1)?.with_context(|| trf!("{} 不是图", "{} is not a picture", p.name))?;
                (*at, Some(sinfo.shown(&sheet.pimg, dress, diff, face)?))
            }
            Shape::PimgVariant { at, visible, exclusive, overlays } => {
                if !overlays.is_empty() {
                    return Ok(None);
                }
                let sheet = sheet::open(&self.game, &self.cache, at.0, at.1)?.with_context(|| trf!("{} 不是图", "{} is not a picture", p.name))?;
                (*at, Some(self.pimg_variant_own(&sheet.pimg, visible, exclusive)?))
            }
            _ => return Ok(None),
        };
        let Some(mut layers) = crate::layered::Layers::of_member(&self.game, at.0, at.1)? else { return Ok(None) };
        if let Some(own) = own {
            for (l, on) in layers.layers.iter_mut().zip(own) {
                l.visible = on;
            }
        }
        layers.body(None).map(Some)
    }

    fn media(&self, item: &str, variant: &str, task: &Task) -> Result<Option<GalleryMedia>> {
        task.check()?;
        let p = self.picture(item, variant)?.2;
        match &p.shape {
            Shape::Scene(scene) => {
                let (list, delay) = scene.render(&self.game, &self.cache, MOTION_SIDE, true, task)?;
                let frames: Vec<_> = list.into_iter().map(|i| Frame { delay_ms: delay, ..frame(i) }).collect();
                let steps = (0..frames.len()).map(|index| AnimStep { frame: Some(index), ticks: delay.max(1) }).collect();
                Ok(Some(GalleryMedia::Animation { frames, anim: Animation { audio: None, steps, ticks_per_second: 1000.0, looping: true, loop_from: 0 } }))
            }
            Shape::MotionSet(state) if state.has_timeline() => {
                let package = state.package(&self.game, &self.cache, task)?;
                let play = state.play(&package)?;
                let (list, delay) = package.preview_frames_with_values(&play, &state.values, MOTION_SIDE, task)?;
                let frames: Vec<_> = list.into_iter().map(|image| Frame { delay_ms: delay, ..frame(image) }).collect();
                let steps = (0..frames.len()).map(|index| AnimStep { frame: Some(index), ticks: delay.max(1) }).collect();
                Ok(Some(GalleryMedia::Animation { frames, anim: Animation { audio: None, steps, ticks_per_second: 1000.0, looping: true, loop_from: 0 } }))
            }
            Shape::Model { at, motion } => {
                let pkg = self.package(*at)?;
                let live2d =
                    Live2d { bytes: pkg.bytes_arc(), mosaic_tag: Some("mosaic".into()), mosaic_cell: live2d::MOSAIC, premultiplied: false, export_dir: None };
                Ok(Some(GalleryMedia::Live2d { live2d, motion: motion.clone() }))
            }
            Shape::Amv(a, i) => {
                let raw = self.game.picture(*a, *i)?;
                let m = crate::amv::Amv::parse(&raw)?;
                let (frames, anim) = m.preview(&raw, task)?;
                Ok(Some(GalleryMedia::Animation { frames, anim }))
            }
            Shape::Video(a, i) => Ok(Some(GalleryMedia::Video(self.movie_source(*a, *i)?))),
            Shape::Asd { asd, .. } => {
                let raw = self.game.archive(asd.0)?.read(asd.1)?;
                let dec = text::decode(&raw, self.game.encoding)?;
                let name = self.game.archive(asd.0)?.entries.get(asd.1).map(|e| e.name.clone()).unwrap_or_default();
                let (frames, anim, _) = crate::asd::load_in_game(&self.game, &dec.text, &name)?;
                Ok(Some(GalleryMedia::Animation { frames, anim }))
            }
            Shape::Emote { at, play: Some(play) } => {
                let (list, delay) = self.motion_file(*at)?.preview_frames(play, MOTION_SIDE, task)?;
                let frames: Vec<Frame> = list.into_iter().map(|i| Frame { delay_ms: delay, ..frame(i) }).collect();
                let steps: Vec<AnimStep> = (0..frames.len()).map(|idx| AnimStep { frame: Some(idx), ticks: delay.max(1) }).collect();
                let anim = Animation { audio: None, steps, ticks_per_second: 1000.0, looping: true, loop_from: 0 };
                Ok(Some(GalleryMedia::Animation { frames, anim }))
            }
            Shape::Member(a, i) if matches!(member_ext(&self.game, (*a, *i)).as_str(), "gif" | "webp" | "png" | "apng") => {
                let raw = self.game.picture(*a, *i)?;
                let frames = images::decode_frames(&raw)?;
                if frames.len() > 1 {
                    let steps: Vec<AnimStep> = frames.iter().enumerate().map(|(idx, f)| AnimStep { frame: Some(idx), ticks: f.delay_ms.max(1) }).collect();
                    let anim = Animation { audio: None, steps, ticks_per_second: 1000.0, looping: true, loop_from: 0 };
                    return Ok(Some(GalleryMedia::Animation { frames, anim }));
                }
                Ok(self.layered(item, variant)?.map(GalleryMedia::Layered))
            }
            _ => Ok(self.layered(item, variant)?.map(GalleryMedia::Layered)),
        }
    }

    fn thumb(&self, item: &str, variant: &str, max_px: u32) -> Result<Option<Frame>> {
        let p = self.picture(item, variant)?.2;
        match &p.shape {
            Shape::Scene(scene) => Ok(Some(frame(scene.still(&self.game, &self.cache, max_px, &Task::silent())?))),
            Shape::MotionSet(state) => {
                let package = state.package(&self.game, &self.cache, &Task::silent())?;
                let play = state.play(&package)?;
                Ok(Some(frame(package.still_with_values(&play, &state.values, max_px, &Task::silent())?)))
            }
            Shape::Model { at, motion } => {
                let m = motion.as_deref().map(|x| (x, 0.0));
                Ok(Some(frame(live2d::still(&*self.package(*at)?, m, max_px.max(64))?)))
            }
            Shape::Emote { at, play } => {
                let file = self.motion_file(*at)?;
                let first = || file.model.plays().into_iter().next().map(|x| x.1);
                let play = play.clone().or_else(first).context(tr!("没有画面", "nothing to draw"))?;
                Ok(Some(frame(file.still(&play, max_px.max(64), &Task::silent())?)))
            }
            Shape::Amv(a, i) => {
                let raw = self.game.picture(*a, *i)?;
                let m = crate::amv::Amv::parse(&raw)?;
                Ok(Some(m.frame(&raw, 0)?))
            }
            Shape::Video(a, i) => {
                let src = self.movie_source(*a, *i)?;
                Ok(Some(vnab_core::media::video_frame(&src, max_px)?))
            }
            Shape::Asd { .. } => Ok(Some(self.frame(&p)?)),
            _ => Ok(None),
        }
    }

    fn variants(&self, item: &str) -> Vec<(String, String)> {
        if self.face_source(item).is_some() {
            return self.face_variants(item, &BTreeMap::new());
        }
        let list = self.item(item).map(|(_, i)| self.pictures(i)).unwrap_or_default();
        list.iter()
            .enumerate()
            .filter(|(_, p)| {
                if let Shape::Scene(scene) = &p.shape {
                    return scene.valid_selection(&self.game, &self.cache);
                }
                if let Shape::MotionSet(state) = &p.shape
                    && let Some(timeline) = state.timeline.as_deref()
                    && state.problem.is_none()
                    && let Ok(package) = state.package(&self.game, &self.cache, &Task::silent())
                {
                    return crate::motion_preview::play(&package, Some(timeline)).is_ok();
                }
                true
            })
            .map(|(i, p)| (i.to_string(), p.name.clone()))
            .collect()
    }

    fn facets(&self, item: &str) -> Vec<vnab_core::engine::Facet> {
        self.face_facets(item, &BTreeMap::new())
    }

    fn facets_with(&self, item: &str, selected: &BTreeMap<String, String>) -> Vec<vnab_core::engine::Facet> {
        self.face_facets(item, selected)
    }

    fn variants_with(&self, item: &str, facets: &BTreeMap<String, String>) -> Vec<(String, String)> {
        if self.face_source(item).is_some() { self.face_variants(item, facets) } else { self.variants(item) }
    }

    fn render(&self, item: &str, variant: &str, task: &Task) -> Result<Vec<Frame>> {
        task.check()?;
        self.frames(&self.picture(item, variant)?.2, task)
    }

    fn backgrounds(&self) -> Vec<(String, String)> {
        let bg = Kind::Back.title();
        let groups = self.groups.iter().enumerate().filter(|(_, g)| g.kind == bg);
        let items = groups.flat_map(|(n, g)| g.items.iter().enumerate().map(move |(i, it)| (format!("{n}/{i}"), it)));
        items.flat_map(|(key, it)| it.pictures.iter().enumerate().map(move |(v, p)| (format!("{key}|{v}"), p.name.clone()))).collect()
    }

    fn background(&self, key: &str) -> Result<Option<Frame>> {
        let Some((item, variant)) = key.split_once('|') else { return Ok(None) };
        let Ok((_, _, p)) = self.picture(item, variant) else { return Ok(None) };
        self.frame(&p).map(Some)
    }

    fn info(&self, item: &str, variant: &str) -> Option<GalleryInfo> {
        let (g, i, p) = self.picture(item, variant).ok()?;
        if let Shape::Scene(scene) = &p.shape {
            let mut layers = Vec::new();
            for actor in &scene.source.actors {
                for f in &actor.files {
                    layers.push(GalleryLayer { name: f.path.clone(), source: self.game.archive(f.archive).ok()?.name(), ..Default::default() });
                }
            }
            for image in scene.source.view.images.values() {
                layers.push(GalleryLayer {
                    name: image.source.path.clone(),
                    source: self.game.archive(image.source.archive).ok()?.name(),
                    ..Default::default()
                });
            }
            return Some(GalleryInfo {
                group: format!("{} · {}", Self::group_title(g), i.title),
                kind: tr!("完整 CG 场景", "Full CG scene").into(),
                canvas: (scene.canvas[0], scene.canvas[1]),
                layers,
                problem: (!scene.source.view.problems.is_empty()).then(|| scene.source.view.problems.join("; ")),
                ..Default::default()
            });
        }
        if let Shape::MotionSet(state) = &p.shape {
            let layers = state
                .files
                .iter()
                .filter_map(|&(a, index)| {
                    let archive = self.game.archive(a).ok()?;
                    Some(GalleryLayer { name: archive.entry(index).ok()?.name.clone(), source: archive.name(), ..Default::default() })
                })
                .collect();
            return Some(GalleryInfo {
                group: format!("{} · {}", Self::group_title(g), i.title),
                kind: "E-mote".into(),
                frames: 1,
                layers,
                problem: state.problem.clone(),
                ..Default::default()
            });
        }
        if let Shape::Emote { at, play } = &p.shape {
            let file = self.motion_file(*at).ok()?;
            let frames = play.as_ref().map_or(1, |p| file.preview_sampling(p).1);
            let group = format!("{} · {}", Self::group_title(g), i.title);
            let kind = if emote::part::is_preview(&file.psb) { tr!("模型部件", "Model part") } else { "E-mote" };
            return Some(GalleryInfo { group, kind: kind.to_owned(), frames, ..Default::default() });
        }
        if let Shape::Model { at, motion } = &p.shape {
            let package = self.package(*at).ok()?;
            let model = package.model().ok()?;
            let [w, h] = model.moc.canvas.size.map(|v| v.max(0.0) as u32);
            let frames = motion.as_deref().and_then(|m| package.motion(m).ok()).map_or(1, |m| live2d::frame_count(&m));
            let group = format!("{} · {}", Self::group_title(g), i.title);
            return Some(GalleryInfo { group, kind: "Live2D".to_owned(), canvas: (w, h), frames, ..Default::default() });
        }
        if let Shape::Amv(a, idx) = &p.shape {
            let raw = self.game.picture(*a, *idx).ok()?;
            let m = crate::amv::Amv::parse(&raw).ok()?;
            let group = format!("{} · {}", Self::group_title(g), i.title);
            return Some(GalleryInfo {
                group,
                kind: format!("AlphaMovie · {:.2} fps", m.fps()),
                canvas: (u32::from(m.width), u32::from(m.height)),
                frames: m.len(),
                ..Default::default()
            });
        }
        if let Shape::Video(a, idx) = &p.shape {
            let group = format!("{} · {}", Self::group_title(g), i.title);
            let res = self.movie_source(*a, *idx).and_then(|s| vnab_core::media::probe_video(&s));
            let (canvas, kind, problem) = match res {
                Ok(v) => ((v.width, v.height), format!("{} · {:.2} fps · {:.1} s", tr!("影片", "Video"), v.fps, v.seconds), None),
                Err(e) => ((0, 0), tr!("影片", "Video").to_owned(), Some(format!("{e:#}"))),
            };
            return Some(GalleryInfo { group, kind, canvas, frames: 1, problem, ..Default::default() });
        }
        if let Shape::Asd { asd, image } = &p.shape {
            let group = format!("{} · {}", Self::group_title(g), i.title);
            let parsed_res = self
                .game
                .archive(asd.0)
                .and_then(|arc| arc.read(asd.1))
                .and_then(|raw| text::decode(&raw, self.game.encoding))
                .map(|dec| crate::asd::parse(&dec.text));
            let parsed = match parsed_res {
                Ok(p) => p,
                Err(e) => return Some(GalleryInfo { group, kind: "KAG ASD".to_owned(), frames: 1, problem: Some(format!("{e:#}")), ..Default::default() }),
            };
            let (canvas, problem) = match parsed.initial_clip {
                Some((_, _, w, h)) => ((w, h), None),
                None => match self.game.picture_head(image.0, image.1, 4096) {
                    Ok(head) => (images::size(&head).unwrap_or((0, 0)), None),
                    Err(e) => ((0, 0), Some(format!("{e:#}"))),
                },
            };
            return Some(GalleryInfo {
                group,
                kind: if parsed.looping { "KAG ASD · Loop".to_owned() } else { "KAG ASD".to_owned() },
                canvas,
                frames: parsed.ops.len().max(1),
                problem,
                ..Default::default()
            });
        }
        let group = format!("{} · {}", Self::group_title(g), i.title);
        // 拼不出来的（缺图、图层表坏了）：写明原因，查看器按“隐藏无法合成的图”处理。
        let plan = match self.plan(&p) {
            Ok(plan) => plan,
            Err(e) => return Some(GalleryInfo { group, kind: g.kind.clone(), frames: 1, problem: Some(format!("{e:#}")), ..Default::default() }),
        };
        let int = |v: i64| i32::try_from(v).unwrap_or(0);
        let layers = plan.parts.iter().map(|x| {
            // `.dpak` 的资源：用引用它的 `.dref` 做标签（键是图自己的名字，常是一串十六进制）。
            let (label, note) = match compose::dpak_label(&self.game, x) {
                Ok(l) => l.unwrap_or_default(),
                Err(e) => (String::new(), format!("{e:#}")),
            };
            GalleryLayer {
                name: leaf(&x.name).to_owned(),
                offset: (int(x.left), int(x.top)),
                size: x.size,
                label,
                note,
                source: compose::source(&self.game, x),
            }
        });
        let empty_selection = matches!(&p.shape, Shape::Stand { sinfo, .. } if sinfo.default_grouped_face().is_some());
        let problem = (plan.parts.is_empty() && !empty_selection).then(|| {
            tr!(
                "没有可显示的像素：显示着的层都是占位图层（文件里只有位置和大小，没有像素），由游戏运行时在这些位置绘制",
                "Nothing to show: every visible layer is a placeholder (only a position and a size, no pixels); the game draws into them at run time"
            )
            .to_owned()
        });
        Some(GalleryInfo { group, kind: g.kind.clone(), canvas: (plan.width, plan.height), frames: 1, layers: layers.collect(), problem })
    }

    fn layer_image(&self, item: &str, variant: &str, layer: usize) -> Result<Option<Frame>> {
        let picture = self.picture(item, variant)?.2;
        if matches!(picture.shape, Shape::Model { .. } | Shape::Emote { .. }) {
            return Ok(None);
        }
        let plan = self.plan(&picture)?;
        let Some(part) = plan.parts.get(layer) else { return Ok(None) };
        let one = Plan { parts: vec![part.clone()], ..plan };
        Ok(Some(frame(compose::render(&self.game, &self.cache, &one)?)))
    }

    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        self.export_with(items, out, &GalleryExport::default(), task)
    }

    fn export_with(&self, items: &[(String, String)], out: &Path, options: &GalleryExport, task: &Task) -> Result<usize> {
        use rayon::prelude::*;
        let mut targets: Vec<(String, std::path::PathBuf)> = Vec::with_capacity(items.len());
        for (item, variant) in items {
            if let Ok((g, i, p)) = self.picture(item, variant) {
                let base = [g.kind.as_str(), &g.title, &i.title, &p.name].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join("/");
                targets.push((base.clone(), crate::cmd::member_path(out, &base)?));
            }
        }
        crate::cmd::unique_paths(targets.iter().map(|(n, p)| (n.as_str(), p.as_path())))?;
        task.stage(tr!("导出", "Export"), items.len() as u64);
        let zh = vnab_core::i18n::zh();
        let counts: Vec<usize> = items
            .par_iter()
            .map(|(item, variant)| -> Result<usize> {
                vnab_core::i18n::with_zh(zh, || {
                    let done = task.each(format!("{item} {variant}"), || -> Result<()> {
                        let (g, i, p) = self.picture(item, variant)?;
                        let list = self.frames(&p, task)?;
                        let many = list.len() > 1;
                        for (k, f) in list.into_iter().enumerate() {
                            let f = match &options.background {
                                Some(bg) => over_background(&f, bg)?,
                                None if options.trim && !many => trimmed(&f)?,
                                None => f,
                            };
                            let png = images::to_png(&Image { width: f.width, height: f.height, rgba: f.pixels })?;
                            // 动画是一个文件夹的各帧。
                            let file = if many { format!("{}/{k:04}.png", p.name) } else { format!("{}.png", p.name) };
                            let name = [g.kind.as_str(), &g.title, &i.title, &file].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join("/");
                            fsx::write(&crate::cmd::member_path(out, &name)?, &png)?;
                        }
                        Ok(())
                    })?;
                    task.advance(1);
                    Ok(usize::from(done.is_some()))
                })
            })
            .collect::<Result<_>>()?;
        let n: usize = counts.into_iter().sum();
        task.end_quiet();
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standing_storage_aliases_preserve_source_scope_and_explicit_categories() {
        for (archive, path, expected) in [
            ("stimage", "0/st10_s0_1_1.tlg", (Kind::Stand, "0")),
            ("STIMAGE_2", "1/pose.tlg", (Kind::Stand, "1")),
            ("patch", "stimage/0/pose.tlg", (Kind::Stand, "0")),
            ("patch", "StImage_1/hero/pose.tlg", (Kind::Stand, "hero")),
            ("fgimage", "pose.png", (Kind::Stand, "")),
            ("stimage", "bgimage/room.png", (Kind::Back, "")),
            ("stimage", "evimage/scene.png", (Kind::Event, "")),
            ("patch", "pose.tlg", (Kind::Other, "")),
            ("stimages", "0/pose.tlg", (Kind::Other, "0")),
            ("stimagebackup", "pose.tlg", (Kind::Other, "")),
        ] {
            let got = storage_place(archive, path);
            assert_eq!(got, (expected.0, expected.1.to_owned()), "{archive}>{path}");
        }
        assert_eq!(Kind::of("stimage").shelf(), Shelf::Sprite);
        assert_eq!(Kind::of("bgimage").shelf(), Shelf::Other);
    }

    #[test]
    fn animation_rest_defaults_follow_declared_patterns_and_skip_conflicts() {
        let dir = crate::samples::TempDir::new("stand-rest-defaults");
        let source = br#"%["actions"=>%[
            "a"=>%["$eyeb"=>%["handler"=>"RandomFlipAction","pattern"=>"eye"]],
            "b"=>%["$mouth"=>%["handler"=>"FlipAction","pattern"=>"lip"]],
            "c"=>%["$conflict"=>%["handler"=>"FlipAction","pattern"=>"eye"]],
            "d"=>%["$conflict"=>%["handler"=>"FlipAction","pattern"=>"lip"]],
            "e"=>%["$fixed"=>%["handler"=>"FlipAction","pattern"=>"2,2,2"]]
        ]]"#;
        crate::xp3::tests::create(&[("envinit.tjs", source, false)], &crate::keys::Scheme::Plain, &dir.0.join("data.xp3"));
        let game = Game::open(Some(dir.0.clone()), None).unwrap();
        assert_eq!(stand_action_defaults(&game).unwrap(), BTreeMap::from([("eyeb".into(), 2), ("mouth".into(), 0), ("fixed".into(), 2)]));
    }

    #[test]
    fn full_scene_cache_preserves_shared_layout_and_exclusive_choices() {
        use crate::motion_catalog::{Actor, CgScene};
        let mut source = CgScene {
            actors: vec![
                Actor { person: "first".into(), timeline: Some("initial".into()), timelines: vec!["smile".into(), "surprise".into()], ..Actor::default() },
                Actor { person: "second".into(), timeline: Some("idle".into()), ..Actor::default() },
            ],
            ..CgScene::default()
        };
        source.view.camera.x = 120.0;
        let base = crate::motion_scene::Scene { source: Arc::new(source), canvas: [1280, 720], raw_pixels: false, selection: None };
        let mut smile = base.clone();
        smile.selection = Some((0, "smile".into()));
        let mut surprise = base.clone();
        surprise.selection = Some((0, "surprise".into()));
        surprise.raw_pixels = true;
        let groups = vec![Group {
            kind: "CG".into(),
            title: "scene".into(),
            shelf: Shelf::Cg,
            items: vec![Item {
                title: "cg1".into(),
                pictures: [base, smile, surprise]
                    .into_iter()
                    .enumerate()
                    .map(|(i, scene)| Picture { name: i.to_string(), shape: Shape::Scene(Box::new(scene)) })
                    .collect(),
            }],
        }];
        let cached = ViewerCache::from_groups(&groups);
        assert_eq!(cached.scenes.len(), 1);
        let groups = ViewerCache::from_bytes(&cached.to_bytes().unwrap()).unwrap().into_groups().unwrap();
        let scenes: Vec<_> = groups[0].items[0]
            .pictures
            .iter()
            .map(|p| {
                let Shape::Scene(scene) = &p.shape else { panic!("lost full-scene cache entry") };
                scene
            })
            .collect();
        assert!(scenes[0].selection.is_none() && !scenes[0].raw_pixels);
        assert_eq!(scenes[1].selection, Some((0, "smile".into())));
        assert_eq!(scenes[2].selection, Some((0, "surprise".into())));
        assert!(scenes[2].raw_pixels);
        for scene in &scenes {
            assert!(Arc::ptr_eq(&scenes[0].source, &scene.source));
            assert_eq!(scene.canvas, [1280, 720]);
            assert_eq!(scene.source.view.camera.x, 120.0);
            assert_eq!(scene.source.actors[0].timeline.as_deref(), Some("initial"));
            assert_eq!(scene.source.actors[1].timeline.as_deref(), Some("idle"));
        }
    }

    #[test]
    fn declared_motion_variants_replace_presets_without_stacking() {
        use crate::motion_catalog::{Catalog, Entry, MemberRef, Source, Variant};
        let files = vec![MemberRef { archive: 0, index: 1, path: "head.psb".into() }, MemberRef { archive: 0, index: 2, path: "uniform.psb".into() }];
        let catalog = Catalog {
            entries: vec![Entry {
                title: "uniform".into(),
                group: "actor".into(),
                person: Some("actor".into()),
                dress: Some("uniform".into()),
                pose: None,
                files,
                values: BTreeMap::from([("hat".into(), 1.0)]),
                variants: vec![
                    Variant { label: "smile".into(), values: BTreeMap::from([("mouth".into(), 10.0)]), ..Variant::default() },
                    Variant { label: "surprise".into(), values: BTreeMap::from([("eye".into(), 20.0)]), ..Variant::default() },
                ],
                shelf: Shelf::Sprite,
                problem: Vec::new(),
                scene: None,
                timeline: None,
                source: Source { definition: None, line: None },
            }],
            problems: Vec::new(),
        };
        let (groups, used) = motion_groups(&catalog, None);
        let pictures = &groups[0].items[0].pictures;
        assert_eq!(pictures.len(), 3);
        assert_eq!(used.len(), 2);
        let states: Vec<_> = pictures
            .iter()
            .map(|p| {
                let Shape::MotionSet(state) = &p.shape else { panic!() };
                state
            })
            .collect();
        assert_eq!(states[0].values.len(), 1);
        assert_eq!(states[1].values.get("mouth"), Some(&10.0));
        assert!(!states[2].values.contains_key("mouth"));
        assert_eq!(states[2].values.get("eye"), Some(&20.0));
        assert!(states.iter().all(|s| s.files == [(0, 1), (0, 2)] && s.values.get("hat") == Some(&1.0)));
    }
    use crate::game::tests::make;

    #[test]
    fn riddle_joker_cglist_selects_only_registered_layers() {
        use crate::pimg::{Layer, Pimg};
        let layer = |name: String, full: bool| Layer {
            id: 0,
            name,
            left: 0,
            top: 0,
            width: if full { 1920 } else { 200 },
            height: if full { 1080 } else { 100 },
            opacity: 255,
            visible: true,
            kind: 0,
            blend: 2,
            group: None,
            image: 0,
            resource: Some("test".into()),
            same_image: None,
            diff: Vec::new(),
            extra: Vec::new(),
        };
        let layers = (b'A'..=b'C')
            .flat_map(|group| {
                (b'a'..=b'o').map(move |diff| layer(format!("{}{}", group as char, diff as char), diff == b'a' || (group == b'A' && diff == b'f')))
            })
            .collect();
        let pimg = Pimg { width: 1920, height: 1080, layers, extra: Vec::new(), unused: Vec::new(), skipped: Vec::new() };
        let row: Vec<String> =
            (b'a'..=b'c').flat_map(|group| (b'a'..=b'o').map(move |diff| format!("ev101{group}{diff}", group = group as char, diff = diff as char))).collect();
        let variants = named_cg_variants(&pimg, "evimage.xp3>ev101a.pimg", &[row]).unwrap();
        assert_eq!(variants.len(), 45);
        assert_eq!(variants[0].1, vec!["Aa".to_owned()]);
        assert_eq!(variants[1].1, vec!["Aa".to_owned(), "Ab".to_owned()]);
        // 实际 ev110af 的 Af 是全画幅，但 imagediffmap 仍指定 Af:Aa。
        assert_eq!(variants[5].1, vec!["Aa".to_owned(), "Af".to_owned()]);
        assert_eq!(variants[15].1, vec!["Ba".to_owned()]);
        assert_eq!(variants[16].1, vec!["Ba".to_owned(), "Bb".to_owned()]);
        assert_eq!(variants[30].1, vec!["Ca".to_owned()]);
        assert_eq!(variants[0].2.len(), 45);
        let sample = make("riddle-cg-layers");
        let game = Game::open(Some(sample.0.clone()), None).unwrap();
        let own = variant_own(&game, &pimg, &variants[1].1, &variants[1].2).unwrap();
        assert_eq!(own.iter().filter(|&&on| on).count(), 2);
        assert!(own[0] && own[1] && !own[2] && !own[15]);
        let other = variant_own(&game, &pimg, &variants[15].1, &variants[15].2).unwrap();
        assert_eq!(other.iter().filter(|&&on| on).count(), 1);
        assert!(other[15] && !other[0]);
        assert!(named_cg_variants(&pimg, "ev101b.pimg", &[variants.iter().map(|v| v.0.clone()).collect()]).is_none());
        assert_eq!(cg_scene("ev102a_c.pimg").as_deref(), Some("ev102"));
        assert_eq!(cg_scene("ev501_a.pimg"), None);
    }

    #[test]
    fn riddle_joker_seton_preview_replaces_faces_and_restores_base() {
        use crate::pimg::{Layer, Pimg};
        let layer = |name: &str, visible: bool| Layer {
            id: 0,
            name: name.to_owned(),
            left: 0,
            top: 0,
            width: 4,
            height: 4,
            opacity: 255,
            visible,
            kind: 0,
            blend: 13,
            group: None,
            image: 0,
            resource: Some("test".into()),
            same_image: None,
            diff: Vec::new(),
            extra: Vec::new(),
        };
        let pimg = Pimg {
            width: 4,
            height: 4,
            layers: vec![layer("Dh", false), layer("Da", false), layer("Ab", true), layer("Aa", true)],
            extra: Vec::new(),
            unused: Vec::new(),
            skipped: Vec::new(),
        };
        let rows: Vec<Vec<String>> = ["ev603aa,ev603a,seton,Aa", "ev603ab,ev603a,seton,Ab:Aa", "ev603da,ev603a,seton,Da", "ev603dh,ev603a,seton,Dh:Da"]
            .iter()
            .map(|row| row.split(',').map(str::to_owned).collect())
            .collect();
        let rule = cg_seton_rows(&pimg, "ev603a.pimg", &rows).unwrap();
        assert_eq!(rule.variants.iter().map(|v| v.label.as_str()).collect::<Vec<_>>(), ["Aa", "Ab", "Da", "Dh"]);
        let first = rule.initial(&[false, false, true, true]);
        assert_eq!(first, [false, false, false, true]);
        assert_eq!(rule.choose(&first, 0, true).unwrap(), [true, true, false, false]);
        assert!(rule.choose(&first, 0, false).is_none());

        let patch = Pimg { layers: vec![layer("Ac", true), layer("Ab", true), layer("Aa", false)], ..pimg };
        let patch_rows: Vec<Vec<String>> = ["ev501_aa,ev501_a,seton,Aa", "ev501_ab,ev501_a,seton,Ab:Aa", "ev501_ac,ev501_a,seton,Ac:Aa"]
            .iter()
            .map(|row| row.split(',').map(str::to_owned).collect())
            .collect();
        let rule = cg_seton_rows(&patch, "ev501_a_c.pimg", &patch_rows).unwrap();
        assert_eq!(rule.variants.iter().map(|v| v.key.as_str()).collect::<Vec<_>>(), ["ev501_aa", "ev501_ab", "ev501_ac"]);
        assert_eq!(rule.initial(&[true, true, false]), [false, false, true]);
        assert_eq!(rule.choose(&[false, false, true], 0, true).unwrap(), [true, false, true]);
    }

    #[test]
    fn cg_variants_reuse_probed_structure() {
        let dir = crate::samples::TempDir::new("cg-table-reuse");
        let text = "#layer_type\tname\tleft\ttop\twidth\theight\ttype\topacity\tvisible\tlayer_id\n\t\t\t\t4\t4\n0\tAa\t0\t0\t4\t4\t0\t255\t1\t1\n0\tBa\t0\t0\t4\t4\t0\t255\t1\t2\n";
        crate::xp3::tests::create(
            &[("ev101a.txt", text.as_bytes(), false), ("ev102a.txt", b"not a layer table", false)],
            &crate::keys::Scheme::Plain,
            &dir.0.join("data.xp3"),
        );
        let game = Game::open(Some(dir.0.clone()), None).unwrap();
        let at = game.find("ev101a.txt").unwrap();
        let table = sheet::probe_table(&game, at.0, at.1).unwrap().unwrap();
        let cache = Cache::default();
        let original = expand_cg_pimg_variants(&game, &cache, at, &[], None).unwrap();
        assert_eq!(original.len(), 2);
        // A supplied structure is used directly, rather than reparsing the member.
        let other = game.find("ev102a.txt").unwrap();
        assert!(expand_cg_pimg_variants(&game, &cache, other, &[], None).is_none());
        let reused = expand_cg_pimg_variants(&game, &cache, other, &[], Some(&table)).unwrap();
        assert_eq!(original.iter().map(|p| &p.name).collect::<Vec<_>>(), reused.iter().map(|p| &p.name).collect::<Vec<_>>());
        for picture in reused {
            let Shape::PimgVariant { visible, exclusive, .. } = picture.shape else { panic!() };
            assert_eq!(visible.len(), 1);
            assert_eq!(exclusive.len(), 2);
        }
    }

    #[test]
    fn groups_from_folders_and_definitions() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let was = crate::i18n::zh();
        crate::i18n::set_zh(true);
        let t = make("viewer");
        let g = Arc::new(Game::open(Some(t.0.clone()), None).unwrap());
        let v = Viewer::new(&g).unwrap();
        let index = v.index();
        type Row<'a> = (&'a str, Shelf, Vec<(&'a str, Option<usize>)>);
        let shown: Vec<Row> = index.iter().map(|g| (g.name.as_str(), g.shelf, g.items.iter().map(|x| (x.label.as_str(), x.count)).collect())).collect();
        // 页签写着页名：同页内按 family() 折叠差分，不跨页签硬猜 patch/ev02 归属。
        assert_eq!(
            shown,
            [
                ("花子", Shelf::Sprite, vec![("ch_a · 制服 · 基本", Some(2)), ("ch_a · 裸 · 基本", Some(2))]),
                ("立绘", Shelf::Sprite, vec![("st01", Some(2))]),
                ("CG", Shelf::Cg, vec![("ev", Some(1))]),
                ("背景", Shelf::Other, vec![("room", Some(1))]),
                ("data/image", Shelf::Other, vec![("btn", Some(1))]),
                ("patch", Shelf::Other, vec![("ev", Some(1))]),
            ]
        );
        let key = &index[0].items[1].key;
        assert_eq!(v.variants(key).iter().map(|x| x.1.as_str()).collect::<Vec<_>>(), ["笑", "怒"]);
        assert_eq!(v.render(key, "1", &Task::silent()).unwrap()[0].pixels[..4], [2, 2, 2, 255]);
        let info = v.info(key, "1").unwrap();
        assert_eq!((info.canvas, info.layers.len(), info.layers[0].source.as_str()), ((2, 2), 2, "data.xp3\\fgimage\\ch_a.pimg : 4.tlg"));
        assert_eq!(v.layer_image(key, "1", 0).unwrap().unwrap().pixels[..4], [4, 4, 4, 255]);
        assert!(v.layer_image(key, "1", 9).unwrap().is_none());
        let bg = v.backgrounds();
        assert_eq!(bg.len(), 1);
        assert!(v.background(&bg[0].0).unwrap().is_some() && v.background("nope").unwrap().is_none());
        assert!(index.iter().any(|g| g.shelf == Shelf::Other));
        // 分层的立绘给图层面板：默认显示照立绘定义，合成图和渲染的一样。
        let l = v.layered(key, "1").unwrap().unwrap();
        assert_eq!(l.composite.pixels, v.render(key, "1", &Task::silent()).unwrap()[0].pixels);
        assert!(v.stamp().is_some_and(|s| s.contains("data.xp3")));
        let out = vnab_core::workplace::gallery(vnab_core::engine::Shelf::Sprite).under(&g.work);
        assert_eq!(v.export(&[(key.clone(), "1".into())], &out, &Task::silent()).unwrap(), 1);
        assert!(out.join("立绘").join("花子").join("ch_a · 裸 · 基本").join("怒.png").is_file());
        // 二次构建命中磁盘缓存：分组、变体与渲染完全一致；取消的任务立即中止。
        let v_cached = Viewer::new_task(&g, &Task::silent()).unwrap();
        assert_eq!(v_cached.index(), index);
        assert_eq!(v_cached.variants(key), v.variants(key));
        assert_eq!(v_cached.render(key, "1", &Task::silent()).unwrap()[0].pixels[..4], [2, 2, 2, 255]);
        let cancelled = Task::silent();
        cancelled.cancel();
        let err = Viewer::new_task(&g, &cancelled).err().expect("cancelled task must fail");
        assert!(vnab_core::task::is_cancelled(&err), "{err:#}");
        crate::i18n::set_zh(was);
    }

    #[test]
    fn non_traditional_patches_vfs_leaf_and_append_configs() {
        assert_eq!(leaf("fgimage.xp3>cha001.stand"), "cha001");
        assert_eq!(leaf("adult.xp3>かぐや_1006.tlg"), "かぐや_1006");
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let was = crate::i18n::zh();
        crate::i18n::set_zh(true);
        let dir = crate::samples::TempDir::new("viewer-patch-audit");
        let px = crate::images::to_png(&Image { width: 2, height: 2, rgba: [10, 20, 30, 255].repeat(4) }).unwrap();
        let startup = b"Storages.addAutoPath(\"fgimage.xp3>\");\nStorages.addAutoPath(\"bgimage/\");\nStorages.addAutoPath(\"censored1.xp3>\");\nStorages.addAutoPath(\"uncensored1.xp3>\");\nStorages.addAutoPath(\"adult.xp3>\");\n";
        let charlist = "英玲奈,cha001.stand\r\n".as_bytes();
        let cglist = b":,a\r\nthum_a01, eva01, eva01r1\r\n";
        let cglist_1 = b":,b\r\nthum_b60, evb60\r\n";
        let movielist_1 = b"anime_b60, animation_1*021_40, @sc\r\n";
        let stand = b"[%[\"name\"=>\"base\",\"filename\"=>\"ch01\"]]";
        let sinfo = "dress\t裸\tdiff\t基本\t体\nface\t笑\t体\n".as_bytes();
        let txt_table = "#layer_type\tname\tleft\ttop\twidth\theight\ttype\topacity\tvisible\tlayer_id\tgroup_layer_id\n\t\t\t\t2\t2\n0\t体\t0\t0\t2\t2\t13\t255\t1\t10\t\n".as_bytes();
        let dref_censored = b"a01.png\r\n";
        crate::xp3::tests::create(
            &[("startup.tjs", startup, false), ("main/charlist.csv", charlist, false), ("main/cglist.csv", cglist, false), ("bgimage/bg08.png", &px, false)],
            &crate::keys::Scheme::Plain,
            &dir.0.join("data.xp3"),
        );
        crate::xp3::tests::create(
            &[("cha001.stand", stand, false), ("ch01.sinfo", sinfo, false), ("ch01.txt", txt_table, false), ("ch01_10.png", &px, false)],
            &crate::keys::Scheme::Plain,
            &dir.0.join("fgimage.xp3"),
        );
        crate::xp3::tests::create(&[("a01.dref", dref_censored, false)], &crate::keys::Scheme::Plain, &dir.0.join("censored1.xp3"));
        crate::xp3::tests::create(&[("a01.png", &px, false), ("thum_a01.png", &px, false)], &crate::keys::Scheme::Plain, &dir.0.join("uncensored1.xp3"));
        crate::xp3::tests::create(
            &[
                ("cglist_1.csv", cglist_1, false),
                ("movielist_1.csv", movielist_1, false),
                ("ch01_10.tlg", &px, false),
                ("b60.png", &px, false),
                ("ubg08.png", &px, false),
                ("mv021_40h.mpg", b"\x00\x00\x01\xBA", false),
            ],
            &crate::keys::Scheme::Plain,
            &dir.0.join("adult.xp3"),
        );
        let g = Arc::new(Game::open(Some(dir.0.clone()), None).unwrap());
        let v = Viewer::new(&g).unwrap();
        let idx = v.index();
        // 1) fgimage.xp3>cha001.stand 正确映射到人名“英玲奈”，且 adult.xp3>ch01_10.tlg 不会泄漏为裸立绘。
        let sprites: Vec<&str> = idx.iter().filter(|gr| gr.shelf == Shelf::Sprite).map(|gr| gr.name.as_str()).collect();
        assert_eq!(sprites, ["英玲奈"]);
        // 2) cglist 登记的 a01 / b60 归入 CG 且跨扩展名去重；movielist 登记的 mv021_40h.mpg 归入动画 CG。
        let cg = idx.iter().find(|gr| gr.shelf == Shelf::Cg && gr.name == "CG").expect("CG group");
        let cg_pics: usize = cg.items.iter().map(|it| it.count.unwrap_or(0)).sum();
        assert_eq!(cg_pics, 2, "expected deduplicated a01 + b60: {:#?}", cg.items);
        assert!(idx.iter().any(|gr| gr.shelf == Shelf::Cg && gr.name == "动画 CG"));
        // 3) 仅 bgimage/bg08 归入背景；未登记的 ubg08 与缩略图 thum_a01 均留在 Other 且无重复分组。
        let bg = idx.iter().find(|gr| gr.name == "背景").expect("background group");
        let bg_pics: usize = bg.items.iter().map(|it| it.count.unwrap_or(0)).sum();
        assert_eq!(bg_pics, 1, "expected only bgimage/bg08: {:#?}", bg.items);
        let other_names: Vec<&str> = idx.iter().filter(|gr| gr.shelf == Shelf::Other).map(|gr| gr.name.as_str()).collect();
        let unique_other: HashSet<&str> = other_names.iter().copied().collect();
        assert_eq!(other_names.len(), unique_other.len(), "duplicate Other groups: {other_names:?}");
        // 4) movielist 按配置表场景键归并，不把 mv_h02 / mv_x02 揉进 `mv` 组。
        let mv_keys: HashSet<String> = ["mv_a01", "mv_h02", "mv_x02", "006"].into_iter().map(str::to_owned).collect();
        assert_eq!(movie_scene_key("mv_x02r1-30", &mv_keys), "mv_x02");
        assert_eq!(movie_scene_key("mv_h02r2", &mv_keys), "mv_h02");
        assert_eq!(movie_scene_key("mv_a01r5-30", &mv_keys), "mv_a01");
        assert_eq!(movie_scene_key("mv_a01r6h", &mv_keys), "mv_a01");
        assert_eq!(movie_scene_key("mv006_05_03h", &mv_keys), "mv006_05");
        assert_eq!(movie_scene_key("mv_unlisted_01-30", &mv_keys), "mv_unlisted_01");
        crate::i18n::set_zh(was);
    }
}

#[cfg(test)]
mod samples {
    use super::*;
    use rayon::prelude::*;
    use std::time::Instant;

    /// 样本：查看器打开要等的（分组）和后台取的（各组的图、图层名、问题）各用多久；旧的做法（打开时逐组列出变体）对照。
    /// 游戏是主窗口已经打开的，不算在里面。`KRKR_VIEWER_GAMES` 用 `;` 隔开给游戏目录。
    #[test]
    #[ignore = "需要样本游戏"]
    fn opening_time() {
        let dirs = std::env::var("KRKR_VIEWER_GAMES").unwrap_or_default();
        for dir in dirs.split(';').filter(|d| !d.is_empty()) {
            let t = crate::samples::TempDir::new("viewer-time");
            let g = Arc::new(Game::open(Some(dir.into()), Some(t.0.clone())).unwrap());
            let at = Instant::now();
            let v = Viewer::new(&g).unwrap();
            let index = v.index();
            let grouping = at.elapsed();
            let items: Vec<(String, bool)> = index.iter().flat_map(|c| c.items.iter().map(|i| (i.key.clone(), i.count.is_some()))).collect();
            let at = Instant::now();
            let n: usize = items
                .par_iter()
                .map(|(k, counted)| {
                    let vs = v.variants(k);
                    if *counted {
                        vs.iter().for_each(|(x, _)| drop(v.info(k, x)));
                    }
                    vs.len()
                })
                .sum();
            let details = at.elapsed();
            let fresh = Viewer::new(&g).unwrap();
            let at = Instant::now();
            let old: usize = items.iter().map(|(k, _)| fresh.variants(k).len()).sum();
            let sequential = at.elapsed();
            println!("{dir}: 分组 {} 组 {grouping:.2?}；后台详情 {n} 张 {details:.2?}；逐组列变体（旧） {old} 张 {sequential:.2?}", items.len());
        }
    }
}

#[cfg(test)]
#[path = "../test/samples_cafestella.rs"]
mod cafestella_tests;

#[cfg(test)]
#[path = "../test/samples_kugayama.rs"]
mod samples_kugayama;
