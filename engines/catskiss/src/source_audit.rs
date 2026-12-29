//! Opt-in source identity and structural object audit. Game payloads stay outside the repository.
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, path::PathBuf};
use vnab_core::{Task, engine::Game};

#[test]
#[ignore = "requires local CatKiss and VNAB_CATSKISS_AUDIT; object identities and raw structural metadata"]
fn trace_cg_sources() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_CATSKISS_GAME").context("game root")?);
    let out = PathBuf::from(std::env::var_os("VNAB_CATSKISS_AUDIT").context("audit directory")?).join("source-trace");
    std::fs::create_dir_all(&out)?;
    let task = Task::silent();
    let game = crate::engine::game(&root);
    let gallery = crate::gallery::build(&game, &task)?;
    let mut targets = Vec::new();
    for (view, record) in &gallery.records {
        if !record.group.ends_with(":cg_unverified") {
            continue;
        }
        let src = &gallery.sources[record.source];
        let obj = &src.parsed.ser.objects[record.index];
        targets.push(serde_json::json!({"view":view,"source":src.parsed.path.strip_prefix(&root)?.to_string_lossy(),"node":src.node,
            "path_id":obj.path_id,"class":record.class_id,"name":record.name,"index":record.index}));
    }
    targets.sort_by_key(|v| (v["source"].to_string(), v["node"].as_u64(), v["path_id"].as_i64()));
    ensure!(targets.len() == 295, "baseline changed: {}", targets.len());
    std::fs::write(out.join("targets.json"), serde_json::to_vec_pretty(&targets)?)?;
    let (_, dir) = (game.adapter.resource_dir)(game.root()).context("resource directory")?;
    let paths = vnab_unity_browser::scan_files(&dir, &[], &task)?;
    let mut objects = Vec::new();
    let mut trees = BTreeMap::new();
    for path in paths {
        let bundle = vnab_unity_browser::game::is_bundle(&path, &[]);
        if bundle && !path.file_stem().is_some_and(|n| n.to_string_lossy().contains("spine")) {
            continue;
        }
        let nodes = if bundle {
            let b = vnab_unity_browser::bundle::Bundle::open(&path, &[])?;
            b.nodes.iter().enumerate().filter(|(_, n)| !n.name.ends_with(".resS") && !n.name.ends_with(".resource")).map(|(i, _)| i).collect::<Vec<_>>()
        } else {
            vec![0]
        };
        for node in nodes {
            let parsed = game.parsed(&path, node)?;
            let relative = path.strip_prefix(&root)?.to_string_lossy().replace('\\', "/");
            let folder = out.join(format!("{}-{node}", path.file_name().unwrap_or_default().to_string_lossy()));
            std::fs::create_dir_all(&folder)?;
            for ty in &parsed.ser.types {
                if ty.class_id != 114 && ty.node.is_some() {
                    trees.entry((parsed.ser.unity_version.clone(), ty.class_id)).or_insert_with(|| ty.clone());
                }
            }
            for obj in &parsed.ser.objects {
                let ty = parsed.ser.type_of(obj).context("object type")?;
                let raw = parsed.ser.object_bytes(&parsed.data, obj)?;
                let name = vnab_unity_browser::game::quick_name(raw).unwrap_or_default();
                let structural = matches!(ty.class_id, 1 | 4 | 20 | 21 | 23 | 33 | 43 | 48 | 74 | 95 | 111 | 114 | 115 | 212 | 213 | 224 | 225 | 223 | 222);
                let raw_path = if structural {
                    let file = folder.join(format!("{}-{}.bin", ty.class_id, obj.path_id));
                    std::fs::write(&file, raw)?;
                    Some(file.strip_prefix(&out)?.to_string_lossy().replace('\\', "/"))
                } else {
                    None
                };
                objects.push(serde_json::json!({"source":relative,"node":node,"path_id":obj.path_id,"class":ty.class_id,
                    "type_id":obj.type_id,"name":name,"size":raw.len(),"version":parsed.ser.unity_version,"externals":parsed.ser.externals,"raw":raw_path}));
                if structural && let Some(tree) = ty.node.as_ref() {
                    std::fs::write(folder.join(format!("{}-{}.tree.json", ty.class_id, obj.path_id)), serde_json::to_vec(tree)?)?;
                }
            }
        }
    }
    std::fs::write(out.join("objects.json"), serde_json::to_vec(&objects)?)?;
    let trees = trees.into_iter().map(|((version, id), tree)| serde_json::json!({"version":version,"class":id,"type":tree})).collect::<Vec<_>>();
    std::fs::write(out.join("standard-trees.json"), serde_json::to_vec(&trees)?)?;
    println!("SOURCE_TRACE targets={} objects={} exact_version_builtin_trees={} directory={}", targets.len(), objects.len(), trees.len(), out.display());
    Ok(())
}

#[test]
#[ignore = "requires local CatKiss; records structural metadata only"]
fn trace_scene_inputs() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_CATSKISS_GAME").context("game root")?);
    let out = PathBuf::from(std::env::var_os("VNAB_CATSKISS_AUDIT").context("audit directory")?);
    let task = Task::silent();
    let game = crate::engine::game(&root);
    let gallery = crate::gallery::build(&game, &task)?;
    let mut sprites = Vec::new();
    for (key, record) in &gallery.records {
        if record.class_id == 213 {
            let source = &gallery.sources[record.source];
            let value = gallery.value(record)?;
            sprites.push(serde_json::json!({"key":key,"source":source.parsed.path.strip_prefix(&root)?.to_string_lossy(),"id":source.parsed.ser.objects[record.index].path_id,"value":json_value(&value)}));
        }
    }
    std::fs::write(out.join("sprite-values.json"), serde_json::to_vec(&sprites)?)?;
    let path = root.join("CatKiss_Data/StreamingAssets/CatKissDialogue/Windows/catkissdialogue.scenarios.asset");
    let bundle = vnab_unity_browser::bundle::Bundle::open(&path, &[])?;
    let mut tables = Vec::new();
    for (node, info) in bundle.nodes.iter().enumerate() {
        if info.name.ends_with(".resS") || info.name.ends_with(".resource") {
            continue;
        }
        let parsed = game.parsed(&path, node)?;
        for object in &parsed.ser.objects {
            let Some(ty) = parsed.ser.type_of(object).filter(|t| t.class_id == 114) else { continue };
            let Some(tree) = &ty.node else { continue };
            let value = vnab_unity::read_object(tree, parsed.ser.object_bytes(&parsed.data, object)?)?;
            if let Some(grids) = vnab_unity_browser::tables::grids(&value) {
                for grid in grids {
                    tables.push(serde_json::json!({"name":grid.name,"rows":grid.rows}));
                }
            }
        }
    }
    std::fs::write(out.join("scenario-grids.json"), serde_json::to_vec(&tables)?)?;
    println!("SCENE_INPUTS sprites={} grids={}", sprites.len(), tables.len());
    Ok(())
}

fn json_value(v: &vnab_unity::Value) -> serde_json::Value {
    use vnab_unity::Value;
    match v {
        Value::Obj(v) => serde_json::Value::Object(v.iter().map(|(k, v)| (k.clone(), json_value(v))).collect()),
        Value::Arr(v) => serde_json::Value::Array(v.iter().map(json_value).collect()),
        Value::Str(v) => serde_json::json!(v),
        Value::Int(v) => serde_json::json!(v),
        Value::UInt(v) => serde_json::json!(v),
        Value::Float(v) => serde_json::json!(v),
        Value::Double(v) => serde_json::json!(v),
        Value::Bool(v) => serde_json::json!(v),
        _ => serde_json::Value::Null,
    }
}
