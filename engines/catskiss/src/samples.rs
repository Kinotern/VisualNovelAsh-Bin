//! Read-only Cat'sKiss sample audit. Run with VNAB_CATSKISS_GAME set to the game directory.
//! Writes collected embedded type trees to VNAB_CATSKISS_TYPES_JSON (or a local ignored file).

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        env, fs,
        path::{Path, PathBuf},
    };
    use vnab_unity::{Serialized, class_id};
    use vnab_unity_browser::bundle::Bundle;

    pub(super) fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else {
                    out.push(path);
                }
            }
        }
    }

    #[test]
    #[ignore = "requires local CatKiss installation"]
    fn collect_catskiss_embedded_trees_and_audit_assets() {
        let Some(root) = env::var_os("VNAB_CATSKISS_GAME").map(PathBuf::from) else {
            eprintln!("skip: VNAB_CATSKISS_GAME is unset");
            return;
        };
        let data_dir = root.join("CatKiss_Data");
        let mut files = Vec::new();
        walk(&data_dir, &mut files);
        let wanted = [class_id::TEXTURE2D, class_id::SPRITE, class_id::AUDIO_CLIP, class_id::TEXT_ASSET, class_id::SPRITE_ATLAS];
        let mut trees: BTreeMap<i32, vnab_unity::SerType> = BTreeMap::new();
        let mut totals: BTreeMap<i32, usize> = BTreeMap::new();
        let mut parsed_count = 0usize;
        for path in files {
            if path.extension().is_some_and(|e| e == "resS" || e == "resource" || e == "dll") {
                continue;
            }
            let raw = match fs::read(&path) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("READ FAIL {}: {e}", path.display());
                    continue;
                }
            };
            if raw.starts_with(b"UnityFS\0") {
                match Bundle::open(&path, &crate::engine::PROFILES) {
                    Ok(bundle) => {
                        for node in 0..bundle.nodes.len() {
                            let n = &bundle.nodes[node];
                            if n.name.ends_with(".resS") || n.name.ends_with(".resource") {
                                continue;
                            }
                            match bundle.read_node(node).and_then(|bytes| Serialized::parse(&bytes)) {
                                Ok(ser) => {
                                    parsed_count += 1;
                                    absorb(&ser, &mut trees, &mut totals);
                                }
                                Err(e) => eprintln!("SER FAIL {}::{}: {e:#}", path.display(), n.name),
                            }
                        }
                    }
                    Err(e) => eprintln!("BUNDLE FAIL {}: {e:#}", path.display()),
                }
            } else if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("assets"))
                || path.file_name().is_some_and(|x| x == "globalgamemanagers" || x.to_string_lossy().starts_with("level"))
            {
                match Serialized::parse(&raw) {
                    Ok(ser) => {
                        parsed_count += 1;
                        absorb(&ser, &mut trees, &mut totals);
                    }
                    Err(e) => eprintln!("SER FAIL {}: {e:#}", path.display()),
                }
            }
        }
        eprintln!("parsed serialized files: {parsed_count}; objects by class: {totals:?}");
        for id in wanted {
            eprintln!("TREE class={} {}: {}", id, vnab_unity::class_id::label(id), trees.contains_key(&id));
        }
        let json = serde_json::to_string_pretty(&trees.values().collect::<Vec<_>>()).expect("serialize trees");
        let dest = env::var_os("VNAB_CATSKISS_TYPES_JSON").map(PathBuf::from).unwrap_or_else(|| env::temp_dir().join("catskiss-types.json"));
        fs::write(&dest, json).expect("write type-tree audit JSON");
        eprintln!("wrote {} type trees to {}", trees.len(), dest.display());
        assert!(!trees.is_empty(), "no embedded type trees collected from game assets/bundles");
    }

    fn absorb(ser: &Serialized, trees: &mut BTreeMap<i32, vnab_unity::SerType>, totals: &mut BTreeMap<i32, usize>) {
        for object in &ser.objects {
            let Some(ty) = ser.types.get(object.type_id as usize) else { continue };
            *totals.entry(ty.class_id).or_default() += 1;
        }
        for ty in &ser.types {
            if ser.unity_version == "2018.4.19f1" && ty.class_id != 114 && ty.node.is_some() {
                trees.entry(ty.class_id).or_insert_with(|| ty.clone());
            }
        }
    }
}

#[test]
#[ignore = "requires local CatKiss installation"]
fn catskiss_gallery_pixels_and_media() -> anyhow::Result<()> {
    use vnab_core::{Task, browse::EngineSettings, engine::Game};
    let root = std::path::PathBuf::from(std::env::var("VNAB_CATSKISS_GAME")?);
    let game = vnab_unity_browser::game::UnityGame::new(&root, &crate::engine::ADAPTER);
    let task = Task::silent();
    let gallery = game.gallery(&EngineSettings::default(), &task)?.unwrap();
    let mut failures = Vec::new();
    let mut rendered = 0;
    for group in gallery.index() {
        println!("GALLERY {:?}: {} groups", group.shelf, group.items.len());
        for item in group.items {
            let variants = gallery.variants(&item.key);
            for (key, _) in variants.into_iter().take(if std::env::var_os("VNAB_CATSKISS_ALL_PIXELS").is_some() { usize::MAX } else { 1 }) {
                match gallery.render(&item.key, &key, &task) {
                    Ok(frames) => {
                        anyhow::ensure!(frames.iter().all(|f| !f.pixels.is_empty()));
                        rendered += 1;
                    }
                    Err(e) => failures.push(format!("{}: {e:#}", item.label)),
                }
            }
        }
    }
    println!("rendered {rendered} gallery samples; failures {}", failures.len());
    for e in &failures {
        eprintln!("FAIL {e}");
    }
    anyhow::ensure!(rendered > 0 && failures.is_empty());
    Ok(())
}

#[test]
#[ignore = "requires local CatKiss installation"]
fn catskiss_png_export() -> anyhow::Result<()> {
    use vnab_core::{Task, browse::EngineSettings, engine::Game};
    let root = std::path::PathBuf::from(std::env::var("VNAB_CATSKISS_GAME")?);
    let game = vnab_unity_browser::game::UnityGame::new(&root, &crate::engine::ADAPTER);
    let task = Task::silent();
    let gallery = game.gallery(&EngineSettings::default(), &task)?.unwrap();
    let mut targets = Vec::new();
    for group in gallery.index() {
        if let Some(item) = group.items.first()
            && let Some((variant, _)) = gallery.variants(&item.key).first()
        {
            targets.push((item.key.clone(), variant.clone()));
        }
    }
    let out = std::env::temp_dir().join(format!("vnab-catskiss-png-check-{}", std::process::id()));
    let n = gallery.export(&targets, &out, &task)?;
    anyhow::ensure!(n == 3, "three gallery shelves must export");
    let mut files = Vec::new();
    tests::walk(&out, &mut files);
    for file in &files {
        let b = std::fs::read(file)?;
        anyhow::ensure!(b.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]), "not a PNG");
    }
    anyhow::ensure!(files.len() == 3);
    println!("PNG EXPORT: {n} validated files at {}", out.display());
    Ok(())
}
