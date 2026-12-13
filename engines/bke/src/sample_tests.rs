//! Optional local-game regression. No game data is stored in the repository.
use super::*;
use anyhow::{Context, ensure};
use vnab_core::{
    browse::{EngineSettings, ItemKind, Loc, Media},
    engine::Gallery,
};

#[test]
#[ignore = "set VNAB_BKE_GAME_DIR to a local Season of 12 Colors directory"]
fn season12_archives_browser_and_galleries() -> Result<()> {
    let path = std::env::var_os("VNAB_BKE_GAME_DIR").context("VNAB_BKE_GAME_DIR is required")?;
    let root = Path::new(&path);
    let task = Task::silent();
    let begin = std::time::Instant::now();
    let catalog = Arc::new(catalog::Catalog::open(root, &task)?);
    ensure!(catalog.packs.len() == 4, "sample expects four original archives");
    ensure!(catalog.assets.len() == 1873, "sample member count changed");
    let restored = catalog.names.matches.values().filter(|v| v.len() == 1).count();
    println!("catalog: {} entries, {restored} restored hashes, {:?}", catalog.assets.len(), begin.elapsed());
    if let Some(path) = std::env::var_os("VNAB_BKE_NAME_REPORT") {
        let rows = catalog.names.matches.iter().flat_map(|(h, paths)| paths.iter().map(move |p| format!("{h:08X}\t{p}"))).collect::<Vec<_>>().join("\n");
        std::fs::write(path, rows)?;
    }
    ensure!(catalog.assets.iter().all(|a| a.name.is_some()), "some archive members are still hashed");
    ensure!(catalog.scripts.len() == 174, "not all language scripts parsed");
    for (id, script) in &catalog.scripts {
        ensure!(script.warning.is_none(), "{}: {:?}", catalog.assets[*id].label(&catalog), script.warning);
    }
    println!("BKC: all 174 scripts decoded without stopping");
    ensure!(restored == 963, "name recovery regressed below the independent probe");
    let mut pictures = 0;
    for (i, asset) in catalog.assets.iter().enumerate() {
        let bytes = catalog.read(i, &task)?;
        ensure!(format::Kind::sniff(&bytes) == asset.kind, "prefix/full kind disagreement at {i}");
        if asset.kind.media() == Media::Image {
            let frame = format::frame(&bytes)?;
            frame.check()?;
            if asset.dimensions != (0, 0) {
                ensure!(asset.dimensions == (frame.width, frame.height), "image dimensions disagree");
            }
            pictures += 1;
        } else if asset.kind == format::Kind::Script {
            let vnab_core::browse::Body::Text { lines, .. } = script::inspect(&bytes)? else { anyhow::bail!("BKC text body missing") };
            ensure!(!lines.iter().any(|s| s.contains("[native_")), "unresolved native command");
            if catalog.assets[i].name.as_deref() == Some("data/scenario/juzi02.bkbin")
                && catalog::pack_language(&catalog.packs[asset.pack].path) == Some("schinese")
            {
                ensure!(lines.iter().any(|s| s.contains("[airplane_text") && s.contains("inter_juzi")), "macro arguments unreadable");
                ensure!(lines.iter().any(|s| s.contains("纸飞机")), "Chinese dialogue missing");
                if let Some(folder) = std::env::var_os("VNAB_BKE_LAYOUT_REPORT_DIR") {
                    std::fs::create_dir_all(&folder)?;
                    std::fs::write(Path::new(&folder).join("juzi02-readable.txt"), lines.join("\n"))?;
                }
            }
        }
    }
    ensure!(pictures == 1298, "sample image coverage changed");
    for language in ["schinese", "tchinese", "english"] {
        let (_, selected) = catalog.selection(language)?;
        ensure!(
            selected.values().filter(|&&i| catalog.assets[i].kind.media() == Media::Image).all(|&i| catalog.assets[i].name.is_some()),
            "unidentified image remains"
        );
        ensure!(selected.len() == 963, "language layers were duplicated or lost");
        let gallery = gallery::Library::build(catalog.clone(), language, &task)?;
        let groups = gallery.index();
        let count: usize = groups.iter().flat_map(|g| &g.items).map(|i| gallery.variants(&i.key).len()).sum();
        let cg: usize = groups.iter().filter(|g| g.shelf == vnab_core::engine::Shelf::Cg).flat_map(|g| &g.items).map(|i| gallery.variants(&i.key).len()).sum();
        ensure!(count >= 570 && cg > 0, "gallery image/CG coverage incomplete");
        let sprites: usize =
            groups.iter().filter(|g| g.shelf == vnab_core::engine::Shelf::Sprite).flat_map(|g| &g.items).map(|i| gallery.variants(&i.key).len()).sum();
        let layouts = gallery.variants("script:layouts");
        ensure!(sprites == 30, "missing full-body expression images: {sprites}");
        ensure!(!layouts.is_empty(), "script layouts not extracted");
        for (variant, _) in &layouts {
            let frame = gallery.render("script:layouts", variant, &task)?;
            ensure!(frame[0].width == 1024 && frame[0].height == 768, "layout canvas mismatch");
            ensure!(gallery.info("script:layouts", variant).is_some_and(|i| i.layers.len() == 4), "chapter composition lost layers");
        }
        if language == "schinese" {
            if let Some(folder) = std::env::var_os("VNAB_BKE_LAYOUT_REPORT_DIR") {
                std::fs::create_dir_all(&folder)?;
                let (variant, _) =
                    layouts.iter().find(|(_, label)| label.contains("fg=inter_") && label.contains("tg=inter_")).context("missing character chapter layout")?;
                let frame = gallery.render("script:layouts", variant, &task)?.remove(0);
                image::RgbaImage::from_raw(frame.width, frame.height, frame.pixels).context("layout pixels")?.save(Path::new(&folder).join("chapter.png"))?;
                let info = gallery.info("script:layouts", variant).unwrap();
                std::fs::write(
                    Path::new(&folder).join("chapter-layers.txt"),
                    info.layers.iter().map(|l| format!("{}\t{}\t{}\t{}", l.name, l.offset.0, l.offset.1, l.note)).collect::<Vec<_>>().join("\n"),
                )?;
            }
        }
        println!("{language}: {count} gallery entries, {cg} CG variants, {sprites} character expressions, {} script layouts", layouts.len());
        for item in groups.iter().flat_map(|g| &g.items) {
            let variants = gallery.variants(&item.key);
            if let Some((key, _)) = variants.first() {
                ensure!(!gallery.render(&item.key, key, &task)?.is_empty(), "gallery group failed to render");
                ensure!(gallery.info(&item.key, key).is_some(), "missing gallery info");
            }
        }
        let first = groups.iter().flat_map(|g| &g.items).next().context("missing gallery group")?;
        let (variant, _) = gallery.variants(&first.key).into_iter().next().context("missing gallery variant")?;
        let folder = std::env::temp_dir().join(format!("vnab-bke-regression-{}-{language}", std::process::id()));
        let options = vnab_core::engine::GalleryExport {
            trim: true,
            background: Some(vnab_core::browse::Frame { width: 1024, height: 768, channels: 4, pixels: vec![255; 1024 * 768 * 4], delay_ms: 0 }),
        };
        ensure!(gallery.export_with(&[(first.key.clone(), variant)], &folder, &options, &task)? == 1, "gallery export failed");
        let exported = std::fs::read_dir(folder.join("cg"))?.next().context("PNG export missing")??.path();
        ensure!(image::image_dimensions(&exported)? == (1024, 768), "export background size mismatch");
        std::fs::remove_file(&exported)?;
        std::fs::remove_dir(folder.join("cg"))?;
        std::fs::remove_dir(folder)?;
    }
    let game = game::Browser::new(root);
    let mut pending = vec![Loc::Path(root.join("data_schinese.bkarc"))];
    let settings = EngineSettings::new();
    let mut files = 0;
    let mut image_seen = false;
    let mut text_seen = false;
    let mut named_files = 0;
    let mut config_names = std::collections::BTreeSet::new();
    while let Some(loc) = pending.pop() {
        for item in game.children_task(&loc, &settings, &task)? {
            if item.kind != ItemKind::File {
                pending.push(item.loc);
                continue;
            }
            files += 1;
            if !item.tag.hashed {
                named_files += 1;
            }
            if item.name.ends_with(".tjs") {
                ensure!(item.loc.file_name() == item.name, "restored name did not reach the file location");
                config_names.insert(item.name.clone());
            }
            if !image_seen && item.tag.media == Media::Image {
                ensure!(!game.load(&item.loc, &settings, &task)?.bytes.is_empty(), "image load failed");
                image_seen = true;
            }
            if !text_seen && item.tag.media == Media::Text {
                ensure!(!game.load(&item.loc, &settings, &task)?.bytes.is_empty(), "text load failed");
                text_seen = true;
            }
        }
    }
    ensure!(named_files == 455, "browser still hides recovered names: {named_files}/455");
    ensure!(
        config_names.len() == 15 && config_names.contains("setting.tjs") && config_names.contains("uititle.tjs"),
        "restored configurations missing from browser"
    );
    ensure!(files == 455 && image_seen && text_seen, "browser tree lost resources");
    let cancelled = Task::silent();
    cancelled.cancel();
    ensure!(
        game.children_task(&Loc::Path(root.into()), &settings, &cancelled).as_ref().is_err_and(vnab_core::task::is_cancelled),
        "browser ignored cancellation"
    );
    println!("verified {pictures} decoded images, {files} language-pack browser files, total {:?}", begin.elapsed());
    Ok(())
}
