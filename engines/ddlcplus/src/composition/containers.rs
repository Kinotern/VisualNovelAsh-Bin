//! Container-local layout from explicit child show declarations.
use super::{
    blocks::{array, int, text},
    definitions::Definitions,
    placement::Placement,
    render::{Plan, mul},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
};
use vnab_unity::Value;
pub(super) struct Child {
    tag: String,
    plan: Arc<Plan>,
    placement: Placement,
    z: i64,
}
pub(super) fn child(
    defs: &Definitions, parent: &str, show: &Value, vars: &BTreeMap<String, f64>, stack: &mut HashSet<String>, children: &mut Vec<Child>,
    notes: &mut Vec<String>,
) -> Result<()> {
    ensure!(int(show, "HasParent") != 0 && int(show, "IsLayer") == 0 && int(show, "IsStringCall") == 0, "container child requires an explicit parent");
    ensure!(text(show, "Parent") == parent.split(' ').next().unwrap_or(parent), "child refers to a different parent");
    let variant = text(show, "Variant");
    let image = text(show, "ImageName");
    let key = if variant.is_empty() { image.to_owned() } else { format!("{image} {variant}") };
    let tag = if int(show, "HasSynonym") != 0 {
        text(show, "As")
    } else if variant.is_empty() {
        image
    } else {
        variant
    }
    .to_owned();
    children.retain(|child| child.tag != tag);
    // Procedural noise has no fixed raster; retain its declaration as a note.
    if defs.generated_effect(&key) {
        notes.push(format!("{key}：程序生成的噪点/文字层未叠加"));
        return Ok(());
    }
    let mut plan = None;
    let mut placement = Placement::default();
    let mut child_notes = vec![];
    defs.apply(&key, &mut plan, &mut placement, &mut child_notes, vars, "main", false, stack)?;
    let plan = plan.context("container child has no drawable image")?;
    let transform = text(show, "TransformName");
    if !transform.is_empty() {
        let definition = super::definitions::Definition { plan: plan.clone(), delta: placement.clone(), notes: vec![] };
        let (delta, n) = defs.transform(transform, array(show, "TransformCallParameters"), &definition, "onshow")?;
        let mut actual = delta;
        actual.apply(&placement);
        placement = actual;
        child_notes.extend(n)
    }
    ensure!(int(show, "HasBehind") == 0, "container behind ordering requires explicit target resolution");
    ensure!(children.len() < 128, "container child count exceeded");
    children.push(Child { tag, plan, placement, z: if int(show, "HasZOrder") != 0 { int(show, "ZOrder") } else { 1 } });
    notes.extend(child_notes);
    Ok(())
}
pub(super) fn flatten(mut children: Vec<Child>) -> Result<Plan> {
    // GetSpriteSize takes the maximum renderer size, not the union of its offsets.
    let size = [children.iter().map(|c| c.plan.size[0]).max().unwrap_or(0), children.iter().map(|c| c.plan.size[1]).max().unwrap_or(0)];
    ensure!(size.iter().all(|&n| n > 0 && n <= 8192), "container canvas out of bounds");
    children.sort_by_key(|c| c.z);
    let origin = [1., 0., 0., 1., size[0] as f64 / 2. - 640., size[1] as f64 / 2. - 360.];
    let mut parts = vec![];
    for child in children {
        let tiled = child.placement.tiled(&child.plan)?;
        let local = child.placement.matrix(tiled.size, [1280, 720])?;
        let center = super::render::point(local, tiled.size[0] as f64 / 2., tiled.size[1] as f64 / 2.);
        let offset = [center[0] - 640., center[1] - 360.];
        let matrix = mul(origin, local);
        for mut p in tiled.parts {
            ensure!(p.parent_offset.is_none(), "nested runtime containers require their own binding context");
            p.parent_offset = Some(offset);
            p.matrix = mul(matrix, p.matrix);
            p.color[3] *= child.placement.alpha();
            parts.push(p)
        }
    }
    Ok(Plan { size, parts })
}

pub(super) fn hide(children: &mut Vec<Child>, tag: &str) {
    children.retain(|child| child.tag != tag)
}

#[cfg(test)]
mod tests {
    use super::super::{
        Asset,
        render::{ID, Part, point},
    };
    use super::*;
    #[test]
    fn parent_canvas_uses_renderer_size_and_keeps_child_offsets_in_parent_space() {
        let native = Arc::new(Plan {
            size: [960, 960],
            parts: vec![Part {
                asset: Asset { key: "face".into(), size: [960, 960], alternatives: vec![] },
                name: "face".into(),
                matrix: ID,
                parent_offset: None,
                color: [1.; 4],
            }],
        });
        let mut shifted = Placement::default();
        shifted.set(10, 5000.).unwrap();
        let plan = flatten(vec![
            Child { tag: "base".into(), plan: native.clone(), placement: Placement::default(), z: 0 },
            Child { tag: "face".into(), plan: native, placement: shifted, z: 1 },
        ])
        .unwrap();
        // Unity's GetSpriteSize does not expand to the distant offset child's bounds.
        assert_eq!(plan.size, [960, 960]);
        assert_eq!(point(plan.parts[0].matrix, 0., 0.), [0., -120.]);
        assert_eq!(point(plan.parts[1].matrix, 0., 0.), [5000., -120.]);
    }
}
