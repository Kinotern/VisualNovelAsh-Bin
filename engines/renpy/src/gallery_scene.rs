//! Build lazy artwork assemblies from proven narrative display states.
use crate::{
    catalog::Catalog,
    displayable, gallery_classify as classify,
    gallery_composite::{Composition, Layer},
    pickle::Graph,
    scene_script, scene_state,
    scene_transform::Transforms,
};
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, HashMap, HashSet};
use vnab_core::{Task, log::Cat};

pub fn build(
    c: &Catalog, scripts: &[(String, Graph)], definitions: &BTreeMap<String, (String, String)>, aliases: &HashMap<String, usize>,
    automatic: &HashMap<String, Vec<usize>>, task: &Task,
) -> Result<Vec<Composition>> {
    let transforms = Transforms::new(scripts);
    let mut declared = HashSet::new();
    for (_, g) in scripts {
        for (id, _) in g.values.iter().enumerate() {
            if g.class(id) == "renpy.ast.Image"
                && let Some(name) = g.field(id, "imgname")
            {
                let words = g.seq(name).iter().filter_map(|&v| g.string(v)).collect::<Vec<_>>();
                declared.insert(words.join(" ").to_ascii_lowercase());
            }
        }
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut sizes = HashMap::new();
    let mut unsupported = 0;
    for (file, g) in scripts {
        for program in scene_script::programs(g, &transforms, task)? {
            let snapshots = match scene_state::trace(&program.events, task) {
                Ok(s) => s,
                Err(e) => {
                    task.check()?;
                    task.warn(Cat::Viewer, format!("{file} / {}: {e:#}", program.label));
                    continue;
                }
            };
            for snapshot in snapshots {
                task.check()?;
                let Some(scene) = snapshot.scene.as_deref() else {
                    continue;
                };
                let family = family(scene);
                let mut layers = Vec::new();
                let mut supported = true;
                for l in &snapshot.layers {
                    if l.layer != "master" {
                        supported = false;
                        break;
                    }
                    let Some(alpha) = l.alpha else {
                        supported = false;
                        break;
                    };
                    if alpha == 0.0 {
                        continue;
                    }
                    let name = l.name.to_ascii_lowercase();
                    let recipe = definitions.get(&l.name).and_then(|(expr, _)| displayable::parse_composite(expr).ok().flatten());
                    if let Some(recipe) = recipe {
                        // Group opacity must be applied after the group's internal composition.
                        // Until nested surfaces are supported, never fade each part independently.
                        if alpha != 1.0 && recipe.parts.len() > 1 {
                            supported = false;
                            break;
                        }
                        for p in recipe.parts {
                            layers.push(Layer { asset: c.resolve(&p.path), name: p.path, x: p.x, y: p.y, alpha });
                        }
                    } else {
                        let asset = aliases
                            .get(&name)
                            .copied()
                            .or_else(|| if declared.contains(&name) { None } else { automatic.get(&name).filter(|ids| ids.len() == 1).map(|ids| ids[0]) });
                        layers.push(Layer { asset, name: l.name.clone(), x: 0, y: 0, alpha });
                    }
                }
                // Do not present an incomplete or dynamically occluded state as a finished CG.
                if !supported || layers.is_empty() || layers.iter().any(|l| l.asset.is_none_or(|i| !classify::cg_folder(&c.assets[i].name))) {
                    unsupported += 1;
                    continue;
                }
                if layers.iter().all(|l| l.asset.is_some_and(|i| c.assets[i].name.rsplit('/').next().is_some_and(|s| s.contains("_bg.")))) {
                    continue;
                }
                let signature = format!("{family}:{:?}", layers.iter().map(|l| (l.asset, l.x, l.y, l.alpha.to_bits())).collect::<Vec<_>>());
                if !seen.insert(signature) {
                    continue;
                }
                let first = layers[0].asset.context("CG scene base missing")?;
                let canvas = if let Some(&size) = sizes.get(&first) {
                    size
                } else {
                    let bytes = c.assets[first].prefix(256 << 10, task)?;
                    let size = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?.into_dimensions()?;
                    ensure!(size.0 > 0 && size.1 > 0 && u64::from(size.0) * u64::from(size.1) <= 64 * 1024 * 1024, "CG canvas limit");
                    sizes.insert(first, size);
                    size
                };
                let label = snapshot.layers.iter().filter(|l| l.alpha.is_some_and(|a| a > 0.0)).map(|l| l.name.as_str()).collect::<Vec<_>>().join(" + ");
                let conditions = snapshot.conditions.join("; ");
                let transforms = snapshot.layers.iter().flat_map(|l| l.transforms.iter().map(|t| format!("{}: {t}", l.tag))).collect::<Vec<_>>().join(", ");
                let source = format!(
                    "{file}:{} / {}\n{}\n{}: {conditions}\n{}: {transforms}",
                    snapshot.line,
                    program.label,
                    tr!("原图合成（未播放镜头动画）", "Original artwork assembly (camera animation not played)"),
                    tr!("分支条件", "Branch conditions"),
                    tr!("变换", "Transforms")
                );
                let ordinal = out.len();
                out.push(Composition { group: format!("scene-cg/{family}"), name: label, source, canvas, layers, ordinal, problem: None });
                ensure!(out.len() <= 4096, "RenPy CG assembly limit");
            }
        }
    }
    task.info(
        Cat::Viewer,
        trf!(
            "剧情 CG：{} 个组合；{} 个动态或不完整状态保留为原始素材",
            "Scene CG: {} assemblies; {} dynamic or incomplete states kept as original assets",
            out.len(),
            unsupported
        ),
    );
    Ok(out)
}

fn family(name: &str) -> &str {
    for marker in ["_bg", "_base", "_exp"] {
        if let Some((base, _)) = name.split_once(marker) {
            return base;
        }
    }
    name
}
