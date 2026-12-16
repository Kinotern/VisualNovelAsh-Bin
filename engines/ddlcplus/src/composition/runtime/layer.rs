//! ATL runners for scene layers shared by every root on that layer.
use super::{
    super::placement::Placement,
    atl::{Atl, Event},
};
use anyhow::{Result, bail};
use std::{collections::BTreeMap, sync::Arc};
use vnab_unity::Value;

#[derive(Clone)]
pub(crate) struct Spec {
    pub name: String,
    pub transform: String,
    pub args: Vec<Value>,
    pub initial: Placement,
}

pub(super) struct Layers {
    runners: BTreeMap<String, Atl>,
}

impl Layers {
    pub fn new(blocks: Arc<BTreeMap<String, Value>>, specs: &[Spec]) -> Result<Self> {
        let mut runners = BTreeMap::new();
        for spec in specs {
            if runners.contains_key(&spec.name) {
                continue;
            }
            let mut atl = Atl::new(blocks.clone(), &spec.transform, &spec.args, "main", spec.initial.clone(), stable_seed(&spec.name))?;
            check_events(&spec.name, atl.advance(0.)?)?;
            runners.insert(spec.name.clone(), atl);
        }
        Ok(Self { runners })
    }

    pub fn advance(&mut self, dt: f64) -> Result<()> {
        for (name, atl) in &mut self.runners {
            check_events(name, atl.advance(dt)?)?;
        }
        Ok(())
    }

    pub fn placement(&self, name: &str) -> Option<&Placement> {
        self.runners.get(name).map(Atl::placement)
    }
}

fn check_events(name: &str, events: Vec<Event>) -> Result<()> {
    for event in events {
        match event {
            // ATL Size has already updated the runner's Placement.
            Event::Size(_) => {}
            Event::AwaitFlag(_) => {} // no MusicSource; that lane remains waiting
            Event::Load(_) => bail!("layer {name} ATL attempted to load a Sprite"),
            Event::Show(_) => bail!("layer {name} ATL attempted to show an image"),
            Event::Hide(_) => bail!("layer {name} ATL attempted to hide an image"),
            Event::Expression(_) => bail!("layer {name} ATL attempted a visual constructor"),
            Event::Function(_) => bail!("layer {name} ATL attempted an unverified function"),
        }
    }
    Ok(())
}

fn stable_seed(name: &str) -> u64 {
    let mut seed = 0xcbf29ce484222325u64;
    for byte in name.bytes() {
        seed = (seed ^ u64::from(byte)).wrapping_mul(0x100000001b3);
    }
    seed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value as Json, json};

    fn value(j: Json) -> Value {
        match j {
            Json::Null => Value::Null,
            Json::Bool(b) => Value::Bool(b),
            Json::Number(n) => n.as_i64().map(Value::Int).unwrap_or_else(|| Value::Double(n.as_f64().unwrap())),
            Json::String(s) => Value::Str(s),
            Json::Array(a) => Value::Arr(a.into_iter().map(value).collect()),
            Json::Object(o) => Value::Obj(o.into_iter().map(|(k, v)| (k, value(v))).collect()),
        }
    }

    #[test]
    fn layer_starts_once_and_advances_one_shared_placement() {
        let number = |n| json!({"instructions":[{"type":1,"argumentIndex":0}],"constantFloats":[n]});
        let block = value(json!({
            "contents":[
                {"type":18,"index":0},
                {"type":20,"index":0},
                {"type":18,"index":1}
            ],
            "immediateTransforms":[
                {"TransformData":{"HasXZoom":1,"XZoomExpr":number(1.2)}},
                {"TransformData":{"HasAlpha":1,"AlphaExpr":number(0.4)}}
            ],
            "pauses":[{"expression":number(0.1)}]
        }));
        let spec = Spec { name: "master".into(), transform: "pulse".into(), args: vec![], initial: Placement::default() };
        let mut layers = Layers::new(Arc::new([("pulse".into(), block)].into()), &[spec.clone(), spec]).unwrap();
        assert_eq!(layers.runners.len(), 1);
        assert_eq!(layers.placement("master").unwrap().values[0], 1.2);
        assert_eq!(layers.placement("master").unwrap().values[2], 1.);
        layers.advance(0.05).unwrap();
        assert_eq!(layers.placement("master").unwrap().values[2], 1.);
        layers.advance(0.05).unwrap();
        assert_eq!(layers.placement("master").unwrap().values[2], 0.4);
    }

    #[test]
    fn layer_rejects_visual_events() {
        let block = value(json!({"contents":[{"type":21,"index":0}],"images":[{"key":"sprite"}]}));
        let spec = Spec { name: "master".into(), transform: "bad".into(), args: vec![], initial: Placement::default() };
        assert!(Layers::new(Arc::new([("bad".into(), block)].into()), &[spec]).is_err());
    }
}
