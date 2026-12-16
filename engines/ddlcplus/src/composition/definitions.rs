//! Resolve image blocks against the baked prefabs actually loaded by the game.
use super::{
    blocks::{array, int, text},
    placement::{Placement, bindings, eval},
    render::Plan,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};
use vnab_unity::Value;

#[derive(Debug, Clone)]
pub(crate) struct Definition {
    pub plan: Arc<Plan>,
    pub delta: Placement,
    pub notes: Vec<String>,
}

pub(crate) struct Definitions {
    pub blocks: BTreeMap<String, Value>,
    pub prefabs: HashMap<String, Result<Plan, String>>,
    cache: HashMap<String, Result<Definition, String>>,
    pub(super) sample_time: f64,
    pub(super) sample_choice: i64,
}

/// Evaluate only the verified `showop == "..."` bytecode, never arbitrary text.
fn condition(value: &Value, vars: &BTreeMap<String, f64>, event: &str) -> Option<bool> {
    if let Some(n) = eval(value, vars) {
        return Some(n != 0.);
    }
    let instructions = array(value, "instructions");
    if instructions.len() != 3 || int(&instructions[0], "type") != 7 || int(&instructions[1], "type") != 18 {
        return None;
    }
    let strings = array(value, "constantStrings");
    let variable = strings.get(int(&instructions[0], "argumentIndex") as usize)?.as_str()?;
    let literal = strings.get(int(&instructions[1], "argumentIndex") as usize)?.as_str()?;
    if variable != "showop" {
        return None;
    }
    match int(&instructions[2], "type") {
        9 => Some(event == literal),
        10 => Some(event != literal),
        _ => None,
    }
}

impl Definitions {
    pub fn new(blocks: BTreeMap<String, Value>, prefabs: HashMap<String, Result<Plan, String>>) -> Self {
        Self { blocks, prefabs, cache: HashMap::new(), sample_time: 0., sample_choice: 0 }
    }
    pub fn set_sample(&mut self, time: f64, choice: i64) -> Result<()> {
        ensure!(time.is_finite() && time >= 0. && time <= 3600., "invalid sample time");
        self.sample_time = time;
        self.sample_choice = choice;
        self.cache.clear();
        Ok(())
    }
    pub fn resolve(&mut self, key: &str) -> Result<Definition> {
        if let Some(value) = self.cache.get(key) {
            return value.clone().map_err(anyhow::Error::msg);
        }
        let result = (|| {
            let mut plan = None;
            let mut delta = Placement::default();
            let mut notes = Vec::new();
            self.apply(key, &mut plan, &mut delta, &mut notes, &BTreeMap::new(), "main", false, &mut HashSet::new())?;
            Ok(Definition { plan: plan.context("图像声明没有可用的静态图层")?, delta, notes })
        })();
        self.cache.insert(key.to_owned(), result.as_ref().map(Clone::clone).map_err(|e: &anyhow::Error| format!("{e:#}")));
        result
    }
    pub fn transform(&self, key: &str, args: &[Value], current: &Definition, event: &str) -> Result<(Placement, Vec<String>)> {
        let block = self.blocks.get(key).with_context(|| format!("找不到变换声明 {key}"))?;
        let vars = bindings(block, args, &BTreeMap::new());
        let mut plan = Some(current.plan.clone());
        let mut delta = Placement::default();
        let mut notes = Vec::new();
        self.apply(key, &mut plan, &mut delta, &mut notes, &vars, "main", true, &mut HashSet::new())?;
        self.apply(key, &mut plan, &mut delta, &mut notes, &vars, event, true, &mut HashSet::new())?;
        Ok((delta, notes))
    }
    pub fn initial_transform(&self, key: &str, args: &[Value], current: &Definition) -> Result<Placement> {
        let block = self.blocks.get(key).context("initial transform missing")?;
        let vars = bindings(block, args, &BTreeMap::new());
        let mut plan = Some(current.plan.clone());
        let mut delta = Placement::default();
        self.apply(key, &mut plan, &mut delta, &mut vec![], &vars, "main", false, &mut HashSet::new())?;
        Ok(delta)
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply(
        &self, key: &str, plan: &mut Option<Arc<Plan>>, delta: &mut Placement, notes: &mut Vec<String>, vars: &BTreeMap<String, f64>, event: &str,
        endpoint: bool, stack: &mut HashSet<String>,
    ) -> Result<()> {
        ensure!(stack.len() < 32 && stack.insert(key.to_owned()), "图像声明循环 {key}");
        let vars = &mut vars.clone();
        let mut children = Vec::new();
        let block = self.blocks.get(key).with_context(|| format!("找不到图像声明 {key}"))?;
        let contents = array(block, "contents");
        let mut pc = 0;
        let mut visited = HashSet::new();
        while let Some(descriptor) = contents.get(pc) {
            if !visited.insert(pc) {
                notes.push(format!("{key}：循环动画，显示首个已声明布局"));
                break;
            }
            pc += 1;
            let i = usize::try_from(int(descriptor, "index"))?;
            match int(descriptor, "type") {
                1 => {
                    let show = array(block, "showContents").get(i).and_then(|v| v.get("show")).context("invalid container show")?;
                    super::containers::child(self, key, show, vars, stack, &mut children, notes)?;
                }
                2 => {
                    let hide = array(block, "hideContents").get(i).and_then(|v| v.get("hide")).context("invalid container hide")?;
                    super::containers::hide(&mut children, text(hide, "Name"));
                }
                8 => {
                    let function = array(block, "functionContents").get(i).and_then(|v| v.get("m_Function")).context("invalid image function")?;
                    ensure!(
                        text(function, "FunctionName") == "_UnhandledExpression_1608185468" && text(function, "FunctionData") == "function monika_alpha",
                        "{key}：未核实的图像时间函数"
                    );
                    delta.set(2, (self.sample_time / 8.).sin().powi(64) * 1.4)?;
                    notes.push(format!("灯光关键帧 t={:.4}s", self.sample_time));
                }
                24 => {
                    let range = array(block, "setRandomRanges").get(i).context("invalid random range")?;
                    let range = int(range, "Range");
                    ensure!((1..=64).contains(&range), "random range exceeds static limit");
                    let selected = self.sample_choice.rem_euclid(range);
                    vars.insert("randrangevalue".into(), selected as f64);
                    notes.push(format!("随机分支取值 {selected}（0..{}）", range - 1));
                }
                21 => {
                    let image = array(block, "images").get(i).context("invalid image descriptor index")?;
                    let name = text(image, "key");
                    let native = self.prefabs.get(name).with_context(|| format!("找不到图像预制体 {name}"))?.as_ref().map_err(|e| anyhow::anyhow!("{e}"))?;
                    let mut native = native.clone();
                    let path = text(image, "fullImageDetails");
                    if native.parts.len() == 1 && !path.contains(['(', ')']) && path.ends_with(".png") {
                        native.parts[0].name = format!("Sprite {}", super::normalize(path));
                    }
                    *plan = Some(Arc::new(native));
                }
                12 => {
                    let call = array(block, "gotoContents").get(i).context("invalid image call index")?;
                    let target = text(call, "targetLabel");
                    let callee = self.blocks.get(target).context("called image block missing")?;
                    let bindings = bindings(callee, array(call, "callParameters"), vars);
                    self.apply(target, plan, delta, notes, &bindings, event, endpoint, stack)?;
                    if int(call, "isCall") == 0 {
                        break;
                    }
                }
                22 => {
                    let size = array(block, "sizes").get(i).context("invalid size index")?;
                    let source = plan.as_ref().context("size before image load")?;
                    for (axis, field) in [(0, "X"), (1, "Y")] {
                        if int(size, &format!("HasSize{field}")) != 0 {
                            let n = size.get(&format!("Size{field}Expr")).and_then(|e| eval(e, vars)).context("unresolved image size")?;
                            ensure!(n > 0. && n <= 8192., "invalid image size");
                            delta.set(axis, n / source.size[axis] as f64)?;
                        }
                    }
                }
                18 | 19 => {
                    let eased = int(descriptor, "type") == 19;
                    if eased && !endpoint {
                        notes.push(format!("{key}：动画初始布局"));
                        break;
                    }
                    let field = if eased { "easedTransforms" } else { "immediateTransforms" };
                    let transform = array(block, field).get(i).and_then(|v| v.get("TransformData")).context("invalid transform descriptor")?;
                    delta.data(transform, vars)?;
                    if eased {
                        notes.push(format!("{key}：首段动画终点"));
                    }
                }
                15 => {
                    let branch = array(block, "gotoLineUnlessContents").get(i).context("invalid image condition")?;
                    match branch.get("compiledExpression").and_then(|v| condition(v, vars, event)) {
                        Some(true) => {}
                        Some(false) => {
                            pc = usize::try_from(int(branch, "targetLine"))?;
                            ensure!(pc <= contents.len(), "image condition target out of range");
                        }
                        None => anyhow::bail!("{key}：变换依赖运行时条件 {}", text(branch, "conditionText")),
                    }
                }
                13 => break,
                14 | 16 | 17 | 20 | 23 => {
                    notes.push(format!("{key}：时间/并行循环，显示首个已声明布局"));
                    break;
                }
                26 => {
                    let expression = array(block, "expressions").get(i).and_then(|v| v.get("Expr")).context("invalid image expression")?;
                    let instructions = array(expression, "instructions");
                    let strings = array(expression, "constantStrings");
                    ensure!(
                        instructions.len() == 4 && instructions.iter().zip([18, 1, 1, 8]).all(|(v, k)| int(v, "type") == k),
                        "{key}：图像表达式需要运行时求值"
                    );
                    let name = strings.get(int(&instructions[3], "argumentIndex") as usize).and_then(Value::as_str);
                    let color = strings.get(int(&instructions[0], "argumentIndex") as usize).and_then(Value::as_str).context("Solid color missing")?;
                    let floats = array(expression, "constantFloats");
                    ensure!(
                        name == Some("Solid")
                            && floats.get(int(&instructions[1], "argumentIndex") as usize).and_then(super::placement::scalar) == Some(1.)
                            && floats.get(int(&instructions[2], "argumentIndex") as usize).and_then(super::placement::scalar) == Some(0.),
                        "{key}：不支持的图像表达式"
                    );
                    ensure!(
                        color.starts_with('#') && [7, 9].contains(&color.len()) && color[1..].bytes().all(|b| b.is_ascii_hexdigit()),
                        "invalid Solid color"
                    );
                    *plan = Some(Arc::new(Plan {
                        size: [1280, 720],
                        parts: vec![super::render::Part {
                            asset: super::Asset { key: format!("solid:{color}"), size: [1, 1], alternatives: vec![] },
                            name: format!("Solid {color}"),
                            matrix: [1280., 0., 0., 720., 0., 0.],
                            parent_offset: None,
                            color: [1.; 4],
                        }],
                    }));
                }
                // A serialized nested-label marker is metadata, not an executable child block.
                0 | 4 | 5 | 6 | 7 | 9 | 10 | 11 | 25 | 30 | 31 | 32 | 33 => {}
                kind => anyhow::bail!("{key}：指令 {kind} 需要动态场景，保留原始素材"),
            }
        }
        if !children.is_empty() {
            ensure!(plan.is_none(), "mixed native image and dynamic children require separate root geometry");
            *plan = Some(Arc::new(super::containers::flatten(children)?));
        }
        stack.remove(key);
        Ok(())
    }
    pub fn keys(&self) -> Vec<String> {
        self.blocks.iter().filter(|(_, b)| int(b, "isMainLabel") == 0).map(|(k, _)| k.clone()).collect()
    }
    pub fn generated_effect(&self, key: &str) -> bool {
        let Some(block) = self.blocks.get(key) else { return false };
        if !array(block, "texts").is_empty() {
            return true;
        }
        array(block, "expressions").iter().any(|v| {
            v.get("Expr").is_some_and(|e| {
                let code = array(e, "instructions");
                let Some(last) = code.last().filter(|v| int(v, "type") == 8) else { return false };
                array(e, "constantStrings")
                    .get(int(last, "argumentIndex") as usize)
                    .and_then(Value::as_str)
                    .is_some_and(|s| ["AnimatedMask", "RectStatic", "RectCluster"].contains(&s))
            })
        })
    }
}
