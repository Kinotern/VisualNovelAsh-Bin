//! Live2D Cubism：`model3.json` 和它指的 moc3、贴图、动作、表情（exp3）、姿势（pose3）、用户数据（userdata3）。
//!
//! 规范以外的东西（哪个 UserData 值表示马赛克、贴图预乘了没有、清单里的贴图名对应包里哪个文件）是加载模型的
//! 引擎的约定，由引擎插件传进来（[`Conventions`]、[`Model::load_textures`] 的取文件函数），这里不猜。
//! `model3.json` 写了的引用必须读得到、解得开；动作里看不懂的目标报错，看不懂的 UserData 照原样画并记入 [`Model::notes`]。
//!
//! 这里的 [`Model`] 是求值、绘制、骨架几何分析用的（预览、查看器）。解析与修改：moc3 逐段无损读写 [`raw`]、
//! moc3 ⇄ TOML [`moc3_toml`]、JSON [`json`] / [`json_toml`]、包 [`package`]、信息流 [`flow`]、工作目录里的流程 [`work`]。

pub mod expression;
pub mod flow;
pub mod json;
pub mod json_toml;
pub mod moc3;
pub mod moc3_toml;
pub mod model;
pub mod motion;
pub mod package;
pub mod raw;
pub mod work;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use serde::Deserialize;
use vnab_core::trf;

use crate::raster::{self, Blend, Draw};
use crate::texture::{self, Image, Texture};
pub use expression::{Expression, ExpressionBlend, ExpressionParam};
use moc3::Moc3;
use model::Pose;
use motion::{Motion, Target};

/// `model3.json` 清单结构。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Model3 {
    #[serde(default)]
    version: Option<u32>,
    file_references: References,
    #[serde(default)]
    groups: Vec<Group>,
    #[serde(default)]
    hit_areas: Vec<HitArea>,
    #[serde(default)]
    layout: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct References {
    moc: String,
    #[serde(default)]
    textures: Vec<String>,
    #[serde(default)]
    physics: Option<String>,
    #[serde(default)]
    pose: Option<String>,
    #[serde(default)]
    display_info: Option<String>,
    #[serde(default)]
    user_data: Option<String>,
    #[serde(default)]
    expressions: Vec<ExpressionFile>,
    #[serde(default)]
    motions: BTreeMap<String, Vec<MotionFile>>,
}

/// 参数组（`EyeBlink`、`LipSync`：动作里 `Model` 目标的曲线作用在这些参数上）。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Group {
    target: String,
    name: String,
    #[serde(default)]
    ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct HitArea {
    id: String,
    name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ExpressionFile {
    name: String,
    file: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct MotionFile {
    file: String,
    #[serde(default)]
    sound: Option<String>,
    #[serde(default)]
    fade_in_time: Option<f32>,
    #[serde(default)]
    fade_out_time: Option<f32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UserData {
    #[serde(default)]
    user_data: Vec<UserDataNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UserDataNode {
    target: String,
    id: String,
    value: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PoseFile {
    #[serde(default)]
    r#type: Option<String>,
    #[serde(default)]
    fade_in_time: Option<f32>,
    #[serde(default)]
    groups: Vec<Vec<PoseNode>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PoseNode {
    id: String,
    /// 跟着这个部件一起显示 / 隐藏的部件。
    #[serde(default)]
    link: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PhysicsFile {
    #[serde(default)]
    version: Option<u32>,
    #[serde(default)]
    meta: Option<PhysicsMetaFile>,
    #[serde(default)]
    physics_settings: Vec<PhysicsSettingFile>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PhysicsMetaFile {
    #[serde(default)]
    physics_setting_count: Option<u32>,
    #[serde(default)]
    total_input_count: Option<u32>,
    #[serde(default)]
    total_output_count: Option<u32>,
    #[serde(default)]
    vertex_count: Option<u32>,
    #[serde(default)]
    fps: Option<f32>,
    #[serde(default)]
    effective_forces: Option<PhysicsForcesFile>,
    #[serde(default)]
    physics_dictionary: Vec<PhysicsDictEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PhysicsForcesFile {
    #[serde(default)]
    gravity: Option<Vec2File>,
    #[serde(default)]
    wind: Option<Vec2File>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Vec2File {
    #[serde(default)]
    x: f32,
    #[serde(default)]
    y: f32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PhysicsDictEntry {
    id: String,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PhysicsSettingFile {
    id: String,
    #[serde(default)]
    input: Vec<serde_json::Value>,
    #[serde(default)]
    output: Vec<serde_json::Value>,
    #[serde(default)]
    vertices: Vec<serde_json::Value>,
}

/// `physics3.json` 解析后的元数据摘要。
#[derive(Debug, Clone, Default)]
pub struct PhysicsInfo {
    pub file: String,
    pub version: Option<u32>,
    pub fps: Option<f32>,
    pub gravity: Option<[f32; 2]>,
    pub wind: Option<[f32; 2]>,
    pub setting_count: Option<u32>,
    pub total_input_count: Option<u32>,
    pub total_output_count: Option<u32>,
    pub vertex_count: Option<u32>,
    /// `(id, 友好名, 输入数, 输出数, 顶点数)`。
    pub settings: Vec<(String, Option<String>, usize, usize, usize)>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CdiFile {
    #[serde(default)]
    version: Option<u32>,
    #[serde(default)]
    parameters: Vec<CdiEntryFile>,
    #[serde(default)]
    parameter_groups: Vec<CdiEntryFile>,
    #[serde(default)]
    parts: Vec<CdiEntryFile>,
    #[serde(default)]
    combined_parameters: Vec<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CdiEntryFile {
    id: String,
    #[serde(default)]
    group_id: Option<String>,
    #[serde(default)]
    name: String,
}

/// `cdi3.json` 中的单条显示名映射。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayEntry {
    pub id: String,
    pub group_id: Option<String>,
    pub name: String,
}

/// `cdi3.json`（DisplayInfo）解析后的参数 / 分组 / 部件友好显示名。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisplayInfo {
    pub file: String,
    pub version: Option<u32>,
    pub parameters: Vec<DisplayEntry>,
    pub parameter_groups: Vec<DisplayEntry>,
    pub parts: Vec<DisplayEntry>,
    pub combined_parameters: Vec<Vec<String>>,
}

/// 单个 `motion3.json` 引用与解析摘要（含 `model3.json` 组名、音频与淡入淡出及 `UserData` 事件）。
#[derive(Debug, Clone)]
pub struct MotionInfo {
    pub group: String,
    pub name: String,
    pub file: String,
    pub sound: Option<String>,
    pub fade_in_time: Option<f32>,
    pub fade_out_time: Option<f32>,
    pub version: Option<u32>,
    pub duration: Option<f32>,
    pub fps: Option<f32>,
    pub looping: Option<bool>,
    pub are_beziers_restricted: Option<bool>,
    pub motion_fade_in: Option<f32>,
    pub motion_fade_out: Option<f32>,
    pub curves_len: Option<usize>,
    pub curve_count: Option<u32>,
    pub total_segment_count: Option<u32>,
    pub total_point_count: Option<u32>,
    pub user_data: Vec<motion::MotionUserData>,
}

/// 按名字取文件（相对 `model3.json` 所在的目录）。没有、读不出来都是错误。
pub type Files<'a> = dyn Fn(&str) -> Result<Vec<u8>> + 'a;
/// 支持跨线程并发按名字取文件的回调，供 [`Model::load_textures_par`] 并行加载多张贴图使用。
pub type SyncFiles<'a> = dyn Fn(&str) -> Result<Vec<u8>> + Sync + 'a;

/// 加载模型的引擎的约定（Cubism 规范没有规定、由引擎决定的）。
#[derive(Debug, Clone, Default)]
pub struct Conventions {
    /// 标着马赛克的网格：`userdata3.json` 里 Target 为 `ArtMesh` 的这个值；None = 这个引擎不打马赛克。
    pub mosaic: Option<String>,
    /// 贴图已经按透明度预乘过。
    pub premultiplied: bool,
}

pub(super) fn strip_bom(b: &[u8]) -> &[u8] {
    b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(b)
}

pub(super) fn json<T: for<'a> Deserialize<'a>>(b: &[u8]) -> Result<T> {
    Ok(serde_json::from_slice(strip_bom(b))?)
}

/// 预解析为 moc3 下标的 `pose3` 互斥节点，避免逐帧线性查找参数与部件名。
#[derive(Debug)]
struct ResolvedPoseNode {
    param: Option<usize>,
    parts: Vec<usize>,
}

/// 打开的模型。
#[derive(Debug)]
pub struct Model {
    pub moc: Moc3,
    /// `model3.json` 版本号。
    pub model_version: Option<u32>,
    /// `model3.json` 的 `Layout` 字段。
    pub layout: BTreeMap<String, serde_json::Value>,
    /// 动作：名字（文件名去掉 `.motion3.json`）、内容所在的文件。
    pub motions: Vec<(String, String)>,
    /// 动作详细元数据（含组名、`Sound`、`FadeInTime`、`FadeOutTime`、`motion3.json` 摘要与 `UserData`）。
    pub motion_infos: Vec<MotionInfo>,
    /// 开包时已并行解析好的动作对象（与 `motions` 一一对应），供预览器直接复用，避免二次解析。
    parsed_motions: Vec<Option<Motion>>,
    /// 表情：`(名称, 相对文件路径)`（来自 `model3.json` 的 `FileReferences.Expressions`）。
    pub expressions: Vec<(String, String)>,
    pub textures: Vec<String>,
    /// `model3.json` 的参数组：`(组名, 参数 ID 列表)`。
    pub groups: Vec<(String, Vec<String>)>,
    /// `model3.json` 的命中区：`(名称, 网格 ID)`。
    pub hit_areas: Vec<(String, String)>,
    /// `pose3.json` 互斥组：每组为 `(部件 ID, 连带部件 ID 列表)`。
    pub pose_groups: Vec<Vec<(String, Vec<String>)>>,
    /// `pose3.json` 文件元信息：`(Type, FadeInTime)`。
    pub pose_meta: Option<(Option<String>, Option<f32>)>,
    /// `physics3.json` 物理配置摘要（存在时加载）。
    pub physics: Option<PhysicsInfo>,
    /// `cdi3.json` 显示名称（存在时加载）。
    pub display_info: Option<DisplayInfo>,
    /// 标着马赛克的网格（供元数据报告展示）。
    mosaic: BTreeSet<String>,
    /// 按网格下标预计算的马赛克标记，消除逐帧集合查找。
    mosaic_mesh: Vec<bool>,
    /// 参数 ID / 部件 ID 到 moc3 下标的 O(1) 哈希映射。
    param_index: HashMap<String, usize>,
    part_index: HashMap<String, usize>,
    /// 命中区对应的网格下标（与 `hit_areas` 一一对应）。
    hit_area_mesh: Vec<Option<usize>>,
    /// 预解析的互斥部件组（pose3）：一组里显示一个，别的隐藏；每个带着跟它一起的部件下标。
    pose_resolved: Vec<Vec<ResolvedPoseNode>>,
    /// `EyeBlink`、`LipSync` 组的参数下标与按参数下标索引的位图。
    eye_blink_idx: Vec<usize>,
    lip_sync_idx: Vec<usize>,
    eye_blink_mask: Vec<bool>,
    lip_sync_mask: Vec<bool>,
    premultiplied: bool,
    /// 读模型时遇到的、未识别但不妨碍绘制的附加项（如未定义用途的 UserData），会呈现给用户。
    pub notes: Vec<String>,
}

/// 屏幕空间中的旋转变形器骨架节点（`index` / `parent` 均使用 `moc.deformers` 统一变形器下标）。
#[derive(Debug, Clone, PartialEq)]
pub struct RigRotation {
    pub index: usize,
    pub id: String,
    pub parent: Option<usize>,
    pub part: Option<usize>,
    pub shown: bool,
    pub origin: [f32; 2],
    pub angle_deg: f32,
    pub scale: [f32; 2],
}

/// 屏幕空间中的弯曲变形器控制网格（`index` / `parent` 均使用 `moc.deformers` 统一变形器下标）。
#[derive(Debug, Clone, PartialEq)]
pub struct RigWarp {
    pub index: usize,
    pub id: String,
    pub parent: Option<usize>,
    pub part: Option<usize>,
    pub shown: bool,
    pub rows: usize,
    pub cols: usize,
    pub points: Vec<[f32; 2]>,
}

/// 屏幕空间中的网格几何（`deformer` 使用 `moc.deformers` 统一变形器下标；`bounds` 为 `[min_x, min_y, max_x, max_y]`）。
#[derive(Debug, Clone, PartialEq)]
pub struct RigMesh {
    pub index: usize,
    pub id: String,
    pub part: Option<usize>,
    pub deformer: Option<usize>,
    pub shown: bool,
    pub opacity: f32,
    pub draw_order: f32,
    pub vertices: Vec<[f32; 2]>,
    pub triangles: Vec<[u16; 3]>,
    pub bounds: Option<[f32; 4]>,
}

/// 屏幕空间中的命中区包围盒（`bounds` 为 `[min_x, min_y, max_x, max_y]`）。
#[derive(Debug, Clone, PartialEq)]
pub struct RigHitArea {
    pub name: String,
    pub mesh_id: String,
    pub bounds: Option<[f32; 4]>,
}

/// 完整 Live2D 骨架与网格屏幕空间几何快照，供界面矢量叠加与点选分析使用。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RigGeometry {
    pub width: u32,
    pub height: u32,
    pub rotations: Vec<RigRotation>,
    pub warps: Vec<RigWarp>,
    pub meshes: Vec<RigMesh>,
    pub hit_areas: Vec<RigHitArea>,
}

/// 画的大小：画布按比例缩到多大（像素）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub width: u32,
    pub height: u32,
    /// 画布的一个像素是几个输出像素。
    pub scale: f32,
}

/// 一边最大多少像素（画布写得比这大就是坏数据）。
const MAX_SIDE: f32 = 16384.0;

impl Model {
    /// `model3`：`model3.json` 的内容（对 moc3 执行严格无损往返校验）。
    pub fn open(model3: &[u8], files: &Files<'_>, conventions: &Conventions) -> Result<Self> {
        Self::open_inner(model3, files, conventions, false)
    }

    /// 快速打开模型（使用 [`Moc3::parse_fast`] 跳过 moc3 重序列化往返校验，仍做完整一致性检查），供只读预览使用。
    pub fn open_fast(model3: &[u8], files: &Files<'_>, conventions: &Conventions) -> Result<Self> {
        Self::open_inner(model3, files, conventions, true)
    }

    fn open_inner(model3: &[u8], files: &Files<'_>, conventions: &Conventions, fast: bool) -> Result<Self> {
        let m: Model3 = json(model3).context("model3.json")?;
        let r = m.file_references;
        let moc_bytes = files(&r.moc).with_context(|| r.moc.clone())?;
        let moc = if fast { Moc3::parse_fast(&moc_bytes) } else { Moc3::parse(&moc_bytes) }.with_context(|| r.moc.clone())?;
        let mut mosaic = BTreeSet::new();
        let mut notes = Vec::new();
        if let Some(name) = &r.user_data {
            let data: UserData = json(&files(name).with_context(|| name.clone())?).with_context(|| name.clone())?;
            for n in data.user_data {
                let marks = n.target == "ArtMesh" && conventions.mosaic.as_deref() == Some(n.value.as_str());
                if !marks {
                    // 不认识的值：不知道引擎拿它做什么，照原样画（不打码），但要报出来（[`Model::notes`]）。
                    notes.push(format!(
                        "{name}: {} {} 的用户数据 {:?} 无法识别（引擎约定的马赛克标记为 {:?}），按原样绘制",
                        n.target, n.id, n.value, conventions.mosaic
                    ));
                    continue;
                }
                // 指着模型里没有的网格的（样本游戏里有）：Cubism 按名字找网格，找不到就没有东西可打码，照样不打。
                mosaic.insert(n.id);
            }
        }
        let param_index: HashMap<String, usize> = moc.parameters.ids.iter().enumerate().map(|(i, id)| (id.clone(), i)).collect();
        let part_index: HashMap<String, usize> = moc.parts.ids.iter().enumerate().map(|(i, id)| (id.clone(), i)).collect();
        let (pose_nodes, pose_meta) = match &r.pose {
            Some(name) => {
                let pose: PoseFile = json(&files(name).with_context(|| name.clone())?).with_context(|| name.clone())?;
                for n in pose.groups.iter().flatten() {
                    for id in std::iter::once(&n.id).chain(&n.link) {
                        ensure!(part_index.contains_key(id.as_str()), "{name}: 部件 {id} 不在模型里");
                    }
                }
                (pose.groups, Some((pose.r#type, pose.fade_in_time)))
            }
            None => (Vec::new(), None),
        };
        let pose_groups: Vec<Vec<(String, Vec<String>)>> = pose_nodes.iter().map(|g| g.iter().map(|n| (n.id.clone(), n.link.clone())).collect()).collect();
        let pose_resolved: Vec<Vec<ResolvedPoseNode>> = pose_nodes
            .iter()
            .map(|g| {
                g.iter()
                    .map(|n| ResolvedPoseNode {
                        param: param_index.get(n.id.as_str()).copied(),
                        parts: std::iter::once(&n.id).chain(&n.link).filter_map(|id| part_index.get(id.as_str()).copied()).collect(),
                    })
                    .collect()
            })
            .collect();
        let physics = if let Some(name) = &r.physics {
            match files(name).and_then(|b| json::<PhysicsFile>(&b)) {
                Ok(pf) => {
                    let meta = pf.meta.as_ref();
                    let dict: BTreeMap<&str, &str> =
                        meta.map(|pm| pm.physics_dictionary.iter().map(|d| (d.id.as_str(), d.name.as_str())).collect()).unwrap_or_default();
                    let settings = pf
                        .physics_settings
                        .iter()
                        .map(|s| {
                            let friendly = dict.get(s.id.as_str()).filter(|n| !n.is_empty()).map(|n| (*n).to_owned());
                            (s.id.clone(), friendly, s.input.len(), s.output.len(), s.vertices.len())
                        })
                        .collect();
                    let forces = meta.and_then(|pm| pm.effective_forces.as_ref());
                    Some(PhysicsInfo {
                        file: name.clone(),
                        version: pf.version,
                        fps: meta.and_then(|pm| pm.fps),
                        gravity: forces.and_then(|ef| ef.gravity).map(|v| [v.x, v.y]),
                        wind: forces.and_then(|ef| ef.wind).map(|v| [v.x, v.y]),
                        setting_count: meta.and_then(|pm| pm.physics_setting_count),
                        total_input_count: meta.and_then(|pm| pm.total_input_count),
                        total_output_count: meta.and_then(|pm| pm.total_output_count),
                        vertex_count: meta.and_then(|pm| pm.vertex_count),
                        settings,
                    })
                }
                Err(e) => {
                    notes.push(format!("{name}: physics3.json 解析失败（{e}）"));
                    None
                }
            }
        } else {
            None
        };
        let cdi_candidate: Option<(String, bool)> = match &r.display_info {
            Some(name) => Some((name.clone(), true)),
            None => r.moc.strip_suffix(".moc3").map(|stem| (format!("{stem}.cdi3.json"), false)),
        };
        let display_info = if let Some((name, explicit)) = cdi_candidate {
            match files(&name).and_then(|b| json::<CdiFile>(&b)) {
                Ok(cf) => Some(DisplayInfo {
                    file: name,
                    version: cf.version,
                    parameters: cf.parameters.into_iter().map(|e| DisplayEntry { id: e.id, group_id: e.group_id, name: e.name }).collect(),
                    parameter_groups: cf.parameter_groups.into_iter().map(|e| DisplayEntry { id: e.id, group_id: e.group_id, name: e.name }).collect(),
                    parts: cf.parts.into_iter().map(|e| DisplayEntry { id: e.id, group_id: e.group_id, name: e.name }).collect(),
                    combined_parameters: cf.combined_parameters,
                }),
                Err(e) => {
                    if explicit {
                        notes.push(format!("{name}: cdi3.json 解析失败（{e}）"));
                    }
                    None
                }
            }
        } else {
            None
        };
        let group = |want: &str| -> Result<Vec<String>> {
            let mut out = Vec::new();
            for g in m.groups.iter().filter(|g| g.name == want) {
                ensure!(g.target == "Parameter", "model3.json: group {} targets {}", g.name, g.target);
                out.extend(g.ids.iter().cloned());
            }
            Ok(out)
        };
        let (eye_blink, lip_sync) = (group("EyeBlink")?, group("LipSync")?);
        let mut eye_blink_mask = vec![false; moc.parameters.ids.len()];
        let mut eye_blink_idx = Vec::with_capacity(eye_blink.len());
        for id in &eye_blink {
            if let Some(&i) = param_index.get(id.as_str()) {
                eye_blink_idx.push(i);
                eye_blink_mask[i] = true;
            }
        }
        let mut lip_sync_mask = vec![false; moc.parameters.ids.len()];
        let mut lip_sync_idx = Vec::with_capacity(lip_sync.len());
        for id in &lip_sync {
            if let Some(&i) = param_index.get(id.as_str()) {
                lip_sync_idx.push(i);
                lip_sync_mask[i] = true;
            }
        }
        let mosaic_mesh: Vec<bool> = moc.meshes.ids.iter().map(|id| mosaic.contains(id)).collect();
        let groups: Vec<(String, Vec<String>)> = m.groups.into_iter().map(|g| (g.name, g.ids)).collect();
        let hit_areas: Vec<(String, String)> = m.hit_areas.into_iter().map(|h| (h.name, h.id)).collect();
        let hit_area_mesh: Vec<Option<usize>> = if hit_areas.is_empty() {
            Vec::new()
        } else {
            let mesh_index: HashMap<&str, usize> = moc.meshes.ids.iter().enumerate().map(|(i, id)| (id.as_str(), i)).collect();
            hit_areas.iter().map(|(_, mesh_id)| mesh_index.get(mesh_id.as_str()).copied()).collect()
        };
        let expressions: Vec<(String, String)> = r.expressions.into_iter().map(|e| (e.name, e.file)).collect();
        let name = |f: &str| {
            let l = f.rsplit(['/', '\\']).next().unwrap_or(f);
            l.strip_suffix(".motion3.json").unwrap_or(l).to_owned()
        };
        type RawMotion = (String, String, MotionFile, Result<Vec<u8>, String>);
        let raw_motions: Vec<RawMotion> = r
            .motions
            .into_iter()
            .flat_map(|(grp, list)| {
                list.into_iter().map(move |mf| {
                    let mname = name(&mf.file);
                    (grp.clone(), mname, mf)
                })
            })
            .map(|(grp, mname, mf)| {
                let bytes = files(&mf.file).map_err(|e| format!("{e:#}"));
                (grp, mname, mf, bytes)
            })
            .collect();
        let motions: Vec<(String, String)> = raw_motions.iter().map(|(_, mname, mf, _)| (mname.clone(), mf.file.clone())).collect();
        let parsed_pairs: Vec<(MotionInfo, Option<Motion>, Option<String>)> = raw_motions
            .into_par_iter()
            .map(|(grp, mname, mf, bytes)| {
                let (parsed, err_note) = match bytes {
                    Ok(b) => match Motion::parse(&b) {
                        Ok(m) => (Some(m), None),
                        Err(e) => (None, Some(trf!("动作 {} 解析失败：{e:#}", "Failed to parse motion {}: {e:#}", mf.file))),
                    },
                    Err(e) => (None, Some(trf!("无法读取动作 {}：{e}", "Cannot read motion {}: {e}", mf.file))),
                };
                let info = MotionInfo {
                    group: grp,
                    name: mname,
                    file: mf.file,
                    sound: mf.sound,
                    fade_in_time: mf.fade_in_time,
                    fade_out_time: mf.fade_out_time,
                    version: parsed.as_ref().and_then(|pm| pm.version),
                    duration: parsed.as_ref().map(|pm| pm.duration),
                    fps: parsed.as_ref().map(|pm| pm.fps),
                    looping: parsed.as_ref().map(|pm| pm.looping),
                    are_beziers_restricted: parsed.as_ref().map(Motion::are_beziers_restricted),
                    motion_fade_in: parsed.as_ref().and_then(|pm| pm.fade_in_time),
                    motion_fade_out: parsed.as_ref().and_then(|pm| pm.fade_out_time),
                    curves_len: parsed.as_ref().map(|pm| pm.curves.len()),
                    curve_count: parsed.as_ref().and_then(|pm| pm.curve_count),
                    total_segment_count: parsed.as_ref().and_then(|pm| pm.total_segment_count),
                    total_point_count: parsed.as_ref().and_then(|pm| pm.total_point_count),
                    user_data: parsed.as_ref().map(|pm| pm.user_data.clone()).unwrap_or_default(),
                };
                (info, parsed, err_note)
            })
            .collect();
        let mut motion_infos = Vec::with_capacity(parsed_pairs.len());
        let mut parsed_motions = Vec::with_capacity(parsed_pairs.len());
        for (info, parsed, err_note) in parsed_pairs {
            if let Some(note) = err_note {
                notes.push(note);
            }
            motion_infos.push(info);
            parsed_motions.push(parsed);
        }
        Ok(Self {
            moc,
            model_version: m.version,
            layout: m.layout,
            motions,
            motion_infos,
            parsed_motions,
            expressions,
            textures: r.textures,
            groups,
            hit_areas,
            pose_groups,
            pose_meta,
            physics,
            display_info,
            mosaic,
            mosaic_mesh,
            param_index,
            part_index,
            hit_area_mesh,
            pose_resolved,
            eye_blink_idx,
            lip_sync_idx,
            eye_blink_mask,
            lip_sync_mask,
            premultiplied: conventions.premultiplied,
            notes,
        })
    }

    /// 生成完整的 Live2D 模型结构化检视报告（moc3 / model3 / pose3 / motion3+UserData / physics3 / cdi3 / notes）。
    #[must_use]
    pub fn inspect_report(&self) -> vnab_core::inspect::InspectReport {
        use vnab_core::inspect::{MarkerKind, MetaSection, TimelineMarker};
        use vnab_core::{tr, trf};

        let mut rep = self.moc.inspect_report();

        // 1. model3.json 清单
        let mut m3 = MetaSection::new("model3", "Model3");
        if let Some(v) = self.model_version {
            m3.push("Version", v.to_string());
        }
        if !self.layout.is_empty() {
            let summary = self.layout.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ");
            m3.push("Layout", summary);
        }
        m3.push_detail(tr!("贴图", "Textures"), self.textures.len().to_string(), self.textures.join(", "));
        if !self.expressions.is_empty() {
            let names: Vec<&str> = self.expressions.iter().map(|(n, _)| n.as_str()).collect();
            m3.push_detail(tr!("表情", "Expressions"), self.expressions.len().to_string(), names.join(", "));
        }
        for (gname, ids) in &self.groups {
            m3.push_detail(format!("Group:{gname}"), ids.len().to_string(), ids.join(", "));
        }
        for (hname, mesh) in &self.hit_areas {
            m3.push(format!("HitArea:{hname}"), mesh.clone());
        }
        if !self.mosaic.is_empty() {
            let list: Vec<&str> = self.mosaic.iter().map(String::as_str).collect();
            m3.push_detail(tr!("马赛克网格", "Mosaic Meshes"), self.mosaic.len().to_string(), list.join(", "));
        }
        m3.push(tr!("预乘透明", "Premultiplied Alpha"), if self.premultiplied { tr!("是", "Yes") } else { tr!("否", "No") });
        rep.push_section(m3);

        // 2. pose3.json 姿态互斥组
        if let Some((pose_type, fade_in)) = &self.pose_meta {
            let mut ps = MetaSection::new("pose3", "Pose3");
            if let Some(t) = pose_type {
                ps.push("Type", t.clone());
            }
            if let Some(fi) = fade_in {
                ps.push("FadeInTime", format!("{fi:.3}s"));
            }
            ps.push(tr!("互斥组", "Groups"), self.pose_groups.len().to_string());
            for (gi, g) in self.pose_groups.iter().enumerate() {
                let desc = g
                    .iter()
                    .map(|(id, links)| if links.is_empty() { id.clone() } else { format!("{id} (+{})", links.join(",")) })
                    .collect::<Vec<_>>()
                    .join(" | ");
                ps.push(format!("#{gi}"), desc);
            }
            rep.push_section(ps);
        }

        // 3. 动作列表（model3 + motion3 + UserData 时间轴标记）
        if !self.motion_infos.is_empty() {
            let mut ms = MetaSection::new("motions", tr!("动作（motion3）", "Motions (motion3)"));
            let mut by_group: BTreeMap<&str, usize> = BTreeMap::new();
            for mi in &self.motion_infos {
                *by_group.entry(mi.group.as_str()).or_insert(0) += 1;
            }
            let group_summary = by_group
                .iter()
                .map(|(g, n)| {
                    let gname = if g.is_empty() { "(default)" } else { *g };
                    format!("{gname}: {n}")
                })
                .collect::<Vec<_>>()
                .join(", ");
            ms.push_detail(tr!("动作组", "Motion Groups"), by_group.len().to_string(), group_summary);

            let mut ud_sec = MetaSection::new("motion_userdata", tr!("动作事件（UserData）", "Motion Events (UserData)"));
            for mi in &self.motion_infos {
                let label = if mi.group.is_empty() { mi.name.clone() } else { format!("[{}] {}", mi.group, mi.name) };
                let mut val_parts = Vec::new();
                if let Some(dur) = mi.duration {
                    val_parts.push(format!("{dur:.2}s"));
                }
                if let Some(fps) = mi.fps {
                    val_parts.push(format!("{fps:.0} fps"));
                }
                if mi.looping == Some(true) {
                    val_parts.push("loop".into());
                }
                if let Some(snd) = &mi.sound {
                    val_parts.push(format!("Sound={snd}"));
                }
                if let Some(fi) = mi.fade_in_time {
                    val_parts.push(format!("FadeIn={fi:.2}s"));
                }
                if let Some(fo) = mi.fade_out_time {
                    val_parts.push(format!("FadeOut={fo:.2}s"));
                }
                let val = if val_parts.is_empty() { mi.file.clone() } else { val_parts.join(", ") };

                let mut det = vec![mi.file.clone()];
                if let Some(v) = mi.version {
                    det.push(format!("v{v}"));
                }
                if let Some(fi) = mi.motion_fade_in {
                    det.push(format!("Meta.FadeIn={fi:.2}s"));
                }
                if let Some(fo) = mi.motion_fade_out {
                    det.push(format!("Meta.FadeOut={fo:.2}s"));
                }
                if let Some(cc) = mi.curve_count.or(mi.curves_len.map(|n| n as u32)) {
                    det.push(format!("Curves={cc}"));
                }
                if let Some(sc) = mi.total_segment_count {
                    det.push(format!("Segments={sc}"));
                }
                if let Some(pc) = mi.total_point_count {
                    det.push(format!("Points={pc}"));
                }
                if let Some(r) = mi.are_beziers_restricted {
                    det.push(format!("RestrictedBeziers={r}"));
                }
                if !mi.user_data.is_empty() {
                    det.push(format!("UserData={}", mi.user_data.len()));
                }
                ms.push_detail(label.clone(), val, det.join(" · "));

                for ud in &mi.user_data {
                    ud_sec.push(format!("{label} @ {:.3}s", ud.time), ud.value.clone());
                    rep.markers.push(TimelineMarker {
                        label: format!("{label}: {}", ud.value),
                        start_sec: f64::from(ud.time),
                        end_sec: None,
                        start_sample: None,
                        end_sample: None,
                        kind: MarkerKind::Label,
                    });
                }
            }
            rep.push_section(ms);
            rep.push_section(ud_sec);
        }

        // 4. physics3.json 物理配置
        if let Some(ph) = &self.physics {
            let mut ps = MetaSection::new("physics3", "Physics3");
            ps.push(tr!("文件", "File"), ph.file.clone());
            if let Some(v) = ph.version {
                ps.push("Version", v.to_string());
            }
            if let Some(fps) = ph.fps {
                ps.push("Fps", format!("{fps:.1}"));
            }
            if let Some([gx, gy]) = ph.gravity {
                ps.push("Gravity", format!("({gx}, {gy})"));
            }
            if let Some([wx, wy]) = ph.wind {
                ps.push("Wind", format!("({wx}, {wy})"));
            }
            let counts = [
                ph.setting_count.map(|n| format!("Settings={n}")),
                ph.total_input_count.map(|n| format!("Inputs={n}")),
                ph.total_output_count.map(|n| format!("Outputs={n}")),
                ph.vertex_count.map(|n| format!("Vertices={n}")),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
            if !counts.is_empty() {
                ps.push("Meta", counts.join(", "));
            }
            for (id, friendly, nin, nout, nv) in &ph.settings {
                let key = match friendly {
                    Some(name) => format!("{id} ({name})"),
                    None => id.clone(),
                };
                ps.push(key, trf!("输入 {nin} / 输出 {nout} / 顶点 {nv}", "in {nin} / out {nout} / vertices {nv}"));
            }
            rep.push_section(ps);
        }

        // 5. cdi3.json 显示名称（DisplayInfo）
        if let Some(cdi) = &self.display_info {
            let mut cs = MetaSection::new("cdi3", tr!("显示名称（cdi3）", "DisplayInfo (cdi3)"));
            cs.push(tr!("文件", "File"), cdi.file.clone());
            if let Some(v) = cdi.version {
                cs.push("Version", v.to_string());
            }
            if !cdi.parameter_groups.is_empty() {
                let list = cdi.parameter_groups.iter().map(|e| format!("{} = {}", e.id, e.name)).collect::<Vec<_>>().join("; ");
                cs.push_detail(tr!("参数分组", "ParameterGroups"), cdi.parameter_groups.len().to_string(), list);
            }
            if !cdi.parameters.is_empty() {
                let list = cdi.parameters.iter().map(|e| format!("{} = {}", e.id, e.name)).collect::<Vec<_>>().join("; ");
                cs.push_detail(tr!("参数名称", "Parameters"), cdi.parameters.len().to_string(), list);
            }
            if !cdi.parts.is_empty() {
                let list = cdi.parts.iter().map(|e| format!("{} = {}", e.id, e.name)).collect::<Vec<_>>().join("; ");
                cs.push_detail(tr!("部件名称", "Parts"), cdi.parts.len().to_string(), list);
            }
            if !cdi.combined_parameters.is_empty() {
                let list = cdi.combined_parameters.iter().map(|pair| pair.join(" + ")).collect::<Vec<_>>().join("; ");
                cs.push_detail(tr!("组合参数", "CombinedParameters"), cdi.combined_parameters.len().to_string(), list);
            }
            rep.push_section(cs);
        }

        // 6. 提示与未知项（例如未定义用途的 userdata3.json 值）
        if !self.notes.is_empty() {
            let mut ns = MetaSection::new("notes", tr!("提示与未知项", "Notes & Unknown Entries"));
            for (idx, note) in self.notes.iter().enumerate() {
                ns.push_warn(format!("#{}", idx + 1), note.clone(), None);
                rep.warnings.push(note.clone());
            }
            rep.push_section(ns);
        }

        rep
    }

    /// 只读访问底层 moc3 数据。
    #[must_use]
    pub fn moc(&self) -> &Moc3 {
        &self.moc
    }

    /// 只读访问参数表。
    #[must_use]
    pub fn parameters(&self) -> &moc3::Parameters {
        &self.moc.parameters
    }

    /// 只读访问部件表。
    #[must_use]
    pub fn parts(&self) -> &moc3::Parts {
        &self.moc.parts
    }

    /// 只读访问变形器表。
    #[must_use]
    pub fn deformers(&self) -> &moc3::Deformers {
        &self.moc.deformers
    }

    /// 只读访问网格表。
    #[must_use]
    pub fn meshes(&self) -> &moc3::Meshes {
        &self.moc.meshes
    }

    /// 取出开包时已并行解析好的全部动作（按 `motions` 顺序），供预览器直接复用而免去二次 JSON 解析。
    #[must_use]
    pub fn parsed_motions(&self) -> &[Option<Motion>] {
        &self.parsed_motions
    }

    /// 贴图。`file` 按清单里写的名字给出贴图文件的内容（名字怎么对应包里的文件是引擎的约定）；
    /// KTX 这里解（`skip > 0` 且含多级 Mipmap 时直跳目标层级），别的（PNG）由 `png` 解。
    pub fn load_textures(&self, file: &Files<'_>, png: &dyn Fn(&[u8]) -> Result<Image>, skip: usize) -> Result<Vec<Texture>> {
        let straight = !self.premultiplied;
        let mut raw = Vec::with_capacity(self.textures.len());
        for t in &self.textures {
            raw.push((t, file(t).with_context(|| t.clone())?));
        }
        if raw.len() > 1 && raw.iter().all(|(_, b)| texture::is_ktx(b)) {
            return raw.into_par_iter().map(|(t, b)| Texture::from_ktx(&b, straight, skip).with_context(|| t.clone())).collect();
        }
        let mut out = Vec::with_capacity(raw.len());
        for (t, b) in raw {
            let tex = if texture::is_ktx(&b) {
                Texture::from_ktx(&b, straight, skip).with_context(|| t.clone())?
            } else {
                let img = png(&b).with_context(|| t.clone())?;
                Texture::new(img, straight, skip)
            };
            out.push(tex);
        }
        Ok(out)
    }

    /// 跨贴图并行加载并解码（取字节、KTX 直跳 Mip 解码 / PNG 解码、预乘与 Mipmap 构建均由 Rayon 并行执行）。
    pub fn load_textures_par(&self, file: &SyncFiles<'_>, png: &(dyn Fn(&[u8]) -> Result<Image> + Sync), skip: usize) -> Result<Vec<Texture>> {
        let straight = !self.premultiplied;
        self.textures
            .par_iter()
            .map(|t| {
                let b = file(t).with_context(|| t.clone())?;
                if texture::is_ktx(&b) {
                    Texture::from_ktx(&b, straight, skip).with_context(|| t.clone())
                } else {
                    let img = png(&b).with_context(|| t.clone())?;
                    Ok(Texture::new(img, straight, skip))
                }
            })
            .collect()
    }

    /// 缩到一边不超过 `max`。画布大小不对（不是正数、超过 16384）是错误。
    pub fn view(&self, max: u32) -> Result<View> {
        let [w, h] = self.moc.canvas.size;
        ensure!([w, h].iter().all(|v| v.is_finite() && *v >= 1.0 && *v <= MAX_SIDE), "Live2D: canvas {w}×{h} is not a size (1–{MAX_SIDE})");
        let scale = (max as f32 / w.max(h)).min(1.0);
        Ok(View { width: (w * scale).round().max(1.0) as u32, height: (h * scale).round().max(1.0) as u32, scale })
    }

    /// 按 `pose3.json` 互斥组根据当前参数刷新部件不透明度。
    fn apply_pose_groups(&self, params: &[f32], parts: &mut [f32]) {
        for g in &self.pose_resolved {
            let visible = g.iter().position(|n| n.param.and_then(|i| params.get(i).copied()).is_some_and(|v| v > 0.001)).unwrap_or(0);
            for (i, n) in g.iter().enumerate() {
                let v = f32::from(i == visible);
                for &pi in &n.parts {
                    if let Some(slot) = parts.get_mut(pi) {
                        *slot = v;
                    }
                }
            }
        }
    }

    /// 某一刻的姿势。没有动作的是默认的。
    ///
    /// 照 Cubism Framework：先把各互斥组的“部件同名参数”设成第一个 1、其余 0，再套动作；动作里 `Model` 目标的
    /// `EyeBlink` / `LipSync` 作用在 model3.json 的同名参数组上（有自己曲线的参数乘上眨眼值、加上口型值，没有的直接取它），
    /// `Opacity` 是整个模型的不透明度。然后每组显示第一个同名参数大于 0.001 的部件（都不是就第一个），连着的部件跟着。
    /// 组之间切换的渐变（FadeInTime）是播放时的过渡，这里每一刻都是切换完的样子。
    pub fn pose(&self, motion: Option<(&Motion, f32)>) -> Pose {
        let moc = &self.moc;
        let mut p = Pose::new(moc);
        for g in &self.pose_resolved {
            for (i, n) in g.iter().enumerate() {
                if let Some(idx) = n.param
                    && let Some(slot) = p.parameters.get_mut(idx)
                {
                    *slot = f32::from(i == 0);
                }
            }
        }
        if let Some((m, t)) = motion {
            self.evaluate_motion(m, t, &mut p.parameters, &mut p.part_opacity);
            if let Some((_, o)) = m.values(t).find(|(c, _)| c.target == Target::Model && c.id == "Opacity") {
                p.opacity = o;
            }
        } else {
            self.apply_pose_groups(&p.parameters, &mut p.part_opacity);
        }
        p
    }

    /// 按用户 / 滑块 / 表情 / 动作驱动的自定义参数与部件不透明度构造 [`Pose`]；缺省项取模型默认值。
    /// `part_opacities` 为 `None` 时自动按 `pose3.json` 互斥组计算部件显隐。
    #[must_use]
    pub fn pose_with(&self, params: &[f32], part_opacities: Option<&[f32]>) -> Pose {
        let mut p = Pose::new(&self.moc);
        for (dst, &src) in p.parameters.iter_mut().zip(params.iter()) {
            if src.is_finite() {
                *dst = src;
            }
        }
        match part_opacities {
            Some(parts) => {
                for (dst, &src) in p.part_opacity.iter_mut().zip(parts.iter()) {
                    if src.is_finite() {
                        *dst = src.clamp(0.0, 1.0);
                    }
                }
            }
            None => self.apply_pose_groups(&p.parameters, &mut p.part_opacity),
        }
        p
    }

    /// 按某时刻动作曲线采样写入参数数组与部件不透明度数组（并同步 `pose3` 互斥组），供界面同步动画滑块。
    pub fn evaluate_motion(&self, motion: &Motion, time: f32, params: &mut [f32], parts: &mut [f32]) {
        if !time.is_finite() {
            return;
        }
        let values: Vec<(&motion::Curve, f32)> = motion.values(time).collect();
        let model = |id: &str| values.iter().find(|(c, _)| c.target == Target::Model && c.id == id).map(|x| x.1);
        let (eye, lip) = (model("EyeBlink"), model("LipSync"));
        let mut seen = vec![false; self.moc.parameters.ids.len()];
        for (c, v) in &values {
            match c.target {
                Target::Parameter => {
                    if let Some(&i) = self.param_index.get(c.id.as_str()) {
                        let mut v = *v;
                        if let Some(e) = eye
                            && self.eye_blink_mask[i]
                        {
                            v *= e;
                        }
                        if let Some(l) = lip
                            && self.lip_sync_mask[i]
                        {
                            v += l;
                        }
                        seen[i] = true;
                        if let Some(slot) = params.get_mut(i) {
                            *slot = v;
                        }
                    }
                }
                Target::PartOpacity => {
                    if let Some(&i) = self.part_index.get(c.id.as_str())
                        && let Some(slot) = parts.get_mut(i)
                    {
                        *slot = *v;
                    }
                }
                Target::Model => {}
            }
        }
        for (ids, value) in [(&self.eye_blink_idx, eye), (&self.lip_sync_idx, lip)] {
            if let Some(v) = value {
                for &i in ids {
                    if !seen[i]
                        && let Some(slot) = params.get_mut(i)
                    {
                        *slot = v;
                    }
                }
            }
        }
        self.apply_pose_groups(params, parts);
    }

    /// 应用 `exp3.json` 表情到参数数组（按模型参数上下限钳制）。
    pub fn apply_expression(&self, expr: &Expression, params: &mut [f32]) {
        let p = &self.moc.parameters;
        for ep in &expr.parameters {
            let Some(&i) = self.param_index.get(ep.id.as_str()) else { continue };
            let Some(slot) = params.get_mut(i) else { continue };
            let next = match ep.blend {
                ExpressionBlend::Add => *slot + ep.value,
                ExpressionBlend::Multiply => *slot * ep.value,
                ExpressionBlend::Overwrite => ep.value,
            };
            *slot = next.clamp(p.min[i], p.max[i]);
        }
    }

    /// 求值并输出屏幕坐标下的完整骨架与网格几何（旋转骨骼、弯曲控制网、网格三角线框、命中区包围盒）。
    #[must_use]
    pub fn rig_geometry(&self, pose: &Pose, view: View) -> RigGeometry {
        let m = &self.moc;
        let normalized;
        let use_pose = if pose.parameters.len() == m.parameters.ids.len() && pose.part_opacity.len() == m.parts.ids.len() {
            pose
        } else {
            let mut p = self.pose_with(&pose.parameters, Some(&pose.part_opacity));
            p.opacity = pose.opacity;
            normalized = p;
            &normalized
        };
        let Ok(eval) = model::evaluate(m, use_pose) else {
            return RigGeometry { width: view.width, height: view.height, ..RigGeometry::default() };
        };
        self.rig_from_eval(&eval, use_pose, view)
    }

    fn rig_from_eval(&self, eval: &model::Evaluated, use_pose: &Pose, view: View) -> RigGeometry {
        let m = &self.moc;
        let c = &m.canvas;
        let mesh_to_screen =
            |p: [f32; 2]| -> [f32; 2] { [(p[0] * c.pixels_per_unit + c.origin[0]) * view.scale, (p[1] * c.pixels_per_unit + c.origin[1]) * view.scale] };
        let deformer_to_screen = |p: [f32; 2]| -> [f32; 2] {
            let y = if c.up { -p[1] } else { p[1] };
            [(p[0] * c.pixels_per_unit + c.origin[0]) * view.scale, (y * c.pixels_per_unit + c.origin[1]) * view.scale]
        };

        let mut rotations = Vec::with_capacity(m.rotations.binding.len());
        let mut warps = Vec::with_capacity(m.warps.binding.len());
        for d in 0..m.deformers.ids.len() {
            let id = m.deformers.ids[d].clone();
            let parent = usize::try_from(m.deformers.parent[d]).ok();
            let part = usize::try_from(m.deformers.part[d]).ok();
            let spec = m.deformers.index[d] as usize;
            if m.deformers.kind[d] == 1 {
                let (shown, origin, angle_deg, scale) = match eval.deformers[d].as_ref().map(|x| &x.shape) {
                    Some(model::Shape::Rotation { angle, base, x, y, scale, reflect }) => {
                        let total = base + angle;
                        let deg = if c.up { -total } else { total };
                        let sx = if reflect.0 { -*scale } else { *scale };
                        let sy = if reflect.1 { -*scale } else { *scale };
                        (true, deformer_to_screen([*x, *y]), deg, [sx, sy])
                    }
                    _ => (false, [0.0, 0.0], 0.0, [1.0, 1.0]),
                };
                rotations.push(RigRotation { index: d, id, parent, part, shown, origin, angle_deg, scale });
            } else {
                let (rows, cols) = (m.warps.rows[spec] as usize, m.warps.columns[spec] as usize);
                let (shown, points) = match eval.deformers[d].as_ref().map(|x| &x.shape) {
                    Some(model::Shape::Warp { grid, .. }) => (true, grid.points.iter().map(|&p| deformer_to_screen(p)).collect()),
                    _ => (false, Vec::new()),
                };
                warps.push(RigWarp { index: d, id, parent, part, shown, rows, cols, points });
            }
        }

        let mut meshes = Vec::with_capacity(m.meshes.ids.len());
        for (i, d) in eval.drawables.iter().enumerate() {
            let part = usize::try_from(m.meshes.part[i]).ok();
            let deformer = usize::try_from(m.meshes.deformer[i]).ok();
            let (vertices, triangles, bounds) = if d.visible {
                let verts: Vec<[f32; 2]> = d.points.iter().map(|&p| mesh_to_screen(p)).collect();
                let bounds = bounds_of(&verts);
                let tris: Vec<[u16; 3]> =
                    m.indices[m.meshes.indices.get(i)].as_chunks::<3>().0.iter().map(|&t| if c.up { [t[2], t[1], t[0]] } else { t }).collect();
                (verts, tris, bounds)
            } else {
                (Vec::new(), Vec::new(), None)
            };
            meshes.push(RigMesh {
                index: i,
                id: m.meshes.ids[i].clone(),
                part,
                deformer,
                shown: d.visible,
                opacity: (d.opacity * use_pose.opacity).clamp(0.0, 1.0),
                draw_order: d.order as f32,
                vertices,
                triangles,
                bounds,
            });
        }

        let hit_areas = self
            .hit_areas
            .iter()
            .zip(self.hit_area_mesh.iter())
            .map(|((name, mesh_id), &idx)| {
                let bounds = idx.and_then(|i| meshes.get(i)).and_then(|x| x.bounds);
                RigHitArea { name: name.clone(), mesh_id: mesh_id.clone(), bounds }
            })
            .collect();

        RigGeometry { width: view.width, height: view.height, rotations, warps, meshes, hit_areas }
    }

    /// 画出来。`mosaic`：标着马赛克的网格用多大的格子（画布像素；0 = 不打）。
    pub fn render(&self, pose: &Pose, textures: &[Texture], view: View, mosaic: f32) -> Result<Image> {
        raster::render(view.width, view.height, &self.draws(pose, view, mosaic, textures.len())?, textures)
    }

    /// 单次求值同时生成渲染画面与骨架几何（避免交互渲染重复执行两次 `model::evaluate`）。
    pub fn render_with_rig(&self, pose: &Pose, textures: &[Texture], view: View, mosaic: f32) -> Result<(Image, RigGeometry)> {
        let m = &self.moc;
        let normalized;
        let use_pose = if pose.parameters.len() == m.parameters.ids.len() && pose.part_opacity.len() == m.parts.ids.len() {
            pose
        } else {
            let mut p = self.pose_with(&pose.parameters, Some(&pose.part_opacity));
            p.opacity = pose.opacity;
            normalized = p;
            &normalized
        };
        let eval = model::evaluate(m, use_pose)?;
        let rig = self.rig_from_eval(&eval, use_pose, view);
        let draws = self.draws_from_list(&eval.drawables, use_pose, view, mosaic, textures.len())?;
        let img = raster::render(view.width, view.height, &draws, textures)?;
        Ok((img, rig))
    }

    /// 按绘制次序的各次绘制。`textures`：有几张贴图（网格用的贴图编号要在里面）。
    pub fn draws(&self, pose: &Pose, view: View, mosaic: f32, textures: usize) -> Result<Vec<Draw>> {
        let list = model::update(&self.moc, pose)?;
        self.draws_from_list(&list, pose, view, mosaic, textures)
    }

    fn draws_from_list(&self, list: &[model::Drawable], pose: &Pose, view: View, mosaic: f32, textures: usize) -> Result<Vec<Draw>> {
        let m = &self.moc;
        let c = &m.canvas;
        let mut order: Vec<usize> = (0..list.len()).collect();
        order.sort_by_key(|i| list[*i].order);
        // 网格编号 → 第几次绘制。
        let mut place = vec![0; list.len()];
        for (k, i) in order.iter().enumerate() {
            place[*i] = k;
        }
        let mut out = Vec::with_capacity(list.len());
        for i in order {
            let d = &list[i];
            let flags = m.meshes.flags[i];
            // 下面的下标 Moc3::check 都核对过。
            let texture = m.meshes.texture[i] as usize;
            ensure!(texture < textures, "Live2D: art mesh {} uses texture {texture}, the model lists {textures}", m.meshes.ids[i]);
            let uv = m.meshes.uv_begin[i] as usize;
            let n = d.points.len();
            let uvs = m.uvs[uv..uv + n * 2].as_chunks::<2>().0;
            // 遮罩表里的 -1 是空项（Moc3::check 核对过别的都在范围里）。
            let masks: Vec<usize> = m.meshes.masks.get(i).filter_map(|k| usize::try_from(m.masks[k]).ok()).map(|x| place[x]).collect();
            let marked = self.mosaic_mesh.get(i).copied().unwrap_or(false);
            out.push(Draw {
                points: d
                    .points
                    .iter()
                    .map(|p| [(p[0] * c.pixels_per_unit + c.origin[0]) * view.scale, (p[1] * c.pixels_per_unit + c.origin[1]) * view.scale])
                    .collect(),
                // y 向下的模型，贴图坐标的原点在左上角；向上的在左下角。
                uvs: uvs.iter().map(|t| [t[0], if c.up { 1.0 - t[1] } else { t[1] }]).collect(),
                indices: if d.visible {
                    let mut v = m.indices[m.meshes.indices.get(i)].to_vec();
                    // 正面的方向也跟着反。
                    if c.up {
                        v.as_chunks_mut::<3>().0.iter_mut().for_each(|t| t.swap(0, 2));
                    }
                    v
                } else {
                    Vec::new()
                },
                texture,
                opacity: (d.opacity * pose.opacity).clamp(0.0, 1.0),
                multiply: d.multiply,
                screen: d.screen,
                blend: match flags & 3 {
                    0 => Blend::Normal,
                    1 => Blend::Add,
                    2 => Blend::Multiply,
                    // Moc3::check 不让 3 通过。
                    f => bail!("Live2D: art mesh {} blend {f}", m.meshes.ids[i]),
                },
                masks: if masks.is_empty() { Vec::new() } else { vec![(masks, flags & 8 != 0)] },
                hidden: !d.visible || (marked && mosaic <= 0.0),
                mosaic: if marked { mosaic * view.scale } else { 0.0 },
                cull: flags & 4 == 0,
            });
        }
        Ok(out)
    }
}

/// 一组二维顶点的包围盒 `[min_x, min_y, max_x, max_y]`；空集返回 `None`。
fn bounds_of(verts: &[[f32; 2]]) -> Option<[f32; 4]> {
    let &[first, ..] = verts else { return None };
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (first[0], first[1], first[0], first[1]);
    for &[x, y] in &verts[1..] {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    Some([min_x, min_y, max_x, max_y])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::texture::tests::ktx;

    fn conventions() -> Conventions {
        Conventions { mosaic: Some("mosaic".into()), premultiplied: false }
    }

    #[test]
    fn opens_and_draws() {
        let moc = moc3::tests::sample();
        let tex = ktx(&Image { width: 2, height: 2, rgba: [255, 0, 0, 255].repeat(4) });
        let files = |n: &str| match n {
            "a.moc3" => Ok(moc.clone()),
            "t/0.png" => Ok(tex.clone()),
            "m/x.motion3.json" => {
                Ok(br#"{"Meta":{"Duration":1.0,"Fps":30,"Loop":true},"Curves":[{"Target":"Parameter","Id":"Param","Segments":[0,-1,0,1,1]}]}"#.to_vec())
            }
            "u.userdata3.json" => Ok(br#"{"UserData":[{"Target":"ArtMesh","Id":"Mesh","Value":"mosaic"}]}"#.to_vec()),
            "bad.userdata3.json" => Ok(br#"{"UserData":[{"Target":"ArtMesh","Id":"Mesh","Value":"blur"}]}"#.to_vec()),
            "broken.json" => Ok(b"{".to_vec()),
            "p.pose3.json" => Ok(br#"{"Type":"Live2D Pose","Groups":[[{"Id":"Part","Link":[]}]]}"#.to_vec()),
            _ => anyhow::bail!("no {n}"),
        };
        let model3 = br#"{"Version":3,"FileReferences":{"Moc":"a.moc3","Textures":["t/0.png"],"Motions":{"":[{"File":"m/x.motion3.json"}]}}}"#;
        let m = Model::open(model3, &files, &conventions()).unwrap();
        assert_eq!(m.motions, [("x".to_owned(), "m/x.motion3.json".to_owned())]);
        let textures = m.load_textures(&files, &|_| anyhow::bail!("png"), 0).unwrap();
        let view = m.view(100).unwrap();
        assert_eq!((view.width, view.height), (10, 10));
        let px = |i: &Image, x: usize, y: usize| i.rgba[(y * 10 + x) * 4..][..4].to_vec();
        let still = m.render(&m.pose(None), &textures, view, 0.0).unwrap();
        assert_eq!((px(&still, 5, 5), px(&still, 0, 0)), (vec![255, 0, 0, 128], vec![0, 0, 0, 0]));
        let motion = Motion::parse(&files(&m.motions[0].1).unwrap()).unwrap();
        let moved = m.render(&m.pose(Some((&motion, 1.0))), &textures, view, 0.0).unwrap();
        assert_eq!((px(&moved, 9, 5)[3], px(&moved, 4, 5)[3]), (128, 0));
        // 贴图不够：报错，不是不画。
        assert!(m.render(&m.pose(None), &[], view, 0.0).is_err());
        assert!(Model::open(b"{}", &files, &conventions()).is_err());
        // 写了的引用必须读得到、解得开；看不懂的 UserData 报错。
        let with = |refs: &str| format!(r#"{{"FileReferences":{{"Moc":"a.moc3","Textures":["t/0.png"],{refs}}}}}"#).into_bytes();
        let marked = Model::open(&with(r#""UserData":"u.userdata3.json""#), &files, &conventions()).unwrap();
        assert!(marked.draws(&marked.pose(None), view, 4.0, 1).unwrap()[0].mosaic > 0.0);
        for refs in [r#""UserData":"missing.json""#, r#""UserData":"broken.json""#, r#""Pose":"missing.json""#] {
            assert!(Model::open(&with(refs), &files, &conventions()).is_err(), "{refs}");
        }
        // 看不懂的用户数据：照原样画，报在 notes 里；引擎没有马赛克约定时标了马赛克的也是看不懂的。
        let odd = Model::open(&with(r#""UserData":"bad.userdata3.json""#), &files, &conventions()).unwrap();
        assert!(odd.notes.len() == 1 && odd.mosaic.is_empty());
        assert_eq!(Model::open(&with(r#""UserData":"u.userdata3.json""#), &files, &Conventions::default()).unwrap().notes.len(), 1);
        assert!(Model::open(&with(r#""Pose":"p.pose3.json""#), &files, &conventions()).is_ok());
    }

    #[test]
    fn rig_geometry_expression_and_pose_with() {
        let moc = moc3::tests::sample();
        let tex = ktx(&Image { width: 2, height: 2, rgba: [255, 0, 0, 255].repeat(4) });
        let files = |n: &str| {
            match n {
            "a.moc3" => Ok(moc.clone()),
            "t/0.png" => Ok(tex.clone()),
            "e/happy.exp3.json" => Ok(br#"{"Type":"Live2D Expression","Parameters":[{"Id":"Param","Value":0.5,"Blend":"Add"}]}"#.to_vec()),
            "m\\x.motion3.json" => {
                Ok(br#"{"Meta":{"Duration":1.0,"Fps":30,"Loop":true},"Curves":[{"Target":"Parameter","Id":"Param","Segments":[0,-1,0,1,1]},{"Target":"PartOpacity","Id":"Part","Segments":[0,0.4]}]}"#.to_vec())
            }
            _ => anyhow::bail!("no {n}"),
        }
        };
        let model3 = br#"{"Version":3,"FileReferences":{"Moc":"a.moc3","Textures":["t/0.png"],"Expressions":[{"Name":"Happy","File":"e/happy.exp3.json"}],"Motions":{"":[{"File":"m\\x.motion3.json"}]}},"Groups":[{"Target":"Parameter","Name":"EyeBlink","Ids":["Param"]}],"HitAreas":[{"Id":"Mesh","Name":"Body"}]}"#;
        let m = Model::open(model3, &files, &conventions()).unwrap();
        // 反斜杠路径也能正确取出动作名，并读取 Expressions / Groups / HitAreas 元数据。
        assert_eq!(m.motions, [("x".to_owned(), "m\\x.motion3.json".to_owned())]);
        assert_eq!(m.expressions, [("Happy".to_owned(), "e/happy.exp3.json".to_owned())]);
        assert_eq!(m.groups, [("EyeBlink".to_owned(), vec!["Param".to_owned()])]);
        assert_eq!(m.hit_areas, [("Body".to_owned(), "Mesh".to_owned())]);
        assert_eq!(m.parameters().ids, ["Param"]);
        assert_eq!(m.parts().ids, ["Part"]);
        assert_eq!(m.deformers().ids, ["Warp"]);
        assert_eq!(m.meshes().ids, ["Mesh"]);
        assert_eq!(m.moc().version, 1);

        // 验证 apply_expression + pose_with + evaluate_motion
        let expr = Expression::parse(&files("e/happy.exp3.json").unwrap()).unwrap();
        let mut params = m.parameters().default.clone();
        m.apply_expression(&expr, &mut params);
        assert!((params[0] - 0.5).abs() < 1e-6);
        let p_custom = m.pose_with(&params, Some(&[0.5]));
        assert!((p_custom.parameters[0] - 0.5).abs() < 1e-6);
        assert!((p_custom.part_opacity[0] - 0.5).abs() < 1e-6);

        let motion = Motion::parse(&files("m\\x.motion3.json").unwrap()).unwrap();
        let mut m_params = vec![0.0];
        let mut m_parts = vec![1.0];
        m.evaluate_motion(&motion, 1.0, &mut m_params, &mut m_parts);
        assert!((m_params[0] - 1.0).abs() < 1e-6);
        assert!((m_parts[0] - 0.4).abs() < 1e-6);

        // rig_geometry：Warp 控制网、Mesh 顶点/三角/包围盒与 HitArea 包围盒
        let view = m.view(100).unwrap();
        let rig = m.rig_geometry(&m.pose(None), view);
        let texs = m.load_textures(&files, &|_| unreachable!(), 0).unwrap();
        let (img_pair, rig_pair) = m.render_with_rig(&m.pose(None), &texs, view, 0.0).unwrap();
        let img_solo = m.render(&m.pose(None), &texs, view, 0.0).unwrap();
        assert_eq!(img_pair.rgba, img_solo.rgba);
        assert_eq!(rig_pair, rig);
        assert_eq!((rig.width, rig.height), (10, 10));
        assert!(rig.rotations.is_empty());
        assert_eq!(rig.warps.len(), 1);
        assert_eq!((rig.warps[0].index, rig.warps[0].id.as_str(), rig.warps[0].rows, rig.warps[0].cols, rig.warps[0].shown), (0, "Warp", 1, 1, true));
        assert_eq!(rig.warps[0].points, vec![[0.0, 0.0], [10.0, 0.0], [0.0, 10.0], [10.0, 10.0]]);
        assert_eq!(rig.meshes.len(), 1);
        assert_eq!((rig.meshes[0].index, rig.meshes[0].id.as_str(), rig.meshes[0].deformer, rig.meshes[0].shown), (0, "Mesh", Some(0), true));
        assert_eq!(rig.meshes[0].triangles, vec![[0, 1, 2], [1, 3, 2]]);
        assert_eq!(rig.meshes[0].bounds, Some([2.5, 2.5, 7.5, 7.5]));
        assert_eq!(rig.hit_areas.len(), 1);
        assert_eq!(rig.hit_areas[0], RigHitArea { name: "Body".into(), mesh_id: "Mesh".into(), bounds: Some([2.5, 2.5, 7.5, 7.5]) });

        // 含旋转变形器与 y_up = true 的 RigRotation 测试。
        let mut rot_m = m;
        rot_m.moc.canvas.up = true;
        rot_m.moc.deformers.ids.push("Rot".into());
        rot_m.moc.deformers.binding.push(0);
        rot_m.moc.deformers.visible.push(1);
        rot_m.moc.deformers.enabled.push(1);
        rot_m.moc.deformers.part.push(0);
        rot_m.moc.deformers.parent.push(-1);
        rot_m.moc.deformers.kind.push(1);
        rot_m.moc.deformers.index.push(0);
        rot_m.moc.rotations.binding.push(0);
        rot_m.moc.rotations.keyforms.begin.push(0);
        rot_m.moc.rotations.keyforms.count.push(1);
        rot_m.moc.rotations.base_angle.push(15.0);
        rot_m.moc.rotations.opacity.push(1.0);
        rot_m.moc.rotations.angle.push(30.0);
        rot_m.moc.rotations.x.push(0.2);
        rot_m.moc.rotations.y.push(0.3);
        rot_m.moc.rotations.scale.push(2.0);
        rot_m.moc.rotations.reflect_x.push(1);
        rot_m.moc.rotations.reflect_y.push(0);
        let rig_rot = rot_m.rig_geometry(&rot_m.pose(None), view);
        assert_eq!(rig_rot.rotations.len(), 1);
        let r0 = &rig_rot.rotations[0];
        assert_eq!((r0.index, r0.id.as_str(), r0.parent, r0.part, r0.shown), (1, "Rot", None, Some(0), true));
        assert!((r0.origin[0] - 7.0).abs() < 1e-5 && (r0.origin[1] - 2.0).abs() < 1e-5, "{:?}", r0.origin);
        assert!((r0.angle_deg - (-45.0)).abs() < 1e-5, "{}", r0.angle_deg);
        assert_eq!(r0.scale, [-2.0, 2.0]);
    }

    #[test]
    fn open_fast_and_load_textures_par() {
        let moc = moc3::tests::sample();
        let tex0 = ktx(&Image { width: 2, height: 2, rgba: [255, 0, 0, 255].repeat(4) });
        let tex1 = b"fake-png".to_vec();
        let files = |n: &str| match n {
            "a.moc3" => Ok(moc.clone()),
            "t/0.ktx" => Ok(tex0.clone()),
            "t/1.png" => Ok(tex1.clone()),
            _ => anyhow::bail!("no {n}"),
        };
        let model3 = br#"{"Version":3,"FileReferences":{"Moc":"a.moc3","Textures":["t/0.ktx","t/1.png"]}}"#;
        let m = Model::open_fast(model3, &files, &conventions()).unwrap();
        let png = |_: &[u8]| Ok(Image { width: 2, height: 2, rgba: [0, 255, 0, 255].repeat(4) });
        let seq = m.load_textures(&files, &png, 0).unwrap();
        let par = m.load_textures_par(&files, &png, 0).unwrap();
        assert_eq!(seq.len(), 2);
        assert_eq!(par.len(), 2);
        assert_eq!(par[0].levels, seq[0].levels);
        assert_eq!(par[1].levels, seq[1].levels);
    }

    #[test]
    fn inspect_report_exposes_all_live2d_metadata() {
        let moc = moc3::tests::sample();
        let tex = ktx(&Image { width: 2, height: 2, rgba: [255, 0, 0, 255].repeat(4) });
        let files = |n: &str| {
            match n {
            "a.moc3" => Ok(moc.clone()),
            "t/0.ktx" => Ok(tex.clone()),
            "a.pose3.json" => Ok(br#"{"Type":"Live2D Pose","FadeInTime":0.4,"Groups":[[{"Id":"Part","Link":[]}]]}"#.to_vec()),
            "a.physics3.json" => Ok(br#"{"Version":3,"Meta":{"PhysicsSettingCount":1,"TotalInputCount":1,"TotalOutputCount":1,"VertexCount":2,"Fps":60.0,"EffectiveForces":{"Gravity":{"X":0.0,"Y":-1.0},"Wind":{"X":0.2,"Y":0.0}},"PhysicsDictionary":[{"Id":"PhysicsSetting1","Name":"Hair"}]},"PhysicsSettings":[{"Id":"PhysicsSetting1","Input":[{}],"Output":[{}],"Vertices":[{},{}]}]}"#.to_vec()),
            "a.cdi3.json" => Ok(br#"{"Version":3,"Parameters":[{"Id":"Param","GroupId":"ParamGroup1","Name":"Head Angle X"}],"ParameterGroups":[{"Id":"ParamGroup1","GroupId":"","Name":"Head"}],"Parts":[{"Id":"Part","Name":"Main Body"}]}"#.to_vec()),
            "a.userdata3.json" => Ok(br#"{"UserData":[{"Target":"ArtMesh","Id":"Mesh","Value":"custom_tag"}]}"#.to_vec()),
            "m/idle.motion3.json" => Ok(br#"{"Version":3,"Meta":{"Duration":2.0,"Fps":30.0,"Loop":true,"AreBeziersRestricted":true,"FadeInTime":0.2,"FadeOutTime":0.3,"CurveCount":1,"TotalSegmentCount":1,"TotalPointCount":2,"UserDataCount":1},"Curves":[{"Target":"Parameter","Id":"Param","Segments":[0.0,0.0,0,2.0,1.0]}],"UserData":[{"Time":0.75,"Value":"BlinkCue"}]}"#.to_vec()),
            _ => anyhow::bail!("no {n}"),
        }
        };
        let model3 = br#"{"Version":3,"Layout":{"Width":2.0,"CenterX":0.0},"FileReferences":{"Moc":"a.moc3","Textures":["t/0.ktx"],"Physics":"a.physics3.json","Pose":"a.pose3.json","DisplayInfo":"a.cdi3.json","UserData":"a.userdata3.json","Motions":{"Idle":[{"File":"m/idle.motion3.json","Sound":"voice/idle.ogg","FadeInTime":0.5,"FadeOutTime":0.6}]}},"Groups":[{"Target":"Parameter","Name":"EyeBlink","Ids":["Param"]}],"HitAreas":[{"Id":"Mesh","Name":"Head"}]}"#;
        let m = Model::open_fast(model3, &files, &conventions()).unwrap();
        let rep = m.inspect_report();

        // moc3 分区
        let moc_sec = rep.sections.iter().find(|s| s.id == "moc3").unwrap();
        assert!(moc_sec.rows.iter().any(|r| r.value == "v1"));
        assert!(moc_sec.rows.iter().any(|r| r.detail.as_deref().is_some_and(|d| d.contains("visible") || d.contains("可见"))));

        // model3 分区
        let m3 = rep.sections.iter().find(|s| s.id == "model3").unwrap();
        assert!(m3.rows.iter().any(|r| r.key == "Version" && r.value == "3"));
        assert!(m3.rows.iter().any(|r| r.key == "Layout" && r.value.contains("Width=2")));

        // pose3 分区
        let pose = rep.sections.iter().find(|s| s.id == "pose3").unwrap();
        assert!(pose.rows.iter().any(|r| r.key == "Type" && r.value == "Live2D Pose"));
        assert!(pose.rows.iter().any(|r| r.key == "FadeInTime" && r.value.contains("0.400")));

        // 动作与 UserData 时间轴标记
        let motions = rep.sections.iter().find(|s| s.id == "motions").unwrap();
        assert!(motions.rows.iter().any(|r| r.key == "[Idle] idle"
            && r.value.contains("Sound=voice/idle.ogg")
            && r.value.contains("FadeIn=0.50s")
            && r.value.contains("FadeOut=0.60s")));
        assert!(
            rep.markers
                .iter()
                .any(|mk| mk.kind == vnab_core::inspect::MarkerKind::Label && mk.label.contains("BlinkCue") && (mk.start_sec - 0.75).abs() < 1e-6)
        );

        // physics3 分区
        let phys = rep.sections.iter().find(|s| s.id == "physics3").unwrap();
        assert!(phys.rows.iter().any(|r| r.key == "Fps" && r.value == "60.0"));
        assert!(phys.rows.iter().any(|r| r.key == "Gravity" && r.value == "(0, -1)"));
        assert!(phys.rows.iter().any(|r| r.key == "Wind" && r.value == "(0.2, 0)"));
        assert!(phys.rows.iter().any(|r| r.key.contains("Hair")));

        // cdi3 显示名称分区
        let cdi = rep.sections.iter().find(|s| s.id == "cdi3").unwrap();
        assert!(cdi.rows.iter().any(|r| r.detail.as_deref().is_some_and(|d| d.contains("Head Angle X"))));
        assert!(cdi.rows.iter().any(|r| r.detail.as_deref().is_some_and(|d| d.contains("Main Body"))));

        // 提示与未知项（未识别的 userdata3）
        assert_eq!(rep.warnings.len(), 1);
        assert!(rep.warnings[0].contains("custom_tag"));
    }
}
