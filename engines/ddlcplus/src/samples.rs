#[test]
#[ignore = "requires local DDLC Plus installation"]
fn ddlcplus_containers() -> anyhow::Result<()> {
    use std::{collections::BTreeMap, path::PathBuf};
    let root = PathBuf::from(std::env::var("VNAB_DDLCPLUS_GAME")?);
    let dir = root.join("Doki Doki Literature Club Plus_Data");
    let mut paths = Vec::new();
    for e in std::fs::read_dir(&dir)? {
        let p = e?.path();
        if vnab_unity_browser::game::is_serialized(&p) {
            paths.push(p);
        }
    }
    for e in std::fs::read_dir(dir.join("StreamingAssets/AssetBundles/Windows"))? {
        let p = e?.path();
        if p.extension().is_some_and(|e| e == "cy") {
            paths.push(p);
        }
    }
    paths.sort();
    let mut classes = BTreeMap::<i32, usize>::new();
    let mut trees = BTreeMap::new();
    let mut bundles = 0;
    let mut files = 0;
    for path in paths {
        let blocks = if vnab_unity_browser::game::is_bundle(&path, &crate::engine::PROFILES) {
            bundles += 1;
            let b = vnab_unity_browser::bundle::Bundle::open(&path, &crate::engine::PROFILES)?;
            let mut data = Vec::new();
            for (i, n) in b.nodes.iter().enumerate() {
                if !n.name.ends_with(".resS") && !n.name.ends_with(".resource") {
                    data.push(b.read_node(i)?);
                }
            }
            data
        } else {
            vec![std::fs::read(&path)?]
        };
        for data in blocks {
            let ser = vnab_unity::Serialized::parse(&data)?;
            anyhow::ensure!(ser.unity_version == "2019.4.20f1");
            files += 1;
            for o in &ser.objects {
                let t = ser.type_of(o).unwrap();
                *classes.entry(t.class_id).or_default() += 1;
            }
            for t in ser.types {
                if t.node.is_some() && t.class_id != 114 {
                    trees.entry(t.class_id).or_insert(t);
                }
            }
        }
    }
    let output = PathBuf::from(std::env::var("VNAB_DDLCPLUS_TREES")?);
    std::fs::write(output, serde_json::to_vec_pretty(&trees.values().collect::<Vec<_>>())?)?;
    println!("DDLC PLUS: {bundles} Windows bundles, {files} SerializedFiles; classes {classes:?}; trees {:?}", trees.keys());
    anyhow::ensure!(bundles == 137 && files > 137);
    Ok(())
}

#[test]
#[ignore = "requires local DDLC Plus installation"]
fn ddlcplus_gallery() -> anyhow::Result<()> {
    use vnab_core::{Task, browse::EngineSettings, engine::Game};
    let root = std::path::PathBuf::from(std::env::var("VNAB_DDLCPLUS_GAME")?);
    let game = vnab_unity_browser::game::UnityGame::new(&root, &crate::engine::ADAPTER);
    let task = Task::silent();
    let gallery = game.gallery(&EngineSettings::default(), &task)?.unwrap();
    let mut rendered = 0;
    let mut failures = Vec::new();
    for group in gallery.index() {
        println!("SHELF {:?} {} groups", group.shelf, group.items.len());
        for item in group.items {
            let variants = gallery.variants(&item.key);
            println!("GROUP {} {}", item.label, variants.len());
            for (key, label) in variants.into_iter().take(if std::env::var_os("VNAB_DDLCPLUS_ALL_PIXELS").is_some() { usize::MAX } else { 1 }) {
                match gallery.render(&item.key, &key, &task) {
                    Ok(f) => {
                        anyhow::ensure!(!f.is_empty());
                        rendered += 1;
                    }
                    Err(e) => failures.push(format!("{} / {label}: {e:#}", item.label)),
                }
            }
        }
    }
    for e in &failures {
        eprintln!("FAILED {e}");
    }
    println!("DDLC PLUS PIXELS {rendered}, failures {}", failures.len());
    anyhow::ensure!(rendered > 0 && failures.is_empty());
    Ok(())
}

#[test]
#[ignore = "requires local DDLC Plus installation"]
fn ddlcplus_export() -> anyhow::Result<()> {
    use vnab_core::{Task, browse::EngineSettings, engine::Game};
    let root = std::path::PathBuf::from(std::env::var("VNAB_DDLCPLUS_GAME")?);
    let game = vnab_unity_browser::game::UnityGame::new(&root, &crate::engine::ADAPTER);
    let task = Task::silent();
    let gallery = game.gallery(&EngineSettings::default(), &task)?.unwrap();
    let mut targets = Vec::new();
    for prefix in ["ddlc:character:", "ddlc:scene:", "sprite:"] {
        let mut picked = None;
        for group in gallery.index() {
            for item in group.items {
                for (key, _) in gallery.variants(&item.key) {
                    if key.starts_with(prefix) && gallery.info(&item.key, &key).is_some_and(|i| i.problem.is_none()) {
                        picked = Some((item.key.clone(), key));
                        break;
                    }
                }
                if picked.is_some() {
                    break;
                }
            }
            if picked.is_some() {
                break;
            }
        }
        targets.push(picked.ok_or_else(|| anyhow::anyhow!("export target missing {prefix}"))?);
    }
    let out = std::env::temp_dir().join(format!("vnab-ddlcplus-export-{}", std::process::id()));
    let n = gallery.export(&targets, &out, &task)?;
    anyhow::ensure!(n == 3);
    println!("DDLC PLUS EXPORT: {n} PNGs at {}", out.display());
    Ok(())
}

#[test]
#[ignore = "requires local DDLC Plus installation"]
fn ddlcplus_composition_research() -> anyhow::Result<()> {
    use std::path::PathBuf;
    let root = PathBuf::from(std::env::var("VNAB_DDLCPLUS_GAME")?);
    let out = PathBuf::from(std::env::var("VNAB_DDLCPLUS_RESEARCH")?);
    std::fs::create_dir_all(&out)?;
    let dir = root.join("Doki Doki Literature Club Plus_Data");
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let p = entry?.path();
        if vnab_unity_browser::game::is_serialized(&p) {
            paths.push(p)
        }
    }
    for name in ["Windows.cy", "label ch1_main.cy", "cg.cy", "monika.cy"] {
        paths.push(dir.join("StreamingAssets/AssetBundles/Windows").join(name));
    }
    for path in paths {
        let data = if vnab_unity_browser::game::is_bundle(&path, &crate::engine::PROFILES) {
            vnab_unity_browser::bundle::Bundle::open(&path, &crate::engine::PROFILES)?.read_node(0)?
        } else {
            std::fs::read(&path)?
        };
        let ser = vnab_unity::Serialized::parse(&data)?;
        for obj in &ser.objects {
            let ty = ser.type_of(obj).unwrap();
            let raw = ser.object_bytes(&data, obj)?;
            if [142, 1, 4, 212, 213].contains(&ty.class_id)
                && (path.file_name().unwrap() == "cg.cy" || path.file_name().unwrap() == "monika.cy")
                && let Some(tree) = &ty.node
            {
                let value = vnab_unity::read_object(tree, raw)?;
                std::fs::write(
                    out.join(format!("{}-class{}-{}.txt", path.file_name().unwrap().to_string_lossy(), ty.class_id, obj.path_id)),
                    format!("{value:#?}"),
                )?;
            }
            if ty.class_id == 114 && (raw.windows(12).any(|w| w == b"im.Composite") || raw.windows(13).any(|w| w == b"LiveComposite")) {
                let file = format!("{}-{}.bin", path.file_name().unwrap().to_string_lossy(), obj.path_id);
                std::fs::write(out.join(&file), raw)?;
                println!("COMPOSITION {file} size {} prefix {:?}", raw.len(), &raw[..raw.len().min(80)]);
            }
            if (path.file_name().unwrap() == "label ch1_main.cy" || path.file_name().unwrap() == "Windows.cy")
                && ty.class_id == 114
                && let Some(tree) = &ty.node
            {
                let value = vnab_unity::read_object(tree, raw)?;
                std::fs::write(out.join(format!("{}-{}.txt", path.file_name().unwrap().to_string_lossy(), obj.path_id)), format!("{value:#?}"))?;
            }
        }
    }
    Ok(())
}
