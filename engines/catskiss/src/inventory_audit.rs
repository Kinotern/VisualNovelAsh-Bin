//! Opt-in local metadata and routing audit; no game files are written.
use anyhow::{Context, Result};
use std::{collections::BTreeMap, path::PathBuf};
use vnab_core::{
    Task,
    browse::{EngineSettings, Loc},
    engine::Game,
};
use vnab_unity as unity;

#[test]
#[ignore = "requires VNAB_CATSKISS_GAME and VNAB_CATSKISS_AUDIT; metadata and file routing"]
fn inventory_and_routes() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_CATSKISS_GAME").context("VNAB_CATSKISS_GAME")?);
    let out = PathBuf::from(std::env::var_os("VNAB_CATSKISS_AUDIT").context("VNAB_CATSKISS_AUDIT")?);
    std::fs::create_dir_all(&out)?;
    let task = Task::silent();
    let game = crate::engine::game(&root);
    let paths = (crate::engine::ADAPTER.gallery_paths)(&root, &task)?;
    let mut images = String::from("source\tnode\tindex\tpath_id\tclass\tname\tlogical\n");
    let mut logical = String::from("source\tnode\tpath_id\tcontainer\n");
    let mut counts = BTreeMap::new();
    for path in &paths {
        let nodes = if vnab_unity_browser::game::is_bundle(path, &[]) {
            let b = vnab_unity_browser::bundle::Bundle::open(path, &[])?;
            b.nodes.iter().enumerate().filter(|(_, n)| !n.name.ends_with(".resS") && !n.name.ends_with(".resource")).map(|(i, _)| i).collect::<Vec<_>>()
        } else {
            vec![0]
        };
        for node in nodes {
            let parsed = game.parsed(path, node)?;
            for entry in vnab_unity_browser::containers::entries(&parsed)? {
                println!("LOGICAL_ENTRY {}\t{node}\t{}\t{}\t{}", path.strip_prefix(&root)?.display(), entry.file_id, entry.path_id, entry.path);
            }
            for (index, obj) in parsed.ser.objects.iter().enumerate() {
                let ty = parsed.ser.type_of(obj).context("object type")?;
                *counts.entry(ty.class_id).or_insert(0usize) += 1;
                let raw = parsed.ser.object_bytes(&parsed.data, obj)?;
                if matches!(ty.class_id, 28 | 213) {
                    let name = vnab_unity_browser::game::quick_name(raw).unwrap_or_default();
                    images.push_str(&format!(
                        "{}\t{node}\t{index}\t{}\t{}\t{}\t\n",
                        path.strip_prefix(&root)?.display(),
                        obj.path_id,
                        ty.class_id,
                        name.replace(['\t', '\n'], " ")
                    ));
                }
                if matches!(ty.class_id, 142 | 147) {
                    let tree = ty.node.as_ref().or_else(|| unity::fallback_tree(&parsed.ser.unity_version, ty.class_id));
                    if let Some(tree) = tree {
                        let value = unity::read_object(tree, raw)?;
                        if let Some(unity::Value::Arr(entries)) = value.get("m_Container") {
                            println!("CONTAINER {} {node} class={} entries={}", path.display(), ty.class_id, entries.len());
                            for entry in entries {
                                let key = entry.get("first").and_then(unity::Value::as_str).unwrap_or("");
                                let second = entry.get("second");
                                let target = second.and_then(|v| v.get("asset")).or(second);
                                let id = target.and_then(|v| v.get("m_PathID")).and_then(unity::Value::as_i64).unwrap_or(0);
                                logical.push_str(&format!("{}\t{node}\t{id}\t{key}\n", path.strip_prefix(&root)?.display()));
                            }
                        }
                    } else {
                        println!(
                            "NO_CONTAINER_TREE {} class={} id={} bytes={} prefix={:02x?}",
                            path.display(),
                            ty.class_id,
                            obj.path_id,
                            raw.len(),
                            &raw[..raw.len().min(96)]
                        );
                    }
                }
            }
        }
    }
    std::fs::write(out.join("images.tsv"), images)?;
    std::fs::write(out.join("logical-paths.tsv"), logical)?;
    println!("INVENTORY paths={} classes={counts:?}", paths.len());
    let settings = EngineSettings::default();
    for name in ["resources.assets", "resources.assets.resS", "resources.resource", "sharedassets0.assets", "sharedassets0.assets.resS"] {
        let path = root.join("CatKiss_Data").join(name);
        let loc = Loc::Path(path.clone());
        let children = game.children(&loc, &settings)?;
        let content = game.load(&loc, &settings, &task)?;
        println!("ROUTE {name} archive={} children={} info={} byte_len={}", game.is_archive(&path), children.len(), content.info, content.bytes.len());
    }
    Ok(())
}

#[test]
#[ignore = "requires local CatKiss installation; real asset and sidecar preview routes"]
fn sidecar_previews_and_logical_classification() -> Result<()> {
    use anyhow::ensure;
    use vnab_core::{
        browse::{Body, Media},
        engine::Shelf,
    };
    let root = PathBuf::from(std::env::var_os("VNAB_CATSKISS_GAME").context("VNAB_CATSKISS_GAME")?);
    let game = crate::engine::game(&root);
    let settings = EngineSettings::default();
    let task = Task::silent();
    let data = root.join("CatKiss_Data");
    let mut decoded = 0;
    for name in ["resources.assets.resS", "resources.resource", "sharedassets0.assets.resS", "sharedassets0.resource", "sharedassets3.resource"] {
        let path = data.join(name);
        let loc = Loc::Path(path.clone());
        ensure!(game.is_archive(&path), "sidecar must be browsable: {name}");
        let content = game.load(&loc, &settings, &task)?;
        ensure!(content.bytes.is_empty(), "stream overview must not read the whole file: {name}");
        let items = game.children(&loc, &settings)?;
        ensure!(!items.is_empty(), "no stream references for {name}");
        let mut types = std::collections::BTreeSet::new();
        for item in &items {
            if !types.insert(format!("{:?}", item.tag.media)) {
                continue;
            }
            let preview = game.load(&item.loc, &settings, &task)?;
            match &preview.body {
                Body::Image(frames) => ensure!(!frames.is_empty() && frames.iter().all(|f| f.pixels.len() == f.width as usize * f.height as usize * 4)),
                Body::Audio(_) => ensure!(!item.loc.read()?.is_empty(), "audio payload export failed"),
                _ => anyhow::bail!("{name}: {} failed preview: {:?}", item.name, preview.notes),
            }
            decoded += 1;
        }
        println!("SIDECAR {name}: {} references, overview bytes={}, sampled={types:?}", items.len(), content.bytes.len());
    }
    for name in ["resources.assets", "Resources/unity_builtin_extra", "Resources/unity default resources"] {
        let path = data.join(name);
        ensure!(game.is_archive(&path), "serialized header not recognized: {name}");
        let content = game.load(&Loc::Path(path), &settings, &task)?;
        ensure!(matches!(content.body, Body::Info(ref v) if !v.is_empty()), "missing class overview");
    }
    let empty = game.load(&Loc::Path(data.join("level0.resS")), &settings, &task)?;
    ensure!(empty.bytes.is_empty() && matches!(empty.body, Body::Info(ref lines) if !lines.is_empty()));

    let preview_file = std::env::temp_dir().join(format!("vnab-catskiss-loose-{}.png", std::process::id()));
    {
        let mut enc = png::Encoder::new(std::fs::File::create(&preview_file)?, 1, 1);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()?.write_image_data(&[1, 2, 3, 255])?;
    }
    let image = game.load(&Loc::Path(preview_file.clone()), &settings, &task)?;
    ensure!(matches!(image.body,Body::Image(ref frames) if frames.len()==1 && frames[0].pixels==[1,2,3,255]));
    std::fs::remove_file(preview_file)?;
    // Exercise embedded streams through exactly the same locations returned to the browser.
    let paths = (crate::engine::ADAPTER.gallery_paths)(&root, &task)?;
    let bundle = paths.iter().find(|p| p.to_string_lossy().replace('\\', "/").contains("/texture/character/")).context("character bundle")?;
    let nodes = game.children(&Loc::Path(bundle.clone()), &settings)?;
    let stream = nodes.iter().find(|n| n.name.ends_with(".resS")).context("embedded stream")?;
    let objects = game.children(&stream.loc, &settings)?;
    ensure!(!objects.is_empty() && objects.iter().any(|v| v.tag.media == Media::Image));
    ensure!(matches!(game.load(&objects[0].loc, &settings, &task)?.body, Body::Image(_)));

    let gallery = game.gallery(&settings, &task)?.context("gallery")?;
    let mut totals = [0usize; 3];
    let character_groups = gallery.index().into_iter().filter(|g| g.shelf == Shelf::Sprite).flat_map(|g| g.items).map(|i| i.label).collect::<Vec<_>>();
    ensure!(character_groups.iter().any(|v| v == "Suzu") && character_groups.iter().any(|v| v == "Maid"), "character table grouping: {character_groups:?}");
    println!("CHARACTER_GROUPS {character_groups:?}");
    for group in gallery.index() {
        let n: usize = group.items.iter().map(|i| gallery.variants(&i.key).len()).sum();
        totals[match group.shelf {
            Shelf::Sprite => 0,
            Shelf::Cg => 1,
            Shelf::Other => 2,
        }] += n;
        println!("CLASSIFIED {:?}: {n} views / {} groups", group.shelf, group.items.len());
    }
    let mut report = String::from("shelf\tgroup\tname\n");
    let mut cases = std::collections::BTreeSet::new();
    for group in gallery.index() {
        for item in group.items {
            for (variant, label) in gallery.variants(&item.key) {
                let info = gallery.info(&item.key, &variant).context("gallery info")?;
                let name = info.kind.strip_prefix("Unity Sprite · ").unwrap_or(&label).to_lowercase();
                if name.starts_with("mobile")
                    || name == "black"
                    || name == "event01"
                    || name == "event02"
                    || name.starts_with("crdit_")
                    || name.starts_with("guide")
                    || name == "gameover"
                    || name.starts_with("game01cat")
                {
                    ensure!(group.shelf == Shelf::Other, "utility image on artwork shelf: {name}");
                    cases.insert(name.clone());
                }
                if name == "s11111" {
                    ensure!(group.shelf == Shelf::Sprite);
                    cases.insert(name.clone());
                }
                if name == "cg01a" || name == "cg02s" || name == "ac10a" {
                    ensure!(group.shelf == Shelf::Cg);
                    cases.insert(name.clone());
                }
                report.push_str(&format!("{:?}\t{}\t{}\n", group.shelf, item.label, name));
            }
        }
    }
    ensure!(cases.contains("mobile00") && cases.contains("black") && cases.contains("s11111") && cases.contains("cg01a"), "missing semantic cases: {cases:?}");
    let out = PathBuf::from(std::env::var_os("VNAB_CATSKISS_AUDIT").context("VNAB_CATSKISS_AUDIT")?);
    std::fs::create_dir_all(&out)?;
    std::fs::write(out.join("classification-v2.tsv"), report)?;
    println!("PREVIEW_ROUTE sampled={decoded} classified={totals:?}");
    Ok(())
}

#[test]
#[ignore = "requires local CatKiss installation; Utage scenario schema audit"]
fn scenario_schema() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_CATSKISS_GAME").context("VNAB_CATSKISS_GAME")?);
    let path = root.join("CatKiss_Data/StreamingAssets/CatKissDialogue/Windows/catkissdialogue.scenarios.asset");
    let game = crate::engine::game(&root);
    let bundle = vnab_unity_browser::bundle::Bundle::open(&path, &[])?;
    fn summary(value: &unity::Value, key: &str, depth: usize, out: &mut Vec<String>) {
        if depth > 9 || out.len() > 180 {
            return;
        }
        match value {
            unity::Value::Obj(fields) => {
                for (name, value) in fields {
                    summary(value, &format!("{key}/{name}"), depth + 1, out);
                }
            }
            unity::Value::Arr(values) => {
                out.push(format!("{key}: array[{}]", values.len()));
                if let Some(v) = values.first() {
                    summary(v, &format!("{key}[0]"), depth + 1, out);
                }
            }
            unity::Value::Str(s) => out.push(format!("{key}: {:?}", s.chars().take(120).collect::<String>())),
            _ => {}
        }
    }
    for node in 0..bundle.nodes.len() {
        if bundle.nodes[node].name.ends_with(".resS") {
            continue;
        }
        let parsed = game.parsed(&path, node)?;
        for obj in &parsed.ser.objects {
            let ty = parsed.ser.type_of(obj).context("object type")?;
            if ty.class_id != 114 {
                continue;
            }
            let raw = parsed.ser.object_bytes(&parsed.data, obj)?;
            let tree = ty.node.as_ref().context("scenario type tree")?;
            let value = unity::read_object(tree, raw)?;
            if let Some(grids) = vnab_unity_browser::tables::grids(&value) {
                for grid in grids {
                    println!("GRID {} rows={}", grid.name, grid.rows.len());
                    if grid.name.ends_with(":Character") || grid.name.ends_with(":Texture") {
                        let out = PathBuf::from(std::env::var_os("VNAB_CATSKISS_AUDIT").context("VNAB_CATSKISS_AUDIT")?);
                        std::fs::create_dir_all(&out)?;
                        let kind = grid.name.rsplit(':').next().unwrap_or("table");
                        std::fs::write(out.join(format!("{kind}.tsv")), grid.rows.iter().map(|r| r.join("\t")).collect::<Vec<_>>().join("\n"))?;
                    }

                    if [":Character", ":Texture", ":Layer", ":EyeBlink", ":LipSynch"].iter().any(|suffix| grid.name.ends_with(suffix)) {
                        for row in grid.rows.iter().take(14) {
                            println!("ROW {row:?}");
                        }
                    }
                }
                let content = game.load(
                    &game.object_loc(&path, node, parsed.ser.objects.iter().position(|o| o.path_id == obj.path_id).context("scenario object")?),
                    &EngineSettings::default(),
                    &Task::silent(),
                )?;
                anyhow::ensure!(matches!(content.body, vnab_core::browse::Body::Text { .. }), "scenario spreadsheet preview");
            }
            let mut lines = Vec::new();
            summary(&value, "", 0, &mut lines);
            println!("SCENARIO {} {:?}\n{}", obj.path_id, vnab_unity_browser::game::quick_name(raw), lines.join("\n"));
            if let Some(unity::Value::Arr(grids)) = value.get("settingList") {
                for grid in grids {
                    let mut lines = Vec::new();
                    summary(grid, "grid", 0, &mut lines);
                    println!("SETTING {}", lines.join("\n"));
                }
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires local CatKiss; local classification review images"]
fn classification_review_images() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_CATSKISS_GAME").context("game")?);
    let out = PathBuf::from(std::env::var_os("VNAB_CATSKISS_AUDIT").context("out")?).join("classification-review");
    std::fs::create_dir_all(&out)?;
    let task = Task::silent();
    let game = crate::engine::game(&root);
    let gallery = game.gallery(&EngineSettings::default(), &task)?.context("gallery")?;
    let mut done = std::collections::BTreeSet::new();
    for group in gallery.index() {
        for item in group.items {
            for (variant, label) in gallery.variants(&item.key) {
                let lower = label.to_lowercase();
                if (lower == "ac10a" && group.shelf != vnab_core::engine::Shelf::Other)
                    || !["game01cat1", "ac03f111", "event01", "cg02s", "catplay1", "ac10a"].contains(&lower.as_str())
                    || !done.insert(lower.clone())
                {
                    continue;
                }
                let frames = gallery.render(&item.key, &variant, &task)?;
                let frame = frames.first().context("frame")?;
                let path = out.join(format!("{lower}.png"));
                let mut enc = png::Encoder::new(std::fs::File::create(&path)?, frame.width, frame.height);
                enc.set_color(png::ColorType::Rgba);
                enc.set_depth(png::BitDepth::Eight);
                enc.write_header()?.write_image_data(&frame.pixels)?;
                println!("REVIEW {} {}x{}", path.display(), frame.width, frame.height);
            }
        }
    }
    Ok(())
}
