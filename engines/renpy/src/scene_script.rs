//! Lower narrative display commands to bounded data events, without running code.
use crate::{
    pickle::{Graph, Id, Value},
    scene_state::{Event, LayerSpec},
    scene_transform::Transforms,
};
use anyhow::{Result, ensure};
use vnab_core::Task;

pub struct Program {
    pub label: String,
    pub events: Vec<Event>,
}
pub fn programs(g: &Graph, transforms: &Transforms<'_>, task: &Task) -> Result<Vec<Program>> {
    let mut out = Vec::new();
    let mut budget = 0;
    for (id, _) in g.values.iter().enumerate() {
        task.check()?;
        if g.class(id) != "renpy.ast.Label" {
            continue;
        }
        let label = g.field(id, "name").and_then(|v| g.string(v)).unwrap_or("?").to_owned();
        if let Some(block) = g.field(id, "block") {
            out.push(Program { label, events: block_events(g, block, transforms, task, 0, &mut budget)? });
        }
    }
    Ok(out)
}
fn is_none(g: &Graph, id: Id) -> bool {
    matches!(g.values[id], Value::None)
}
fn layer(g: &Graph, id: Id, transforms: &Transforms<'_>) -> Option<LayerSpec> {
    let spec = g.seq(g.field(id, "imspec")?);
    if spec.len() != 7 && spec.len() != 6 && spec.len() != 3 {
        return None;
    }
    let name = g.seq(spec[0]).iter().map(|&v| g.string(v)).collect::<Option<Vec<_>>>()?.join(" ");
    let modern = spec.len() >= 6;
    if modern && !is_none(g, spec[1]) {
        return None;
    }
    let tag = if modern { g.string(spec[2]).map(str::to_owned) } else { None }.unwrap_or_else(|| name.split_whitespace().next().unwrap_or_default().into());
    let at = spec[if modern { 3 } else { 1 }];
    let transforms_list = g.seq(at).iter().map(|&v| g.source(v).map(str::to_owned)).collect::<Option<Vec<_>>>()?;
    let target = spec[if modern { 4 } else { 2 }];
    let target = if is_none(g, target) { "master" } else { g.string(target)? };
    let z = if modern {
        let v = spec[5];
        if is_none(g, v) {
            None
        } else if let Some(n) = g.integer(v) {
            Some(i32::try_from(n).ok()?)
        } else {
            Some(g.source(v)?.trim().parse().ok()?)
        }
    } else {
        None
    };
    let behind = if spec.len() == 7 { g.seq(spec[6]).iter().map(|&v| g.string(v).map(str::to_owned)).collect::<Option<Vec<_>>>()? } else { Vec::new() };
    let inline = g.field(id, "atl");
    let alpha = transforms.opacity(g, &transforms_list, inline);
    Some(LayerSpec { name, tag, layer: target.into(), z, behind, alpha, transforms: transforms_list })
}
fn block_events(g: &Graph, block: Id, transforms: &Transforms<'_>, task: &Task, depth: usize, budget: &mut usize) -> Result<Vec<Event>> {
    ensure!(depth < 64, "CG AST nesting limit");
    let mut out = Vec::new();
    for &id in g.seq(block) {
        task.check()?;
        *budget += 1;
        ensure!(*budget <= 500_000, "CG AST event limit");
        let class = g.class(id).rsplit('.').next().unwrap_or_default();
        let line = g.field(id, "linenumber").and_then(|v| g.integer(v)).and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
        match class {
            "Scene" => {
                if let Some(s) = layer(g, id, transforms) {
                    let target = s.layer.clone();
                    let image = (!s.name.is_empty()).then_some(s);
                    out.push(Event::Scene { layer: target, image });
                } else {
                    out.push(Event::Barrier);
                }
            }
            "Show" => {
                if let Some(s) = layer(g, id, transforms) {
                    out.push(Event::Show(s));
                } else {
                    out.push(Event::Barrier);
                }
            }
            "Hide" => {
                if let Some(s) = layer(g, id, transforms) {
                    out.push(Event::Hide { layer: s.layer, tag: s.tag });
                } else {
                    out.push(Event::Barrier);
                }
            }
            "Say" | "With" | "Pause" | "Menu" => {
                out.push(Event::Capture { line });
                if class == "Menu"
                    && let Some(items) = g.field(id, "items")
                {
                    let mut branches = Vec::new();
                    for &item in g.seq(items) {
                        if let [label, condition, block] = g.seq(item)
                            && !is_none(g, *block)
                        {
                            let guard = format!("{} [{}]", g.string(*label).unwrap_or("choice"), g.source(*condition).unwrap_or("?"));
                            branches.push((guard, block_events(g, *block, transforms, task, depth + 1, budget)?));
                        }
                    }
                    if !branches.is_empty() {
                        out.push(Event::Branch(branches));
                    }
                }
            }
            "If" => {
                let mut branches = Vec::new();
                let mut guards = Vec::new();
                let mut exhaustive = false;
                if let Some(entries) = g.field(id, "entries") {
                    for &pair in g.seq(entries) {
                        let [condition, block] = g.seq(pair) else {
                            out.push(Event::Barrier);
                            continue;
                        };
                        let condition = g.source(*condition).unwrap_or("?").trim();
                        if matches!(condition, "False" | "0") {
                            continue;
                        }
                        let mut guard = guards.iter().map(|s: &String| format!("not ({s})")).collect::<Vec<_>>();
                        if !matches!(condition, "True" | "1") {
                            guard.push(condition.into());
                        }
                        branches.push((guard.join(" and "), block_events(g, *block, transforms, task, depth + 1, budget)?));
                        guards.push(condition.into());
                        if matches!(condition, "True" | "1") {
                            exhaustive = true;
                            break;
                        }
                    }
                }
                if !exhaustive {
                    branches.push((guards.iter().map(|s| format!("not ({s})")).collect::<Vec<_>>().join(" and "), Vec::new()));
                }
                out.push(Event::Branch(branches));
            }
            "Python" => {
                let source = g.field(id, "code").and_then(|v| g.source(v)).unwrap_or_default();
                // Only a literal built-in pause is known not to change display state.
                // Arbitrary assignments/calls can hide side effects; never run or guess them.
                let pause = source
                    .trim()
                    .strip_prefix("renpy.pause(")
                    .and_then(|s| s.strip_suffix(')'))
                    .is_some_and(|s| s.trim().is_empty() || s.trim().parse::<f64>().is_ok_and(|n| n.is_finite() && n >= 0.0));
                if pause {
                    out.push(Event::Capture { line });
                } else {
                    out.push(Event::Barrier);
                }
            }
            "UserStatement" => {
                let text = g.field(id, "line").and_then(|v| g.string(v)).unwrap_or_default();
                let mut words = text.split_whitespace();
                // Built-in audio statements in this runtime do not change the image list.
                let audio = matches!(words.next(), Some("play" | "stop" | "queue")) && matches!(words.next(), Some("music" | "sound" | "voice"));
                if !audio {
                    out.push(Event::Barrier);
                }
            }
            "Call" | "ShowLayer" | "While" => out.push(Event::Barrier),
            "Jump" | "Return" => {
                out.push(Event::Capture { line });
                out.push(Event::End);
                break;
            }
            "Label" => out.push(Event::Barrier),
            "Pass" | "RPY" | "EndTranslate" => {}
            _ => out.push(Event::Barrier),
        }
    }
    Ok(out)
}
