//! PureStation 原版资源的本地回归；只读游戏，不执行 EXE/DLL。
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use vnab_core::Task;

use crate::{emote, images, keys, scn, xp3};

/// 组合检查使用当前游戏的有效存储；必需依赖缺失与未绑定可选动作槽分开统计。
#[test]
#[ignore = "requires VNAB_PURESTATION_GAME local installation"]
fn purestation_declared_composites() -> Result<()> {
    use std::collections::HashSet;
    let root = PathBuf::from(std::env::var("VNAB_PURESTATION_GAME")?);
    let work = crate::samples::TempDir::new("purestation-composites");
    let game = Arc::new(crate::game::Game::open_with(Some(root), Some(work.0.clone()), false)?);
    if game.find("cglist_0.csv").is_some() {
        return crate::samples_purestation_patch::audit(game);
    }
    let task = Task::silent();
    let catalog = game.motion_catalog(&task)?;
    let cache = crate::compose::Cache::default();
    let mut parts = HashSet::new();
    let mut raw = 0;
    for (a, archive) in game.archives.iter().enumerate().filter(|(_, archive)| crate::game::stem(&archive.path).eq_ignore_ascii_case("emotedx")) {
        for (i, _) in archive.entries.iter().enumerate().filter(|(_, entry)| !entry.notice && crate::game::ext_of(&entry.name) == "psb") {
            let psb = cache.psb(&game, a, i)?;
            raw += 1;
            if emote::Model::open(&psb).is_err() {
                parts.insert((a, i));
            }
        }
    }
    let mut covered = HashSet::new();
    let mut combined = 0;
    let mut unavailable = 0;
    let mut failures = Vec::new();
    let mut unavailable_timelines = HashSet::new();
    let mut sprites = 0;
    let mut scenes = 0;
    let mut presets = 0;
    let mut rendered = 0;
    let mut actor_combinations = HashSet::new();
    let mut missing_actors = 0;
    let mut expression_checked = false;
    for entry in &catalog.entries {
        if let Some(scene) = &entry.scene {
            scenes += 1;
            for actor in &scene.actors {
                if !actor.problem.is_empty() {
                    missing_actors += 1;
                    continue;
                }
                let files: Vec<_> = actor.files.iter().map(|file| (file.archive, file.index)).collect();
                if !actor_combinations.insert(files.clone()) {
                    continue;
                }
                match crate::motion_preview::package(&game, &cache, &files, &task) {
                    Ok(package) => {
                        covered.extend(files);
                        crate::motion_preview::play(&package, None)?;
                        if let Err(error) = crate::motion_preview::play(&package, actor.timeline.as_deref()) {
                            unavailable_timelines.insert(format!("CG {} / {}: {error:#}", entry.title, actor.person));
                        }
                        for timeline in &actor.timelines {
                            if let Err(error) = crate::motion_preview::play(&package, Some(timeline)) {
                                unavailable_timelines.insert(format!("CG {} / {}: {error:#}", entry.title, actor.person));
                            }
                        }
                    }
                    Err(error) => failures.push(format!("CG {} / {}: {error:#}", entry.title, actor.person)),
                }
            }
            continue;
        }
        sprites += 1;
        presets += entry.variants.len();
        if !entry.problem.is_empty() {
            unavailable += 1;
            continue;
        }
        let files = entry.files.iter().map(|file| (file.archive, file.index)).collect::<Vec<_>>();
        let result = crate::motion_preview::package(&game, &cache, &files, &task);
        match result {
            Ok(package) => {
                combined += 1;
                covered.extend(files);
                // 实际渲染一套有多个 PSB 的完整衣装，并验证脸部预设不会改变衣装依赖。
                if rendered == 0 && entry.files.len() > 2 && entry.person.as_deref() == Some("れいな") && entry.dress.as_deref() == Some("制服") {
                    let play = crate::motion_preview::play(&package, entry.timeline.as_deref())?;
                    let image = package.still_with_values(&play, &entry.values, 256, &task)?;
                    ensure!(image.rgba.iter().skip(3).step_by(4).any(|&a| a != 0));
                    rendered += 1;
                    if let Some(face) = entry.variants.iter().find(|v| v.kind == crate::motion_catalog::VariantKind::Face && !v.values.is_empty()) {
                        let mut values = entry.values.clone();
                        values.extend(face.values.clone());
                        let expression = package.still_with_values(&play, &values, 256, &task)?;
                        ensure!(expression.width > 0 && expression.height > 0);
                        rendered += 1;
                    }
                }
                if !expression_checked
                    && entry.dress.as_deref() == Some("制服")
                    && let Some(face) =
                        entry.variants.iter().find(|v| v.kind == crate::motion_catalog::VariantKind::Face && v.values.values().any(|&value| value != 0.0))
                {
                    let play = crate::motion_preview::play(&package, entry.timeline.as_deref())?;
                    let image = package.still_with_values(&play, &entry.values, 256, &task)?;
                    let mut values = entry.values.clone();
                    values.extend(face.values.clone());
                    let expression = package.still_with_values(&play, &values, 256, &task)?;
                    ensure!(image != expression, "{} / {}: expression preset did not change pixels", entry.group, face.label);
                    println!("expression pixels verified: {} / {}", entry.group, face.label);
                    expression_checked = true;
                    rendered += 2;
                }
            }
            Err(error) => failures.push(format!("{} / {}: {error:#}", entry.group, entry.title)),
        }
    }
    let uncovered = parts.difference(&covered).copied().collect::<Vec<_>>();
    println!(
        "PureStation: {raw} PSBs, {} raw parts, {sprites} declared outfits, {combined} linked, {unavailable} missing-file definitions, {scenes} CG states, {presets} numeric presets, {rendered} rendered samples",
        parts.len()
    );
    println!("parts with declared complete context: {} / {}", parts.intersection(&covered).count(), parts.len());
    println!("CG: {} unique actor file combinations, {missing_actors} incomplete actors", actor_combinations.len());
    let event_images: HashSet<_> =
        catalog.entries.iter().filter_map(|e| e.scene.as_ref()).flat_map(|s| s.images.iter().map(|m| (m.archive, m.index))).collect();
    let timelines: usize = catalog.entries.iter().filter_map(|e| e.scene.as_ref()).flat_map(|s| s.actors.iter().map(|a| a.timelines.len())).sum();
    println!("CG: {} explicitly referenced background/overlay images, {timelines} timeline choices", event_images.len());
    for &(a, i) in &uncovered {
        println!("no complete context: {} / {}", game.archives[a].name(), game.archives[a].entries[i].name);
    }
    for error in &failures {
        eprintln!("combination failed: {error}");
    }
    for note in &unavailable_timelines {
        println!("script-only timeline (not offered): {note}");
    }
    for error in catalog.problems.iter().take(10) {
        eprintln!("catalog note: {error}");
    }
    ensure!(raw == 309 && sprites >= 402 && scenes > 0 && presets > 0 && combined > 0 && rendered > 0 && expression_checked);
    ensure!(failures.is_empty(), "{} declared complete combinations failed", failures.len());
    ensure!(unavailable_timelines.len() <= 10, "unexpected missing model timeline definitions");
    ensure!(parts.intersection(&covered).count() >= 95 && !event_images.is_empty() && timelines > 0, "dependency or CG reference coverage regressed");
    // 浏览器需复用同一依赖上下文；未被定义引用的部件仍能查看原结构。
    let location = |a: usize, i: usize| {
        let archive = &game.archives[a];
        let name = archive.entries[i].name.clone();
        vnab_core::browse::Loc::Engine(Arc::new(crate::browse::tree::KrkrLoc::Entry {
            arc: crate::browse::tree::ArcRef::new(&game, &archive.path),
            index: i,
            member: name.clone(),
            shown: name,
        }))
    };
    let (a, i) = game.find("dx_れいな_頭.psb").context("head sample missing")?;
    let content = crate::browse::content::load(&game, &cache, &location(a, i), None, &task)?;
    ensure!(matches!(content.body, vnab_core::browse::Body::Image(_)) && content.merged.is_some(), "browser did not load declared outfit context");
    let mut part_images = std::collections::HashMap::new();
    let mut controllers = 0;
    for &(a, i) in &uncovered {
        let original = cache.psb(&game, a, i)?;
        let content = crate::browse::content::load(&game, &cache, &location(a, i), None, &task)?;
        if emote::part::preview(original.clone())?.is_some() {
            let package = crate::motion_preview::member_package(&game, &cache, (a, i), &task)?;
            ensure!(emote::part::is_preview(&package.psb));
            let image = package.still(&crate::motion_preview::play(&package, None)?, 256, &task)?;
            ensure!(image.rgba.iter().skip(3).step_by(4).any(|&alpha| alpha > 0), "part preview is transparent: {}", game.archives[a].entries[i].name);
            ensure!(matches!(content.body, vnab_core::browse::Body::Image(_)) && content.merged.is_some(), "part preview or original structure missing");
            part_images.insert(game.archives[a].entries[i].name.clone(), image);
        } else {
            controllers += 1;
            ensure!(matches!(content.body, vnab_core::browse::Body::Text { tree: Some(_), .. }), "controller structure was not retained");
        }
        ensure!(emote::Model::open(&original).is_err(), "part preview unexpectedly changed the original model");
    }
    ensure!(part_images.len() == 6 && controllers == 1, "unexpected orphan part inventory");
    ensure!(part_images.get("凪/dx_凪_スク水.psb") == part_images.get("凪/凪_スク水.psb"), "DX and native swimsuit previews differ");
    println!("unassigned resources: {} part previews rendered, {controllers} controller retained as structure", part_images.len());
    use vnab_core::engine::{Gallery, Shelf};
    let started = std::time::Instant::now();
    let viewer = crate::viewer::Viewer::new(&game)?;
    let index = viewer.index();
    ensure!(index.iter().any(|group| group.shelf == Shelf::Sprite) && index.iter().any(|group| group.shelf == Shelf::Cg && group.name.contains("E-mote")));
    println!("gallery index validated: {} groups in {:.2?}", index.len(), started.elapsed());
    Ok(())
}

#[test]
#[ignore = "requires VNAB_PURESTATION_GAME local installation"]
fn purestation_loader_bytecode_evidence() -> Result<()> {
    let root = PathBuf::from(std::env::var("VNAB_PURESTATION_GAME")?);
    let (found, _) = keys::recover_files(&root, &[root.join("PureStation.crack.exe")]);
    let a = xp3::Archive::open(&root.join("data.xp3"), &found)?;
    for file in ["system/D3DaffineSourceEmote.tjs", "system/D3DAffineSourceMotion.tjs"] {
        let bytes = a.read(a.find(file).context("loader missing")?)?;
        let (_, bodies) = crate::tjs2::bodies(&bytes)?;
        let mut found_prefix = false;
        for body in bodies {
            let instructions = format!("{:#?}", body.ins);
            if instructions.contains("DIRECTX_PREFIX") || instructions.contains("dx_") {
                found_prefix = true;
                println!("{file} / {}:\n{instructions}", body.name);
            }
        }
        ensure!(found_prefix, "loader prefix evidence missing");
    }
    Ok(())
}

#[test]
#[ignore = "requires VNAB_PURESTATION_GAME local installation"]
fn purestation_resource_decoding() -> Result<()> {
    let root = PathBuf::from(std::env::var("VNAB_PURESTATION_GAME")?);
    let (found, notes) = keys::recover_files(&root, &[root.join("PureStation.crack.exe")]);
    ensure!(found.iter().any(|f| matches!(f.scheme, keys::Scheme::CxdecFs(_))), "{notes:?}");
    let mut errors = Vec::new();
    let mut models = 0;
    let mut payloads = 0;
    let mut external_models = Vec::new();
    let mut scenes = 0;
    let mut auxiliary = 0;
    let mut definitions = 0;
    let mut dresses = 0;
    let mut references = 0;
    let mut luminance_sources = 0;
    let mut decoded = 0;
    let archives = ["data.xp3", "bgimage.xp3", "emotedx.xp3"]
        .into_iter()
        .map(|file| xp3::Archive::open(&root.join(file), &found).map(Arc::new))
        .collect::<Result<Vec<_>>>()?;
    let candidates = crate::psb_keys::discover(&archives);
    ensure!(candidates.len() == 1, "expected one checksum-validated header key: {candidates:x?}");
    println!("PSB candidates from verified headers: {candidates:x?}");
    for a in &archives {
        let file = a.path.file_name().unwrap().to_string_lossy();
        let mut image_formats = std::collections::HashSet::new();
        for (i, entry) in a.entries.iter().enumerate().filter(|(i, e)| !e.notice && a.find(&e.name) == Some(*i)) {
            let ext = crate::game::ext_of(&entry.name);
            if matches!(ext.as_str(), "psb" | "scn") {
                let result = (|| -> Result<()> {
                    let p = crate::psb_keys::parse(&a.read(i)?, None, || candidates.clone())?;
                    if ext == "scn" {
                        if scn::is_scn(&p) {
                            scn::entries(&p)?;
                            scenes += 1;
                        } else {
                            ensure!(
                                ["charvoice.scn", "classlist.scn", "scenelist.scn"].contains(&crate::game::leaf_of(&entry.name)),
                                "unexpected auxiliary PSB"
                            );
                            auxiliary += 1;
                        }
                    } else {
                        payloads += 1;
                        let has_luminance = p.get("source").and_then(crate::psb::Value::dict).is_some_and(|sources| {
                            sources.iter().any(|(_, source)| {
                                matches!(source.get("texture").and_then(|t| t.get("type")).and_then(crate::psb::Value::as_str), Some("L8" | "A8L8"))
                            })
                        });
                        if has_luminance {
                            // 独立验证实际图集像素；移除跨文件动作引用不会被算作完整模型渲染。
                            let mut probe = p.clone();
                            if let crate::psb::Value::Dict(fields) = &mut probe.root {
                                fields.retain(|(key, _)| key != "object" && key != "metadata");
                                fields.push(("object".into(), crate::psb::Value::Dict(Vec::new())));
                            }
                            let model = emote::Model::open(&probe)?;
                            ensure!(!model.icons.is_empty(), "empty atlas sample");
                            for icon in &model.icons {
                                let image = icon.decode(&probe)?;
                                ensure!(image.width > 0 && image.height > 0);
                            }
                            luminance_sources += 1;
                        }
                        let model = match emote::Model::open(&p) {
                            Ok(model) => model,
                            Err(error) => {
                                // 这是依赖审计，不把单个部件缺少同组模型记成 PSB 解密成功之外的“可显示”。
                                external_models.push(format!("{}: {error:#}", entry.name));
                                return Ok(());
                            }
                        };
                        let plays = model.plays();
                        ensure!(!plays.is_empty(), "no playable motion");
                        if models < 3 {
                            let package = emote::Package { model, psb: Arc::new(p) };
                            let image = package.still(&plays[0].1, 512, &Task::silent())?;
                            ensure!(image.width > 0 && image.height > 0 && image.rgba.iter().skip(3).step_by(4).any(|&a| a != 0), "empty model frame");
                            println!("{}: first pose {}x{}", entry.name, image.width, image.height);
                            decoded += 1;
                        }
                        models += 1;
                    }
                    Ok(())
                })();
                if let Err(e) = result {
                    errors.push(format!("{file}/{}: {e:#}", entry.name));
                }
            } else if ext == "mstand" {
                let text = crate::text::decode(&a.read(i)?, None)?;
                let definition = crate::mstand::parse(&text.text).with_context(|| entry.name.clone())?;
                definitions += 1;
                dresses += definition.dresses.len();
                references += definition.dresses.iter().map(|d| d.files.len()).sum::<usize>();
            } else if matches!(ext.as_str(), "jpg" | "png" | "tlg") && image_formats.insert(ext) {
                let bytes = a.read(i)?;
                let image = images::decode(&bytes).with_context(|| format!("{file}/{}", entry.name))?;
                ensure!(image.width > 0 && image.height > 0);
                println!("{file}/{}: decoded {}x{}", entry.name, image.width, image.height);
                decoded += 1;
            }
        }
    }
    println!(
        "PureStation: {models} independent models, {scenes} scenarios, {auxiliary} auxiliary PSBs, {decoded} rendered/decoded samples, {} failures",
        errors.len()
    );
    println!("mstand: {definitions} definitions, {dresses} outfits, {references} ordered file references");
    println!("L8/A8L8 actual resource sources decoded: {luminance_sources}");
    println!("Parsed {payloads} motion PSBs; {} require dependency/feature work before standalone rendering", external_models.len());
    for note in external_models.iter().take(6) {
        println!("unresolved model: {note}");
    }
    for e in &errors {
        eprintln!("{e}");
    }
    ensure!(errors.is_empty(), "{} resources failed decoding", errors.len());
    ensure!(
        payloads == 309 && models >= 159 && decoded >= 8 && luminance_sources > 0 && scenes >= 78 && auxiliary == 3 && definitions == 61 && dresses == 402,
        "unexpected original resource inventory"
    );
    Ok(())
}
