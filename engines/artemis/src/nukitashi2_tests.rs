//! Installed sequel audits use only existing Catalog reads.
use anyhow::{Context, Result};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use vnab_core::{
    Task,
    engine::{Gallery, Shelf},
};
fn root() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("VNAB_NUKITASHI2_GAME").context("VNAB_NUKITASHI2_GAME")?))
}
#[test]
#[ignore = "requires VNAB_NUKITASHI2_GAME; metadata only"]
fn sequel_metadata() -> Result<()> {
    let task = Task::silent();
    let c = Arc::new(crate::catalog::Catalog::open(&root()?, &task)?);
    let mut extensions = BTreeMap::<String, usize>::new();
    for name in c.names() {
        *extensions.entry(crate::game::extension(name)).or_default() += 1;
    }
    println!("SEQUEL_PACKS {} EXT {extensions:?}", c.packs.len());
    let cg = crate::gallery::declared_cg(&c, &task)?.context("CG table")?;
    println!("SEQUEL_CG sets={} resolved={} missing={}", cg.sets, cg.resources.len(), cg.missing.len());
    for name in &cg.missing {
        println!("MISSING_CG {name}");
    }
    let sprites = crate::sprites::Sprites::load(&c, &task)?;
    println!(
        "SEQUEL_SPRITES records={} characters={} bodies={} problems={}",
        sprites.records,
        sprites.index().len(),
        sprites.index().iter().map(|g| g.items.len()).sum::<usize>(),
        sprites.problems.len()
    );
    for p in &sprites.problems {
        println!("SPRITE_PROBLEM {p}");
    }
    use std::io::{Read, Seek, SeekFrom};
    for path in ["image/fg/schubert_01f/schubert_01f_00001.png", "image/fg/hinami_05l/hinami_05l_00005.png"] {
        let mut stream = c.resolve(path)?.stream()?;
        let mut sig = [0; 8];
        stream.read_exact(&mut sig)?;
        loop {
            let mut h = [0; 8];
            stream.read_exact(&mut h)?;
            let size = u32::from_be_bytes(h[..4].try_into()?);
            if matches!(&h[4..], b"tEXt" | b"iTXt" | b"zTXt") && size < 65536 {
                let mut data = vec![0; size as usize];
                stream.read_exact(&mut data)?;
                println!("PNG_COMMENT {path} {:?} {:?}", String::from_utf8_lossy(&h[4..]), String::from_utf8_lossy(&data));
                stream.seek(SeekFrom::Current(4))?;
            } else {
                stream.seek(SeekFrom::Current(i64::from(size) + 4))?;
            }
            if &h[4..] == b"IEND" {
                break;
            }
        }
    }
    let lib = crate::gallery::Library::from_catalog(c, &task)?;
    for g in lib.index() {
        println!("CATEGORY {:?} {} {}", g.shelf, g.name, g.items.len());
    }
    Ok(())
}

#[test]
#[ignore = "requires VNAB_NUKITASHI2_GAME; all PNG/IPT pixel validation"]
fn sequel_images() -> Result<()> {
    audit_images(false)
}
#[test]
#[ignore = "requires VNAB_NUKITASHI2_GAME; affected IPT compositions and on-demand animation frames"]
fn sequel_ipt() -> Result<()> {
    audit_images(true)
}
fn audit_images(ipt_only: bool) -> Result<()> {
    let task = Task::silent();
    let c = Arc::new(crate::catalog::Catalog::open(&root()?, &task)?);
    let cg = crate::gallery::declared_cg(&c, &task)?.context("CG table")?;
    println!("CG_RESOLVED {} missing={:?}", cg.resources.len(), cg.missing);
    let mut names: Vec<_> = c.names().filter(|n| n.ends_with(".ipt") || !ipt_only && n.ends_with(".png")).collect();
    names.sort();
    let (mut passed, mut frames) = (0, 0);
    let mut failed = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let result = (|| -> Result<usize> {
            if let Some(player) = crate::ipt_animation::Player::open(c.clone(), name, &task)? {
                let spec = crate::ipt::animation_spec(&c.read(name, &task)?)?.context("animation definition missing")?;
                let scene = player.scene();
                for i in 0..player.len() {
                    let sample =
                        scene.source.sample(vnab_core::scene::Request { inputs: Vec::new(), time: i as f64 * spec.delay / 1000. + 1e-8, seed: 1 }, &task)?;
                    sample.check()?;
                    anyhow::ensure!(sample.draws.len() == 1, "animation draw count");
                    scene.source.texture(&sample.draws[0].texture, &task)?.frame.check()?;
                }
                Ok(player.len())
            } else {
                let images = c.render(name, &task)?;
                anyhow::ensure!(!images.is_empty(), "empty image");
                for image in &images {
                    image.check()?;
                }
                Ok(images.len())
            }
        })();
        match result {
            Ok(count) => {
                passed += 1;
                frames += count;
            }
            Err(e) => {
                println!("IMAGE_FAIL {name}: {e:#}");
                failed.push(name.to_string());
            }
        }
        if i % 200 == 0 {
            println!("IMAGES {i}/{}", names.len());
        }
    }
    println!("SEQUEL_IMAGES total={} passed={passed} frames={frames} failed={}", names.len(), failed.len());
    anyhow::ensure!(names.len() == if ipt_only { 1967 } else { 11927 } && failed.is_empty(), "image failures: {failed:?}");
    Ok(())
}
#[test]
#[ignore = "requires VNAB_NUKITASHI2_GAME; every individual sprite part, in-memory rendering"]
fn sequel_sprites() -> Result<()> {
    let task = Task::silent();
    let lib = crate::gallery::Library::open(&root()?, &task)?;
    let (mut bodies, mut selections) = (0, 0);
    let mut failed = Vec::new();
    for group in lib.index().into_iter().filter(|g| g.shelf == Shelf::Sprite) {
        for item in group.items {
            bodies += 1;
            let facets = lib.facets(&item.key);
            let mut seen = std::collections::BTreeSet::new();
            for option in std::iter::once(None).chain(facets.iter().flat_map(|(key, _, choices)| choices.iter().map(move |(n, _)| Some((key, n))))) {
                let mut saved = BTreeMap::new();
                if let Some((key, n)) = option {
                    saved.insert(key.clone(), n.clone());
                }
                let variants = lib.variants_with(&item.key, &saved);
                anyhow::ensure!(variants.len() == 1, "invalid current sprite");
                let variant = &variants[0].0;
                if !seen.insert(variant.clone()) {
                    continue;
                }
                let result = (|| -> Result<()> {
                    let images = lib.render(&item.key, variant, &task)?;
                    anyhow::ensure!(images.len() == 1, "sprite frame count");
                    images[0].check()?;
                    let info = lib.info(&item.key, variant).context("sprite metadata missing")?;
                    anyhow::ensure!(info.canvas == (images[0].width, images[0].height), "metadata size mismatch");
                    Ok(())
                })();
                if let Err(e) = result {
                    println!("SPRITE_FAIL {} {variant}: {e:#}", item.label);
                    failed.push(format!("{} {variant}", item.label));
                }
                selections += 1;
            }
        }
        println!("SPRITES {} bodies={bodies} selections={selections}", group.name);
    }
    println!("SEQUEL_SPRITES_RENDERED bodies={bodies} selections={selections} failed={}", failed.len());
    anyhow::ensure!(bodies == 470 && selections > bodies && failed.is_empty(), "sprite render failures {failed:?}");
    Ok(())
}
#[test]
#[ignore = "requires VNAB_NUKITASHI2_GAME and workspace media DLL; no device playback"]
fn sequel_media() -> Result<()> {
    crate::nukitashi_tests::streaming_audit(&root()?, 28)
}
#[test]
#[ignore = "requires VNAB_NUKITASHI2_GAME; scripts/fonts/all OGG headers and representative audio"]
fn sequel_other_resources() -> Result<()> {
    crate::nukitashi_tests::other_resources_audit(&root()?)
}

#[test]
#[ignore = "requires VNAB_NUKITASHI2_GAME; story CG classification and affected image pixels"]
fn sequel_story_cg() -> Result<()> {
    let task = Task::silent();
    let c = Arc::new(crate::catalog::Catalog::open(&root()?, &task)?);
    let declared = crate::gallery::declared_cg(&c, &task)?.context("CG table")?;
    let story = crate::cg_story::load(&c, &task)?;
    for p in &story.problems {
        println!("STORY_CG_PROBLEM {p}");
    }
    assert_eq!(
        story.problems.iter().map(String::as_str).collect::<Vec<_>>(),
        [
            "script/02_c13_trialend.ast: CG image reference unmatched: image/cg/trialend/trialend_00000",
            "script/11_zz11.ast: CG image reference unmatched: image/cg/hame_head/hame_head_00000",
        ],
        "unexpected story CG diagnostics"
    );
    let declared_paths: std::collections::BTreeSet<_> = declared.resources.iter().map(|s| s.to_lowercase()).collect();
    let extras: Vec<_> = story.resources.keys().filter(|s| !declared_paths.contains(*s)).collect();
    println!("STORY_CG actual={} additional={} table_unmatched={:?}", story.resources.len(), extras.len(), declared.missing);
    for name in &extras {
        println!("STORY_CG_ADDED {name}\t{:?}", story.resources[*name]);
    }
    let lib = crate::gallery::Library::from_catalog(c, &task)?;
    let cg_keys: std::collections::BTreeSet<_> =
        lib.index().into_iter().filter(|g| g.shelf == Shelf::Cg).flat_map(|g| g.items.into_iter().map(|i| i.key)).collect();
    for name in &extras {
        anyhow::ensure!(cg_keys.contains(*name), "script CG not classified as CG: {name}");
    }
    for name in ["image/cg/kcg05_l/kcg05_l_00001.png", "image/cg/tci2_m/tci2_m0102-1-1.ipt"] {
        anyhow::ensure!(story.resources.contains_key(name) && cg_keys.contains(name), "affected CG not indexed: {name}");
        let frames = lib.preview(name, "0", 4096, &task)?;
        anyhow::ensure!(!frames.is_empty() && !frames[0].pixels.is_empty(), "affected CG rendered no pixels: {name}");
        println!("STORY_CG_RENDERED {name} {}x{}", frames[0].width, frames[0].height);
    }
    Ok(())
}

#[test]
#[ignore = "requires VNAB_NUKITASHI2_GAME and VNAB_NUKITASHI2_EVIDENCE; selected reference versions only"]
fn sequel_reference_versions() -> Result<()> {
    let task = Task::silent();
    let c = crate::catalog::Catalog::open(&root()?, &task)?;
    let output = PathBuf::from(std::env::var_os("VNAB_NUKITASHI2_EVIDENCE").context("VNAB_NUKITASHI2_EVIDENCE")?);
    for archive in &c.packs {
        let volume = archive.path.file_name().context("archive name")?.to_string_lossy();
        for (index, entry) in archive.entries.iter().enumerate() {
            if matches!(
                entry.name.as_str(),
                "system/table/list_windows.tbl"
                    | "system/table/list_android.tbl"
                    | "system/init.lua"
                    | "system/extra/cg.lua"
                    | "system/image/image.lua"
                    | "system/image/image_sys.lua"
                    | "system/adv/mainloop.lua"
                    | "system/adv/delay.lua"
                    | "script/02_c13_trialend.ast"
                    | "script/11_zz11.ast"
                    | "script/01_c13.ast"
                    | "script/02_c23_1.ast"
            ) {
                let bytes = archive.read(index, &task)?;
                let dest = output.join(volume.as_ref()).join(&entry.name);
                std::fs::create_dir_all(dest.parent().context("evidence parent")?)?;
                std::fs::write(dest, &bytes)?;
                println!("REFERENCE_VERSION {volume}\t{}\t{}\t{:08x}", entry.name, bytes.len(), crc32fast::hash(&bytes));
            }
            if entry.name.ends_with(".asb") {
                let bytes = archive.read(index, &task)?;
                let dest = output.join(volume.as_ref()).join(format!("{}.txt", entry.name));
                std::fs::create_dir_all(dest.parent().context("evidence parent")?)?;
                std::fs::write(dest, crate::asb::lines(&bytes)?.join("\n"))?;
                println!("ASB_VERSION {volume}\t{}", entry.name);
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires VNAB_NUKITASHI2_GAME; constant registrations, version rows and block links"]
fn sequel_reference_links() -> Result<()> {
    use crate::lua::{self, Value};
    use std::collections::BTreeSet;
    let task = Task::silent();
    let c = crate::catalog::Catalog::open(&root()?, &task)?;
    let targets = ["kcg05_00001", "tci2_m0102", "aci2_m_00003", "trialend_00000", "hame_head_00000"];
    let mut registrations = [0usize; 5];
    let mut loads = [0usize; 5];
    let mut scripts: Vec<_> = c.names().filter(|n| n.starts_with("script/") && n.ends_with(".ast")).collect();
    scripts.sort();
    for name in scripts {
        let bytes = c.read(name, &task)?;
        let source = std::str::from_utf8(&bytes)?;
        for (tag, counts) in [("evset", &mut registrations), ("bg", &mut loads)] {
            for command in lua::commands(source, tag).with_context(|| format!("{name}: {tag}"))? {
                if let Some(index) = command.get("file").and_then(Value::text).and_then(|file| targets.iter().position(|n| *n == file)) {
                    counts[index] += 1;
                    println!(
                        "REFERENCE_COMMAND {name}\t{tag}\t{}\tpath={:?}\tset={:?}",
                        targets[index],
                        command.get("path").and_then(Value::text),
                        command.get("set").and_then(Value::text)
                    );
                }
            }
        }
    }
    assert_eq!(registrations, [1, 0, 0, 0, 0]);
    assert_eq!(loads, [0, 0, 0, 2, 1]);
    println!("REFERENCE_COUNTS registered={registrations:?} loaded={loads:?}");
    let current = c.read("system/table/list_windows.tbl", &task)?;
    let source = std::str::from_utf8(&current)?;
    let init = lua::assignment(source, "init")?.context("init config")?;
    let csv = lua::assignment(source, "csv")?.context("csv config")?;
    for name in targets {
        anyhow::ensure!(init.get(name).is_none(), "init image alias found: {name}");
        anyhow::ensure!(csv.get("imglang").and_then(|v| v.get(name)).is_none(), "localized image alias found: {name}");
    }
    anyhow::ensure!(csv.get("cgscroll").is_none(), "CG viewer override table found");
    println!("REFERENCE_NAME_RULES init_alias=none imglang_alias=none cgscroll=none");
    let current = lua::assignment(source, "extra_cgmode")?.context("CG declarations")?;
    let mut versions = 0;
    for archive in &c.packs {
        for (index, entry) in archive.entries.iter().enumerate().filter(|(_, e)| e.name == "system/table/list_windows.tbl") {
            let bytes = archive.read(index, &task)?;
            let table = lua::assignment(std::str::from_utf8(&bytes)?, "extra_cgmode")?.context("version CG declarations")?;
            for set in ["kcg05", "tci2_m", "aci2_m"] {
                let files = |t: &Value| -> Vec<String> { t.get(set).unwrap().positional()[2..].iter().map(|v| v.text().unwrap().to_owned()).collect() };
                assert_eq!(files(&table), files(&current), "changed CG row {set}: {}", archive.path.display());
                println!("REFERENCE_TABLE {}\t{set}\t{:?}", archive.path.file_name().unwrap().to_string_lossy(), files(&table));
            }
            println!("REFERENCE_TABLE_SOURCE {}\t{}", archive.path.display(), entry.name);
            versions += 1;
        }
    }
    assert_eq!(versions, 5);
    for (name, target) in [("script/11_zz11.ast", "0125_00031"), ("script/02_c13_trialend.ast", "block_00000")] {
        let bytes = c.read(name, &task)?;
        let ast = lua::assignment(std::str::from_utf8(&bytes)?, "ast")?.context("AST table")?;
        let top = ast.get("label").and_then(|v| v.get("top")).and_then(|v| v.get("block")).and_then(Value::text).context("top block")?;
        let mut block = top;
        let mut visited = BTreeSet::new();
        let mut sequence = Vec::new();
        while visited.insert(block) {
            sequence.push(block);
            if block == target {
                break;
            }
            let Some(next) = ast.get(block).and_then(|v| v.get("linknext")).and_then(Value::text) else { break };
            block = next;
        }
        anyhow::ensure!(visited.contains(target), "reference block not connected to top: {name}");
        println!("REFERENCE_BLOCK_PATH {name}\t{}", sequence.join(" -> "));
        if name.ends_with("11_zz11.ast") {
            let delay = ast.get(target).and_then(|v| v.get("delay")).context("delay table")?;
            let at2000 = delay.get("2000").context("2000ms group")?;
            assert!(at2000.positional().iter().any(|v| v.get("file").and_then(Value::text) == Some("hame_head_00000")));
            println!("REFERENCE_DELAY {name}\t{target}\t2000ms\thame_head_00000");
        }
    }
    Ok(())
}
