//! 从实际envinit的常量字段读取图层模式；不执行函数、条件或补丁脚本。
use crate::{
    game::Game,
    motion_catalog::read_text,
    tjs::{
        ast::{Expr, Value},
        parser::expression,
    },
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Modes {
    pub camera: bool,
    pub shift: bool,
    pub depth_move: bool,
    pub depth_zoom: bool,
}
impl Default for Modes {
    fn default() -> Self {
        Self { camera: false, shift: true, depth_move: false, depth_zoom: false }
    }
}
pub(super) fn field<'a>(v: &'a Expr, key: &str) -> Option<&'a Expr> {
    let fields = match v {
        Expr::Dict(v) | Expr::ConstDict(v) => v,
        _ => return None,
    };
    fields.iter().rev().find_map(|(k, v)| matches!(k,Expr::Const(Value::Str(s)) if s==key).then_some(v))
}
pub(super) fn string(v: &Expr) -> Option<&str> {
    match v {
        Expr::Const(Value::Str(s)) => Some(s),
        _ => None,
    }
}
fn list(v: &Expr) -> Vec<&Expr> {
    match v {
        Expr::Array(v) => v.iter().filter_map(Option::as_ref).collect(),
        Expr::ConstArray(v) => v.iter().collect(),
        _ => Vec::new(),
    }
}
fn mode(name: &str, classes: &BTreeMap<String, &Expr>, depth: usize) -> Result<Modes> {
    ensure!(depth < 16, "cyclic scene class inheritance");
    let class = classes.get(name).with_context(|| format!("unknown scene class {name}"))?;
    let mut m = if let Some(parent) = field(class, "parent").and_then(string) { mode(parent, classes, depth + 1)? } else { Modes::default() };
    for (key, value) in [("cameraMode", &mut m.camera), ("shiftMode", &mut m.shift), ("zorderMove", &mut m.depth_move), ("zorderZoom", &mut m.depth_zoom)] {
        if let Some(v) = field(class, key) {
            *value = match v {
                Expr::Const(Value::Int(n)) => *n != 0,
                _ => anyhow::bail!("nonconstant scene class flag {name}/{key}"),
            };
        }
    }
    Ok(m)
}
pub(crate) fn load(game: &Game) -> Result<BTreeMap<String, Modes>> {
    let (a, i) = game.find("envinit.tjs").context("scene envinit missing")?;
    parse(&read_text(game, a, i, "envinit.tjs")?)
}
fn parse(text: &str) -> Result<BTreeMap<String, Modes>> {
    let tree = expression(text)?;
    let mut out = BTreeMap::new();
    let classes = field(&tree, "classList").context("scene classes missing")?;
    let classes: BTreeMap<_, _> = list(classes).into_iter().filter_map(|v| Some((string(field(v, "name")?)?.to_owned(), v))).collect();
    out.insert("*actor".into(), mode("character", &classes, 0)?);
    for object in list(field(&tree, "objectList").context("scene objects missing")?) {
        let (Some(name), Some(class)) = (field(object, "name").and_then(string), field(object, "class").and_then(string)) else { continue };
        if name == "bg" || name.strip_prefix("fg").is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())) {
            out.insert(name.into(), mode(class, &classes, 0)?);
        }
    }
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inherited_layer_flags_ignore_unrelated_functions() {
        let p=parse(r#"%["classList"=>[%["name"=>"layer","cameraMode"=>false],%["name"=>"character","parent"=>"layer","cameraMode"=>true,"zorderMove"=>true,"zorderZoom"=>true],%["name"=>"fore","parent"=>"layer"]],"objectList"=>[%["name"=>"fg11","class"=>"fore"]],"hook"=>function(){return 1;} ]"#).unwrap();
        assert!(p["*actor"].camera && p["*actor"].depth_zoom);
        assert!(!p["fg11"].camera);
        assert!(p["fg11"].shift);
    }
}
