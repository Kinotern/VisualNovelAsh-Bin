//! 未关联零件只预览其本地绘图入口，不借用其他服装来拼整个人物。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::{Context, Result};

use crate::psb::{Psb, Value};

type Key = (String, String);

fn motion_ref(value: &Value) -> Option<Key> {
    let src = value.get("src")?.as_str()?;
    if let Some((chara, motion)) = src.strip_prefix("motion/").and_then(|v| v.split_once('/')) {
        Some((chara.into(), motion.into()))
    } else if super::integer(value.get("mask")) & 0x80000 != 0 {
        Some((src.into(), value.get("icon")?.as_str()?.into()))
    } else {
        None
    }
}

fn has_pixels(value: &Value, motions: &HashMap<Key, &Value>, sources: &HashSet<&str>, visited: &mut HashSet<Key>) -> bool {
    if let Some(key) = motion_ref(value) {
        if visited.insert(key.clone()) && motions.get(&key).is_some_and(|motion| has_pixels(motion, motions, sources, visited)) {
            return true;
        }
    } else if let Some(src) = value.get("src").and_then(Value::as_str) {
        let source = src.strip_prefix("src/").and_then(|v| v.split_once('/')).map_or(src, |v| v.0);
        // 裁剪框也引用真实贴图，但 opa=0 的遮罩不能当作可见部件。
        let hidden = super::integer(value.get("mask")) & 0x400 != 0 && super::number(value.get("opa")) <= 0.0;
        if sources.contains(source) && !hidden {
            return true;
        }
    }
    match value {
        Value::Dict(fields) => fields.iter().any(|(_, v)| has_pixels(v, motions, sources, visited)),
        Value::List(values) => values.iter().any(|v| has_pixels(v, motions, sources, visited)),
        _ => false,
    }
}

/// 接受作者声明的本地入口、全体绘图结构或唯一绘图动作；没有本地画面/歧义入口返回 None。
/// 原始 PSB 保持不变，生成的副本标记为部件预览，缺失动作仅在这个模式中空置。
pub fn preview(file: Arc<Psb>) -> Result<Option<Psb>> {
    if super::Model::open(&file).is_ok() {
        return Ok(None);
    }
    let mut motions = HashMap::new();
    for (chara, object) in file.get("object").and_then(Value::dict).context("part object is not a dictionary")? {
        for (name, motion) in object.get("motion").and_then(Value::dict).context("part motion is not a dictionary")? {
            motions.insert((chara.clone(), name.clone()), motion);
        }
    }
    let sources = file.get("source").and_then(Value::dict).context("part source is not a dictionary")?.iter().map(|(name, _)| name.as_str()).collect();
    let authored = file
        .get("metadata")
        .and_then(|v| v.get("base"))
        .and_then(|base| Some((base.get("chara")?.as_str()?.to_owned(), base.get("motion")?.as_str()?.to_owned())))
        .filter(|key| motions.contains_key(key) && has_pixels(motions[key], &motions, &sources, &mut HashSet::from([key.clone()])));
    let structure = ("all_parts".into(), "全体構造".into());
    let root = if let Some(root) = authored {
        root
    } else if motions.contains_key(&structure) {
        structure
    } else if motions.len() == 1 {
        let Some(key) = motions.keys().next() else { return Ok(None) };
        key.clone()
    } else {
        return Ok(None);
    };
    if !has_pixels(motions[&root], &motions, &sources, &mut HashSet::from([root.clone()])) {
        return Ok(None);
    }
    super::bundle::assemble(&[file.clone()], Some((&root.0, &root.1))).map(Some)
}

pub fn is_preview(file: &Psb) -> bool {
    matches!(file.get("vnabPartPreview"), Some(Value::Bool(true)))
}

#[cfg(test)]
mod tests {
    use super::super::{Model, Package};
    use super::*;
    use crate::emote::tests::{d, sample};

    fn single_motion(chara: &str, name: &str) -> Psb {
        let mut p = sample();
        let motion = p.get("object").unwrap().get(chara).unwrap().get("motion").unwrap().get(name).unwrap().clone();
        let Value::Dict(root) = &mut p.root else { panic!() };
        root.retain(|(k, _)| k != "object");
        root.push(("object".into(), d(&[(chara, d(&[("motion", d(&[(name, motion)]))]))])));
        p
    }

    #[test]
    fn isolated_pixels_do_not_require_the_whole_character_base() {
        let p = Arc::new(single_motion("part", "m"));
        assert!(Model::open(&p).is_err());
        assert!(super::super::bundle::combine(&[p.clone()]).is_ok_and(|p| Model::open(&p).is_err()));
        let partial = Arc::new(preview(p.clone()).unwrap().unwrap());
        assert!(is_preview(&partial));
        let package = Package { model: Model::open(&partial).unwrap(), psb: partial };
        assert_eq!(package.model.plays().len(), 1);
        let image = package.still(&package.model.plays()[0].1, 64, &vnab_core::Task::silent()).unwrap();
        assert!(image.rgba.iter().skip(3).step_by(4).any(|&alpha| alpha > 0));
        assert!(Model::open(&p).is_err());
    }

    #[test]
    fn external_only_controller_is_not_presented_as_a_picture() {
        let p = Arc::new(single_motion("all", "top"));
        assert!(preview(p).unwrap().is_none());
        // 多入口也不能按字典顺序随便挑一个。
        assert!(preview(Arc::new(sample())).unwrap().is_none());
    }

    #[test]
    fn authored_entry_can_display_local_artwork_with_external_actor_unbound() {
        use crate::emote::tests::{key, layer_of};
        let mut file = sample();
        let path = [
            crate::psb::Step::Key("object".into()),
            crate::psb::Step::Key("all".into()),
            crate::psb::Step::Key("motion".into()),
            crate::psb::Step::Key("top".into()),
            crate::psb::Step::Key("layer".into()),
        ];
        let Value::List(layers) = file.root.pick_mut(&path).unwrap() else { panic!() };
        layers.push(layer_of("unbound actor", 3, vec![key(0.0, 2, &[("mask", Value::int(0)), ("src", Value::str("motion/actor/body"))])], Vec::new(), &[]));
        assert!(Model::open(&file).is_err());
        let psb = Arc::new(preview(Arc::new(file)).unwrap().unwrap());
        let package = Package { model: Model::open(&psb).unwrap(), psb };
        let image = package.still(&package.model.plays()[0].1, 64, &vnab_core::Task::silent()).unwrap();
        assert!(image.rgba.iter().skip(3).step_by(4).any(|&alpha| alpha > 0));
        assert_eq!(package.model.plays().len(), 1);
    }

    #[test]
    fn hidden_clipping_texture_does_not_make_a_controller_a_visible_part() {
        let mut file = single_motion("part", "m");
        fn hide_sources(value: &mut Value) {
            match value {
                Value::Dict(fields) => {
                    if fields.iter().any(|(key, _)| key == "src") {
                        let mask = super::super::integer(fields.iter().find(|(key, _)| key == "mask").map(|(_, value)| value));
                        fields.retain(|(key, _)| key != "mask" && key != "opa");
                        fields.push(("mask".into(), Value::int(mask | 0x400)));
                        fields.push(("opa".into(), Value::int(0)));
                    }
                    for (_, child) in fields {
                        hide_sources(child);
                    }
                }
                Value::List(values) => values.iter_mut().for_each(hide_sources),
                _ => {}
            }
        }
        hide_sources(&mut file.root);
        assert!(preview(Arc::new(file)).unwrap().is_none());
    }
}
