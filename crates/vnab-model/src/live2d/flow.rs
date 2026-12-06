//! 信息流：参数 → 变形器 → 网格的影响关系，以及物理、动作、表情、姿势、参数组、命中区、用户数据各自作用在哪些参数 / 部件 / 网格上。
//!
//! 全部从模型自己的数据推出来：
//! * 关键形绑定（moc3）：对象（部件、变形器、网格、胶合）的关键形按哪些参数插值 → “直接”驱动；
//! * 父变形器链：网格、变形器跟着父变形器动 → 父变形器的参数“经由”它影响子对象；
//! * 融合形状（第 4 版）：参数的融合形状绑定作用在哪些弯曲变形器 / 网格上；约束的参数；
//! * physics3 的输入、输出参数；motion3 的曲线目标；exp3、pose3、model3 的组和命中区、userdata3 的目标。

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use anyhow::{Context, Result};
use rayon::prelude::*;
use serde::Deserialize;
use serde::de::{MapAccess, Visitor};

use super::expression::Expression;
use super::moc3::Moc3;
use super::motion::{Motion, Target};
use super::package::{ByteBuf, Package};
use super::raw;

/// 一个参数影响什么。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Parameter {
    pub id: String,
    pub min: f32,
    pub default: f32,
    pub max: f32,
    pub blend_shape: bool,
    /// 关键形按它插值的对象。
    pub parts: Vec<String>,
    pub deformers: Vec<String>,
    pub art_meshes: Vec<String>,
    pub glues: Vec<String>,
    /// 融合形状作用的弯曲变形器、网格，以及作为融合形状约束参数所约束的对象。
    pub blend_warps: Vec<String>,
    pub blend_meshes: Vec<String>,
    pub blend_constraints: Vec<String>,
    /// 经由变形器（它直接驱动的变形器的子孙）影响到的网格。
    pub art_meshes_through: Vec<String>,
    /// 谁写这个参数：物理、动作、表情。
    pub physics_out: Vec<String>,
    pub physics_in: Vec<String>,
    pub motions: Vec<String>,
    pub expressions: Vec<String>,
    pub groups: Vec<String>,
}

/// 变形器树的一项。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Deformer {
    pub id: String,
    pub kind: String,
    pub parent: Option<String>,
    pub part: Option<String>,
    pub parameters: Vec<String>,
    pub children: Vec<String>,
    pub art_meshes: Vec<String>,
}

/// 网格。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ArtMesh {
    pub id: String,
    pub part: Option<String>,
    /// 父变形器，从近到远。
    pub deformers: Vec<String>,
    pub parameters: Vec<String>,
    pub parameters_through: Vec<String>,
    pub masks: Vec<String>,
    pub texture: i32,
}

/// 物理的一组。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Physics {
    pub id: String,
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
}

/// 一个动作、表情：作用的参数、部件。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Driver {
    pub file: String,
    pub parameters: Vec<String>,
    pub parts: Vec<String>,
    /// 模型整体的目标（`Opacity`、`EyeBlink`、`LipSync`）。
    pub model: Vec<String>,
    /// 模型里没有的参数 / 部件（Cubism 对它们不起作用）。
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Flow {
    pub parameters: Vec<Parameter>,
    pub deformers: Vec<Deformer>,
    pub art_meshes: Vec<ArtMesh>,
    pub physics: Vec<Physics>,
    pub motions: Vec<Driver>,
    pub expressions: Vec<Driver>,
    /// 姿势：互斥的组，每组（部件，连带的部件）。
    pub pose: Vec<Vec<(String, Vec<String>)>>,
    /// model3 的参数组（名字 → 参数）。
    pub groups: Vec<(String, Vec<String>)>,
    /// 命中区（名字 → 网格）。
    pub hit_areas: Vec<(String, String)>,
    /// userdata3：（目标种类、对象、值）。
    pub user_data: Vec<(String, String, String)>,
}

fn opt(i: i32, ids: &[String]) -> Option<String> {
    usize::try_from(i).ok().and_then(|k| ids.get(k)).cloned()
}

/// 保持插入顺序的 O(1) 去重列表（键借用自已有模型/文档切片，避免重复克隆与 O(M²) 线性查找）。
#[derive(Default)]
struct UniqueList<'a> {
    items: Vec<String>,
    seen: HashSet<&'a str>,
}

impl<'a> UniqueList<'a> {
    fn push(&mut self, s: &'a str) {
        if self.seen.insert(s) {
            self.items.push(s.to_owned());
        }
    }

    fn into_vec(self) -> Vec<String> {
        self.items
    }
}

#[derive(Default)]
struct ParamAcc<'a> {
    parts: UniqueList<'a>,
    deformers: UniqueList<'a>,
    art_meshes: UniqueList<'a>,
    glues: UniqueList<'a>,
    blend_warps: UniqueList<'a>,
    blend_meshes: UniqueList<'a>,
    blend_constraints: UniqueList<'a>,
    art_meshes_through: UniqueList<'a>,
}

/// 只从 moc3 推（参数、变形器、网格）。
pub fn of_moc(m: &Moc3) -> Flow {
    let p = &m.parameters;
    // 参数绑定 → 参数。
    let mut binding_param = vec![usize::MAX; m.keys.begin.len()];
    for i in 0..p.ids.len() {
        for b in p.bindings.get(i) {
            if let Some(slot) = binding_param.get_mut(b) {
                *slot = i;
            }
        }
    }
    // 关键形绑定 → 参数。
    let params_of = |kb: i32| -> Vec<usize> {
        let Ok(kb) = usize::try_from(kb) else { return Vec::new() };
        m.bindings
            .get(kb)
            .filter_map(|k| usize::try_from(m.binding_indices[k]).ok())
            .filter_map(|b| binding_param.get(b).copied())
            .filter(|x| *x != usize::MAX)
            .collect()
    };
    let mut acc: Vec<ParamAcc<'_>> = (0..p.ids.len()).map(|_| ParamAcc::default()).collect();
    for (i, id) in m.parts.ids.iter().enumerate() {
        for k in params_of(m.parts.binding[i]) {
            acc[k].parts.push(id.as_str());
        }
    }
    let d = &m.deformers;
    // 预计算每个变形器直接绑定的参数下标，避免在网格循环里对每个祖先变形器反复分配。
    let def_params: Vec<Vec<usize>> = (0..d.ids.len()).map(|i| params_of(d.binding[i])).collect();
    let mut def_children: Vec<UniqueList<'_>> = (0..d.ids.len()).map(|_| UniqueList::default()).collect();
    let mut def_meshes: Vec<UniqueList<'_>> = (0..d.ids.len()).map(|_| UniqueList::default()).collect();
    for (i, params) in def_params.iter().enumerate() {
        let id = d.ids[i].as_str();
        for &k in params {
            acc[k].deformers.push(id);
        }
        if let Ok(parent) = usize::try_from(d.parent[i])
            && let Some(slot) = def_children.get_mut(parent)
        {
            slot.push(id);
        }
    }
    // 变形器链上的参数（自己 + 各级父变形器）。
    let chain = |mut at: Option<usize>| -> Vec<usize> {
        let mut out = Vec::new();
        while let Some(i) = at {
            out.push(i);
            at = usize::try_from(d.parent[i]).ok();
        }
        out
    };
    let me = &m.meshes;
    let mut meshes = Vec::with_capacity(me.ids.len());
    for i in 0..me.ids.len() {
        let id = me.ids[i].as_str();
        let own: Vec<usize> = params_of(me.binding[i]);
        for &k in &own {
            acc[k].art_meshes.push(id);
        }
        let up = chain(usize::try_from(me.deformer[i]).ok());
        if let Some(&first) = up.first() {
            def_meshes[first].push(id);
        }
        let mut through = UniqueList::default();
        for &di in &up {
            for &k in &def_params[di] {
                if !own.contains(&k) {
                    through.push(p.ids[k].as_str());
                    acc[k].art_meshes_through.push(id);
                }
            }
        }
        meshes.push(ArtMesh {
            id: id.to_owned(),
            part: opt(me.part[i], &m.parts.ids),
            deformers: up.iter().map(|k| d.ids[*k].clone()).collect(),
            parameters: own.iter().map(|k| p.ids[*k].clone()).collect(),
            parameters_through: through.into_vec(),
            masks: me.masks.get(i).filter_map(|k| opt(m.masks[k], &me.ids)).collect(),
            texture: me.texture[i],
        });
    }
    for (i, id) in m.glues.ids.iter().enumerate() {
        for k in params_of(m.glues.binding[i]) {
            acc[k].glues.push(id.as_str());
        }
    }
    // 融合形状：参数的融合绑定 → 作用的弯曲变形器 / 网格（O(1) 反查表）。
    let bl = &m.blend;
    let warp_ids: Vec<&str> = {
        let mut v = vec![""; m.warps.binding.len()];
        for i in 0..d.ids.len() {
            if d.kind[i] == 0
                && let Some(x) = usize::try_from(d.index[i]).ok().and_then(|k| v.get_mut(k))
            {
                *x = d.ids[i].as_str();
            }
        }
        v
    };
    let mut blend_binding_param = vec![usize::MAX; bl.keys.begin.len()];
    let n_blend_params = p.ids.len().min(p.blend_bindings.begin.len()).min(p.blend_bindings.count.len());
    for i in 0..n_blend_params {
        for b in p.blend_bindings.get(i) {
            if let Some(slot) = blend_binding_param.get_mut(b)
                && *slot == usize::MAX
            {
                *slot = i;
            }
        }
    }
    let mesh_ids: Vec<&str> = me.ids.iter().map(String::as_str).collect();
    for (targets, ranges, names, warp) in [(&bl.warp, &bl.warp_bindings, &warp_ids, true), (&bl.mesh, &bl.mesh_bindings, &mesh_ids, false)] {
        for (n, t) in targets.iter().enumerate() {
            let Some(&name) = usize::try_from(*t).ok().and_then(|k| names.get(k)) else { continue };
            for b in ranges.get(n) {
                if let Some(k) = usize::try_from(bl.binding[b]).ok().and_then(|idx| blend_binding_param.get(idx).copied()).filter(|&k| k != usize::MAX) {
                    if warp {
                        acc[k].blend_warps.push(name);
                    } else {
                        acc[k].blend_meshes.push(name);
                    }
                }
                for ci in bl.constraints.get(b) {
                    let Ok(c) = usize::try_from(bl.constraint_indices[ci]) else { continue };
                    let Some(&cp) = bl.constraint_parameter.get(c) else { continue };
                    if let Some(cp) = usize::try_from(cp).ok().filter(|&x| x < acc.len()) {
                        acc[cp].blend_constraints.push(name);
                    }
                }
            }
        }
    }
    let params: Vec<Parameter> = acc
        .into_iter()
        .enumerate()
        .map(|(i, a)| Parameter {
            id: p.ids[i].clone(),
            min: p.min[i],
            default: p.default[i],
            max: p.max[i],
            blend_shape: p.kind[i] == 1,
            parts: a.parts.into_vec(),
            deformers: a.deformers.into_vec(),
            art_meshes: a.art_meshes.into_vec(),
            glues: a.glues.into_vec(),
            blend_warps: a.blend_warps.into_vec(),
            blend_meshes: a.blend_meshes.into_vec(),
            blend_constraints: a.blend_constraints.into_vec(),
            art_meshes_through: a.art_meshes_through.into_vec(),
            ..Parameter::default()
        })
        .collect();
    let deformers: Vec<Deformer> = def_params
        .into_iter()
        .zip(def_children)
        .zip(def_meshes)
        .enumerate()
        .map(|(i, ((dp, children), d_meshes))| Deformer {
            id: d.ids[i].clone(),
            kind: raw::DEFORMER_TYPES.get(d.kind[i] as usize).copied().unwrap_or("?").to_owned(),
            parent: opt(d.parent[i], &d.ids),
            part: opt(d.part[i], &m.parts.ids),
            parameters: dp.into_iter().map(|k| p.ids[k].clone()).collect(),
            children: children.into_vec(),
            art_meshes: d_meshes.into_vec(),
        })
        .collect();
    Flow { parameters: params, deformers, art_meshes: meshes, ..Flow::default() }
}

fn from_json<T: for<'a> Deserialize<'a>>(b: &[u8]) -> Result<T> {
    super::json(b)
}

fn norm_driver_key(s: &str) -> String {
    s.replace('\\', "/").to_lowercase()
}

/// 保留 JSON 键出现次序的 `FileReferences.Motions` 反序列化。
fn deserialize_ordered_motion_groups<'de, D>(deserializer: D) -> std::result::Result<Vec<(String, Vec<MotionRef>)>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct OrderedGroups;
    impl<'de> Visitor<'de> for OrderedGroups {
        type Value = Vec<(String, Vec<MotionRef>)>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a map of motion groups")
        }

        fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
            Ok(Vec::new())
        }

        fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut out = Vec::new();
            while let Some((k, v)) = map.next_entry::<String, Vec<MotionRef>>()? {
                out.push((k, v));
            }
            Ok(out)
        }
    }
    deserializer.deserialize_any(OrderedGroups)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Model3FlowFile {
    file_references: Option<Model3FlowRefs>,
    #[serde(default)]
    groups: Vec<Model3GroupRef>,
    #[serde(default)]
    hit_areas: Vec<Model3HitAreaRef>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Model3FlowRefs {
    #[serde(default)]
    moc: Option<String>,
    #[serde(default)]
    physics: Option<String>,
    #[serde(default)]
    pose: Option<String>,
    #[serde(default)]
    user_data: Option<String>,
    #[serde(default, deserialize_with = "deserialize_ordered_motion_groups")]
    motions: Vec<(String, Vec<MotionRef>)>,
    #[serde(default)]
    expressions: Vec<ExpressionRef>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct MotionRef {
    #[serde(default)]
    file: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ExpressionRef {
    #[serde(default)]
    file: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Model3GroupRef {
    #[serde(default)]
    name: String,
    #[serde(default)]
    ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Model3HitAreaRef {
    #[serde(default)]
    name: String,
    #[serde(default)]
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PhysicsFlowFile {
    #[serde(default)]
    physics_settings: Vec<PhysicsSettingRef>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PhysicsSettingRef {
    #[serde(default)]
    id: String,
    #[serde(default)]
    input: Vec<PhysicsInputRef>,
    #[serde(default)]
    output: Vec<PhysicsOutputRef>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PhysicsInputRef {
    #[serde(default)]
    source: Option<TargetIdRef>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PhysicsOutputRef {
    #[serde(default)]
    destination: Option<TargetIdRef>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct TargetIdRef {
    #[serde(default)]
    id: Option<String>,
}

/// 轻量动作文件视图：省略 `Segments` 字段，由 `serde_json` 零分配跳过海量浮点曲线数组。
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct MotionFlowFile {
    #[serde(default)]
    curves: Vec<DriverTargetItem>,
}

/// 轻量表情文件视图：仅提取目标与参数 ID。
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ExpFlowFile {
    #[serde(default)]
    parameters: Vec<DriverTargetItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DriverTargetItem {
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PoseFlowFile {
    #[serde(default)]
    groups: Vec<Vec<PoseFlowNode>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PoseFlowNode {
    #[serde(default)]
    id: String,
    #[serde(default)]
    link: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UserDataFlowFile {
    #[serde(default)]
    user_data: Vec<UserDataFlowNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UserDataFlowNode {
    #[serde(default)]
    target: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    value: String,
}

fn driver_from_items(file: &str, items: &[DriverTargetItem], index: &HashMap<&str, usize>, parts: &HashSet<&str>) -> Driver {
    let mut parameters = UniqueList::default();
    let mut part_list = UniqueList::default();
    let mut model = UniqueList::default();
    let mut missing = UniqueList::default();
    for c in items {
        let id = c.id.as_str();
        match c.target.as_deref().unwrap_or("Parameter") {
            "Parameter" if index.contains_key(id) => parameters.push(id),
            "PartOpacity" if parts.contains(id) => part_list.push(id),
            "Model" => model.push(id),
            _ => missing.push(id),
        }
    }
    Driver { file: file.to_owned(), parameters: parameters.into_vec(), parts: part_list.into_vec(), model: model.into_vec(), missing: missing.into_vec() }
}

fn driver_from_motion(file: &str, motion: &Motion, index: &HashMap<&str, usize>, parts: &HashSet<&str>) -> Driver {
    let mut parameters = UniqueList::default();
    let mut part_list = UniqueList::default();
    let mut model = UniqueList::default();
    let mut missing = UniqueList::default();
    for c in &motion.curves {
        let id = c.id.as_str();
        match c.target {
            Target::Parameter if index.contains_key(id) => parameters.push(id),
            Target::PartOpacity if parts.contains(id) => part_list.push(id),
            Target::Model => model.push(id),
            _ => missing.push(id),
        }
    }
    Driver { file: file.to_owned(), parameters: parameters.into_vec(), parts: part_list.into_vec(), model: model.into_vec(), missing: missing.into_vec() }
}

fn driver_from_expression(file: &str, expr: &Expression, index: &HashMap<&str, usize>) -> Driver {
    let mut parameters = UniqueList::default();
    let mut missing = UniqueList::default();
    for ep in &expr.parameters {
        let id = ep.id.as_str();
        if index.contains_key(id) {
            parameters.push(id);
        } else {
            missing.push(id);
        }
    }
    Driver { file: file.to_owned(), parameters: parameters.into_vec(), parts: Vec::new(), model: Vec::new(), missing: missing.into_vec() }
}

/// 整个包：moc3 加上 model3 引用的各个文件（走轻量 `serde_json` 与快速 moc3 解析路径）。
pub fn of_package<B: ByteBuf + Sync>(p: &Package<B>) -> Result<Flow> {
    let model3: Model3FlowFile = from_json(&p.read(p.model3()?)?).context("model3.json")?;
    let refs = model3.file_references.as_ref().context("model3.json: FileReferences")?;
    let moc_name = refs.moc.as_deref().context("model3.json: Moc")?;
    let moc = Moc3::parse_fast(&p.file(moc_name)?).with_context(|| moc_name.to_owned())?;
    of_loaded_inner(p, &moc, model3, &[], &[])
}

/// 复用已解析的 [`Moc3`] 从包中快速推导信息流（跳过二次 `.moc3` 解压与解析，
/// 并行以轻量 `serde_json` 跳过 `Segments` 浮点数组读取各动作 / 表情的目标）。
pub fn of_loaded<B: ByteBuf + Sync>(p: &Package<B>, moc: &Moc3) -> Result<Flow> {
    let model3: Model3FlowFile = from_json(&p.read(p.model3()?)?).context("model3.json")?;
    of_loaded_inner(p, moc, model3, &[], &[])
}

/// 复用已解析的 [`Moc3`]、已解析动作 `motions`（`(相对路径, &Motion)`）与已解析表情 `expressions`（`(相对路径, &Expression)`）
/// 推导信息流：命中的条目零二次 ZIP 解压、零二次 JSON 解析；未提供的条目自动回退轻量 `serde_json` 读取。
pub fn of_loaded_with_drivers<B: ByteBuf + Sync>(p: &Package<B>, moc: &Moc3, motions: &[(&str, &Motion)], expressions: &[(&str, &Expression)]) -> Result<Flow> {
    let model3: Model3FlowFile = from_json(&p.read(p.model3()?)?).context("model3.json")?;
    of_loaded_inner(p, moc, model3, motions, expressions)
}

fn of_loaded_inner<B: ByteBuf + Sync>(
    p: &Package<B>, moc: &Moc3, model3: Model3FlowFile, motions: &[(&str, &Motion)], expressions: &[(&str, &Expression)],
) -> Result<Flow> {
    let refs = model3.file_references.context("model3.json: FileReferences")?;
    let mut f = of_moc(moc);
    let n_params = f.parameters.len();
    let index: HashMap<&str, usize> = moc.parameters.ids.iter().enumerate().map(|(i, x)| (x.as_str(), i)).collect();
    let parts: HashSet<&str> = moc.parts.ids.iter().map(String::as_str).collect();

    // model3 的组与命中区。
    let mut group_seen: Vec<HashSet<&str>> = (0..n_params).map(|_| HashSet::new()).collect();
    f.groups = model3.groups.into_iter().map(|g| (g.name, g.ids)).collect();
    for (name, ids) in &f.groups {
        for id in ids {
            if let Some(&i) = index.get(id.as_str())
                && group_seen[i].insert(name.as_str())
            {
                f.parameters[i].groups.push(name.clone());
            }
        }
    }
    f.hit_areas = model3.hit_areas.into_iter().map(|h| (h.name, h.id)).collect();

    // 物理。
    if let Some(name) = refs.physics.as_deref() {
        let ph: PhysicsFlowFile = from_json(&p.file(name)?).with_context(|| name.to_owned())?;
        f.physics = ph
            .physics_settings
            .into_iter()
            .map(|s| {
                let inputs = s.input.into_iter().filter_map(|x| x.source?.id).collect();
                let outputs = s.output.into_iter().filter_map(|x| x.destination?.id).collect();
                Physics { id: s.id, inputs, outputs }
            })
            .collect();
        let mut pin_seen: Vec<HashSet<&str>> = (0..n_params).map(|_| HashSet::new()).collect();
        let mut pout_seen: Vec<HashSet<&str>> = (0..n_params).map(|_| HashSet::new()).collect();
        for ph_item in &f.physics {
            for x in &ph_item.inputs {
                if let Some(&i) = index.get(x.as_str())
                    && pin_seen[i].insert(ph_item.id.as_str())
                {
                    f.parameters[i].physics_in.push(ph_item.id.clone());
                }
            }
            for x in &ph_item.outputs {
                if let Some(&i) = index.get(x.as_str())
                    && pout_seen[i].insert(ph_item.id.as_str())
                {
                    f.parameters[i].physics_out.push(ph_item.id.clone());
                }
            }
        }
    }

    // 动作、表情：优先复用调用方已解析实例，其余并行轻量解析（忽略 Segments）。
    let motion_files: Vec<&str> =
        refs.motions.iter().flat_map(|(_, list)| list.iter()).map(|m| m.file.as_deref().context("model3.json: motion without File")).collect::<Result<_>>()?;
    let exp_files: Vec<&str> = refs.expressions.iter().map(|e| e.file.as_deref().context("model3.json: expression without File")).collect::<Result<_>>()?;

    let pre_motions: HashMap<String, &Motion> =
        if motions.is_empty() { HashMap::new() } else { motions.iter().map(|&(k, m)| (norm_driver_key(k), m)).collect() };
    let pre_exps: HashMap<String, &Expression> =
        if expressions.is_empty() { HashMap::new() } else { expressions.iter().map(|&(k, e)| (norm_driver_key(k), e)).collect() };

    let load_motion = |file: &&str| -> Result<Driver> {
        if !pre_motions.is_empty()
            && let Some(&m) = pre_motions.get(&norm_driver_key(file))
        {
            return Ok(driver_from_motion(file, m, &index, &parts));
        }
        let bytes = p.file(file).with_context(|| (*file).to_owned())?;
        let parsed: MotionFlowFile = from_json(&bytes).with_context(|| (*file).to_owned())?;
        Ok(driver_from_items(file, &parsed.curves, &index, &parts))
    };
    let load_exp = |file: &&str| -> Result<Driver> {
        if !pre_exps.is_empty()
            && let Some(&e) = pre_exps.get(&norm_driver_key(file))
        {
            return Ok(driver_from_expression(file, e, &index));
        }
        let bytes = p.file(file).with_context(|| (*file).to_owned())?;
        let parsed: ExpFlowFile = from_json(&bytes).with_context(|| (*file).to_owned())?;
        Ok(driver_from_items(file, &parsed.parameters, &index, &parts))
    };

    f.motions = if motion_files.len() > 1 {
        motion_files.par_iter().map(load_motion).collect::<Result<_>>()?
    } else {
        motion_files.iter().map(load_motion).collect::<Result<_>>()?
    };
    f.expressions =
        if exp_files.len() > 1 { exp_files.par_iter().map(load_exp).collect::<Result<_>>()? } else { exp_files.iter().map(load_exp).collect::<Result<_>>()? };

    let mut motion_seen: Vec<HashSet<&str>> = (0..n_params).map(|_| HashSet::new()).collect();
    for m in &f.motions {
        for id in &m.parameters {
            if let Some(&i) = index.get(id.as_str())
                && motion_seen[i].insert(m.file.as_str())
            {
                f.parameters[i].motions.push(m.file.clone());
            }
        }
    }
    let mut exp_seen: Vec<HashSet<&str>> = (0..n_params).map(|_| HashSet::new()).collect();
    for e in &f.expressions {
        for id in &e.parameters {
            if let Some(&i) = index.get(id.as_str())
                && exp_seen[i].insert(e.file.as_str())
            {
                f.parameters[i].expressions.push(e.file.clone());
            }
        }
    }

    if let Some(name) = refs.pose.as_deref() {
        let pose: PoseFlowFile = from_json(&p.file(name)?).with_context(|| name.to_owned())?;
        f.pose = pose.groups.into_iter().map(|g| g.into_iter().map(|n| (n.id, n.link)).collect()).collect();
    }
    if let Some(name) = refs.user_data.as_deref() {
        let u: UserDataFlowFile = from_json(&p.file(name)?).with_context(|| name.to_owned())?;
        f.user_data = u.user_data.into_iter().map(|n| (n.target, n.id, n.value)).collect();
    }
    Ok(f)
}

fn q(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{7F}' => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn num(x: f32) -> String {
    if x.is_nan() {
        "nan".into()
    } else if x.is_infinite() {
        if x.is_sign_positive() { "inf".into() } else { "-inf".into() }
    } else {
        format!("{x:?}")
    }
}

fn list(v: &[String]) -> String {
    format!("[{}]", v.iter().map(|s| q(s)).collect::<Vec<_>>().join(", "))
}

impl Flow {
    /// 只从 moc3 推导信息流（同 [`of_moc`]）。
    #[must_use]
    pub fn of_moc(m: &Moc3) -> Self {
        of_moc(m)
    }

    /// 从整个 Live2D 包推导信息流（同 [`of_package`]）。
    pub fn of_package<B: ByteBuf + Sync>(p: &Package<B>) -> Result<Self> {
        of_package(p)
    }

    /// 复用已解析的 [`Moc3`] 快速推导信息流（同 [`of_loaded`]）。
    pub fn of_loaded<B: ByteBuf + Sync>(p: &Package<B>, moc: &Moc3) -> Result<Self> {
        of_loaded(p, moc)
    }

    /// 复用已解析的 [`Moc3`] 与动作 / 表情实例快速推导信息流（同 [`of_loaded_with_drivers`]）。
    pub fn of_loaded_with_drivers<B: ByteBuf + Sync>(
        p: &Package<B>, moc: &Moc3, motions: &[(&str, &Motion)], expressions: &[(&str, &Expression)],
    ) -> Result<Self> {
        of_loaded_with_drivers(p, moc, motions, expressions)
    }

    /// 写成 TOML（只供查看、查找，不读回）。
    pub fn to_toml(&self) -> String {
        let mut o = String::from("#! Live2D 信息流：参数 → 变形器 → 网格，物理、动作、表情、姿势作用在哪里（只供查看）\n");
        for p in &self.parameters {
            let _ = writeln!(o, "\n[[parameters]]\nid = {}\nrange = [{}, {}, {}]  # 最小、默认、最大", q(&p.id), num(p.min), num(p.default), num(p.max));
            if p.blend_shape {
                o.push_str("blend_shape = true\n");
            }
            for (k, v) in [
                ("parts", &p.parts),
                ("deformers", &p.deformers),
                ("art_meshes", &p.art_meshes),
                ("art_meshes_through_deformers", &p.art_meshes_through),
                ("glues", &p.glues),
                ("blend_shape_warps", &p.blend_warps),
                ("blend_shape_art_meshes", &p.blend_meshes),
                ("blend_shape_constraints", &p.blend_constraints),
                ("physics_inputs", &p.physics_in),
                ("physics_outputs", &p.physics_out),
                ("motions", &p.motions),
                ("expressions", &p.expressions),
                ("groups", &p.groups),
            ] {
                if !v.is_empty() {
                    let _ = writeln!(o, "{k} = {}", list(v));
                }
            }
        }
        for d in &self.deformers {
            let _ = writeln!(o, "\n[[deformers]]\nid = {}\ntype = {}", q(&d.id), q(&d.kind));
            if let Some(x) = &d.parent {
                let _ = writeln!(o, "parent = {}", q(x));
            }
            if let Some(x) = &d.part {
                let _ = writeln!(o, "part = {}", q(x));
            }
            for (k, v) in [("parameters", &d.parameters), ("children", &d.children), ("art_meshes", &d.art_meshes)] {
                if !v.is_empty() {
                    let _ = writeln!(o, "{k} = {}", list(v));
                }
            }
        }
        for m in &self.art_meshes {
            let _ = writeln!(o, "\n[[art_meshes]]\nid = {}\ntexture = {}", q(&m.id), m.texture);
            if let Some(x) = &m.part {
                let _ = writeln!(o, "part = {}", q(x));
            }
            for (k, v) in
                [("deformers", &m.deformers), ("parameters", &m.parameters), ("parameters_through_deformers", &m.parameters_through), ("masks", &m.masks)]
            {
                if !v.is_empty() {
                    let _ = writeln!(o, "{k} = {}", list(v));
                }
            }
        }
        for p in &self.physics {
            let _ = writeln!(o, "\n[[physics]]\nid = {}\ninputs = {}\noutputs = {}", q(&p.id), list(&p.inputs), list(&p.outputs));
        }
        for (k, v) in [("motions", &self.motions), ("expressions", &self.expressions)] {
            for d in v {
                let _ = writeln!(o, "\n[[{k}]]\nfile = {}\nparameters = {}", q(&d.file), list(&d.parameters));
                for (name, x) in [("parts", &d.parts), ("model", &d.model), ("not_in_model", &d.missing)] {
                    if !x.is_empty() {
                        let _ = writeln!(o, "{name} = {}", list(x));
                    }
                }
            }
        }
        for g in &self.pose {
            o.push_str("\n[[pose]]\nparts = [\n");
            for (id, link) in g {
                let _ = writeln!(o, "  {{ id = {}, link = {} }},", q(id), list(link));
            }
            o.push_str("]\n");
        }
        for (name, ids) in &self.groups {
            let _ = writeln!(o, "\n[[groups]]\nname = {}\nparameters = {}", q(name), list(ids));
        }
        for (name, id) in &self.hit_areas {
            let _ = writeln!(o, "\n[[hit_areas]]\nname = {}\nart_mesh = {}", q(name), q(id));
        }
        for (t, id, v) in &self.user_data {
            let _ = writeln!(o, "\n[[user_data]]\ntarget = {}\nid = {}\nvalue = {}", q(t), q(id), q(v));
        }
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_flow() {
        let p = Package::open(super::super::package::tests::sample()).unwrap();
        let f = of_package(&p).unwrap();
        let param = &f.parameters[0];
        assert_eq!(param.id, "Param");
        // 网格的关键形按 Param 插值；弯曲变形器没有参数；动作写 Param。
        assert_eq!(param.art_meshes, ["Mesh"]);
        assert!(param.deformers.is_empty());
        assert_eq!(param.motions, ["m/x.motion3.json"]);
        assert_eq!(f.art_meshes[0].deformers, ["Warp"]);
        assert_eq!(f.deformers[0].art_meshes, ["Mesh"]);
        assert_eq!(f.user_data, [("ArtMesh".to_owned(), "Mesh".to_owned(), "mosaic".to_owned())]);
        let t = f.to_toml();
        assert!(toml::from_str::<toml::Table>(&t).is_ok(), "{t}");
        // Flow::of_package / Flow::of_loaded / Flow::of_loaded_with_drivers 结果一致。
        assert_eq!(Flow::of_package(&p).unwrap(), f);
        let moc_loaded = Moc3::parse_fast(&p.file("a.moc3").unwrap()).unwrap();
        assert_eq!(Flow::of_loaded(&p, &moc_loaded).unwrap(), f);
        let shared_pkg = Package::open_shared(std::sync::Arc::new(p.bytes.clone())).unwrap();
        assert_eq!(Flow::of_loaded(&shared_pkg, &moc_loaded).unwrap(), f);
        let borrowed_pkg = Package::open_bytes(p.bytes.as_slice()).unwrap();
        assert_eq!(Flow::of_loaded(&borrowed_pkg, &moc_loaded).unwrap(), f);
        let mo_loaded = Motion::parse(&p.file("m/x.motion3.json").unwrap()).unwrap();
        assert_eq!(Flow::of_loaded_with_drivers(&p, &moc_loaded, &[("m/x.motion3.json", &mo_loaded)], &[]).unwrap(), f);
        let mut special = f.clone();
        special.parameters[0].id = "Param\u{7F}X".into();
        special.parameters[0].min = f32::NEG_INFINITY;
        special.parameters[0].default = f32::NAN;
        special.parameters[0].max = f32::INFINITY;
        let ts = special.to_toml();
        assert!(ts.contains("\\u007F") && ts.contains("[-inf, nan, inf]"), "{ts}");
        assert!(toml::from_str::<toml::Table>(&ts).is_ok(), "{ts}");

        // 融合形状约束参数统计。
        let mut moc = Moc3::parse(&super::super::moc3::tests::sample()).unwrap();
        moc.parameters.ids.push("ConstraintParam".into());
        moc.parameters.min.push(0.0);
        moc.parameters.max.push(1.0);
        moc.parameters.default.push(0.0);
        moc.parameters.repeat.push(0);
        moc.parameters.decimals.push(3);
        moc.parameters.kind.push(0);
        moc.parameters.bindings.begin.push(0);
        moc.parameters.bindings.count.push(0);
        moc.parameters.blend_bindings.begin = vec![0, 0];
        moc.parameters.blend_bindings.count = vec![0, 0];
        moc.blend.mesh = vec![0];
        moc.blend.mesh_bindings.begin = vec![0];
        moc.blend.mesh_bindings.count = vec![1];
        moc.blend.binding = vec![-1];
        moc.blend.constraints.begin = vec![0];
        moc.blend.constraints.count = vec![1];
        moc.blend.constraint_indices = vec![0];
        moc.blend.constraint_parameter = vec![1];
        let fc = Flow::of_moc(&moc);
        assert_eq!(fc.parameters[1].blend_constraints, ["Mesh"]);
        assert!(toml::from_str::<toml::Table>(&fc.to_toml()).is_ok());

        // 验证多组动作（保留非字母顺序）、表情、物理、姿势、缺失目标，以及预解析复用跳过二次读包。
        let moc_bytes = super::super::moc3::tests::sample();
        let model3 = br#"{"Version":3,"FileReferences":{"Moc":"a.moc3","Physics":"a.physics3.json","Pose":"a.pose3.json","Expressions":[{"Name":"E1","File":"e/1.exp3.json"}],"Motions":{"Zeta":[{"File":"m/z.motion3.json"}],"Alpha":[{"File":"m/a.motion3.json"}]}},"Groups":[{"Target":"Parameter","Name":"G","Ids":["Param","Param"]}],"HitAreas":[{"Id":"Mesh","Name":"Body"}]}"#;
        let physics = br#"{"Version":3,"PhysicsSettings":[{"Id":"Ph1","Input":[{"Source":{"Target":"Parameter","Id":"Param"}}],"Output":[{"Destination":{"Target":"Parameter","Id":"Param"}}]}]}"#;
        let pose = br#"{"Type":"Live2D Pose","Groups":[[{"Id":"Part","Link":[]}]]}"#;
        let exp = br#"{"Type":"Live2D Expression","Parameters":[{"Id":"Param","Value":0.5},{"Id":"Ghost","Value":1.0}]}"#;
        let mz = br#"{"Version":3,"Meta":{"Duration":1.0,"Fps":30.0,"Loop":false},"Curves":[{"Target":"Parameter","Id":"Param","Segments":[0,0,0,1,1]},{"Target":"Model","Id":"Opacity","Segments":[0,1]}]}"#;
        let ma = br#"{"Version":3,"Meta":{"Duration":1.0,"Fps":30.0,"Loop":false},"Curves":[{"Target":"PartOpacity","Id":"Part","Segments":[0,1]},{"Target":"Parameter","Id":"MissingParam","Segments":[0,0]}]}"#;
        let zip_full = crate::zip::tests::build(&[
            ("a.model3.json", model3, false),
            ("a.moc3", &moc_bytes, false),
            ("a.physics3.json", physics, false),
            ("a.pose3.json", pose, false),
            ("e/1.exp3.json", exp, false),
            ("m/z.motion3.json", mz, false),
            ("m/a.motion3.json", ma, false),
        ]);
        let pkg_full = Package::open(zip_full).unwrap();
        let f_full = Flow::of_package(&pkg_full).unwrap();
        assert_eq!(f_full.motions.iter().map(|d| d.file.as_str()).collect::<Vec<_>>(), vec!["m/z.motion3.json", "m/a.motion3.json"]);
        assert_eq!(f_full.motions[0].model, vec!["Opacity"]);
        assert_eq!(f_full.motions[1].parts, vec!["Part"]);
        assert_eq!(f_full.motions[1].missing, vec!["MissingParam"]);
        assert_eq!(f_full.expressions[0].parameters, vec!["Param"]);
        assert_eq!(f_full.expressions[0].missing, vec!["Ghost"]);
        assert_eq!(f_full.parameters[0].groups, vec!["G"]);
        assert_eq!(f_full.parameters[0].physics_in, vec!["Ph1"]);
        assert_eq!(f_full.parameters[0].physics_out, vec!["Ph1"]);
        assert_eq!(f_full.parameters[0].expressions, vec!["e/1.exp3.json"]);
        assert_eq!(f_full.pose, vec![vec![("Part".to_owned(), Vec::new())]]);

        // 用不含 m/z、m/a、e/1 的最小包配合已解析驱动，证明命中的条目确实不会再从 ZIP 读取或解析。
        let moc_fast = Moc3::parse_fast(&moc_bytes).unwrap();
        let parsed_mz = Motion::parse(mz).unwrap();
        let parsed_ma = Motion::parse(ma).unwrap();
        let parsed_exp = Expression::parse(exp).unwrap();
        let zip_no_drivers = crate::zip::tests::build(&[("a.model3.json", model3, false), ("a.physics3.json", physics, false), ("a.pose3.json", pose, false)]);
        let pkg_no_drivers = Package::open(zip_no_drivers).unwrap();
        let f_reused = Flow::of_loaded_with_drivers(
            &pkg_no_drivers,
            &moc_fast,
            &[("m\\z.motion3.json", &parsed_mz), ("m/a.motion3.json", &parsed_ma)],
            &[("E/1.EXP3.JSON", &parsed_exp)],
        )
        .unwrap();
        assert_eq!(f_reused, f_full);
    }
}
