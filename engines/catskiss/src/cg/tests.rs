use super::*;
#[test]
#[ignore = "requires installed CatKiss; three native scene compositions"]
fn installed_scene_compositions() -> Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("VNAB_CATSKISS_GAME").context("game root")?);
    let out = std::path::PathBuf::from(std::env::var_os("VNAB_CATSKISS_AUDIT").context("audit dir")?).join("composed");
    std::fs::create_dir_all(&out)?;
    let game = crate::engine::game(&root);
    let task = Task::silent();
    let gallery = CatsGallery::build(&game, crate::gallery::build(&game, &task)?, &task)?;
    ensure!(gallery.models.len() == 3, "CG root count changed: {}", gallery.models.len());
    let linked = gallery.raw_links.keys().filter(|k| gallery.raw.records[*k].group.ends_with(":cg_unverified")).count();
    ensure!(linked == 270, "source reference count changed: {linked}");
    for (item, model) in &gallery.models {
        let variant = format!("{item}:face:0");
        let mut frames = gallery.render(item, &variant, &task)?;
        let frame = frames.remove(0);
        ensure!(frame.width == 1920 && frame.height == 1080);
        ensure!(frame.pixels.as_chunks::<4>().0.iter().any(|p| p[0] > 0 || p[1] > 0 || p[2] > 0));
        let visible = model.draws(0, None)?;
        println!("CG {} parts={} visible={} faces={} {}", model.label, model.parts.len(), visible.len(), model.faces.len(), model.origin);
        gallery.export(&[(item.clone(), variant)], &out, &task)?;
        for (id, _) in &model.faces {
            let states = model.overrides(*id);
            ensure!(states.values().filter(|&&b| b).count() == 1);
            let a = model.draws(*id, None)?;
            ensure!(!a.is_empty());
        }
        let default_keys = model.draws(0, None)?.iter().map(|d| d.key.clone()).collect::<BTreeSet<_>>();
        let selected = model
            .faces
            .iter()
            .find(|(id, _)| {
                !model.graph.nodes[id].active
                    && model.draws(*id, None).is_ok_and(|draws| draws.iter().map(|d| d.key.clone()).collect::<BTreeSet<_>>() != default_keys)
            })
            .map(|(id, _)| *id)
            .context("no alternate face with a different Sprite payload")?;
        let alternate = format!("{item}:face:{selected}");
        let changed = gallery.render(item, &alternate, &task)?.remove(0);
        ensure!(changed.pixels != frame.pixels, "alternate face did not change output: {}", model.label);
        gallery.export(&[(item.clone(), alternate)], &out, &task)?;
        let variant = format!("{item}:face:0");
        if let Some(GalleryMedia::Layered(layers)) = gallery.media(item, &variant, &task)? {
            layers.check()?;
            let own = layers.layers.iter().map(|l| l.visible).collect::<Vec<_>>();
            ensure!(layers.source.compose(&own)?.pixels == frame.pixels, "layer default differs: {}", model.label);
            let index = layers
                .layers
                .iter()
                .position(|l| l.group && l.note.as_ref().is_some_and(|n| n.ends_with(&format!("GameObject#{selected}"))))
                .context("alternate face layer missing")?;
            let switched = layers.source.select(&own, index, true).context("face selection handler missing")?;
            ensure!(switched == vnab_core::browse::LayerTree(&layers.layers).show(&own, index, true), "face button and layer toggle disagree");
            ensure!(layers.source.compose(&switched)?.pixels == changed.pixels, "layer switch differs from face variant: {}", model.label);
        } else {
            anyhow::bail!("layered CG missing");
        }
    }
    Ok(())
}
#[test]
#[ignore = "requires local CatKiss; native rule and game-table metadata"]
fn installed_runtime_metadata() -> Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("VNAB_CATSKISS_GAME").context("game root")?);
    let game = crate::engine::game(&root);
    let task = Task::silent();
    let raw = crate::gallery::build(&game, &task)?;
    let tables = super::game_tables::Tables::read(&raw, &task)?;
    ensure!(tables.get("NightEvent")?.rows.len() == 51);
    ensure!(tables.0.len() == 18);
    let book = super::book::Book::read(&game, &task)?;
    for row in &tables.get("NightEvent")?.rows {
        book.resolve("", row.get("劇情編號"))?;
    }
    for (file, values, parts) in [("level4", 7, 8), ("level5", 3, 0)] {
        let parsed = game.parsed(&root.join("CatKiss_Data").join(file), 0)?;
        let graph = super::graph::Graph::read(&parsed, &task)?;
        let rules = graph.datasets.values().next().context("dataset missing")?;
        ensure!(rules.values.len() == values && rules.parts.len() == parts);
        for definition in &graph.definitions {
            let members = graph.descendants(definition.go)?.into_iter().collect::<BTreeSet<_>>();
            let mut animations = Vec::new();
            let mut scripts = BTreeSet::new();
            for object in &parsed.ser.objects {
                let class = parsed.ser.type_of(object).context("class missing")?.class_id;
                if !matches!(class, 95 | 111 | 114) {
                    continue;
                }
                let mut reader = binary::Reader::new(parsed.ser.object_bytes(&parsed.data, object)?);
                let go = reader.ptr()?.local()?;
                if !members.contains(&go) {
                    continue;
                }
                let enabled = reader.u8()? != 0;
                if enabled && matches!(class, 95 | 111) {
                    animations.push((class, object.path_id));
                }
                if let Some(name) = graph.scripts.get(&object.path_id) {
                    scripts.insert(name.clone());
                }
            }
            ensure!(animations.is_empty(), "CG has unmodeled native animation components: {animations:?}");
            println!("CG_DRIVER_AUDIT {file} root={} native_animations={} scripts={scripts:?}", definition.component, animations.len());
        }
        println!("RUNTIME_METADATA {file} rules={} part_groups={} roots={:?}", rules.values.len(), rules.parts.len(), rules.roots);
    }
    println!("RUNTIME_METADATA tables={} night_events={} script_lines={}", tables.0.len(), tables.get("NightEvent")?.rows.len(), book.lines.len());
    Ok(())
}
#[test]
#[ignore = "requires local CatKiss; closes the 25 remaining resource registrations"]
fn audit_remaining_registrations() -> Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("VNAB_CATSKISS_GAME").context("game root")?);
    let out = std::path::PathBuf::from(std::env::var_os("VNAB_CATSKISS_AUDIT").context("audit directory")?);
    let task = Task::silent();
    let game = crate::engine::game(&root);
    let gallery = CatsGallery::build(&game, crate::gallery::build(&game, &task)?, &task)?;
    let mut images = BTreeMap::new();
    for (k, r) in &gallery.raw.records {
        let s = &gallery.raw.sources[r.source];
        images.insert((path_key(&s.parsed.path), s.node, s.parsed.ser.objects[r.index].path_id), k.clone());
    }
    let mut bindings: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for source in &gallery.raw.sources {
        task.check()?;
        for entry in vnab_unity_browser::containers::entries(&source.parsed)? {
            let ptr = binary::Ptr { file: i32::try_from(entry.file_id)?, id: entry.path_id };
            let id = target(&source.parsed, source.node, ptr)?;
            if let Some(key) = images.get(&id) {
                bindings.entry(key.clone()).or_default().insert(format!("{} / {}", source.parsed.path.strip_prefix(&root)?.display(), entry.path));
            }
        }
    }
    // A Texture2D may be registered through its Sprite, so retain that typed edge.
    for (k, r) in &gallery.raw.records {
        if r.class_id != 213 {
            continue;
        }
        let value = gallery.raw.value(r)?;
        let ptr = value.get("m_RD").and_then(|r| r.get("texture")).context("Sprite texture pointer")?;
        let file = i32::try_from(ptr.get("m_FileID").and_then(unity::Value::as_i64).context("file ID")?)?;
        let id = ptr.get("m_PathID").and_then(unity::Value::as_i64).context("path ID")?;
        let source = &gallery.raw.sources[r.source];
        if let Some(texture) = images.get(&target(&source.parsed, source.node, binary::Ptr { file, id })?) {
            let sprite_bindings = bindings.get(k).cloned().unwrap_or_default();
            for binding in sprite_bindings {
                bindings
                    .entry(texture.clone())
                    .or_default()
                    .insert(format!("{binding} -> Sprite#{} -> m_RD.texture", source.parsed.ser.objects[r.index].path_id));
            }
        }
    }
    let mut report = String::from("source\tnode\tpath_id\tclass\tname\tregistration\tconfigured_visual_reference\tconclusion\n");
    let mut count = 0;
    let mut missing = Vec::new();
    for (k, r) in &gallery.raw.records {
        if !r.group.ends_with(":cg_unverified") || gallery.raw_links.contains_key(k) {
            continue;
        }
        count += 1;
        let source = &gallery.raw.sources[r.source];
        let object = &source.parsed.ser.objects[r.index];
        let registered = bindings.get(k).cloned().unwrap_or_default();
        ensure!(!gallery.runtime.configured(k), "a remaining resource is actually declared in visual settings");
        ensure!(gallery.registrations.get(k).is_some_and(|paths| !paths.is_empty()), "production raw preview lost a registration");
        if registered.is_empty() {
            missing.push(format!("{}#{}", source.parsed.path.display(), object.path_id));
        }
        let conclusion = if r.class_id == 213 {
            "资源表登记的 Sprite；当前三组 CgData 未引用"
        } else if source.parsed.path.file_name().is_some_and(|n| n == "resources.assets") {
            "已关联登记 Sprite 的纹理；当前三组 CgData 未引用"
        } else {
            "AssetBundle 已登记贴图；当前 Texture/Character 配置未登记该资源"
        };
        report.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t0\t{}\n",
            source.parsed.path.strip_prefix(&root)?.display(),
            source.node,
            object.path_id,
            r.class_id,
            r.name,
            registered.into_iter().collect::<Vec<_>>().join(" | "),
            conclusion
        ));
    }
    std::fs::write(out.join("remaining-25-registrations.tsv"), report)?;
    println!("REMAINING_AUDIT count={count} unregistered={missing:?}");
    ensure!(count == 25 && missing.is_empty(), "some remaining resources have no verified registration");
    Ok(())
}
