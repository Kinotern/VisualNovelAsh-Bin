//! Visibility for original-resolution CG assemblies. Geometric stage motion
//! is retained as provenance rather than sampled at an invented animation time.
use crate::{
    pickle::{Graph, Id, Value},
    scene_state::Opacity,
};
use std::collections::BTreeMap;

pub struct Transforms<'a> {
    defs: BTreeMap<String, Option<(&'a Graph, Id)>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    fn add(g: &mut Graph, v: Value) -> Id {
        g.values.push(v);
        g.values.len() - 1
    }
    fn object(g: &mut Graph, class: &str, fields: Vec<(&str, Id)>) -> Id {
        let class = add(g, Value::Global(format!("renpy.atl.{class}")));
        let args = add(g, Value::Seq(Vec::new()));
        let mut pairs = Vec::new();
        for (k, v) in fields {
            let k = add(g, Value::Str(k.into()));
            pairs.push((k, v));
        }
        let state = add(g, Value::Dict(pairs));
        add(g, Value::Object { class, args, state: Some(state), collection: None })
    }
    fn property(g: &mut Graph, name: &str, value: Value) -> Id {
        let key = add(g, Value::Str(name.into()));
        let v = add(g, value);
        let pair = add(g, Value::Seq(vec![key, v]));
        let properties = add(g, Value::Seq(vec![pair]));
        object(g, "RawMultipurpose", vec![("properties", properties)])
    }
    fn block(g: &mut Graph, statements: Vec<Id>) -> Id {
        let statements = add(g, Value::Seq(statements));
        object(g, "RawBlock", vec![("statements", statements)])
    }
    #[test]
    fn finite_fade_uses_show_endpoint_but_repeating_fade_is_unknown() {
        let mut g = Graph { values: Vec::new(), root: 0 };
        let a = property(&mut g, "alpha", Value::Str("0.0".into()));
        let b = property(&mut g, "alpha", Value::Str("1.0".into()));
        let show = block(&mut g, vec![a, b]);
        let h = property(&mut g, "alpha", Value::Str("0.0".into()));
        let hide = block(&mut g, vec![h]);
        let key = add(&mut g, Value::Str("show".into()));
        let key2 = add(&mut g, Value::Str("hide".into()));
        let handlers = add(&mut g, Value::Dict(vec![(key, show), (key2, hide)]));
        let on = object(&mut g, "RawOn", vec![("handlers", handlers)]);
        let atl = block(&mut g, vec![on]);
        let transforms = Transforms::new(&[]);
        assert_eq!(transforms.opacity(&g, &[], Some(atl)), Some(Opacity::Known(1.0)));
        let repeat = object(&mut g, "RawRepeat", Vec::new());
        let looped = block(&mut g, vec![a, b, repeat]);
        assert_eq!(transforms.opacity(&g, &[], Some(looped)), Some(Opacity::Unknown));
    }
    #[test]
    fn geometry_keeps_inherited_alpha_and_dynamic_visibility_is_unknown() {
        let mut g = Graph { values: Vec::new(), root: 0 };
        let offset = property(&mut g, "xoffset", Value::Str("20".into()));
        let repeat = object(&mut g, "RawRepeat", Vec::new());
        let geometric = block(&mut g, vec![offset, repeat]);
        let transforms = Transforms::new(&[]);
        assert_eq!(transforms.opacity(&g, &[], Some(geometric)), None);
        let alpha = property(&mut g, "alpha", Value::Str("get_alpha()".into()));
        let dynamic = block(&mut g, vec![alpha]);
        assert_eq!(transforms.opacity(&g, &[], Some(dynamic)), Some(Opacity::Unknown));
        assert_eq!(transforms.opacity(&g, &["unknown_transform".into()], None), Some(Opacity::Unknown));
    }
}
#[derive(Default)]
struct Effect {
    alpha: Option<Opacity>,
    values: Vec<f32>,
    repeating: bool,
}
impl Effect {
    fn unknown() -> Self {
        Self { alpha: Some(Opacity::Unknown), ..Self::default() }
    }
    fn merge(&mut self, next: Self) {
        if matches!(self.alpha, Some(Opacity::Unknown)) || matches!(next.alpha, Some(Opacity::Unknown)) {
            self.alpha = Some(Opacity::Unknown);
        } else if next.alpha.is_some() {
            self.alpha = next.alpha;
        }
        self.values.extend(next.values);
        self.repeating |= next.repeating;
    }
    fn finish(mut self) -> Self {
        if self.repeating && self.values.windows(2).any(|p| p[0] != p[1]) {
            self.alpha = Some(Opacity::Unknown);
        }
        self
    }
}
fn none(g: &Graph, id: Id) -> bool {
    matches!(g.values[id], Value::None)
}
fn number(g: &Graph, id: Id) -> Option<f32> {
    let n = match g.values[id] {
        Value::Int(n) => n as f32,
        Value::Float(n) => n as f32,
        _ => g.source(id)?.trim().parse().ok()?,
    };
    n.is_finite().then_some(n)
}
impl<'a> Transforms<'a> {
    pub fn new(scripts: &'a [(String, Graph)]) -> Self {
        let mut defs = BTreeMap::new();
        for (_, g) in scripts {
            for (id, _) in g.values.iter().enumerate() {
                if g.class(id) != "renpy.ast.Transform" {
                    continue;
                }
                if let Some(name) = g.field(id, "varname").and_then(|v| g.string(v)) {
                    if let std::collections::btree_map::Entry::Vacant(e) = defs.entry(name.to_owned()) {
                        e.insert(Some((g, id)));
                    } else {
                        defs.insert(name.to_owned(), None);
                    }
                }
            }
        }
        Self { defs }
    }
    pub fn opacity(&self, g: &Graph, names: &[String], inline: Option<Id>) -> Option<Opacity> {
        let mut out = Effect::default();
        let mut budget = 16384usize;
        if names.len() > 64 {
            return Some(Opacity::Unknown);
        }
        for name in names {
            out.merge(self.named(name, &mut Vec::new(), 0, &mut budget));
        }
        if let Some(id) = inline.filter(|&id| !none(g, id)) {
            out.merge(self.atl(g, id, &mut Vec::new(), 0, &mut budget));
        }
        out.finish().alpha
    }
    fn named(&self, name: &str, stack: &mut Vec<String>, depth: usize, budget: &mut usize) -> Effect {
        // Verified positional-only built-ins in Ren'Py's common definitions.
        if matches!(name, "truecenter" | "center" | "left" | "right" | "top" | "bottom" | "topleft" | "topright") {
            return Effect::default();
        }
        if depth > 32 || *budget == 0 || stack.iter().any(|s| s == name) {
            return Effect::unknown();
        }
        let Some(Some((g, id))) = self.defs.get(name) else {
            return Effect::unknown();
        };
        let Some(atl) = g.field(*id, "atl") else {
            return Effect::unknown();
        };
        stack.push(name.into());
        let out = self.atl(g, atl, stack, depth + 1, budget);
        stack.pop();
        out
    }
    fn atl(&self, g: &Graph, id: Id, stack: &mut Vec<String>, depth: usize, budget: &mut usize) -> Effect {
        if depth > 64 || *budget == 0 {
            return Effect::unknown();
        }
        *budget -= 1;
        match g.class(id).rsplit('.').next().unwrap_or_default() {
            "RawBlock" => {
                let Some(v) = g.field(id, "statements") else {
                    return Effect::unknown();
                };
                let mut out = Effect::default();
                if g.seq(v).len() > 4096 {
                    return Effect::unknown();
                }
                for &s in g.seq(v) {
                    out.merge(self.atl(g, s, stack, depth + 1, budget));
                }
                out.finish()
            }
            "RawMultipurpose" => {
                if g.field(id, "warp_function").is_some_and(|v| !none(g, v)) {
                    return Effect::unknown();
                }
                let mut out = Effect::default();
                if let Some(props) = g.field(id, "properties") {
                    for &pair in g.seq(props) {
                        let [k, v] = g.seq(pair) else {
                            return Effect::unknown();
                        };
                        match g.string(*k).unwrap_or_default() {
                            "alpha" => {
                                let Some(a) = number(g, *v).filter(|n| (0.0..=1.0).contains(n)) else {
                                    return Effect::unknown();
                                };
                                out.alpha = Some(Opacity::Known(a));
                                out.values.push(a);
                            }
                            "subpixel" | "xoffset" | "yoffset" | "offset" | "zoom" | "xzoom" | "yzoom" | "rotate" | "xalign" | "yalign" | "align"
                            | "xanchor" | "yanchor" | "anchor" | "xpos" | "ypos" | "pos" | "crop" | "size" | "xysize" | "xsize" | "ysize" | "xcenter"
                            | "ycenter" | "nearest" => {}
                            _ => return Effect::unknown(),
                        }
                    }
                }
                if let Some(exps) = g.field(id, "expressions") {
                    for &pair in g.seq(exps) {
                        let [expr, transition] = g.seq(pair) else {
                            return Effect::unknown();
                        };
                        if !none(g, *transition) {
                            return Effect::unknown();
                        }
                        if number(g, *expr).is_some_and(|n| n >= 0.0) {
                            continue;
                        }
                        let Some(name) = g.source(*expr) else {
                            return Effect::unknown();
                        };
                        out.merge(self.named(name, stack, depth + 1, budget));
                    }
                }
                out
            }
            "RawOn" => {
                let Some(handlers) = g.field(id, "handlers") else {
                    return Effect::unknown();
                };
                let mut out = Effect::default();
                for &(k, v) in g.pairs(handlers) {
                    match g.string(k).unwrap_or_default() {
                        "show" => out.merge(self.atl(g, v, stack, depth + 1, budget)),
                        "hide" => {}
                        _ => return Effect::unknown(),
                    }
                }
                out
            }
            "RawRepeat" => {
                let infinite = g.field(id, "repeats").is_none_or(|v| none(g, v));
                if !infinite && g.field(id, "repeats").and_then(|v| number(g, v)).is_none() {
                    return Effect::unknown();
                }
                Effect { repeating: infinite, ..Effect::default() }
            }
            "RawTime" => Effect::default(),
            _ => Effect::unknown(),
        }
    }
}
