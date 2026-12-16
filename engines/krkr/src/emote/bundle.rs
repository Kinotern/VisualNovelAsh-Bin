//! 组合声明在同一个 filename 列表中的 PSB。只用于预览，不作为回封后的文件格式。
//! emote driver 0x1002D8F0：动作先查所属 PSB，再顺序查其余文件；图集/资源编号始终属于原文件。

use std::collections::HashSet;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};

use crate::psb::{Psb, Value};

type Motions = HashSet<(String, String)>;

fn character(part: usize, name: &str) -> String {
    format!("__vnab_part{part}__{name}")
}

fn texture(part: usize, name: &str) -> String {
    format!("__vnab_texture{part}__{name}")
}

fn resolve(owner: usize, chara: &str, motion: &str, motions: &[Motions]) -> Result<usize> {
    let key = (chara.to_owned(), motion.to_owned());
    if motions[owner].contains(&key) {
        return Ok(owner);
    }
    motions.iter().position(|set| set.contains(&key)).with_context(|| format!("PSB #{}: missing dependency {chara}/{motion}", owner + 1))
}

fn resources(value: &mut Value, main: u32, extra: u32) -> Result<()> {
    match value {
        Value::Res(index) => *index = index.checked_add(main).context("PSB resource index overflow")?,
        Value::Extra(index) => *index = index.checked_add(extra).context("PSB extra resource index overflow")?,
        Value::List(list) => {
            for value in list {
                resources(value, main, extra)?;
            }
        }
        Value::Dict(dict) => {
            for (_, value) in dict {
                resources(value, main, extra)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn references(value: &mut Value, part: usize, sources: &HashSet<String>, motions: &[Motions], missing: &mut HashSet<String>) -> Result<()> {
    match value {
        Value::Dict(dict) => {
            let field = |key: &str| dict.iter().find(|(k, _)| k == key).map(|(_, v)| v);
            if let Some(src) = field("src").and_then(Value::as_str) {
                let replacement = if let Some((chara, motion)) = src.strip_prefix("motion/").and_then(|s| s.split_once('/')) {
                    Some(match resolve(part, chara, motion, motions) {
                        Ok(owner) => format!("motion/{}/{}", character(owner, chara), motion),
                        Err(_) => {
                            missing.insert(format!("{chara}/{motion}"));
                            "motion/__vnab_unbound_motion__/none".to_owned()
                        }
                    })
                } else if super::integer(field("mask")) & 0x80000 != 0 {
                    let motion = field("icon").and_then(Value::as_str).context("split motion reference has no icon")?;
                    Some(match resolve(part, src, motion, motions) {
                        Ok(owner) => character(owner, src),
                        Err(_) => {
                            missing.insert(format!("{src}/{motion}"));
                            "motion/__vnab_unbound_motion__/none".to_owned()
                        }
                    })
                } else if let Some((set, icon)) = src.strip_prefix("src/").and_then(|s| s.split_once('/')) {
                    Some(format!("src/{}/{icon}", texture(part, set)))
                } else if sources.contains(src) {
                    Some(texture(part, src))
                } else {
                    None
                };
                if let Some(replacement) = replacement {
                    dict.iter_mut().find(|(k, _)| k == "src").unwrap().1 = Value::str(replacement);
                }
            }
            for (_, child) in dict {
                references(child, part, sources, motions, missing)?;
            }
        }
        Value::List(list) => {
            for child in list {
                references(child, part, sources, motions, missing)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// 保留每个文件的动作与图像作用域；不会把同名图集、动作或不同服装混在一起。
pub fn combine(files: &[Arc<Psb>]) -> Result<Psb> {
    assemble(files, None)
}

pub(super) fn assemble(files: &[Arc<Psb>], root_override: Option<(&str, &str)>) -> Result<Psb> {
    ensure!(!files.is_empty(), "empty PSB dependency list");
    if files.len() == 1 && root_override.is_none() {
        return Ok((*files[0]).clone());
    }
    let mut motions = Vec::new();
    for file in files {
        ensure!(super::is_motion(file), "dependency is not a motion PSB");
        let mut set = HashSet::new();
        for (chara, object) in file.get("object").and_then(Value::dict).context("object is not a dictionary")? {
            for (motion, _) in object.get("motion").and_then(Value::dict).context("motion is not a dictionary")? {
                set.insert((chara.clone(), motion.clone()));
            }
        }
        motions.push(set);
    }
    let mut source = Vec::new();
    let mut object = Vec::new();
    let mut missing = HashSet::new();
    let mut out = Psb::new(files.iter().map(|p| p.version).max().unwrap().max(3), Value::Null);
    for (part, file) in files.iter().enumerate() {
        let main = u32::try_from(out.resources.len())?;
        let extra = u32::try_from(out.extras.len())?;
        let sets = file.get("source").and_then(Value::dict).context("source is not a dictionary")?;
        let names = sets.iter().map(|(name, _)| name.clone()).collect();
        for (name, value) in sets {
            let mut value = value.clone();
            resources(&mut value, main, extra)?;
            source.push((texture(part, name), value));
        }
        for (name, value) in file.get("object").and_then(Value::dict).unwrap() {
            let mut value = value.clone();
            resources(&mut value, main, extra)?;
            references(&mut value, part, &names, &motions, &mut missing)?;
            object.push((character(part, name), value));
        }
        out.resources.extend(file.resources.iter().cloned());
        out.extras.extend(file.extras.iter().cloned());
    }
    if !missing.is_empty() {
        // driver 0x100348D3 / 0x10034F01：找不到动作就将子动作句柄与激活标记清零，继续加载。
        // 用空动作保留外层变换，不用另一套衣服的部件填补。缺失文件则由调用方提前报错。
        let empty = Value::Dict(vec![
            ("layer".into(), Value::List(Vec::new())),
            ("priority".into(), Value::List(Vec::new())),
            ("parameter".into(), Value::List(Vec::new())),
            ("parameterize".into(), Value::Null),
            ("lastTime".into(), Value::int(1)),
            ("loopTime".into(), Value::int(-1)),
        ]);
        object.push(("__vnab_unbound_motion__".into(), Value::Dict(vec![("motion".into(), Value::Dict(vec![("none".into(), empty)]))])));
    }
    // 主 PSB 决定 metadata，包括 scale。时间线 PSB 常为 scale=1，不能覆盖前面缩放后的图像文件。
    let mut metadata = files[0].get("metadata").cloned().unwrap_or(Value::Null);
    if let Some((chara, motion)) = root_override {
        let Value::Dict(fields) = &mut metadata else { anyhow::bail!("part metadata is not a dictionary") };
        fields.retain(|(k, _)| k != "base" && k != "timelineControl");
        fields.push(("base".into(), Value::Dict(vec![("chara".into(), Value::str(chara)), ("motion".into(), Value::str(motion))])));
        fields.push(("timelineControl".into(), Value::List(Vec::new())));
    }
    // 伴随文件可提供独有的时间线（如共通02a_loop）；只补可单选的控制定义，
    // 不覆盖主文件的比例/默认参数，也不自动启动这些时间线。
    if let Value::Dict(fields) = &mut metadata {
        let mut timelines = fields.iter().find(|(k, _)| k == "timelineControl").and_then(|(_, v)| v.list()).unwrap_or_default().to_vec();
        let mut labels: HashSet<_> = timelines.iter().filter_map(|v| v.get("label").and_then(Value::as_str).map(str::to_owned)).collect();
        for file in files.iter().skip(1) {
            for timeline in file.get("metadata").and_then(|m| m.get("timelineControl")).and_then(Value::list).unwrap_or_default() {
                if let Some(label) = timeline.get("label").and_then(Value::as_str)
                    && !label.is_empty()
                    && labels.insert(label.to_owned())
                {
                    timelines.push(timeline.clone());
                }
            }
        }
        fields.retain(|(k, _)| k != "timelineControl");
        fields.push(("timelineControl".into(), Value::List(timelines)));
    }
    if let Some(Value::Dict(base)) = metadata.pick_mut(&[crate::psb::Step::Key("base".into())]) {
        let chara = base.iter().find(|(k, _)| k == "chara").and_then(|(_, v)| v.as_str()).context("missing base character")?.to_owned();
        let motion = base.iter().find(|(k, _)| k == "motion").and_then(|(_, v)| v.as_str()).context("missing base motion")?;
        let owner = resolve(0, &chara, motion, &motions)?;
        base.iter_mut().find(|(k, _)| k == "chara").unwrap().1 = Value::str(character(owner, &chara));
    }
    let mut missing: Vec<_> = missing.into_iter().collect();
    missing.sort();
    out.root = Value::Dict(vec![
        ("id".into(), Value::str("motion")),
        ("source".into(), Value::Dict(source)),
        ("object".into(), Value::Dict(object)),
        ("metadata".into(), metadata),
        ("vnabPartPreview".into(), Value::Bool(root_override.is_some())),
        ("vnabUnboundMotions".into(), Value::List(missing.into_iter().map(Value::str).collect())),
    ]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emote::tests::{d, sample};

    #[test]
    fn scoped_lookup_prefers_owner_then_declared_order() {
        let key = ("actor".into(), "pose".into());
        let sets = vec![HashSet::from([key.clone()]), HashSet::new(), HashSet::from([key])];
        assert_eq!(resolve(2, "actor", "pose", &sets).unwrap(), 2);
        assert_eq!(resolve(1, "actor", "pose", &sets).unwrap(), 0);
        assert!(resolve(1, "missing", "pose", &sets).is_err());
    }

    #[test]
    fn companion_timelines_extend_choices_without_overwriting_main_defaults() {
        let first = Arc::new(sample());
        let mut companion = sample();
        let Value::Dict(metadata) = companion.root.pick_mut(&[crate::psb::Step::Key("metadata".into())]).unwrap() else { panic!() };
        metadata.retain(|(key, _)| key != "timelineControl" && key != "scale");
        metadata.push(("scale".into(), Value::Double(2.0)));
        metadata.push(("timelineControl".into(), Value::List(vec![d(&[("label", Value::str("companion_loop")), ("lastTime", Value::int(20))])])));
        let merged = combine(&[first.clone(), Arc::new(companion)]).unwrap();
        assert_eq!(merged.get("metadata").unwrap().get("scale"), first.get("metadata").unwrap().get("scale"));
        let model = super::super::Model::open(&merged).unwrap();
        assert!(model.plays().iter().any(|(label, _)| label == "companion_loop"));
        assert_eq!(super::super::Model::open(&first).unwrap().plays().len() + 1, model.plays().len());
    }

    #[test]
    fn same_texture_names_keep_separate_pixels_and_resource_indices() {
        let first = Arc::new(sample());
        let mut second = sample();
        second.resources[0][1] ^= 1;
        let merged = combine(&[first.clone(), Arc::new(second.clone())]).unwrap();
        assert_eq!(merged.resources.len(), first.resources.len() + second.resources.len());
        let model = super::super::Model::open(&merged).unwrap();
        assert_eq!(model.icons.len(), super::super::Model::open(&first).unwrap().icons.len() * 2);
        assert!(model.icons.iter().any(|icon| icon.name.starts_with("__vnab_texture0__")));
        assert!(model.icons.iter().any(|icon| icon.name.starts_with("__vnab_texture1__")));
        let mut replacement = sample();
        if let Value::Dict(root) = &mut replacement.root {
            root.retain(|(key, _)| key != "metadata");
            root.push(("metadata".into(), d(&[("scale", Value::Double(2.0))])));
        }
        let merged = combine(&[first.clone(), Arc::new(replacement)]).unwrap();
        assert_eq!(merged.get("metadata").unwrap().get("timelineControl"), first.get("metadata").unwrap().get("timelineControl"));
        assert_eq!(merged.get("metadata").unwrap().get("scale"), first.get("metadata").unwrap().get("scale"));
        let original = super::super::Package { model: super::super::Model::open(&first).unwrap(), psb: first };
        let merged = Arc::new(merged);
        let combined = super::super::Package { model: super::super::Model::open(&merged).unwrap(), psb: merged };
        let a = original.model.plays()[0].1.clone();
        let b = combined.model.plays()[0].1.clone();
        assert_eq!(original.still(&a, 128, &vnab_core::Task::silent()).unwrap(), combined.still(&b, 128, &vnab_core::Task::silent()).unwrap());
    }
}
