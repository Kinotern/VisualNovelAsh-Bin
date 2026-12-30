use super::*;
use vnab_core::browse::{Body, EngineSettings};
use vnab_core::engine::{Folder, identify_folder};

struct Fixture(PathBuf);
impl Fixture {
    fn new(tag: &str) -> Result<Self> {
        let root = std::env::temp_dir().join(format!("vnab-unityplayer-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&root)?;
        Ok(Self(root))
    }
    fn install(&self, relative: &str, name: &str) -> Result<PathBuf> {
        let root = self.0.join(relative);
        let data = root.join(format!("{name}_Data"));
        std::fs::create_dir_all(&data)?;
        for file in [root.join(format!("{name}.exe")), root.join("UnityPlayer.dll"), data.join("globalgamemanagers")] {
            std::fs::write(file, [])?;
        }
        Ok(root)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        // The fixture root is constructed directly below temp; no game directory is removed.
        if self.0.parent() == Some(std::env::temp_dir().as_path()) && self.0.file_name().is_some_and(|s| s.to_string_lossy().starts_with("vnab-unityplayer-")) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[test]
fn selects_only_the_explicit_installation_and_its_data() -> Result<()> {
    let t = Fixture::new("boundary")?;
    let ce = t.install("CE", "ExampleCE")?;
    let futuro = t.install("Futuro", "ExampleFuturo")?;
    assert!(data_dir(&t.0)?.is_none());
    assert!(UnityEngine.open(&t.0).is_err());
    for (root, other, name) in [(&ce, &futuro, "ExampleCE"), (&futuro, &ce, "ExampleFuturo")] {
        let Folder::Game(id) = identify_folder(root, &Task::silent())? else { anyhow::bail!("missing independent game") };
        assert_eq!(id.engine.id(), "unity");
        assert_eq!(&id.root, root);
        let data = root.join(format!("{name}_Data"));
        let Folder::Game(id) = identify_folder(&data.join("globalgamemanagers"), &Task::silent())? else { anyhow::bail!("resource file not normalized") };
        assert_eq!(&id.root, root);
        let files = gallery_paths(root, &Task::silent())?;
        assert!(!files.is_empty());
        assert!(files.iter().all(|p| p.starts_with(&data) && !p.starts_with(other)));
        assert!(UnityEngine.local_layout_evidence(root)?.is_some());
    }
    let cancelled = Task::silent();
    cancelled.cancel();
    assert!(gallery_paths(&ce, &cancelled).is_err());
    Ok(())
}

#[test]
fn rejects_partial_unrelated_and_ambiguous_layouts() -> Result<()> {
    let t = Fixture::new("identity")?;
    let root = t.install("partial", "First")?;
    std::fs::remove_file(root.join("UnityPlayer.dll"))?;
    assert!(data_dir(&root)?.is_none());
    std::fs::write(root.join("UnityPlayer.dll"), [])?;
    std::fs::rename(root.join("First.exe"), root.join("Unrelated.exe"))?;
    assert!(data_dir(&root)?.is_none());
    t.install("partial", "Second")?;
    assert_eq!(data_dir(&root)?, Some(root.join("Second_Data")));
    std::fs::write(root.join("First.exe"), [])?;
    assert!(data_dir(&root)?.is_none());
    // Merely containing an NVL or other game's folder does not identify this parent.
    assert!(UnityEngine.layout_evidence(&t.0)?.is_none());
    Ok(())
}

#[test]
#[ignore = "requires the two Tricolour Unity installations (VNAB_TRICOLOUR)"]
fn tricolour_installation_objects_are_browsable() -> Result<()> {
    let parent = PathBuf::from(std::env::var("VNAB_TRICOLOUR")?);
    assert!(UnityEngine.layout_evidence(&parent)?.is_none());
    let task = Task::silent();
    let settings = EngineSettings::new();
    for title in ["TricolourLovestoryCE", "TricolourLovestoryFuturo"] {
        let root = parent.join(title);
        let Folder::Game(id) = identify_folder(&root, &task)? else { anyhow::bail!("Unity game missing: {title}") };
        assert_eq!(id.engine.id(), "unity");
        assert_eq!(id.root, root);
        let game = UnityGame::new(&root, &ADAPTER);
        let files = gallery_paths(&root, &task)?;
        let mut counts = [0usize; 3];
        let mut verified_layouts = 0;
        for path in files.iter().filter(|p| vnab_unity_browser::game::is_serialized(p)) {
            // Editor-supplied default resources have their own 2019.4.32f1 version;
            // keep the same artwork boundary as UnityGallery, without guessing a schema.
            if path.file_name().is_some_and(|n| n == "unity default resources" || n == "unity_builtin_extra") {
                continue;
            }
            assert!(path.starts_with(root.join(format!("{title}_Data"))));
            let parsed = game.parsed(path, 0)?;
            for (index, object) in parsed.ser.objects.iter().enumerate() {
                let Some(ty) = parsed.ser.type_of(object) else { continue };
                if ty.node.is_none() && [28, 83, 213, 687078895].contains(&ty.class_id) {
                    let tree = vnab_unity::fallback_tree(&parsed.ser.unity_version, ty.class_id).context("verified native type tree missing")?;
                    vnab_unity::read_object_exact(tree, parsed.ser.object_bytes(&parsed.data, object)?)?;
                    verified_layouts += 1;
                }
                // Actual raw metadata, text and image preview without constructing a whole gallery.
                let slot = match ty.class_id {
                    28 => 0,
                    49 => 1,
                    213 => 2,
                    _ => continue,
                };
                if counts[slot] != 0 {
                    continue;
                }
                if let Some(tree) = ty.node.as_ref().or_else(|| vnab_unity::fallback_tree(&parsed.ser.unity_version, ty.class_id)) {
                    vnab_unity::read_object_exact(tree, parsed.ser.object_bytes(&parsed.data, object)?)?;
                }
                let loc = game.object_loc(path, 0, index);
                let content = game.load(&loc, &settings, &task)?;
                assert!(content.notes.iter().any(|n| n.contains("PathID")));
                assert!(content.notes.iter().any(|n| n.contains("SerializedFile")));
                match slot {
                    0 | 2 => assert!(
                        matches!(content.body, Body::Image(_)),
                        "{title} {} Unity {}: image PathID {} not decoded: {:?}",
                        path.display(),
                        parsed.ser.unity_version,
                        object.path_id,
                        content.body
                    ),
                    _ => assert!(matches!(content.body, Body::Text { .. })),
                }
                counts[slot] += 1;
                println!("{title} {} PathID {} preview verified", path.file_name().unwrap_or_default().to_string_lossy(), object.path_id);
            }
        }
        assert!(counts[0] > 0, "no Texture2D verified: {title}");
        println!("{title}: {} source files, preview classes {counts:?}, {verified_layouts} strict native layouts verified", files.len());
    }
    Ok(())
}

/// Reproducible metadata-only export; no resource payloads or executable analysis.
#[test]
#[ignore = "requires VNAB_TRICOLOUR and optional VNAB_UNITY_SCHEMAS output file"]
fn audit_same_version_type_trees() -> Result<()> {
    let parent = PathBuf::from(std::env::var("VNAB_TRICOLOUR")?);
    let mut trees = std::collections::BTreeMap::new();
    for title in ["TricolourLovestoryCE", "TricolourLovestoryFuturo"] {
        let root = parent.join(title);
        let game = UnityGame::new(&root, &ADAPTER);
        let windows = root.join(format!("{title}_Data/StreamingAssets/TricolourLovestory{}/Windows", if title.ends_with("CE") { "" } else { "Futuro" }));
        // This schema audit includes audio explicitly; gallery discovery correctly skips it.
        for relative in ["texture/sprite/white.asset", "sound/bgm/bgm01.asset"] {
            let path = windows.join(relative);
            ensure!(vnab_unity_browser::game::is_bundle(&path, &[]), "audit source missing: {}", path.display());
            let bundle = vnab_unity_browser::bundle::Bundle::open(&path, &[])?;
            for (node, info) in bundle.nodes.iter().enumerate() {
                if info.name.ends_with(".resS") || info.name.ends_with(".resource") {
                    continue;
                }
                let parsed = game.parsed(&path, node)?;
                assert_eq!(parsed.ser.unity_version, "2019.4.33f1");
                for ty in &parsed.ser.types {
                    if ty.node.is_none() || ![28, 49, 83, 213, 329, 687078895].contains(&ty.class_id) {
                        continue;
                    }
                    let json = serde_json::to_value(ty)?;
                    if let Some((previous, source)) = trees.get(&ty.class_id) {
                        assert_eq!(&json, previous, "schema conflict class {}: {source} / {}", ty.class_id, path.display());
                    } else {
                        println!("class {} verified from {} / {}", ty.class_id, path.strip_prefix(&parent)?.display(), info.name);
                        trees.insert(ty.class_id, (json, path.display().to_string()));
                    }
                }
            }
        }
    }
    assert!(trees.contains_key(&28), "no source Texture2D type tree");
    assert!(trees.contains_key(&83), "no source AudioClip type tree");
    if let Some(output) = std::env::var_os("VNAB_UNITY_SCHEMAS") {
        let values: Vec<_> = trees.values().map(|(json, _)| json).collect();
        std::fs::write(output, serde_json::to_string_pretty(&values)?)?;
    }
    Ok(())
}

#[test]
#[ignore = "requires VNAB_TRICOLOUR; full gallery build and shelf/variant previews"]
fn tricolour_complete_galleries_load_and_preview() -> Result<()> {
    use vnab_core::engine::{Gallery, Shelf};
    struct ProgressSink;
    impl vnab_core::task::Sink for ProgressSink {
        fn stage(&self, title: &str, total: u64) {
            println!("STAGE {title}: {total}");
        }
        fn progress(&self, done: u64, total: u64) {
            if done.is_multiple_of(2000) || done == total {
                println!("PROGRESS {done}/{total}");
            }
        }
        fn detail(&self, text: &str) {
            if !text.replace('\\', "/").contains("/sound/") {
                println!("DETAIL {text}");
            }
        }
        fn record(&self, record: &vnab_core::log::Record) {
            println!("LOG {record:?}");
        }
    }
    let parent = PathBuf::from(std::env::var("VNAB_TRICOLOUR")?);
    for title in ["TricolourLovestoryCE", "TricolourLovestoryFuturo"] {
        let root = parent.join(title);
        let game = UnityGame::new(&root, &ADAPTER);
        let task = Task::new(ProgressSink);
        let cancel = task.clone();
        let (stop, wait) = std::sync::mpsc::channel();
        let watchdog = std::thread::spawn(move || {
            if wait.recv_timeout(std::time::Duration::from_secs(60)).is_err() {
                cancel.cancel();
            }
        });
        let result = crate::gallery::LazyGallery::build(&game, &task);
        let _ = stop.send(());
        watchdog.join().map_err(|_| anyhow::anyhow!("gallery deadline thread"))?;
        let gallery = result?;
        let groups = gallery.index();
        println!("FULL {title}: {:?}", gallery.stats);
        assert!(gallery.stats.retained_metadata_bytes < 128 * 1024 * 1024, "index retained too much metadata");
        assert_eq!(gallery.stats.errors, 0, "resource problems must be resolved before acceptance");
        assert_eq!(gallery.stats.retained_prefetch_bytes, 0, "gallery must release all temporary object bodies");
        if title == "TricolourLovestoryCE" {
            assert!(groups.iter().any(|g| g.shelf == Shelf::Sprite), "declared CE characters must be present");
        }
        let exhaustive = std::env::var_os("VNAB_GALLERY_EXHAUSTIVE").is_some_and(|s| s == "1");
        let mut structured = 0;
        let mut changed = 0;
        let mut preview_kinds = std::collections::BTreeMap::<String, usize>::new();
        for group in &groups {
            for item in &group.items {
                let variants = gallery.variants(&item.key);
                let Some((first, _)) = variants.first() else { continue };
                let Some(info) = gallery.info(&item.key, first) else { continue };
                if !matches!(info.kind.as_str(), "Utage Dicing" | "Utage Avatar") {
                    continue;
                }
                let counter = preview_kinds.entry(info.kind.clone()).or_default();
                if !exhaustive && *counter >= 2 {
                    continue;
                }
                *counter += 1;
                let frames = gallery.render(&item.key, first, &task)?;
                frames[0].check()?;
                assert_eq!((frames[0].width, frames[0].height), info.canvas);
                if info.kind == "Utage Dicing" {
                    if let Some((last, _)) = variants.last() {
                        gallery.render(&item.key, last, &task)?[0].check()?;
                    }
                } else if let Some((key, _, values)) =
                    gallery.facets(&item.key).into_iter().find(|(_, _, v)| v.iter().filter(|(key, _)| key != "none").count() > 1)
                {
                    let value = &values.iter().filter(|(key, _)| key != "none").nth(1).context("second pattern")?.0;
                    let selection = std::collections::BTreeMap::from([(key, value.clone())]);
                    let selected = gallery.variants_with(&item.key, &selection);
                    let altered = gallery.render(&item.key, &selected[0].0, &task)?;
                    if altered[0].pixels != frames[0].pixels {
                        changed += 1;
                    }
                }
                structured += 1;
            }
        }
        println!("STRUCTURED {title}: {structured} Avatar/Dicing groups, {changed} visible pattern switches");
        assert!(structured > 0);
        assert!(changed > 0, "pattern selection must change real pixels");
        if let Some(dest) = std::env::var_os("VNAB_GALLERY_ACCEPTANCE") {
            let output = std::path::PathBuf::from(dest).join(title);
            std::fs::create_dir_all(&output)?;
            let item = groups
                .iter()
                .flat_map(|g| &g.items)
                .find(|i| i.label == if title == "TricolourLovestoryCE" { "ev01" } else { "d2-cg1-2" })
                .context("declared composite sample")?;
            let variant = gallery.variants(&item.key)[0].0.clone();
            assert_eq!(gallery.export(&[(item.key.clone(), variant)], &output, &task)?, 1);
            if title == "TricolourLovestoryCE" {
                let item =
                    groups.iter().filter(|g| g.shelf == Shelf::Sprite).flat_map(|g| &g.items).find(|i| i.label == "chiguo-a").context("Avatar sample")?;
                let variant = gallery.variants(&item.key)[0].0.clone();
                assert_eq!(gallery.export(&[(item.key.clone(), variant)], &output, &task)?, 1);
            }
        }
        for shelf in Shelf::ALL {
            let shelf_groups: Vec<_> = groups.iter().filter(|g| g.shelf == shelf).collect();
            println!(
                "SHELF {title} {shelf:?}: {} categories {} groups {} views",
                shelf_groups.len(),
                shelf_groups.iter().map(|g| g.items.len()).sum::<usize>(),
                shelf_groups.iter().flat_map(|g| &g.items).map(|i| gallery.variants(&i.key).len()).sum::<usize>()
            );
            let Some(item) = shelf_groups.iter().flat_map(|g| &g.items).next() else { continue };
            let mut choices = std::collections::BTreeMap::new();
            for (key, _, values) in gallery.facets(&item.key) {
                if let Some((value, _)) = values.first() {
                    choices.insert(key, value.clone());
                }
            }
            let variants = gallery.variants_with(&item.key, &choices);
            let (variant, _) = variants.first().context("no variant")?;
            let time = std::time::Instant::now();
            let frames = gallery.render(&item.key, variant, &task)?;
            for f in &frames {
                f.check()?;
                assert!(f.width > 0 && f.height > 0);
                assert!(f.pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0), "blank gallery preview");
            }
            println!("PREVIEW {title} {shelf:?} {} {variant}: {}x{} {:.3}s", item.label, frames[0].width, frames[0].height, time.elapsed().as_secs_f64());
            let thumb = gallery.thumb(&item.key, variant, 160)?.context("thumbnail")?;
            thumb.check()?;
            assert!(thumb.width <= 160 && thumb.height <= 160);
        }
        assert!(groups.iter().any(|g| g.shelf == Shelf::Cg), "no resolved CG for {title}");
    }
    Ok(())
}

#[test]
#[ignore = "requires an installed Catboys Paradise (VNAB_CATBOYS)"]
fn catboys_steam_gallery_and_cri() -> Result<()> {
    use vnab_core::{
        browse::{Body, Loc},
        engine::Gallery,
    };
    let root = PathBuf::from(std::env::var("VNAB_CATBOYS")?);
    let data = data_dir(&root)?.context("Catboys Data")?;
    assert!(catboys::applies(&data));
    struct Show;
    impl vnab_core::task::Sink for Show {
        fn record(&self, r: &vnab_core::log::Record) {
            println!("{r:?}");
        }
    }
    let task = Task::new(Show);
    let settings = Default::default();
    let disk = UnityEngine.open(&root)?;
    let game = UnityGame::new(&root, &ADAPTER);
    let gallery = gallery::LazyGallery::build(&game, &task)?;
    assert!(
        gallery.index().iter().filter(|group| group.shelf == Shelf::Sprite).flat_map(|group| group.items.iter()).all(|item| !item.label.starts_with("？？？"))
    );
    let mut stands = 0;
    let mut rendered = 0;
    let mut cgs = 0;
    let mut thumbnails = 0;
    let mut other = 0;
    let mut variations = std::collections::BTreeMap::new();
    for group in gallery.index() {
        for item in group.items {
            let selected = gallery.variants(&item.key);
            match group.shelf {
                Shelf::Sprite => {
                    stands += selected.len();
                    assert!(selected.iter().all(|(_, label)| label.contains(" · chara")));
                    let first = gallery.render(&item.key, &selected[0].0, &task)?.remove(0);
                    println!("STAND {} {}", item.label, selected.len());
                    assert_eq!(gallery.info(&item.key, &selected[0].0).unwrap().kind, "Utage Dicing");
                    first.check()?;
                    assert!(first.pixels.as_chunks::<4>().0.iter().any(|p| p[3] == 255));
                    if let Some((variant, _)) = selected.get(1) {
                        let after = gallery.render(&item.key, variant, &task)?.remove(0);
                        after.check()?;
                        assert!(first.pixels != after.pixels, "same pixels for {}", item.label);
                    }
                    for (variant, _) in selected.iter().skip(2) {
                        gallery.render(&item.key, variant, &task)?.remove(0).check()?;
                    }
                    rendered += 1;
                }
                Shelf::Cg => {
                    variations.insert(item.label.clone(), selected.len());
                    for (key, _) in selected {
                        cgs += 1;
                        let info = gallery.info(&item.key, &key).context("CG")?;
                        assert_eq!(info.kind, "JPEG");
                        assert!(info.layers[0].source.contains("fullinst"));
                        let frame = gallery.render(&item.key, &key, &task)?.remove(0);
                        assert_eq!((frame.width, frame.height), info.canvas);
                        assert!(frame.width >= 1280 && frame.height >= 720);
                    }
                }
                Shelf::Other => {
                    if group.name == "CG 缩略图" {
                        thumbnails += selected.len();
                    }
                    for (variant, label) in selected {
                        let frame = gallery.render(&item.key, &variant, &task).with_context(|| format!("{} / {label}", item.label))?.remove(0);
                        frame.check()?;
                        other += 1;
                    }
                }
            }
        }
    }
    println!("stand {stands}, rendered groups {rendered}; CG {cgs}; thumbs {thumbnails}; background {}; {:?}", gallery.backgrounds().len(), gallery.stats);
    assert_eq!((rendered, cgs, thumbnails, gallery.backgrounds().len()), (16, 13, 9, 37));
    assert_eq!(variations.get("ev03_01"), Some(&2));
    assert_eq!(variations.get("ev08_01"), Some(&3));
    assert_eq!((stands, other), (134, 212));
    assert_eq!(gallery.stats.errors, 0);
    let mut sprites = 0;
    let mut textures = 0;
    let mut clips = 0;
    for name in ["resources.assets", "sharedassets1.assets", "sharedassets2.assets", "sharedassets3.assets", "sharedassets4.assets"] {
        let path = data.join(name);
        let p = game.parsed(&path, 0)?;
        for (i, object) in p.ser.objects.iter().enumerate() {
            let ty = p.ser.type_of(object).context("builtin type")?;
            if !matches!(ty.class_id, 28 | 83 | 213) {
                continue;
            }
            let tree = vnab_unity::fallback_tree(&p.ser.unity_version, ty.class_id).context("builtin schema")?;
            let bytes = p.ser.object_bytes(&p.data, object)?;
            vnab_unity::read_object_exact(tree, bytes).with_context(|| format!("{name} PathID {} class {}", object.path_id, ty.class_id))?;
            let n = match ty.class_id {
                28 => &mut textures,
                83 => &mut clips,
                _ => &mut sprites,
            };
            if *n == 0 {
                let c = disk.load(&game.object_loc(&path, 0, i), &settings, &task)?;
                assert!(
                    if ty.class_id == 83 { matches!(c.body, Body::Audio(_)) } else { matches!(c.body, Body::Image(_)) },
                    "{name} class {} {:?}",
                    ty.class_id,
                    c.notes
                );
            }
            *n += 1;
        }
    }
    println!("stripped builtin schemas: Texture2D={textures}, Sprite={sprites}, AudioClip={clips}");
    assert!(sprites > 80 && textures > 130 && clips > 0);
    let ab = data.join("StreamingAssets/AdvMain/Windows/advmain.scenarios.asset");
    let node = game.parsed(&ab, 0)?;
    let mut books = 0;
    for (i, obj) in node.ser.objects.iter().enumerate() {
        if !node.ser.type_of(obj).and_then(|t| t.node.as_ref()).is_some_and(|t| t.children.iter().any(|c| c.name == "importGridList")) {
            continue;
        }
        let loc = game.object_loc(&ab, 0, i);
        let c = disk.load(&loc, &settings, &task)?;
        assert!(!loc.name().starts_with("PathID "), "{:?}", loc.name());
        assert!(matches!(&c.body,Body::Text{lines,..} if lines.len()>10 && lines[0].starts_with('[')));
        books += 1;
    }
    assert!(books >= 6);
    let sound = data.join("StreamingAssets/preinst/snd");
    for (name, expected) in [("bgm.awb", 6), ("se_strm.awb", 20), ("voice.awb", 201)] {
        let parent = Loc::Path(sound.join(name));
        assert!(disk.is_archive(&sound.join(name)));
        let waves = disk.children(&parent, &settings)?;
        assert_eq!(waves.len(), expected);
        // Decode only effects/voice in the smoke test; music indexing does not decode.
        if name != "bgm.awb" {
            for item in waves.iter().take(2).chain(waves.last()) {
                let c = disk.load(&item.loc, &settings, &task)?;
                let Body::Audio(a) = c.body else { anyhow::bail!("{}: {:?}", item.name, c.body) };
                assert!(a.frames() > 100 && a.rate > 8000);
                assert!(a.channels.iter().flatten().any(|v| v.is_finite() && v.abs() > 0.001));
                assert!(item.loc.read()?.starts_with(b"HCA\0"));
            }
        }
    }
    // Full-install banks are indexed too; walk nested voice banks rather than
    // only the top-level `snd` folder. Metadata parsing is cheap; decode only
    // representative HCA tracks after every bank has passed its bounds checks.
    let mut acbs = 0usize;
    let mut awbs = 0usize;
    let mut samples = Vec::new();
    for set in ["preinst", "fullinst"] {
        let root = data.join("StreamingAssets").join(set).join("snd");
        if !root.is_dir() {
            continue;
        }
        let mut dirs = vec![root];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir)? {
                let path = entry?.path();
                if path.is_dir() {
                    dirs.push(path);
                    continue;
                }
                if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("acb")) {
                    acbs += 1;
                    assert!(disk.is_archive(&path), "ACB not recognized: {path:?}");
                    let c = disk.load(&Loc::Path(path.clone()), &settings, &task)?;
                    assert!(matches!(c.body, Body::Text { .. }), "ACB not readable: {path:?}");
                    assert!(!disk.children(&Loc::Path(path), &settings)?.is_empty());
                } else if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("awb")) {
                    awbs += 1;
                    assert!(disk.is_archive(&path), "AWB not recognized: {path:?}");
                    let children = disk.children(&Loc::Path(path.clone()), &settings)?;
                    assert!(!children.is_empty(), "AWB has no entries: {path:?}");
                    let first = &children[0];
                    assert!(first.loc.read()?.starts_with(b"HCA\0"), "AWB first track is not HCA: {path:?}");
                    if first.tag.media == vnab_core::browse::Media::Audio {
                        samples.push(first.loc.clone());
                    }
                }
            }
        }
    }
    assert_eq!((acbs, awbs), (3047, 3046));
    for loc in samples.iter().take(2).chain(samples.last()) {
        let c = disk.load(loc, &settings, &task)?;
        let Body::Audio(a) = c.body else { anyhow::bail!("CRI HCA sample not decoded") };
        assert!(a.frames() > 100 && a.channels.iter().flatten().any(|v| v.abs() > 0.001));
    }
    let sheet = Loc::Path(sound.join("se_mem.acb"));
    let c = disk.load(&sheet, &settings, &task)?;
    let Body::Text { lines, .. } = c.body else { anyhow::bail!("ACB metadata") };
    assert!(lines.iter().any(|s| s.starts_with("CueNameTable · ")), "{lines:?}");
    let waves = disk.children(&sheet, &settings)?;
    assert!(!waves.is_empty());
    let c = disk.load(&waves[0].loc, &settings, &task)?;
    assert!(matches!(c.body, Body::Audio(_)));
    Ok(())
}

#[test]
#[ignore = "requires an installed Catboys Paradise (VNAB_CATBOYS); fully decodes every AWB track"]
fn catboys_all_awb_tracks_decode() -> Result<()> {
    use vnab_core::browse::{Loc, Media};

    let root = PathBuf::from(std::env::var("VNAB_CATBOYS")?);
    let data = data_dir(&root)?.context("Catboys Data")?;
    let game = UnityEngine.open(&root)?;
    let settings = EngineSettings::default();
    let task = Task::silent();
    let mut banks = 0;
    let mut tracks = 0;
    let mut later = 0;
    let mut decoded = 0;
    let mut silent = 0;
    let mut failures = Vec::new();
    for set in ["preinst", "fullinst"] {
        let mut dirs = vec![data.join("StreamingAssets").join(set).join("snd")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).with_context(|| dir.display().to_string())? {
                let entry = entry?;
                let path = entry.path();
                if entry.file_type()?.is_dir() {
                    dirs.push(path);
                    continue;
                }
                if !path.extension().is_some_and(|x| x.eq_ignore_ascii_case("awb")) {
                    continue;
                }
                banks += 1;
                let name = path.strip_prefix(&data)?.display();
                let waves = match game.children(&Loc::Path(path.clone()), &settings) {
                    Ok(waves) if !waves.is_empty() => waves,
                    Ok(_) => {
                        failures.push(format!("{name}: no track entries"));
                        continue;
                    }
                    Err(e) => {
                        failures.push(format!("{name}: {e:#}"));
                        continue;
                    }
                };
                if waves.len() > 1 {
                    println!("{name}: {} tracks ({} after first)", waves.len(), waves.len() - 1);
                }
                tracks += waves.len();
                later += waves.len() - 1;
                for wave in waves {
                    let result = (|| -> Result<bool> {
                        let content = game.load(&wave.loc, &settings, &task)?;
                        let audio = match content.body {
                            Body::Audio(audio) => audio,
                            Body::Text { lines, .. } => anyhow::bail!("{}", lines.join(" ")),
                            _ => anyhow::bail!("preview did not return audio"),
                        };
                        anyhow::ensure!(wave.tag.media == Media::Audio, "decoded track is not marked as audio");
                        anyhow::ensure!(audio.rate > 0 && audio.frames() > 0, "empty PCM output");
                        let mut nonzero = false;
                        for channel in &audio.channels {
                            anyhow::ensure!(channel.len() == audio.frames(), "unequal PCM channel lengths");
                            for &sample in channel {
                                anyhow::ensure!(sample.is_finite(), "non-finite PCM sample");
                                nonzero |= sample != 0.0;
                            }
                        }
                        Ok(!nonzero)
                    })();
                    match result {
                        Ok(is_silent) => {
                            decoded += 1;
                            silent += usize::from(is_silent);
                        }
                        Err(e) => failures.push(format!("{name} / {}: {e:#}", wave.name)),
                    }
                }
            }
        }
    }
    println!("AWB banks={banks}, tracks={tracks}, after first={later}, decoded={decoded}, silent={silent}, failures={}", failures.len());
    for failure in &failures {
        eprintln!("{failure}");
    }
    assert_eq!((banks, tracks, later), (3046, 3425, 379));
    assert!(failures.is_empty(), "one or more AWB banks or tracks could not be decoded");
    assert_eq!(decoded, tracks);
    Ok(())
}
