//! Static image layouts extracted from the game's own macro definitions.
//! No script evaluation: accept only literal coordinates and bound string inputs.
use crate::{
    catalog::Catalog,
    names::hash,
    script::{Operation, Value},
};
use anyhow::Result;
use regex::Regex;
use std::collections::{BTreeMap, HashMap};
use vnab_core::{Task, browse::Media};

#[derive(Clone)]
pub struct Part {
    pub asset: usize,
    pub x: i32,
    pub y: i32,
}
pub struct Layout {
    pub name: String,
    pub parts: Vec<Part>,
    pub canvas: (u32, u32),
    pub source: String,
}

pub fn image(catalog: &Catalog, selected: &HashMap<u32, usize>, name: &str) -> Option<usize> {
    // config.bkpsr: ImageAutoSearchPath and the runtime's PNG > JPG > BMP priority.
    let name = crate::names::normalize(name);
    for dir in ["", "data/bgimage/", "data/fgimage/", "data/image/", "data/others/", "data/rule/", "data/face/", "data/map/"] {
        for ext in ["", ".png", ".jpg", ".bmp"] {
            if let Some(&id) = selected.get(&hash(&format!("{dir}{name}{ext}"))) {
                if catalog.assets[id].kind.media() == Media::Image {
                    return Some(id);
                }
            }
        }
    }
    None
}
fn scalar(value: Option<&Value>) -> Option<i32> {
    match value? {
        Value::Integer(n) => i32::try_from(*n).ok(),
        Value::Literal(s) => s.parse().ok(),
        _ => None,
    }
}
fn storage(value: &Value, bindings: &BTreeMap<String, String>) -> Option<String> {
    match value {
        Value::Literal(s) => Some(s.clone()),
        Value::Expression(s) => bindings.get(s).cloned(),
        _ => None,
    }
}

pub fn layouts(catalog: &Catalog, selected: &HashMap<u32, usize>, task: &Task) -> Result<Vec<Layout>> {
    let resolution = Regex::new(r"ResolutionSize\s*=\s*\[\s*(\d+)\s*,\s*(\d+)\s*\]")?;
    let mut canvas = None;
    if let Some(&id) = selected.get(&hash("config.bkpsr")) {
        let text = crate::format::text(&catalog.read(id, task)?)?;
        if let Some(c) = resolution.captures(&text) {
            let w = c[1].parse::<u32>().ok();
            let h = c[2].parse::<u32>().ok();
            canvas = w.zip(h).filter(|&(w, h)| w > 0 && h > 0 && u64::from(w) * u64::from(h) <= 32_000_000);
        }
    }
    let Some(canvas) = canvas else {
        return Ok(Vec::new());
    };
    let default = Regex::new(r#"if\(([A-Za-z_][A-Za-z_0-9]*)==void\)([A-Za-z_][A-Za-z_0-9]*)="([A-Za-z_0-9/.-]+)";"#)?;
    let mut templates = BTreeMap::new();
    let mut script_ids: Vec<usize> = selected.values().copied().filter(|id| catalog.scripts.contains_key(id)).collect();
    script_ids.sort_unstable();
    for id in &script_ids {
        for row in &catalog.scripts[id].instructions {
            if let Operation::Macro { name, file, label, .. } = &row.operation {
                let path = file.strip_suffix(".bkscr").map(|p| format!("{p}.bkbin")).unwrap_or_else(|| file.clone());
                if let Some(&target) = selected.get(&hash(&path)) {
                    templates.insert(name.clone(), (target, label.clone()));
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for id in script_ids {
        task.check()?;
        let script = &catalog.scripts[&id];
        if script.warning.is_some() {
            continue;
        }
        for call in &script.instructions {
            let Operation::Call { name, args } = &call.operation else { continue };
            let Some((target, label)) = templates.get(name) else { continue };
            let Some(body) = catalog.scripts.get(target).filter(|s| s.warning.is_none()) else { continue };
            let Some((start, _)) = body.labels.iter().find(|(_, s)| s == label) else { continue };
            let stop = body.labels.iter().filter(|(n, _)| n > start).map(|(n, _)| *n).min().unwrap_or(body.code_len);
            let mut bindings: BTreeMap<String, String> = args.iter().filter_map(|(k, v)| v.literal().map(|s| (k.clone(), s.to_owned()))).collect();
            let mut parts = BTreeMap::new();
            let mut valid = true;
            for row in body.instructions.iter().filter(|r| r.offset >= *start && r.offset < stop) {
                match &row.operation {
                    Operation::Eval(text) => {
                        let remainder = default.replace_all(text, "").replace(';', "");
                        if !remainder.is_empty() {
                            valid = false;
                            break;
                        }
                        for c in default.captures_iter(text) {
                            if c[1] != c[2] {
                                valid = false;
                                break;
                            }
                            bindings.entry(c[1].into()).or_insert_with(|| c[3].into());
                        }
                    }
                    Operation::Control { .. } => {
                        valid = false;
                        break;
                    }
                    Operation::Call { name, args } if name == "image" => {
                        if args.keys().any(|k| !matches!(k.as_str(), "storage" | "layer" | "visible" | "left" | "top")) {
                            valid = false;
                            break;
                        }
                        if args.get("visible").is_some_and(|v| !matches!(v,Value::Literal(s) if s=="true" || s=="1") && !matches!(v, Value::Integer(1))) {
                            valid = false;
                            break;
                        }
                        let Some(file) = args.get("storage").and_then(|v| storage(v, &bindings)) else {
                            valid = false;
                            break;
                        };
                        let Some(asset) = image(catalog, selected, &file) else {
                            valid = false;
                            break;
                        };
                        let layer = if args.get("layer").and_then(Value::literal) == Some("base") {
                            -1
                        } else if let Some(n) = scalar(args.get("layer")) {
                            n
                        } else {
                            valid = false;
                            break;
                        };
                        let xy = if layer == -1 { Some((0, 0)) } else { scalar(args.get("left")).zip(scalar(args.get("top"))) };
                        let Some((x, y)) = xy else {
                            valid = false;
                            break;
                        };
                        // Insert replaces that layer. It never accumulates expressions on one sprite.
                        parts.insert(layer, Part { asset, x, y });
                    }
                    Operation::Call { name, .. } if name == "waitclick" => break,
                    Operation::Call { name, .. } if matches!(name.as_str(), "hidemes" | "wt") => (),
                    Operation::Native { hash, .. } if *hash == crate::names::hash("pretrans") || *hash == crate::names::hash("trans") => (),
                    Operation::Return => break,
                    _ => {
                        valid = false;
                        break;
                    }
                }
            }
            if !valid || parts.len() < 2 {
                continue;
            }
            let parts: Vec<_> = parts.into_values().collect();
            let signature: Vec<_> = parts.iter().map(|p| (p.asset, p.x, p.y)).collect();
            if !seen.insert(signature) {
                continue;
            }
            let description = args.iter().filter_map(|(k, v)| v.literal().map(|s| format!("{k}={s}"))).collect::<Vec<_>>().join(" ");
            let source = format!("{} @{:X} → {} {}", catalog.assets[id].label(catalog), call.offset, catalog.assets[*target].label(catalog), label);
            out.push(Layout { name: format!("{name} {description}"), parts, canvas, source });
        }
    }
    Ok(out)
}
