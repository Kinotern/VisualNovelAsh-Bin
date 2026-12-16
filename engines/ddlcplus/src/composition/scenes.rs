//! Conservative traversal of the serialized visual control flow. Branches own
//! separate actor maps; replacing a tag can never accumulate its expressions.
use super::{
    blocks::{array, int, text},
    definitions::{Definition, Definitions},
    placement::{Placement, eval},
    render::{Plan, mul},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    hash::{Hash, Hasher},
    sync::Arc,
};
use vnab_core::Task;
use vnab_unity::Value;

#[derive(Clone)]
struct Actor {
    runtime: super::runtime::Root,
    key: String,
    definition: Result<Definition, String>,
    placement: Placement,
    z: i64,
    order: u64,
    layer: String,
    parent: String,
    problem: Option<String>,
    notes: Vec<String>,
    generated_effect: bool,
    bind: [f64; 4],
}
#[derive(Clone, Default)]
struct Visual {
    actors: BTreeMap<String, Actor>,
    layers: BTreeMap<String, Placement>,
    layer_specs: BTreeMap<String, super::runtime::layer::Spec>,
    order: u64,
    has_scene: bool,
    conditions: BTreeMap<String, bool>,
    incomplete: Option<String>,
    notes: Vec<String>,
}
#[derive(Clone)]
struct Cursor {
    label: String,
    pc: usize,
    returns: Vec<(String, usize)>,
    visual: Visual,
}
#[derive(Clone)]
pub(crate) struct Scene {
    pub roots: Vec<super::runtime::Root>,
    pub label: String,
    pub location: String,
    pub plan: Result<Arc<Plan>, String>,
    pub notes: Vec<String>,
}
#[derive(Default)]
pub(crate) struct Scenes {
    pub scenes: Vec<Scene>,
    pub warnings: BTreeMap<String, usize>,
}

fn named(show: &Value) -> String {
    if int(show, "HasSynonym") != 0 {
        text(show, "As").into()
    } else if int(show, "HasParent") != 0 && !text(show, "Variant").is_empty() {
        text(show, "Variant").into()
    } else {
        text(show, "ImageName").into()
    }
}
fn asset(show: &Value) -> String {
    let image = text(show, "ImageName");
    let variant = text(show, "Variant");
    if variant.is_empty() { image.into() } else { format!("{image} {variant}") }
}
fn cg(plan: &Plan) -> bool {
    plan.parts.iter().any(|p| {
        let path = p.name.to_ascii_lowercase();
        (path.contains("/cg/") || path.contains("/plus_cg/")) && !path.trim_end_matches(".png").ends_with("_bg")
    })
}
fn signature(visual: &Visual) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    visual.has_scene.hash(&mut h);
    let mut sorted: Vec<_> = visual.actors.iter().collect();
    sorted.sort_by_key(|(_, a)| (a.z, a.order));
    for (tag, a) in sorted {
        tag.hash(&mut h);
        a.key.hash(&mut h);
        a.z.hash(&mut h);
        a.layer.hash(&mut h);
        a.parent.hash(&mut h);
        a.problem.hash(&mut h);
        for n in a.bind {
            n.to_bits().hash(&mut h)
        }
        for n in a.placement.values {
            n.to_bits().hash(&mut h)
        }
    }
    for (name, p) in &visual.layers {
        name.hash(&mut h);
        for n in p.values {
            n.to_bits().hash(&mut h)
        }
    }
    for (name, spec) in &visual.layer_specs {
        name.hash(&mut h);
        spec.transform.hash(&mut h);
        format!("{:?}", spec.args).hash(&mut h);
    }
    // Conditions do not affect pixel identity, but do affect feasible control flow.
    visual.conditions.hash(&mut h);
    visual.incomplete.hash(&mut h);
    format!("{:016x}", h.finish())
}
fn remove(visual: &mut Visual, tag: &str) {
    let children: Vec<_> = visual.actors.iter().filter(|(_, a)| a.parent == tag).map(|(k, _)| k.clone()).collect();
    visual.actors.remove(tag);
    for child in children {
        remove(visual, &child)
    }
}
fn show(visual: &mut Visual, value: &Value, defs: &mut Definitions) -> Result<()> {
    let tag = named(value);
    ensure!(!tag.is_empty(), "empty show tag");
    let transform = text(value, "TransformName");
    if int(value, "IsLayer") != 0 {
        let dummy = Definition { plan: Arc::new(Plan { size: [1280, 720], parts: vec![] }), delta: Placement::default(), notes: vec![] };
        let initial = visual.layers.get(&tag).cloned().unwrap_or_default();
        let transform = if transform.is_empty() { "resetlayer" } else { transform };
        let (delta, _) =
            defs.transform(transform, array(value, "TransformCallParameters"), &dummy, "main")?;
        visual.layers.entry(tag.clone()).or_default().apply(&delta);
        visual.layer_specs.insert(
            tag.clone(),
            super::runtime::layer::Spec {
                name: tag,
                transform: transform.to_owned(),
                args: array(value, "TransformCallParameters").to_vec(),
                initial,
            },
        );
        return Ok(());
    }
    let mut key = asset(value);
    let existing = visual.actors.get(&tag).cloned();
    // `show natsuki at ...` changes placement without selecting another face.
    if text(value, "Variant").is_empty() && existing.is_some() && !defs.blocks.contains_key(&key) {
        key = existing.as_ref().unwrap().key.clone()
    }
    let definition = if !defs.blocks.contains_key(&key) {
        // RunShowInstruction still allocates/clears the tag when TryResolveLabel
        // fails, but never runs LoadImage. Preserve that verified empty display.
        Ok(Definition {
            plan: Arc::new(Plan { size: [1280, 720], parts: vec![] }),
            delta: Placement::default(),
            notes: vec![format!("{key}：脚本中没有对应图像声明，此 show 不加载图层")],
        })
    } else {
        defs.resolve(&key).map_err(|e| format!("{e:#}"))
    };
    let generated_effect = defs.generated_effect(&key);
    let mut placement = existing.as_ref().map(|a| a.placement.clone()).unwrap_or_default();
    let mut runtime = super::runtime::Root::image(key.clone());
    runtime.placement = placement.clone();
    runtime.transform = transform.to_owned();
    runtime.args = array(value, "TransformCallParameters").to_vec();
    runtime.event = if existing.is_some() { "onreplace" } else { "onshow" }.into();
    let mut bind = placement.clone();
    let mut notes = vec![];
    let mut problem = None;
    if let Ok(def) = &definition {
        if def.plan.parts.iter().any(|p| p.parent_offset.is_some()) && !transform.is_empty() {
            match defs.initial_transform(transform, array(value, "TransformCallParameters"), def) {
                Ok(delta) => bind.apply(&delta),
                Err(e) => problem = Some(format!("{e:#}")),
            }
        }
        // The transform ATL is started before the image ATL in RunShowInstruction.
        if !transform.is_empty() {
            match defs.transform(transform, array(value, "TransformCallParameters"), def, if existing.is_some() { "onreplace" } else { "onshow" }) {
                Ok((delta, n)) => {
                    placement.apply(&delta);
                    notes.extend(n)
                }
                Err(e) => problem = Some(format!("{e:#}")),
            }
        }
        placement.apply(&def.delta);
        notes.extend(def.notes.clone());
    }
    let layer = if text(value, "Layer").is_empty() { "master" } else { text(value, "Layer") }.to_owned();
    let mut z = existing.as_ref().map_or(1, |a| a.z);
    if int(value, "HasZOrder") != 0 {
        z = int(value, "ZOrder")
    }
    if int(value, "HasBehind") != 0 {
        if let Some(behind) = visual.actors.get(text(value, "Behind")) {
            z = behind.z;
            for a in visual.actors.values_mut() {
                if a.layer == layer && a.z >= z {
                    a.z += 1
                }
            }
        } else {
            notes.push(format!("behind 目标 {} 不存在；与游戏一致保留原排序", text(value, "Behind")))
        }
    }
    let parent = if int(value, "HasParent") != 0 { text(value, "Parent").to_owned() } else { String::new() };
    // Dynamic containers are retained as diagnostics, not flattened at guessed coordinates.
    if !parent.is_empty() {
        problem = Some(format!("动态父级 {parent} 的布局需要运行时求值"))
    }
    if int(value, "IsStringCall") != 0 {
        problem = Some("图像由运行时字符串决定".into())
    }
    // Replacing a parent also destroys its old children in ActiveImage.ChangeAssetImmediate.
    remove(visual, &tag);
    visual.order += 1;
    let (sin, cos) = bind.values[12].to_radians().sin_cos();
    let bind = [cos * bind.values[0], sin * bind.values[0], -sin * bind.values[1], cos * bind.values[1]];
    visual.actors.insert(tag, Actor { runtime, key, definition, placement, z, order: visual.order, layer, parent, problem, notes, generated_effect, bind });
    Ok(())
}
fn scene(visual: &mut Visual, value: &Value, defs: &mut Definitions) {
    visual.actors.clear();
    visual.layers.clear();
    visual.layer_specs.clear();
    visual.incomplete = None;
    visual.has_scene = true;
    let image = text(value, "Image");
    if image.is_empty() {
        return;
    }
    let key = if int(value, "HasLayer") != 0 { format!("{} {image}", text(value, "Layer")) } else { image.into() };
    let definition = defs.resolve(&key).map_err(|e| format!("{e:#}"));
    let mut placement = Placement::default();
    if let Ok(d) = &definition {
        placement.apply(&d.delta)
    }
    let generated_effect = defs.generated_effect(&key);
    visual.actors.insert(
        "bg".into(),
        Actor {
            runtime: super::runtime::Root::image(key.clone()),
            key,
            definition,
            placement,
            z: 0,
            order: 0,
            layer: "master".into(),
            parent: String::new(),
            problem: None,
            notes: vec![],
            generated_effect,
            bind: [1., 0., 0., 1.],
        },
    );
}
fn capture(cursor: &Cursor, out: &mut Scenes, seen: &mut HashSet<String>) {
    let visual = &cursor.visual;
    if !visual.has_scene || !visual.actors.values().any(|a| a.definition.as_ref().is_ok_and(|d| cg(&d.plan))) {
        return;
    }
    let location = format!("{}:{}", cursor.label, cursor.pc);
    let mut actors: Vec<_> = visual.actors.values().filter(|a| a.layer == "master" || a.layer == "transient").collect();
    actors.sort_by_key(|a| (a.z, a.order));
    let result = (|| -> Result<Arc<Plan>> {
        if let Some(error) = &visual.incomplete {
            anyhow::bail!("{error}")
        }
        let mut parts = vec![];
        for a in actors.iter() {
            if a.generated_effect {
                continue;
            }
            if let Some(error) = &a.problem {
                anyhow::bail!("{}：{error}", a.key)
            }
            let def = a.definition.as_ref().map_err(|e| anyhow::anyhow!("{}：{e}", a.key))?;
            let tiled = a.placement.tiled(&def.plan)?;
            let mut matrix = a.placement.matrix(tiled.size, [1280, 720])?;
            let mut alpha = a.placement.alpha();
            if let Some(layer) = visual.layers.get(&a.layer) {
                matrix = mul(layer.matrix([1280, 720], [1280, 720])?, matrix);
                alpha *= layer.alpha()
            }
            for p in &tiled.parts {
                let mut p = p.clone();
                p.bind_parent(a.bind)?;
                p.matrix = mul(matrix, p.matrix);
                p.color[3] *= alpha;
                parts.push(p)
            }
        }
        ensure!(!parts.is_empty(), "empty CG scene");
        Ok(Arc::new(Plan { size: [1280, 720], parts }))
    })()
    .map_err(|e| format!("{e:#}"));
    let mut h = std::collections::hash_map::DefaultHasher::new();
    match &result {
        Ok(plan) => {
            for p in &plan.parts {
                p.asset.key.hash(&mut h);
                for n in p.matrix {
                    n.to_bits().hash(&mut h)
                }
                for n in p.color {
                    n.to_bits().hash(&mut h)
                }
            }
        }
        Err(e) => {
            location.hash(&mut h);
            e.hash(&mut h)
        }
    }
    let fingerprint = format!("{:016x}", h.finish());
    let fingerprint = if visual.layer_specs.is_empty() {
        fingerprint
    } else {
        let mut layer_hash = std::collections::hash_map::DefaultHasher::new();
        fingerprint.hash(&mut layer_hash);
        for (name, spec) in &visual.layer_specs {
            name.hash(&mut layer_hash);
            spec.transform.hash(&mut layer_hash);
            format!("{:?}", spec.args).hash(&mut layer_hash);
        }
        format!("{:016x}", layer_hash.finish())
    };
    if !seen.insert(fingerprint) {
        return;
    }
    let mut notes: Vec<_> = actors.iter().flat_map(|a| a.notes.iter().cloned()).collect();
    notes.extend(visual.notes.clone());
    for a in &actors {
        if a.generated_effect {
            notes.push(format!("{0}：动态遮罩/噪点/文字效果未叠加，此图为剧情美术组合", a.key))
        }
    }
    for (condition, value) in &visual.conditions {
        notes.push(format!("条件：{condition} = {value}"))
    }
    if visual.actors.values().any(|a| a.layer != "master" && a.layer != "transient") {
        notes.push("此图为剧情主画面，不含界面与转场层".into())
    }
    notes.sort();
    notes.dedup();
    let label = actors.iter().filter(|a| a.definition.as_ref().is_ok_and(|d| cg(&d.plan))).map(|a| a.key.as_str()).collect::<Vec<_>>().join(" + ");
    let roots = actors
        .iter()
        .map(|a| {
            let mut root = a.runtime.clone();
            root.layer = visual.layers.get(&a.layer).cloned().unwrap_or_default();
            root.layer_runtime = visual.layer_specs.get(&a.layer).cloned();
            root
        })
        .collect();
    out.scenes.push(Scene { roots, label, location, plan: result, notes });
}

pub(crate) fn collect(defs: &mut Definitions, task: &Task) -> Result<Scenes> {
    let entries: Vec<_> = defs.blocks.iter().filter(|(_, b)| int(b, "isMainLabel") != 0).map(|(k, _)| k.clone()).collect();
    let mut out = Scenes::default();
    let mut images = HashSet::new();
    task.stage("分析 CG 场景", entries.len() as u64);
    for entry in &entries {
        task.check()?;
        let mut pending = VecDeque::from([Cursor { label: entry.clone(), pc: 0, returns: vec![], visual: Visual::default() }]);
        let mut visited = HashSet::new();
        let mut steps = 0;
        while let Some(mut cursor) = pending.pop_front() {
            steps += 1;
            if steps > 30_000 {
                *out.warnings.entry(format!("{entry}：分支状态超过静态遍历上限")).or_default() += 1;
                break;
            }
            if steps % 256 == 0 {
                task.check()?
            }
            let token = (cursor.label.clone(), cursor.pc, cursor.returns.clone(), signature(&cursor.visual));
            if !visited.insert(token) {
                continue;
            }
            let Some(block) = defs.blocks.get(&cursor.label) else {
                *out.warnings.entry(format!("缺少调用标签 {}", cursor.label)).or_default() += 1;
                continue;
            };
            let Some(descriptor) = array(block, "contents").get(cursor.pc) else {
                capture(&cursor, &mut out, &mut images);
                if let Some((label, pc)) = cursor.returns.pop() {
                    cursor.label = label;
                    cursor.pc = pc;
                    pending.push_back(cursor)
                }
                continue;
            };
            let kind = int(descriptor, "type");
            let index = usize::try_from(int(descriptor, "index"))?;
            let at = |field: &str| -> Result<Value> {
                array(block, field).get(index).cloned().with_context(|| format!("{}:{} invalid {field} index", cursor.label, cursor.pc))
            };
            match kind {
                0 | 4 | 20 | 28 => capture(&cursor, &mut out, &mut images),
                1 => {
                    let value = at("showContents")?;
                    if let Err(e) = show(&mut cursor.visual, value.get("show").context("show payload missing")?, defs) {
                        cursor.visual.incomplete = Some(format!("{e:#}"));
                        *out.warnings.entry(format!("{}:{} {e:#}", cursor.label, cursor.pc)).or_default() += 1;
                    }
                }
                2 => {
                    let value = at("hideContents")?;
                    if let Some(h) = value.get("hide") {
                        remove(&mut cursor.visual, text(h, "Name"))
                    }
                }
                3 => {
                    capture(&cursor, &mut out, &mut images);
                    let value = at("sceneContents")?;
                    scene(&mut cursor.visual, value.get("scene").context("scene payload missing")?, defs)
                }
                12 => {
                    let call = at("gotoContents")?;
                    let target = text(&call, "targetLabel");
                    if target.is_empty() {
                        if let Some((variable, choices)) = call.get("targetExpression").and_then(|e| super::finite_calls::targets(e, &defs.blocks)) {
                            ensure!(cursor.returns.len() < 16, "dynamic call stack exceeds limit");
                            for (target, selected) in &choices {
                                let guard = format!("{variable} == {selected}");
                                if cursor.visual.conditions.get(&guard) == Some(&false) {
                                    continue;
                                }
                                let mut fork = cursor.clone();
                                for (_, other) in &choices {
                                    fork.visual.conditions.insert(format!("{variable} == {other}"), other == selected);
                                }
                                if int(&call, "isCall") != 0 {
                                    fork.returns.push((fork.label.clone(), fork.pc + 1));
                                }
                                fork.label = target.clone();
                                fork.pc = 0;
                                pending.push_back(fork);
                            }
                            continue;
                        }
                    }
                    if defs.blocks.get(target).is_some_and(|b| int(b, "isMainLabel") != 0) {
                        if cursor.returns.len() >= 16 {
                            *out.warnings.entry(format!("{entry}：调用栈超过上限")).or_default() += 1;
                            continue;
                        }
                        if int(&call, "isCall") != 0 {
                            cursor.returns.push((cursor.label.clone(), cursor.pc + 1))
                        }
                        cursor.label = target.into();
                        cursor.pc = 0;
                        pending.push_back(cursor);
                        continue;
                    } else if !target.is_empty() && !defs.blocks.contains_key(target) {
                        let message = format!("静态标签 {target} 不存在；遵循游戏跳转行为");
                        *out.warnings.entry(message.clone()).or_default() += 1;
                        if cursor.visual.notes.len() < 32 && !cursor.visual.notes.contains(&message) {
                            cursor.visual.notes.push(message)
                        }
                        if int(&call, "isCall") == 0 {
                            capture(&cursor, &mut out, &mut images);
                            if let Some((label, pc)) = cursor.returns.pop() {
                                cursor.label = label;
                                cursor.pc = pc;
                                pending.push_back(cursor)
                            }
                            continue;
                        }
                    } else {
                        let message = format!("{}：未静态执行调用 {target}", cursor.label);
                        cursor.visual.incomplete = Some(message.clone());
                        *out.warnings.entry(message).or_default() += 1;
                        if int(&call, "isCall") == 0 {
                            capture(&cursor, &mut out, &mut images);
                            continue;
                        }
                    }
                }
                13 => {
                    capture(&cursor, &mut out, &mut images);
                    if let Some((label, pc)) = cursor.returns.pop() {
                        cursor.label = label;
                        cursor.pc = pc;
                        pending.push_back(cursor)
                    }
                    continue;
                }
                14 => {
                    let branch = at("gotoLineContents")?;
                    cursor.pc = usize::try_from(int(&branch, "targetLine"))?;
                    ensure!(cursor.pc <= array(block, "contents").len(), "jump target out of range");
                    pending.push_back(cursor);
                    continue;
                }
                15 => {
                    let branch = at("gotoLineUnlessContents")?;
                    let target = usize::try_from(int(&branch, "targetLine"))?;
                    ensure!(target <= array(block, "contents").len(), "branch target out of range");
                    let condition = text(&branch, "conditionText").to_owned();
                    let value = branch
                        .get("compiledExpression")
                        .and_then(|e| eval(e, &BTreeMap::new()))
                        .map(|v| v != 0.)
                        .or_else(|| cursor.visual.conditions.get(&condition).copied());
                    if value != Some(true) {
                        let mut fork = cursor.clone();
                        fork.pc = target;
                        fork.visual.conditions.insert(condition.clone(), false);
                        pending.push_back(fork)
                    }
                    if value == Some(false) {
                        continue;
                    }
                    cursor.visual.conditions.insert(condition, true);
                }
                9 | 10 => {
                    cursor.visual.conditions.clear();
                } // Mutable Python state invalidates prior numeric assumptions; never execute it.
                16 | 17 => {
                    *out.warnings.entry(format!("{}：并行/定时跳转需运行时状态", cursor.label)).or_default() += 1;
                    capture(&cursor, &mut out, &mut images);
                    continue;
                }
                _ => {}
            }
            cursor.pc += 1;
            pending.push_back(cursor);
        }
        task.advance(1);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacing_an_actor_removes_its_old_expression_and_children() {
        let d = Definition { plan: Arc::new(Plan { size: [1, 1], parts: vec![] }), delta: Placement::default(), notes: vec![] };
        let actor = |key: &str, parent: &str| Actor {
            runtime: super::super::runtime::Root::image(key),
            key: key.into(),
            definition: Ok(d.clone()),
            placement: Placement::default(),
            z: 1,
            order: 0,
            layer: "master".into(),
            parent: parent.into(),
            problem: None,
            notes: vec![],
            generated_effect: false,
            bind: [1., 0., 0., 1.],
        };
        let mut a = Visual::default();
        a.actors.insert("natsuki".into(), actor("natsuki 1a", ""));
        a.actors.insert("eyes".into(), actor("eyes", "natsuki"));
        let mut b = a.clone();
        remove(&mut b, "natsuki");
        b.actors.insert("natsuki".into(), actor("natsuki 1b", ""));
        assert_eq!(a.actors.len(), 2);
        assert_eq!(b.actors.len(), 1);
        assert_eq!(b.actors["natsuki"].key, "natsuki 1b");
    }
}

#[cfg(test)]
mod flow_tests {
    use super::super::{
        Asset,
        render::{ID, Part},
    };
    use super::*;
    use serde_json::{Value as Json, json};
    fn value(v: Json) -> Value {
        match v {
            Json::Null => Value::Null,
            Json::Bool(v) => Value::Bool(v),
            Json::Number(v) => {
                if let Some(v) = v.as_i64() {
                    Value::Int(v)
                } else {
                    Value::Double(v.as_f64().unwrap())
                }
            }
            Json::String(v) => Value::Str(v),
            Json::Array(v) => Value::Arr(v.into_iter().map(value).collect()),
            Json::Object(v) => Value::Obj(v.into_iter().map(|(k, v)| (k, value(v))).collect()),
        }
    }
    #[test]
    fn conditional_paths_select_one_face_and_keep_their_background() {
        let image = |key: &str| value(json!({"contents":[{"type":21,"index":0}],"images":[{"key":key,"fullImageDetails":format!("cg/{key}.png")}]}));
        let mut blocks = BTreeMap::from([("plain".into(), image("plain")), ("n_cg2 a".into(), image("a")), ("n_cg2 b".into(), image("b"))]);
        blocks.insert("story".into(),value(json!({"isMainLabel":1,
   "contents":[{"type":3,"index":0},{"type":15,"index":0},{"type":1,"index":0},{"type":14,"index":0},{"type":1,"index":1},{"type":30,"index":0},{"type":0,"index":0},{"type":13,"index":0}],
   "sceneContents":[{"scene":{"Image":"plain","HasLayer":0}}],
   "gotoLineUnlessContents":[{"conditionText":"route == 1","targetLine":4}],"gotoLineContents":[{"targetLine":6}],
   "showContents":[{"show":{"ImageName":"n_cg2","Variant":"a"}},{"show":{"ImageName":"n_cg2","Variant":"b"}}]})));
        let prefab = |key: &str| {
            Ok(Plan {
                size: [1, 1],
                parts: vec![Part {
                    asset: Asset { key: key.into(), size: [1, 1], alternatives: vec![] },
                    name: format!("images/cg/{key}.png"),
                    matrix: ID,
                    parent_offset: None,
                    color: [1.; 4],
                }],
            })
        };
        let mut defs = Definitions::new(
            blocks,
            std::collections::HashMap::from([("plain".into(), prefab("background")), ("a".into(), prefab("face-a")), ("b".into(), prefab("face-b"))]),
        );
        let result = collect(&mut defs, &Task::silent()).unwrap();
        assert!(result.warnings.is_empty());
        // The scene background alone is also a valid CG declaration in this fixture.
        let plans: Vec<_> = result.scenes.iter().filter_map(|s| s.plan.as_ref().ok()).filter(|p| p.parts.len() == 2).collect();
        assert_eq!(plans.len(), 2);
        for plan in plans {
            let keys: Vec<_> = plan.parts.iter().map(|p| p.asset.key.as_str()).collect();
            assert!(keys.contains(&"background"));
            assert_ne!(keys.contains(&"face-a"), keys.contains(&"face-b"));
        }
    }
}
