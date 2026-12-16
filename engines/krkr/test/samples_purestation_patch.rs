//! 当前有效存储的补丁回归；不假定原封包里被覆盖的模型仍参与合成。
use std::{collections::HashSet, path::PathBuf, sync::Arc};

use anyhow::{Context, Result, ensure};
use vnab_core::{
    Task,
    engine::{Gallery, Shelf},
};

use crate::{emote, game::Game};

#[test]
#[ignore = "requires VNAB_PURESTATION_GAME with local content patches"]
fn purestation_content_patch() -> Result<()> {
    let root = PathBuf::from(std::env::var("VNAB_PURESTATION_GAME")?);
    let work = crate::samples::TempDir::new("purestation-patch");
    let game = Arc::new(Game::open_with(Some(root), Some(work.0.clone()), false)?);
    audit(game)
}

pub(super) fn audit(game: Arc<Game>) -> Result<()> {
    let task = Task::silent();
    let catalog = game.motion_catalog(&task)?;
    let cache = crate::compose::Cache::default();
    let mut failures = Vec::new();
    let mut models = HashSet::new();
    let mut external = HashSet::new();
    let mut icons = 0;
    for archive in &game.archives {
        println!("ARCHIVE: {} / {}", archive.name(), archive.scheme.as_ref().map_or_else(|| "unknown".to_owned(), |s| s.detail()));
    }
    for (path, (a, i)) in game.members() {
        if crate::game::ext_of(path) != "psb" || !models.insert((a, i)) {
            continue;
        }
        let result = (|| -> Result<()> {
            let psb = cache.psb(&game, a, i)?;
            if !emote::is_motion(&psb) {
                return Ok(());
            }
            if emote::Model::open(&psb).is_err() {
                external.insert((a, i));
            }
            // 图块解码与跨文件装配分开验收，避免缺可选动作掩盖坏图像。
            let mut texture_only = (*psb).clone();
            let crate::psb::Value::Dict(fields) = &mut texture_only.root else { anyhow::bail!("invalid motion root") };
            fields.retain(|(key, _)| key != "object" && key != "metadata");
            fields.push(("object".into(), crate::psb::Value::Dict(Vec::new())));
            for icon in emote::Model::open(&texture_only)?.icons {
                let image = icon.decode(&texture_only).with_context(|| icon.name.clone())?;
                ensure!(image.width > 0 && image.height > 0);
                icons += 1;
            }
            Ok(())
        })();
        if let Err(error) = result {
            failures.push(format!("model {path}: {error:#}"));
        }
    }
    let mut image_formats = HashSet::new();
    for (path, (a, i)) in game.members() {
        let ext = crate::game::ext_of(path);
        if !matches!(ext.as_str(), "png" | "jpg" | "tlg") || !image_formats.insert((a, ext)) {
            continue;
        }
        let result = game.picture(a, i).and_then(|bytes| crate::images::decode(&bytes));
        if let Err(error) = result {
            failures.push(format!("image {path}: {error:#}"));
        }
    }
    println!("standalone image format samples {}", image_formats.len());
    let mut sets = HashSet::new();
    let mut covered = HashSet::new();
    let mut unavailable = Vec::new();
    let mut tables = HashSet::new();
    let mut scenes = 0;
    let mut timeline_missing = HashSet::new();
    let mut initial_missing = HashSet::new();
    let mut rendered_archives = HashSet::new();
    let mut mosaic_samples = HashSet::new();
    let no_choices = Vec::new();
    for entry in &catalog.entries {
        let mut groups = Vec::new();
        if let Some(scene) = &entry.scene {
            scenes += 1;
            if let Some(source) = &entry.source.definition {
                tables.insert(source.path.clone());
            }
            for actor in &scene.actors {
                if !actor.problem.is_empty() {
                    unavailable.push(format!("CG {} / {}: {}", entry.title, actor.person, actor.problem.join("; ")));
                } else {
                    groups.push((&actor.files, &actor.values, actor.timeline.as_deref(), &actor.timelines));
                }
            }
        } else if !entry.problem.is_empty() {
            unavailable.push(format!("{} / {}: {}", entry.group, entry.title, entry.problem.join("; ")));
        } else {
            groups.push((&entry.files, &entry.values, entry.timeline.as_deref(), &no_choices));
        }
        for (files, values, timeline, choices) in groups {
            let locations: Vec<_> = files.iter().map(|f| (f.archive, f.index)).collect();
            let result = (|| -> Result<()> {
                let package = crate::motion_preview::package(&game, &cache, &locations, &task)?;
                let state = crate::motion_preview::State {
                    files: locations.clone(),
                    values: values.clone(),
                    timeline: None,
                    initial_timeline: timeline.map(str::to_owned),
                    problem: None,
                };
                if let Some(name) = timeline {
                    if crate::motion_preview::play(&package, Some(name)).is_err() {
                        initial_missing.insert(format!("{} / {name}", entry.title));
                    }
                }
                let play = state.play(&package)?;
                for name in timeline.into_iter().chain(choices.iter().map(String::as_str)) {
                    if crate::motion_preview::play(&package, Some(name)).is_err() {
                        timeline_missing.insert(format!("{} / {name}", entry.title));
                    }
                }
                covered.extend(locations.iter().copied());
                if sets.insert(locations.clone()) {
                    if let Some(&(a, _)) = locations.first() {
                        let mosaic = matches!(entry.title.as_str(), "ふかみh1a2" | "ふかみh1a3");
                        if mosaic || !rendered_archives.contains(&a) {
                            let image = package.still_with_values(&play, values, if mosaic { 512 } else { 128 }, &task)?;
                            if mosaic {
                                mosaic_samples.insert(entry.title.clone());
                            }
                            ensure!(image.rgba.iter().skip(3).step_by(4).any(|&v| v > 0), "transparent declared model");
                            rendered_archives.insert(a);
                        }
                    }
                }
                Ok(())
            })();
            if let Err(error) = result {
                failures.push(format!("bundle {} / {}: {error:#}", entry.group, entry.title));
            }
        }
    }
    println!(
        "PATCH: {} archives, {} effective PSBs, {icons} decoded icons, {} external models, {} covered external, {} unique bundles, {scenes} CG states, {} tables, {} rendered archives",
        game.archives.len(),
        models.len(),
        external.len(),
        external.intersection(&covered).count(),
        sets.len(),
        tables.len(),
        rendered_archives.len()
    );
    for source in &tables {
        println!("CG table: {source}");
    }
    for &(a, i) in external.difference(&covered) {
        println!("unassigned: {} / {}", game.archives[a].name(), game.archives[a].entries[i].name);
    }
    println!(
        "missing declarations {}, absent timeline choices {}, mosaic samples {}, absent initial requests {}",
        unavailable.len(),
        timeline_missing.len(),
        mosaic_samples.len(),
        initial_missing.len()
    );
    for note in &initial_missing {
        println!("initial fallback: {note}");
    }
    ensure!(mosaic_samples.len() == 2, "both mode6 outfits must render");
    for note in &unavailable {
        println!("unavailable: {note}");
    }
    for note in &catalog.problems {
        failures.push(format!("catalog: {note}"));
    }
    for failure in &failures {
        eprintln!("FAILED: {failure}");
    }
    ensure!(tables.iter().any(|path| path.contains("cglist_0.csv")), "content patch CG table missing");
    ensure!(tables.iter().any(|path| path.contains("cglist_10.csv")), "numeric append CG table missing");
    ensure!(
        catalog.entries.iter().any(|entry| entry.person.as_deref() == Some("ふかみ") && entry.dress.as_deref() == Some("私服f") && entry.problem.is_empty()),
        "appended outfit not merged into its actor"
    );
    let viewer = crate::viewer::Viewer::new(&game)?;
    println!("gallery {} groups", viewer.index().len());
    ensure!(viewer.index().iter().any(|group| group.shelf == Shelf::Cg));
    ensure!(failures.is_empty(), "{} patched resource failures", failures.len());
    Ok(())
}

#[test]
#[ignore = "requires VNAB_PURESTATION_GAME with local content patches"]
fn purestation_full_scenes() -> Result<()> {
    let root = PathBuf::from(std::env::var("VNAB_PURESTATION_GAME")?);
    let work = crate::samples::TempDir::new("purestation-full-scenes");
    let game = Arc::new(Game::open_with(Some(root), Some(work.0.clone()), false)?);
    let task = Task::silent();
    let catalog = game.motion_catalog(&task)?;
    let cache = crate::compose::Cache::default();
    let mut failures = Vec::new();
    let mut count = 0;
    let mut backgrounds = 0;
    let mut multi = 0;
    let mut cameras = 0;
    let mut raw = 0;
    for entry in &catalog.entries {
        let Some(source) = &entry.scene else { continue };
        count += 1;
        let result = (|| -> Result<()> {
            let scene = crate::motion_scene::Scene::new(&game, source)?;
            ensure!(scene.canvas == [1280, 720]);
            if !source.view.images.is_empty() {
                backgrounds += 1;
            }
            if source.actors.len() > 1 {
                multi += 1;
            }
            if source.view.camera.x != 0.0 || source.view.camera.y != 0.0 || source.view.camera.zoom != 100.0 {
                cameras += 1;
            }
            let image = scene.still(&game, &cache, 192, &task)?;
            ensure!([image.width, image.height] == [192, 108]);
            ensure!(image.rgba.chunks_exact(4).any(|p| p[..3] != [0, 0, 0]), "entire scene is black");
            // 对包含模式6的已知服装独立验收原始像素分支，不能将红色遮罩当图片画出来。
            if raw < 2 && source.actors.iter().any(|a| matches!(a.dress.as_deref(), Some("ふかみh1a2" | "ふかみh1a3"))) {
                let mut original = scene.clone();
                original.raw_pixels = true;
                let i = original.still(&game, &cache, 192, &task)?;
                ensure!(i.width == image.width && i.height == image.height);
                raw += 1;
            }
            println!("SCENE OK: {} / {} / {} actors / {} images", entry.group, entry.title, source.actors.len(), source.view.images.len());
            Ok(())
        })();
        if let Err(e) = result {
            failures.push(format!("{} / {}: {e:#}", entry.group, entry.title));
        }
    }
    for e in &failures {
        eprintln!("SCENE FAILED: {e}");
    }
    println!("FULL SCENES: {count}, backgrounds {backgrounds}, multi {multi}, cameras {cameras}, raw checks {raw}, failures {}", failures.len());
    ensure!(count >= 307 && backgrounds > 0 && multi > 0 && cameras > 0);
    ensure!(failures.is_empty(), "{} full scene failures", failures.len());
    Ok(())
}
