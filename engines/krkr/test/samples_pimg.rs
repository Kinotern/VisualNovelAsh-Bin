//! 样本：PIMG 的字段盘点。全部样本游戏里的 PIMG（`.pimg` 和内嵌在别的 PSB 里的同类结构：有 `layers` 列表、
//! 列表里的字典有 `layer_type` 的字典）的值树里出现过的每个键路径，统计出现次数、值类型和样例，
//! 并核对每个键都是引擎读的（[`pimg::ROOT_KEYS`]、图片资源 `<编号>.tlg`、[`pimg::LAYER_KEYS`]），否则失败
//! （新出现的键要查清含义；查不清的在属性区写成“未解析的字段”）。根上的 PIMG 照解析列出未解析的字段、没有图层引用的图像资源。
//! 环境变量 `PIMG_ONLY` 只看路径含它的游戏。

use std::collections::BTreeMap;
use std::sync::Mutex;

use rayon::prelude::*;

use crate::game::Game;
use crate::pimg::{self, Pimg};
use crate::psb::{self, Psb, Value};
use crate::samples;

/// 键路径（`.width`、`.layers[].name`、`（内嵌）.layers[]`……）是引擎读的。
fn known(path: &str) -> bool {
    let p = path.strip_prefix("（内嵌）").unwrap_or(path);
    if p.is_empty() || p == ".layers[]" {
        return true;
    }
    match p.strip_prefix(".layers[].") {
        Some(k) => pimg::LAYER_KEYS.contains(&k),
        None => p.strip_prefix('.').is_some_and(|k| pimg::ROOT_KEYS.contains(&k) || k == "<编号>.tlg"),
    }
}

#[derive(Default)]
struct Field {
    count: usize,
    kinds: BTreeMap<&'static str, usize>,
    samples: Vec<String>,
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Void => "void",
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Int(..) => "int",
        Value::Float(_) => "float",
        Value::Double(_) => "double",
        Value::Array(_) => "array",
        Value::Str(_) => "str",
        Value::Res(_) => "res",
        Value::Extra(_) => "extra",
        Value::List(_) => "list",
        Value::Dict(_) => "dict",
    }
}

/// 图层图的根上 `<编号>.tlg` 的键并成一项。
fn norm(k: &str) -> String {
    match k.strip_suffix(".tlg") {
        Some(n) if n.parse::<i64>().is_ok() => "<编号>.tlg".into(),
        _ => k.to_owned(),
    }
}

fn walk(v: &Value, path: &str, out: &mut BTreeMap<String, Field>) {
    let f = out.entry(path.to_owned()).or_default();
    f.count += 1;
    *f.kinds.entry(kind(v)).or_default() += 1;
    let text = match v {
        Value::Dict(_) | Value::List(_) => None,
        _ => Some(v.to_text()),
    };
    if let Some(t) = text
        && f.samples.len() < 6
        && !f.samples.contains(&t)
    {
        f.samples.push(t.chars().take(60).collect());
    }
    match v {
        Value::Dict(d) => d.iter().for_each(|(k, x)| walk(x, &format!("{path}.{}", norm(k)), out)),
        Value::List(l) => l.iter().for_each(|x| walk(x, &format!("{path}[]"), out)),
        _ => {}
    }
}

/// 值树里的图层图（根本身，或者内嵌的），给出它在树里的位置。
fn find<'a>(v: &'a Value, at: &str, out: &mut Vec<(String, &'a Value)>) {
    let pimg = v.get("layers").and_then(Value::list).is_some_and(|l| l.iter().any(|x| x.get("layer_type").is_some()));
    if pimg {
        out.push((at.to_owned(), v));
        return;
    }
    match v {
        Value::Dict(d) => d.iter().for_each(|(k, x)| find(x, &format!("{at}.{k}"), out)),
        Value::List(l) => l.iter().enumerate().for_each(|(i, x)| find(x, &format!("{at}[{i}]"), out)),
        _ => {}
    }
}

#[test]
#[ignore = "需要样本游戏"]
fn pimg_fields() {
    let only = std::env::var("PIMG_ONLY").unwrap_or_default();
    let all = Mutex::new(BTreeMap::<String, Field>::new());
    let mut files = 0;
    for root in samples::games().into_iter().filter(|r| r.display().to_string().contains(&only)) {
        let work = samples::TempDir::new("pimg-fields");
        let g = Game::open_with(Some(root.clone()), Some(work.0.clone()), false).unwrap();
        let list: Vec<(String, (usize, usize))> = g.members().into_iter().map(|(n, at)| (n.to_owned(), at)).collect();
        let found = Mutex::new(Vec::new());
        list.par_iter().for_each(|(name, (a, i))| {
            let arc = g.archive(*a).unwrap();
            let e = &arc.entries[*i];
            if e.notice || !(41..=64 << 20).contains(&e.size) || !arc.head(*i, 8).is_ok_and(|h| psb::is_psb(&h)) {
                return;
            }
            let Ok(p) = Psb::parse(&arc.read(*i).unwrap()) else { return };
            let mut hits = Vec::new();
            find(&p.root, "", &mut hits);
            if hits.is_empty() {
                return;
            }
            let mut here = BTreeMap::new();
            for (at, v) in &hits {
                let prefix = if at.is_empty() { String::new() } else { "（内嵌）".to_owned() };
                walk(v, &prefix, &mut here);
            }
            // 根上的：照解析看未解析的字段、没有图层引用的图像资源。
            let parsed = pimg::is_pimg(&p).then(|| Pimg::parse(&p).unwrap_or_else(|e| panic!("{name}: {e:#}")));
            let odd = parsed.map(|x| (x.extra.len() + x.layers.iter().map(|l| l.extra.len()).sum::<usize>(), x.unused.len()));
            found.lock().unwrap().push((name.clone(), hits.iter().map(|h| h.0.clone()).collect::<Vec<_>>(), here, odd));
        });
        let found = found.into_inner().unwrap();
        println!("{}：PIMG {} 个", root.display(), found.len());
        for (name, at, here, odd) in found {
            if let Some((extra, unused)) = odd.filter(|o| *o != (0, 0)) {
                println!("  {name}：未解析的字段 {extra} 个，未被图层引用的图像资源 {unused} 个");
            }
            if at.iter().any(|a| !a.is_empty()) {
                println!("  内嵌：{name} {at:?}");
            }
            files += 1;
            let mut all = all.lock().unwrap();
            for (k, f) in here {
                let t = all.entry(k).or_default();
                t.count += f.count;
                f.kinds.into_iter().for_each(|(k, n)| *t.kinds.entry(k).or_default() += n);
                for s in f.samples {
                    if t.samples.len() < 6 && !t.samples.contains(&s) {
                        t.samples.push(s);
                    }
                }
            }
        }
    }
    println!("PIMG 共 {files} 个");
    let mut unknown = Vec::new();
    for (k, f) in all.into_inner().unwrap() {
        println!("{k}\t{}\t{:?}\t{}", f.count, f.kinds, f.samples.join(" | "));
        if !known(&k) {
            unknown.push(k);
        }
    }
    assert!(files > 0);
    assert!(unknown.is_empty(), "引擎不读的键（要查清含义，或在属性区写成未解析的字段）：{unknown:?}");
}

#[test]
fn known_paths() {
    assert!([".width", ".layers", ".layers[]", ".<编号>.tlg", ".layers[].same_image", "（内嵌）.layers[].name", ""].iter().all(|p| known(p)));
    assert!(![".layers[].text", ".font", ".layers[].layers[]", "（内嵌）.x"].iter().any(|p| known(p)));
}
