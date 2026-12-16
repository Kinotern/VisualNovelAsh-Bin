use super::*;
use anyhow::{Context, Result, ensure};
use std::path::Path;

#[test]
#[ignore = "set VNAB_RENPY_GAME_DIR to a local RenPy installation"]
fn installed_game_scripts_and_coverage() -> Result<()> {
    use vnab_core::engine::{Engine, Gallery, Game};
    let root = std::env::var("VNAB_RENPY_GAME_DIR")?;
    let root = Path::new(&root);
    let task = Task::silent();
    ensure!(Renpy.layout_evidence(root)?.is_some());
    let c = catalog::Catalog::open(root, &task)?;
    let mut packed = 0;
    for ent in std::fs::read_dir(catalog::game_dir(root))? {
        let path = ent?.path();
        if !archive::probe(&path) {
            continue;
        }
        let pack = archive::Archive::open(&path, &task)?;
        for (i, e) in pack.entries.iter().enumerate() {
            let bytes = pack.read(i, &task)?;
            ensure!(bytes.len() as u64 == e.size);
            if catalog::extension(&e.name) == "rpyc" {
                script::decompile(&bytes, &task)?;
            }
            packed += 1;
        }
    }
    let mut compiled = 0;
    let mut lines = 0;
    let mut has_start = false;
    for a in &c.assets {
        if catalog::extension(&a.name) == "rpyc" {
            let b = a.read(&task)?;
            let text = script::decompile(&b, &task).map_err(|e| anyhow::anyhow!("{}: {e:#}", a.name))?;
            ensure!(!text.is_empty());
            has_start |= text.iter().any(|l| l.trim() == "label start:");
            if a.name == "episode1/ep1_02_meet_lily.rpyc" {
                ensure!(text.iter().any(|l| l.contains("Back to reality.")), "dialogue body missing");
                ensure!(text.iter().any(|l| l.trim() == "show ep1 mon_simonhome_outside_morning"), "image statement not readable");
            }
            if a.name == "script-ch0.rpyc" {
                ensure!(text.iter().any(|l| l.contains("Heeeeeeeyyy!!")), "DDLC dialogue body missing");
                ensure!(text.iter().any(|l| l.trim_start().starts_with("label ") && l.trim() != "label :"), "DDLC chapter label missing");
                ensure!(text.iter().any(|l| l.trim_start().starts_with("scene ")), "DDLC scene statement missing");
                ensure!(text.iter().any(|l| l.trim_start().starts_with("show ")), "DDLC show statement missing");
            }
            lines += text.len();
            compiled += 1;
        }
    }
    if c.names.contains_key("script-ch0.rpyc") {
        ensure!(has_start, "DDLC entry label missing across scripts");
    }
    let g = gallery::Library::build(root, &task)?;
    let mut count = 0;
    let mut raw_ids = std::collections::HashSet::new();
    let mut raw_shelves = std::collections::BTreeMap::new();
    let mut composed = 0;
    let mut audit_done = false;
    let mut scene_cg = 0;
    let mut n_cg2 = std::collections::BTreeSet::new();
    let mut shelves = [0usize; 3];
    for group in g.index() {
        for item in group.items {
            let variants = g.variants(&item.key);
            let n = variants.len();
            for (variant, _) in &variants {
                if let Ok(id) = variant.parse::<usize>() {
                    raw_ids.insert(id);
                    raw_shelves.insert(id, group.shelf);
                } else if variant.starts_with("image:") {
                    composed += 1;
                    let info = g.info(&item.key, variant).context("composition info missing")?;
                    ensure!(info.problem.is_none(), "{variant}: {:?}", info.problem);
                    let names = info.layers.iter().map(|l| l.name.as_str()).collect::<Vec<_>>();
                    if names == ["images/natsuki/2bl.png", "images/natsuki/2br.png", "images/natsuki/q.png"] {
                        let frames = g.render(&item.key, variant, &task)?;
                        ensure!(frames.len() == 1 && (frames[0].width, frames[0].height) == (960, 960));
                        if let Some(out) = std::env::var_os("VNAB_RENPY_AUDIT_DIR") {
                            let out = Path::new(&out);
                            std::fs::create_dir_all(out)?;
                            let im = image::RgbaImage::from_raw(960, 960, frames[0].to_rgba()?).context("audit RGBA")?;
                            im.save(out.join("ddlc_natsuki_plugin.png"))?;
                        }
                        audit_done = true;
                    }
                } else if variant.starts_with("scene:") {
                    scene_cg += 1;
                    let info = g.info(&item.key, variant).context("scene composition info missing")?;
                    ensure!(group.shelf == vnab_core::engine::Shelf::Cg && info.problem.is_none());
                    if item.key == "scene-cg/n_cg2" {
                        let names = info.layers.iter().map(|l| l.name.clone()).collect::<Vec<_>>();
                        ensure!(info.canvas == (1280, 720));
                        ensure!(info.layers.iter().all(|l| l.offset == (0, 0)), "full-canvas expression was moved");
                        let suffix = match names.len() {
                            2 => "base",
                            3 => "exp1",
                            4 => "exp1_exp2",
                            _ => anyhow::bail!("unexpected n_cg2 stack: {names:?}"),
                        };
                        let f = g.render(&item.key, variant, &task)?.remove(0);
                        ensure!((f.width, f.height) == (1280, 720));
                        if let Some(out) = std::env::var_os("VNAB_RENPY_AUDIT_DIR") {
                            let out = Path::new(&out);
                            std::fs::create_dir_all(out)?;
                            image::RgbaImage::from_raw(f.width, f.height, f.to_rgba()?)
                                .context("CG audit RGBA")?
                                .save(out.join(format!("ddlc_n_cg2_plugin_{suffix}.png")))?;
                        }
                        n_cg2.insert(names);
                    }
                }
            }

            count += n;
            shelves[match group.shelf {
                vnab_core::engine::Shelf::Sprite => 0,
                vnab_core::engine::Shelf::Cg => 1,
                _ => 2,
            }] += n;
        }
    }
    ensure!(shelves[1] > 0, "no scene images were identified");
    if c.names.contains_key("scripts/settings/quad_hd_hack.rpy") {
        let name = "images/ep9/approval/ep9 approval_001@2.jpg";
        if c.names.contains_key(name) {
            ensure!(
                g.index()
                    .into_iter()
                    .filter(|g| g.shelf == vnab_core::engine::Shelf::Cg)
                    .flat_map(|g| g.items)
                    .any(|i| g.variants(&i.key).iter().any(|(_, label)| label == name)),
                "oversampled scene image was misclassified"
            );
        }
    }
    let expected = c.assets.iter().filter(|a| catalog::picture(&a.name) || catalog::video(&a.name)).count()
        + c.assets.iter().filter(|a| catalog::extension(&a.name) == "chr").filter_map(|a| a.prefix(64, &task).ok()).filter(|b| catalog::image_magic(b)).count();
    ensure!(raw_ids.len() == expected, "RenPy gallery did not cover all original image resources");
    for ext in ["jpg", "png", "webp", "avif"] {
        if let Some(a) = c.assets.iter().find(|a| catalog::extension(&a.name) == ext) {
            let f = a.frame(&task)?;
            ensure!(f.width > 0 && f.height > 0);
        }
    }
    let b = game::Browser::new(root);
    let settings = vnab_core::browse::EngineSettings::default();
    for a in c.assets.iter().filter(|a| catalog::video(&a.name)).take(1) {
        if let catalog::Source::File(p) = &a.source {
            ensure!(matches!(b.load(&vnab_core::browse::Loc::Path(p.clone()), &settings, &task)?.body, vnab_core::browse::Body::Video(_)));
        }
    }
    if c.names.contains_key("characters/monika.chr") {
        use vnab_core::engine::Shelf;
        let backgrounds = g.backgrounds();
        let mut bg_count = 0;
        let mut cg_count = 0;
        for (id, a) in c.assets.iter().enumerate() {
            if a.name.starts_with("images/bg/") && catalog::picture(&a.name) {
                ensure!(raw_shelves.get(&id) == Some(&Shelf::Other), "background leaked into CG: {}", a.name);
                ensure!(backgrounds.iter().any(|(key, label)| key == &id.to_string() && label == &a.name), "background absent from selector: {}", a.name);
                bg_count += 1;
            }
            if a.name.starts_with("images/cg/") && catalog::picture(&a.name) {
                ensure!(raw_shelves.get(&id) == Some(&Shelf::Other), "CG raw part presented as a complete artwork: {}", a.name);
                cg_count += 1;
            }
        }
        ensure!(bg_count == 41 && cg_count == 92, "unexpected DDLC image catalog: bg={bg_count}, cg={cg_count}");
        ensure!(backgrounds.len() == bg_count, "non-background resources entered the background selector");
        let club = c.resolve("bg/club.png").context("DDLC club background missing")?;
        let bg = g.background(&club.to_string())?.context("DDLC background preview missing")?;
        let original = c.assets[club].frame(&task)?;
        ensure!((bg.width, bg.height, bg.pixels) == (original.width, original.height, original.pixels), "wrong DDLC background preview");
        let cg_bg = c.resolve("cg/n_cg1_bg.png").context("DDLC CG background component missing")?;
        ensure!(g.background(&cg_bg.to_string())?.is_none(), "CG background component exposed as a scene background");
        println!("DDLC classification: {bg_count} backgrounds, {cg_count} CG resources");
        let b = game::Browser::new(root);
        for (name, width, height) in [("characters/monika.chr", 800, 800), ("characters/natsuki.chr", 528, 647)] {
            let a = c.assets.iter().find(|a| a.name == name).context("DDLC character asset missing")?;
            let catalog::Source::File(p) = &a.source else { anyhow::bail!("DDLC character should be a loose file") };
            let body = b.load(&vnab_core::browse::Loc::Path(p.clone()), &settings, &task)?.body;
            let vnab_core::browse::Body::Image(frames) = body else { anyhow::bail!("{name} magic preview was not an image") };
            ensure!((frames[0].width, frames[0].height) == (width, height), "{name} dimensions differ");
        }
        ensure!(audit_done, "DDLC Natsuki composition missing");
        let bg = "images/cg/n_cg2_bg.png".to_owned();
        let base = "images/cg/n_cg2_base.png".to_owned();
        let exp1 = "images/cg/n_cg2_exp1.png".to_owned();
        let exp2 = "images/cg/n_cg2_exp2.png".to_owned();
        ensure!(
            n_cg2
                == std::collections::BTreeSet::from([vec![bg.clone(), base.clone()], vec![bg.clone(), base.clone(), exp1.clone()], vec![bg, base, exp1, exp2]]),
            "wrong n_cg2 assemblies: {n_cg2:?}"
        );
        ensure!(scene_cg > 3, "other narrative CG assemblies missing");
        println!("DDLC narrative CG: {scene_cg} assemblies, n_cg2 {:?}", n_cg2);
        println!(
            "DDLC CG groups: {:?}",
            g.index().into_iter().filter(|g| g.shelf == Shelf::Cg).flat_map(|g| g.items).map(|i| (i.key, i.count)).collect::<Vec<_>>()
        );
        ensure!(composed >= 751, "DDLC static composition coverage insufficient: {composed}");
        ensure!(shelves[0] >= 751, "DDLC character definitions were not classified as sprites");
        let children = b.children_task(&vnab_core::browse::Loc::Path(root.join("characters")), &settings, &task)?;
        ensure!(children.iter().any(|i| i.name == "sayori.chr" && i.tag.media == vnab_core::browse::Media::Audio), "DDLC Ogg media type was not identified");
        let a = c.assets.iter().find(|a| a.name == "characters/yuri.chr").context("DDLC text character missing")?;
        let catalog::Source::File(p) = &a.source else { anyhow::bail!("DDLC text character should be a loose file") };
        let content = b.load(&vnab_core::browse::Loc::Path(p.clone()), &settings, &task)?;
        ensure!(content.bytes.starts_with(b"SWYgeW91"), "Yuri raw base64 bytes were not preserved");
        ensure!(content.bytes.as_slice() == std::fs::read(p)?.as_slice(), "Yuri original bytes changed during preview");
        let vnab_core::browse::Body::Text { lines, .. } = content.body else { anyhow::bail!("Yuri base64 text was not decoded for preview") };
        ensure!(lines.iter().any(|line| line.contains("If you found")), "Yuri decoded text missing");
    }
    println!(
        "RenPy sample: {} resources, {packed} packed members, {compiled} compiled scripts, {lines} display lines, {count} gallery variants ({composed} compositions), shelves {shelves:?}",
        c.assets.len()
    );
    Ok(())
}
