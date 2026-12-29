use super::*;
use anyhow::Result;
use vnab_core::Task;
fn game() -> Result<std::path::PathBuf> {
    Ok(std::env::var("VNAB_UE_GAME")?.into())
}
#[test]
#[ignore]
fn containers() -> Result<()> {
    let root = game()?;
    let base = root.join("PUKEY_GODDESS_SHOT_TRICK/Content/Paks/PUKEY_GODDESS_SHOT_TRICK-Windows");
    let p = archive::Archive::pak(&base.with_extension("pak"))?;
    let io = archive::Archive::toc(&base.with_extension("utoc"))?;
    assert_eq!((p.entries.len(), io.entries.len()), (4632, 5363));
    p.verify(&Task::silent())?;
    io.verify(&Task::silent())?;
    Ok(())
}

#[test]
#[ignore]
fn installed() -> Result<()> {
    use crate::assets::Asset;
    use anyhow::Context;
    use vnab_core::engine::{Game, Shelf};
    let task = Task::silent();
    let browser = game::Browser::new(&game()?, &task)?;
    let store = &browser.store;
    let now = std::time::Instant::now();
    let cat = browser.catalog(&task)?;
    let mut errors = 0;
    for key in store.files.keys().filter(|s| s.ends_with(".uasset") && !cat.assets.contains_key(*s)) {
        if errors < 6 {
            println!("BAD: {key}");
        }
        errors += 1;
    }
    let mut counts = [0; 9];
    for (key, a) in &cat.assets {
        counts[match a {
            Asset::Texture(t, _) => {
                if t.slices == 1 {
                    0
                } else {
                    1
                }
            }
            Asset::Sprite(_, _) => 2,
            Asset::Flip { .. } => 3,
            Asset::Clip(_) => 4,
            Asset::Pair(..) => 5,
            Asset::Movie(_) => 6,
            Asset::Text => 7,
            Asset::Script => 8,
            _ => continue,
        }] += 1;
        if let Some(media) = cat.movie_path(key)? {
            store.movie(media)?;
        }
    }
    println!("index {:?} errors={errors} counts={counts:?} texts={} commands={}", now.elapsed(), cat.translations.len(), cat.scenes.len());
    let lib = browser.gallery(&Default::default(), &task)?.context("no gallery")?;
    for s in Shelf::ALL {
        println!(
            "{s:?} {:?}",
            lib.index().iter().filter(|g| g.shelf == s).map(|g| (&g.name, g.items.iter().flat_map(|i| lib.variants(&i.key)).count())).collect::<Vec<_>>()
        );
    }
    assert_eq!(errors, 0);
    assert_eq!(cat.translations.len(), 1444);
    assert_eq!(counts, [1028, 7, 527, 74, 73, 10, 85, 17, 126]);
    Ok(())
}

#[test]
#[ignore]
fn render_installed() -> Result<()> {
    use crate::assets::Asset;
    use std::collections::HashSet;
    use vnab_core::{
        browse::{Body, Loc},
        engine::Game,
        engine::{Gallery, GalleryMedia, Shelf},
    };
    let task = Task::silent();
    let browser = game::Browser::new(&game()?, &task)?;
    let store = &browser.store;
    let cat = browser.catalog(&task)?;
    let lib = gallery::Library::new(store.clone(), cat.clone(), 2)?;
    let mut seen = HashSet::new();
    let mut cg_paths = HashSet::new();
    let mut counts = [0; 3];
    let mut mp4 = 0;
    let mut pairs = 0;
    for g in lib.index() {
        for item in g.items {
            for (v, _) in lib.variants(&item.key) {
                assert!(seen.insert(v.clone()));
                if g.shelf == Shelf::Cg {
                    let k = cat.assets.get_key_value(&v).ok_or_else(|| anyhow::anyhow!("no {v}"))?.0;
                    assert!(cg_paths.insert(cat.movie_path(k)?.unwrap_or(k)));
                }
                counts[Shelf::ALL.iter().position(|s| *s == g.shelf).unwrap_or_default()] += 1;
                match cat.item(&v)? {
                    Asset::Movie(_) | Asset::Clip(_) => {
                        let Some(GalleryMedia::Video(vnab_core::browse::MovieSource::Range { path, offset, len })) = lib.media(&item.key, &v, &task)? else {
                            anyhow::bail!("movie")
                        };
                        use std::io::{Read, Seek, SeekFrom};
                        let mut f = std::fs::File::open(path)?;
                        assert!(offset + len <= f.metadata()?.len());
                        f.seek(SeekFrom::Start(offset + 4))?;
                        let mut buf = [0; 4];
                        f.read_exact(&mut buf)?;
                        assert_eq!(&buf, b"ftyp");
                        mp4 += 1;
                    }
                    Asset::Pair(_, _) => {
                        assert_eq!(g.shelf, Shelf::Sprite);
                        let p = playback::render(store, &cat, &v, false, &task)?;
                        assert_eq!(lib.info(&item.key, &v).ok_or_else(|| anyhow::anyhow!("missing pair metadata"))?.frames, p.anim.steps.len());
                        assert!(p.anim.steps.iter().all(|s| s.ticks > 0 && s.frame.is_some_and(|i| i < p.frames.len())));
                        for f in &p.frames {
                            f.check()?
                        }
                        println!("pair {v}: {} frames, {} steps, {}x{}", p.frames.len(), p.anim.steps.len(), p.frames[0].width, p.frames[0].height);
                        pairs += 1;
                    }
                    Asset::Flip { .. } => {
                        let p = playback::render(store, &cat, &v, false, &task)?;
                        for f in &p.frames {
                            f.check()?
                        }
                    }
                    Asset::Texture(..) => {
                        let p = playback::render(store, &cat, &v, false, &task)?;
                        for f in &p.frames {
                            f.check()?
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    println!("gallery: {counts:?}, movie entries={mp4}, pairs={pairs}");
    assert_eq!(pairs, 10);
    assert_eq!(counts, [112, 52, 1653]);
    assert_eq!(cat.scenes.len(), 53);
    let mut targets = HashSet::new();
    for k in &cat.scenes {
        if k.ends_with("/MT_Comic_Movie.uasset") {
            let Asset::Object(class) = cat.item(k)? else { anyhow::bail!("expected media object") };
            println!("comic display target: {class}");
            assert!(!seen.contains(k));
            continue;
        }
        let path = cat.movie_path(k)?.unwrap_or(k);
        if !targets.insert(path) {
            assert!(path.ends_with("/T_PLAYER_BLOODVOMIT_A.mp4"));
        }
    }
    assert!(targets.insert(sequence::PUKE));
    assert_eq!(targets, cg_paths);
    assert_eq!(mp4, 147);
    let st = Default::default();
    let mut loc = Loc::Path(game()?);
    for name in ["Game", "Bacchus", "Text", "DA_LocalizeTextData_Event.uasset"] {
        loc = browser.children(&loc, &st)?.into_iter().find(|it| it.name == name).ok_or_else(|| anyhow::anyhow!("{name}"))?.loc;
    }
    let Body::Text { lines, .. } = browser.load(&loc, &st, &task)?.body else { anyhow::bail!("text") };
    assert_eq!(lines.len(), 200);
    Ok(())
}

#[test]
#[ignore]
fn movie_and_mouth() -> Result<()> {
    use crate::assets::Asset;
    use std::collections::HashSet;
    use vnab_core::scene::Request;
    let task = Task::silent();
    let browser = game::Browser::new(&game()?, &task)?;
    let store = &browser.store;
    let cat = browser.catalog(&task)?;
    let mut n = 0;
    let mut variants = HashSet::new();
    let mut videos = 0;
    for (key, a) in &cat.assets {
        if let Asset::Movie(_) = a {
            let f = playback::still(store, &cat, key, 128, &task)?;
            f.check()?;
            videos += 1;
        }
        if let Asset::Mouth(m) = a {
            variants.extend(m.textures.iter());
            let scene = m.scene(store, &cat)?;
            let first = scene.source.texture("0", &task)?.frame;
            first.check()?;
            let at = scene.source.sample(Request { time: (m.len() - 1) as f64 / scene.fps as f64 + 0.001, seed: 0, inputs: vec![] }, &task)?;
            let last = scene.source.texture(&at.draws[0].texture, &task)?.frame;
            last.check()?;
            let restart = scene.source.texture("0", &task)?.frame;
            assert!(first.pixels == restart.pixels, "restart {key}");
            if m.len() > 1 {
                assert!(first.pixels != last.pixels, "no change {key}");
            }
            n += 1;
        }
    }
    println!("mouth {n} patches {} movies {videos}", variants.len());
    assert_eq!((n, variants.len(), videos), (22, 24, 85));
    Ok(())
}

#[test]
#[ignore]
fn bulk_owners() -> Result<()> {
    use vnab_core::{browse::Body, engine::Game};
    let task = Task::silent();
    let browser = game::Browser::new(&game()?, &task)?;
    let store = &browser.store;
    let cat = browser.catalog(&task)?;
    let mut audio = 0;
    for (key, a) in &cat.assets {
        if matches!(a, assets::Asset::Sound) && key.starts_with("Bacchus/Audio/") {
            let data = store.get(key, usize::MAX)?;
            let pkg = zen::Package::parse(&data, &store.classes)?;
            let Body::Text { lines, .. } = cat.details(&pkg, &data)? else { anyhow::bail!("metadata") };
            audio += lines.iter().filter(|s| s.contains(" · BINKA · ")).count();
        }
    }
    let bulks: Vec<_> = store.files.keys().filter(|k| cat.bulk_texture(k).is_some()).collect();
    println!("SoundWave headers: {audio}; texture bulk files: {}", bulks.len());
    assert_eq!(audio, 891);
    let bulk = bulks.first().ok_or_else(|| anyhow::anyhow!("no texture bulk"))?;
    let parent = cat.bulk_texture(bulk).ok_or_else(|| anyhow::anyhow!("parent"))?;
    let mut loc = vnab_core::browse::Loc::Path(game()?);
    for name in std::iter::once("Game").chain(bulk.split('/')) {
        loc = browser.children(&loc, &Default::default())?.into_iter().find(|it| it.name == name).ok_or_else(|| anyhow::anyhow!("{name}"))?.loc;
    }
    let content = browser.load(&loc, &Default::default(), &task)?;
    assert!(content.info.contains(parent));
    assert!(matches!(content.body, Body::Image(_) | Body::Animation { .. }));
    assert_eq!(content.bytes.as_slice(), store.get(bulk, usize::MAX)?);
    Ok(())
}
#[test]
fn bounded_strings_and_paths() {
    for path in ["", "../up", "/abs", "a//b", "a/./b", "c:dir", "x\\file", "a\0b"] {
        assert!(read::safe(path).is_err());
    }
    assert!(read::safe("Bacchus/字幕/预览.uasset").is_ok());
    assert!(read::Reader(&[2, 0, 0, 0, b'a', b'b']).string().is_err());
    assert!(read::Reader(&[0, 0, 0, 128]).string().is_err());
    assert!(read::bytes(&[1], usize::MAX, 1).is_err());
    assert!(zen::Package::parse(&[0; 64], &Default::default()).is_err());
}
#[test]
#[ignore]
fn roots_and_png() -> Result<()> {
    use vnab_core::engine::{Gallery, Shelf};
    let root = game()?;
    let inner = root.join("PUKEY_GODDESS_SHOT_TRICK");
    let paks = inner.join("Content/Paks");
    for d in [&root, &inner, &inner.join("Content"), &paks] {
        assert_eq!(locate(d).as_ref(), Some(&paks));
    }
    let task = Task::silent();
    let browser = game::Browser::new(&root, &task)?;
    let cat = browser.catalog(&task)?;
    let lib = gallery::Library::new(browser.store.clone(), cat.clone(), 2)?;
    let mut items = vec![];
    for g in lib.index() {
        for i in g.items {
            for (key, _) in lib.variants(&i.key) {
                let info = lib.info(&i.key, &key).ok_or_else(|| anyhow::anyhow!("{key}"))?;
                assert_eq!(info.problem, None, "{key}");
                if key.ends_with("_Menu.uasset") {
                    assert_eq!(g.shelf, Shelf::Other);
                }
                if key.starts_with("Mouth/") {
                    assert_eq!(info.layers.len(), 2);
                }
                if matches!(cat.item(&key)?, assets::Asset::Pair(..)) && items.is_empty() {
                    items.push((i.key.clone(), key));
                }
            }
        }
    }
    let dir = std::env::temp_dir().join(format!("vnab-ue-png-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    assert_eq!(lib.export(&items, &dir, &task)?, 1);
    let png = std::fs::read_dir(&dir)?.next().transpose()?.ok_or_else(|| anyhow::anyhow!("no png"))?.path();
    let decoded = image::load_from_memory(&std::fs::read(&png)?)?.into_rgba8();
    let first = playback::still(&browser.store, &cat, &items[0].1, 0, &task)?;
    assert_eq!(decoded.dimensions(), (first.width, first.height));
    assert!(decoded.into_raw() == first.pixels);
    std::fs::remove_file(png)?;
    std::fs::remove_dir(dir)?;
    Ok(())
}

#[test]
#[ignore]
fn soundwave_streams() -> Result<()> {
    use anyhow::Context;
    use vnab_core::{
        browse::{Body, Loc, Media},
        engine::Game,
    };
    let task = Task::silent();
    let browser = game::Browser::new(&game()?, &task)?;
    let cat = browser.catalog(&task)?;
    let mut totals = [0; 3];
    let mut packet_count = 0;
    for (key, a) in &cat.assets {
        if !matches!(a, assets::Asset::Sound) {
            continue;
        }
        let data = browser.store.get(key, usize::MAX)?;
        let raw = browser.store.get(&key.replace(".uasset", ".ubulk"), usize::MAX)?;
        let pkg = zen::Package::parse(&data, &browser.store.classes)?;
        totals[0] += 1;
        for e in pkg.exports.iter().filter(|e| e.class == "SoundWave") {
            let t = binka::Track::parse(&pkg, e.data(&data)?, &raw).with_context(|| key.clone())?;
            totals[1] += 1;
            packet_count += t.samples.div_ceil(1920);
            if key.contains("/Voice/") || key.contains("/SE/") {
                let pcm = t.decode(&task).with_context(|| key.clone())?;
                assert_eq!(pcm.channels.len(), t.channels);
                assert!(pcm.channels.iter().all(|p| p.len() == t.samples && p.iter().all(|s| s.is_finite())));
                totals[2] += 1;
            }
            if key.ends_with("/ClickButton.uasset") {
                assert!(binka::Track::parse(&pkg, e.data(&data)?, &raw[..raw.len() - 1]).is_err());
                let mut corrupt = raw.clone();
                corrupt[15] = 1;
                assert!(binka::Track::parse(&pkg, e.data(&data)?, &corrupt).is_err());
            }
        }
    }
    println!("BINKA packages / tracks / decoded SE and voice: {totals:?}; {packet_count} packets");
    assert_eq!(totals, [890, 891, 854]);
    let mut loc = Loc::Path(game()?);
    for name in ["Game", "Bacchus", "Audio", "SE"] {
        loc = browser.children(&loc, &Default::default())?.into_iter().find(|i| i.name == name).context("SE")?.loc;
    }
    let files = browser.children(&loc, &Default::default())?;
    for stem in ["Footstep_Outside", "ClickButton", "T_PRERENDER_PAINFUL"] {
        let mut first = None;
        for ext in ["uasset", "ubulk"] {
            let entry = files.iter().find(|i| i.name == format!("{stem}.{ext}")).context("sound entry")?;
            assert_eq!(entry.tag.media, Media::Audio);
            let c = browser.load(&entry.loc, &Default::default(), &task)?;
            let Body::Audio(audio) = c.body else { anyhow::bail!("{stem} {}", c.info) };
            assert_eq!(entry.size, c.bytes.len() as u64);
            if let Some(before) = &first {
                assert!(&audio.channels == before)
            } else {
                first = Some(audio.channels.clone());
            }
        }
    }
    Ok(())
}

#[test]
#[ignore]
fn preview_coverage() -> Result<()> {
    use std::collections::{BTreeMap, HashSet};
    use vnab_core::{
        browse::{Body, ItemKind, Loc, Media},
        engine::Game,
    };
    let task = Task::silent();
    let root = game()?;
    let game = game::Browser::new(&root, &task)?;
    let cat = game.catalog(&task)?;
    let mut counts = BTreeMap::new();
    let mut classes = BTreeMap::new();
    let mut virtual_tiles = BTreeMap::<String, Vec<u8>>::new();
    let mut vt_pairs = 0;
    let mut mesh_entries = BTreeMap::new();
    let mut mesh_pairs = 0;
    let mut bad = vec![];
    let mut seen = HashSet::new();
    let settings = Default::default();
    let mut stack: Vec<_> = game.children(&Loc::Path(root), &settings)?.into_iter().filter(|i| matches!(i.kind, ItemKind::Archive)).collect();
    while let Some(item) = stack.pop() {
        assert!(seen.insert(item.loc.key()));
        if !matches!(item.kind, ItemKind::File) {
            stack.extend(game.children(&item.loc, &settings)?);
            continue;
        }
        let ext = item.name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        let name = item.loc.name();
        let body = if (name.contains("/Audio/BGM/") || name.contains("/Audio/ME/")) && cat.sound_owner(name.rsplit("Content/").next().unwrap_or("")).is_some() {
            "structure-tested"
        } else {
            let c = match game.load(&item.loc, &settings, &task) {
                Ok(c) => c,
                Err(e) => {
                    bad.push(format!("{name} {e:#}"));
                    continue;
                }
            };
            let (kind, media) = match &c.body {
                Body::Text { lines, .. } => {
                    if lines.is_empty() {
                        ("empty", Media::Data)
                    } else {
                        ("text", Media::Data)
                    }
                }
                Body::Mesh(m) => {
                    m.check()?;
                    assert_eq!(item.size, c.bytes.len() as u64);
                    assert!(matches!(c.merged.as_deref().map(|v| &v.body), Some(Body::Text { lines, .. }) if !lines.is_empty()));
                    let stem = name.rsplit_once('.').ok_or_else(|| anyhow::anyhow!("mesh name"))?.0;
                    if ext == "umap" {
                        assert!(m.scene);
                    } else if let Some((other_ext, other_mesh)) = mesh_entries.remove(stem) {
                        assert_ne!(ext, other_ext);
                        assert!(m == &other_mesh, "mesh source mismatch: {name}");
                        mesh_pairs += 1;
                    } else if ext == "ubulk" || game.store.files.contains_key(&format!("{}.ubulk", stem.rsplit("Content/").next().unwrap_or(stem))) {
                        mesh_entries.insert(stem.to_owned(), (ext.clone(), m.clone()));
                    }
                    ("mesh", Media::Data)
                }
                Body::Image(_) => ("image", Media::Image),
                Body::Animation { .. } => ("anim", Media::Image),
                Body::Video(_) => ("video", Media::Video),
                Body::Audio(_) => ("audio", Media::Audio),
                Body::Info(_) if matches!(ext.as_str(), "ufont" | "ttf") => {
                    let data = vnab_media::font::preview_bytes(&c.name, &c.bytes).ok_or_else(|| anyhow::anyhow!("font envelope: {name}"))?;
                    assert!(!vnab_media::font::read(data)?.faces.is_empty());
                    ("font", Media::Binary)
                }
                Body::Info(v) if v.is_empty() => ("raw", Media::Binary),
                _ => ("info", Media::Data),
            };
            if (matches!(item.tag.media, Media::Audio | Media::Image | Media::Video) && item.tag.media != media)
                || kind == "empty"
                || (matches!(ext.as_str(), "locres" | "locmeta" | "scriptobjects") && kind != "text")
            {
                bad.push(format!("{name} {} {kind} {:?}", c.info, c.notes));
            }
            if let Some(frames) = c.body.frames() {
                assert!(!frames.is_empty());
                for f in frames {
                    f.check()?
                }
            }
            if ext == "ubulk" && kind == "text" {
                assert!(c.info.starts_with("StaticMesh"), "{name}");
            }
            if ext == "svg"
                && let Body::Image(frames) = &c.body
            {
                assert!(frames[0].pixels.as_chunks::<4>().0.iter().any(|p| p[3] > 0), "{name}");
            }
            // Some materials have a _VT suffix too. Only Texture2D owns the tile.
            if item.name.ends_with("_VT.ubulk") || (item.name.ends_with("_VT.uasset") && zen::Package::parse(&c.bytes, &game.store.classes)?.has("Texture2D")) {
                let Some([f]) = c.body.frames() else { anyhow::bail!("{name} missing VT") };
                assert_eq!((f.width, f.height), (128, 128));
                let stem = name.rsplit_once('.').ok_or_else(|| anyhow::anyhow!("VT name"))?.0;
                if let Some(pixels) = virtual_tiles.remove(stem) {
                    assert!(pixels == f.pixels, "VT source mismatch: {name}");
                    vt_pairs += 1;
                } else {
                    virtual_tiles.insert(stem.to_string(), f.pixels.clone());
                }
            }
            kind
        };
        *counts.entry((ext, body)).or_insert(0) += 1;
    }
    for asset in cat.assets.values() {
        if let assets::Asset::Object(class) = asset {
            *classes.entry(class.split(" · ").next().unwrap_or("").to_owned()).or_insert(0) += 1;
        }
    }
    println!("coverage {counts:?}");
    let mut classes: Vec<_> = classes.into_iter().collect();
    classes.sort_by_key(|a| std::cmp::Reverse(a.1));
    println!("objects {:?}", &classes[..classes.len().min(44)]);
    println!("failed {} {:?}", bad.len(), &bad[..bad.len().min(5)]);
    assert!(bad.is_empty());
    assert_eq!(counts.values().sum::<usize>(), 9996);
    assert_eq!(vt_pairs, 6);
    assert_eq!(mesh_pairs, 10);
    assert!(mesh_entries.values().all(|(ext, _)| ext == "uasset"));
    assert!(virtual_tiles.is_empty());
    for (ext, kind, n) in [
        ("svg", "image", 345),
        ("locres", "text", 49),
        ("locmeta", "text", 4),
        ("ufont", "font", 31),
        ("ttf", "font", 15),
        ("ubulk", "image", 254),
        ("ubulk", "mesh", 10),
        ("uasset", "mesh", 170),
        ("ubulk", "audio", 861),
        ("uasset", "image", 1641),
    ] {
        assert_eq!(counts.get(&(ext.to_string(), kind)), Some(&n), "{ext}/{kind}");
    }
    Ok(())
}
#[test]
#[ignore]
fn mounted_game_files() -> Result<()> {
    use anyhow::Context;
    use vnab_core::{
        browse::{ItemKind, Loc},
        engine::Game,
    };
    let root = game()?;
    let task = Task::silent();
    let game = game::Browser::new(&root, &task)?;
    let settings = Default::default();
    assert!(game.children(&Loc::Path(root.join("Engine")), &settings)?.is_empty());
    let mut stack = vec![game.children(&Loc::Path(root), &settings)?.into_iter().find(|i| i.name == "Game").context("Game mount")?];
    let mut seen = std::collections::HashSet::new();
    let catalog = game.catalog(&task)?;
    let mut models = [0; 2];
    while let Some(item) = stack.pop() {
        if !matches!(item.kind, ItemKind::File) {
            stack.extend(game.children(&item.loc, &settings)?);
            continue;
        }
        let path = item.loc.name().replace('\\', "/");
        let key = path.split_once("/Game/").context("project root")?.1;
        let (_, entry) = game.store.files.get(key).context("project entry")?;
        assert!(seen.insert(key.to_owned()));
        assert_eq!(entry.size as u64, item.size);
        if key.ends_with("/LV_Sandbox_MainGame.umap") {
            let c = game.load(&item.loc, &settings, &task)?;
            let vnab_core::browse::Body::Mesh(m) = &c.body else { anyhow::bail!("main map missing from Game mount: {:?}", c.notes) };
            assert!(m.scene);
            assert_eq!((m.faces.len(), m.textures.len()), (1_176_012, 80));
            assert_eq!(c.bytes.len(), entry.size);
        }
        let Some((stem, ext @ ("uasset" | "ubulk"))) = key.rsplit_once('.') else { continue };
        let owner = format!("{stem}.uasset");
        if matches!(catalog.assets.get(&owner), Some(assets::Asset::Object(s)) if s.split(" · ").any(|v| v == "StaticMesh")) {
            let c = game.load(&item.loc, &settings, &task)?;
            let vnab_core::browse::Body::Mesh(model) = c.body else { anyhow::bail!("missing Game/{key}: {:?}", c.notes) };
            model.check()?;
            assert_eq!(entry.size, c.bytes.len());
            models[usize::from(ext == "ubulk")] += 1;
            if key.ends_with("SM_Sofa01.uasset") {
                println!("model example: Game/{key}");
            }
        }
    }
    println!("mounted models {models:?}");
    assert_eq!(models, [89, 10]);
    assert_eq!(seen.len(), game.store.files.len());
    println!("Game mount: {} files", seen.len());
    Ok(())
}

#[test]
#[ignore]
fn static_meshes() -> Result<()> {
    use anyhow::Context;
    use vnab_core::browse::mesh::Camera;
    let task = Task::silent();
    let store = game::Store::open(&game()?, &task)?;
    let mut counts = [0; 4];
    let mut bad = vec![];
    for a in &store.archives {
        for (key, &e) in &a.entries {
            if !key.ends_with(".uasset") {
                continue;
            }
            let x = a.get(e, usize::MAX)?;
            let pkg = zen::Package::parse(&x, &store.classes)?;
            if pkg.has("SkeletalMesh") {
                counts[3] += 1;
            }
            let Ok(z) = pkg.export("StaticMesh") else { continue };
            let data = z.data(&x)?;
            let m = match mesh::parse(data, &task) {
                Ok(m) => m,
                Err(err) => {
                    bad.push(format!("{key}: {err:#}"));
                    continue;
                }
            };
            counts[0] += 1;
            if store.files.contains_key(key.split_once("/Content/").context("mount")?.1) {
                counts[1] += 1;
            }
            if a.entries.contains_key(&key.replace(".uasset", ".ubulk")) {
                counts[2] += 1;
            }
            for wire in [false, true] {
                let f = m.draw(Camera { wire, ..Camera::default() }, 256)?;
                f.check()?;
                if !f.pixels.as_chunks::<4>().0.iter().any(|p| p[3] > 0) {
                    bad.push(format!("{key}: blank"));
                }
            }
            if key.ends_with("/BasicShapes/Plane.uasset") {
                assert_eq!((m.vertices.len(), m.faces.len()), (4, 2));
                let obj = String::from_utf8(m.obj(&task)?)?;
                assert_eq!(obj.lines().filter(|s| s.starts_with("f ")).count(), 2);
                assert!(mesh::parse(&data[..300], &task).is_err());
            }
        }
    }
    println!("meshes {counts:?}; {} failed: {:?}", bad.len(), &bad[..bad.len().min(7)]);
    assert!(bad.is_empty());
    assert_eq!(counts, [170, 89, 10, 0]);
    Ok(())
}

#[test]
#[ignore]
fn installed_levels() -> Result<()> {
    use vnab_core::browse::{Body, Content, mesh::Camera};
    let task = Task::silent();
    let store = game::Store::open(&game()?, &task)?;
    let mut total = [0usize; 5];
    for a in &store.archives {
        for (key, &entry) in &a.entries {
            if !key.ends_with(".umap") {
                continue;
            }
            total[0] += 1;
            let bytes = a.get(entry, usize::MAX)?;
            let p = zen::Package::parse(&bytes, &store.classes)?;
            let mut c = Content {
                key: key.clone(),
                name: key.clone(),
                bytes: Default::default(),
                info: String::new(),
                notes: vec![],
                body: Body::text(vec![], None),
                edit: None,
                merged: None,
                diff: None,
                inspect: None,
            };
            level::attach_mode(&mut c, &store, &p, &bytes, Default::default(), &task)?;
            println!("{}: {} {:?}", key.rsplit('/').next().unwrap(), c.info, c.notes);
            if let Body::Mesh(m) = &c.body {
                total[1] += 1;
                let cam = Camera::default();
                let img = m.draw(cam, 256)?;
                img.check()?;
                assert!(img.pixels.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
                if key.ends_with("/LV_Sandbox_MainGame.umap") {
                    assert!(m.scene && m.textures.len() >= 75 && m.faces.len() > 1_100_000);
                    assert!(!c.notes.iter().any(|s| s.contains("Failed:") && !s.ends_with("Failed: 0")));
                    let now = std::time::Instant::now();
                    m.draw(cam, 1024)?;
                    m.draw(Camera { zoom: 2., yaw: cam.yaw + 0.8, cut: 0.25, ..cam }, 448)?;
                    println!("main: {} vertices, {} bytes, {:?}", m.vertices.len(), m.byte_size(), now.elapsed());
                    let cut = m.draw(Camera { cut: 0.5, ..cam }, 256)?;
                    assert!(cut.pixels != img.pixels);
                }
                if let Body::Text { lines, .. } = &c.merged.as_ref().unwrap().body {
                    for line in lines.iter().filter(|l| l.starts_with('#') && l.contains(": ")).take(6) {
                        println!("diag {line}");
                    }
                }
            }
        }
    }
    let mut palette = material::Palette::default();
    for key in store.files.keys().filter(|k| k.ends_with(".uasset")) {
        let bytes = store.get(key, 4096)?;
        let Ok(p) = zen::Package::parse(&bytes, &store.classes) else { continue };
        if !p.has("StaticMesh") {
            continue;
        }
        total[2] += 1;
        let full = store.get(key, usize::MAX)?;
        let d = p.export("StaticMesh")?.data(&full)?;
        let mut target = mesh::parse(d, &task)?;
        target.scene = true;
        let slots = material::sections(&p, d, mesh::lod_start(d)?, target.faces.len())?;
        palette.assign(&store, &mut target, &slots, &[], 0, &task)?;
        if target.sections.iter().any(|s| s.texture.is_some()) {
            total[3] += 1;
        }
        if key.ends_with("SM_Sofa01.uasset") {
            assert!(palette.textures[target.sections[0].texture.unwrap() as usize].name.ends_with("T_Sofa01_C.uasset"));
        }
    }
    total[4] = palette.textures.len();
    println!("levels {:?} errors {:?}", total, palette.errors);
    assert_eq!(&total[..4], &[22, 13, 89, 61]);
    assert!(palette.errors.is_empty(), "{:?}", palette.errors);
    Ok(())
}

#[test]
#[ignore]
fn level_modes_and_mesh_cameras() -> Result<()> {
    use crate::scene_mode::Mode;
    use vnab_core::browse::{Body, Content, mesh::Camera};
    let task = Task::silent();
    let s = game::Store::open(&game()?, &task)?;
    let name = "LV_Sandbox_MainGame.umap";
    let key = format!("Bacchus/Maps/Sandbox/MainGame/{name}");
    let x = s.get(&key, 8 << 20)?;
    let p = zen::Package::parse(&x, &s.classes)?;
    let modes = [
        (Mode::Base, 5, "", "MainGame_Light_"),
        (Mode::Main, 7, "MainGame_Light_MainGame.umap", "MainGame_Light_Search.umap"),
        (Mode::SearchWin, 8, "MainGame_Fog_Seach_Win.umap", "MainGame_Fog_Seach_Lose.umap"),
        (Mode::SearchLose, 8, "MainGame_Fog_Seach_Lose.umap", "MainGame_Fog_Seach_Win.umap"),
        (Mode::Event, 7, "MainGame_Fog_Event000.umap", "Opening_Prop.umap"),
        (Mode::Opening, 3, "Opening_Env.umap", "MainGame_Env.umap"),
    ];
    let mut win = None;
    for (mode, n, yes, no) in modes {
        let mut c = Content {
            key: key.clone(),
            name: name.into(),
            bytes: Default::default(),
            info: String::new(),
            notes: vec![],
            body: Body::text(vec![], None),
            edit: None,
            merged: None,
            diff: None,
            inspect: None,
        };
        level::attach_mode(&mut c, &s, &p, &x, mode, &task)?;
        println!("mode {}: {} {:?}", mode.label(), c.info, c.notes);
        let Body::Mesh(m) = &c.body else { anyhow::bail!("missing {}", mode.label()) };
        let Some(Body::Text { lines, .. }) = c.merged.as_deref().map(|a| &a.body) else { anyhow::bail!("missing diagnostics") };
        let active: Vec<_> = lines.iter().filter(|l| l.starts_with("[+]")).collect();
        assert_eq!(active.len(), n, "{:?}", active);
        assert!(yes.is_empty() || active.iter().any(|s| s.ends_with(yes)));
        assert!(active.iter().all(|s| !s.contains(no) && !s.contains("_Backup")));
        assert!(c.notes.iter().all(|s| !s.contains("Failed:") || s.ends_with("Failed: 0")));
        assert_eq!(m.layout.as_ref().map(|l| l.selected.as_str()), Some(mode.value()));
        let issues = lines.iter().filter(|l| l.starts_with("Environment #")).collect::<Vec<_>>();
        println!("Environment {} lights {:?} issues {issues:?}", m.environment.lights.len(), m.environment.fog);
        assert!(issues.is_empty());
        let (lights, fog) = match mode {
            Mode::Base => (0, None),
            Mode::Main => (8, Some(57.65209)),
            Mode::SearchWin => (15, Some(40.)),
            Mode::SearchLose => (15, Some(-497.)),
            Mode::Event => (15, Some(40.)),
            Mode::Opening => (14, None),
            Mode::Cinematic => unreachable!(),
        };
        let candles = if mode == Mode::Opening { 0 } else { 3 };
        assert_eq!(m.environment.lights.len(), lights + candles);
        if candles > 0 {
            assert_eq!(m.environment.lights.iter().filter(|l| l.radius == Some(100.) && l.power == 500. && l.position[0] < -1000.).count(), 3);
        }
        assert_eq!(m.environment.fog.is_some(), fog.is_some());
        if let Some(z) = fog {
            assert!((m.environment.fog.as_ref().unwrap().height - z).abs() < 0.01);
            let lit = m.draw_viewpoint(0, Camera::default(), 256)?;
            let raw = m.draw_viewpoint(0, Camera { lighting: false, ..Default::default() }, 256)?;
            assert!(lit.pixels != raw.pixels);
            if mode == Mode::SearchWin {
                win = Some((lit.pixels, raw.pixels));
            } else if mode == Mode::SearchLose {
                let (success, baseline) = win.take().unwrap();
                assert!(success != lit.pixels && baseline == raw.pixels, "win/lose fog isolation");
            }
        }
        if mode == Mode::Base {
            use vnab_core::browse::mesh::Surface;
            assert!(m.sections.iter().filter(|s| s.surface == Surface::Proxy).count() >= 2);
            assert!(m.sections.iter().any(|s| matches!(s.surface, Surface::Blend { opacity: 89, additive: false, .. })));
            let mut first_pixels = None;
            for l in lines.iter().filter(|l| l.starts_with("Camera")) {
                println!("{l}");
            }
            assert_eq!(m.viewpoints.len(), 6);
            for (i, v) in m.viewpoints.iter().enumerate() {
                assert_eq!(v.fov, 80.);
                let img = m.draw_viewpoint(i, Camera::default(), 1024)?;
                img.check()?;
                if i == 0
                    && let Some(path) = std::env::var_os("VNAB_UE_CAMERA_CHECK")
                {
                    image::save_buffer(path, &img.pixels, img.width, img.height, image::ColorType::Rgba8)?;
                }
                let area = img.pixels.as_chunks::<4>().0.iter().filter(|p| p[3] != 0).count();
                println!("view {i}: {} {area} pixels", v.name);
                assert!(area > 100);
                let colors = img.pixels.as_chunks::<4>().0.iter().step_by(37).copied().collect::<std::collections::HashSet<_>>();
                println!("view {i}: {} sampled colors", colors.len());
                assert!(colors.len() > 16, "flat camera {}", v.name);
                if let Some(p) = &first_pixels {
                    assert!(p != &img.pixels, "same output for {}", v.name);
                } else {
                    first_pixels = Some(img.pixels);
                }
            }
        }
    }
    Ok(())
}

#[test]
#[ignore]
fn stage_sequences() -> Result<()> {
    use vnab_core::{
        browse::{Body, Loc},
        engine::{GalleryMedia, Game, Shelf},
    };
    let task = Task::silent();
    let browser = game::Browser::new(&game()?, &task)?;
    let cat = browser.catalog(&task)?;
    let mut scripts = 0;
    for (k, a) in &cat.assets {
        if matches!(a, assets::Asset::Script) {
            let x = browser.store.get(k, 16 << 20)?;
            let p = zen::Package::parse(&x, &browser.store.classes)?;
            let src = timeline::script(p.export("CBS_ScriptAsset")?.data(&x)?)?;
            assert!(!src.contains('\0'), "{k}");
            scripts += 1;
        }
    }
    assert_eq!(scripts, 126);
    let mut candle_frame = None;
    for (path, n) in [
        ("Game/Bacchus/Art/LevelSequence/LS_GlassShuffle.uasset", 35),
        ("Game/Bacchus/Art/LevelSequence/LS_PukePlayer.uasset", 300),
        ("Game/Bacchus/Gameplay/MainGame/State/GA_MainGameState_ShuffleDrinksOnBoard.uasset", 35),
        ("Game/Bacchus/EventScript/Search/CS_Search_StartFromLose.uasset", 300),
    ] {
        let mut st = vnab_core::browse::EngineSettings::default();
        if path.contains("/EventScript/") {
            st.insert("sequence_remaining_lp".into(), "0".into());
        }
        let mut loc = Loc::Path(game()?);
        for name in path.split('/') {
            loc = browser.children(&loc, &st)?.into_iter().find(|it| it.name == name).ok_or_else(|| anyhow::anyhow!("{name}"))?.loc;
        }
        let now = std::time::Instant::now();
        let c = browser.load(&loc, &st, &task)?;
        let Body::Animation { frames, anim } = c.body else { anyhow::bail!("{path}: {:?}", c.notes) };
        println!("{path}: {} frames, {:?}, {}", frames.len(), now.elapsed(), c.info);
        assert_eq!(anim.steps.len(), n);
        assert!(!anim.looping && frames.len() > 10);
        let audio = anim.audio.as_ref().ok_or_else(|| anyhow::anyhow!("missing {path} sound: {:?}", c.notes))?;
        assert_eq!((audio.rate, audio.channels.len(), audio.frames()), (48000, 2, if n == 300 { 480000 } else { 56000 }));
        let lane = &audio.channels[0];
        let start = if n == 300 { 99200 } else { 33600 };
        assert!(lane[..start].iter().all(|&x| x == 0.));
        assert!(lane[start..].iter().any(|&x| x.abs() > 0.001));
        if n == 300 {
            assert!(lane[295192..304800].iter().all(|&x| x == 0.), "audio leaked outside the section");
            assert!(lane[304800..].iter().any(|&x| x.abs() > 0.001), "missing candle SFX");
        }
        assert_eq!(anim.steps.iter().map(|s| s.ticks).sum::<u32>(), if n == 35 { 28000 } else { 240000 });
        for step in &anim.steps {
            frames[step.frame.unwrap()].check()?
        }
        let Some(Body::Text { lines, .. }) = c.merged.as_deref().map(|m| &m.body) else { anyhow::bail!("no event listing") };
        assert!(lines.iter().any(|l| l.contains("→ SequenceEvent")));
        if n == 35 {
            assert!(lines.iter().any(|l| l.starts_with("SE · 0.7000 s") && l.ends_with("/PutGlass.uasset")));
            assert!(lines.iter().any(|l| l.starts_with("SE · 0.7625 s") && l.ends_with("/PutGlass.uasset")));
        }
        let at = |i: usize| &frames[anim.steps[i].frame.unwrap()].pixels;
        if path.contains("/Art/") {
            let key = path.strip_prefix("Game/").unwrap();
            let lib = browser.gallery(&st, &task)?.unwrap();
            let info = lib.info(key, key).unwrap();
            assert_eq!(info.frames, n);
            let thumb = lib.thumb(key, key, 128)?.unwrap();
            assert_eq!(thumb.width, 128);
            let poster = lib.render(key, key, &task)?;
            assert_eq!(poster.len(), 1);
            assert!(&poster[0].pixels == at(if n == 300 { 225 } else { 4 }));
            assert_eq!((poster[0].width, poster[0].height), info.canvas);
            let shelf = if n == 300 { Shelf::Cg } else { Shelf::Other };
            let mut listed = 0;
            for group in lib.index() {
                for item in group.items {
                    if lib.variants(&item.key).iter().any(|(v, _)| v == key) {
                        assert_eq!(group.shelf, shelf);
                        listed += 1;
                    }
                }
            }
            assert_eq!(listed, 1);
            let Some(GalleryMedia::Animation { frames: gf, anim: ga }) = lib.media(key, key, &task)? else { anyhow::bail!("not a gallery animation: {key}") };
            assert_eq!(ga.ticks_per_second, anim.ticks_per_second);
            assert_eq!(ga.steps.len(), anim.steps.len());
            assert_eq!(ga.looping, anim.looping);
            assert_eq!(ga.audio.as_ref().unwrap().channels, audio.channels);
            for (i, step) in ga.steps.iter().enumerate() {
                assert_eq!(step.ticks, anim.steps[i].ticks);
                assert_eq!(&gf[step.frame.unwrap()].pixels, at(i), "playback mismatch: {key} #{i}");
            }
        }
        if let Some(dir) = std::env::var_os("VNAB_STAGE_CHECK")
            && path.contains("/Art/")
        {
            for i in if n == 300 { [30, 190, 225] } else { [4, 13, 28] } {
                let f = &frames[anim.steps[i].frame.unwrap()];
                image::save_buffer(std::path::PathBuf::from(&dir).join(format!("stage{n}_{i}.png")), &f.pixels, f.width, f.height, image::ColorType::Rgba8)?;
            }
        }
        if n == 300 {
            if let Some((before, after)) = candle_frame {
                assert!(&before == at(185) && &after != at(220), "candle event did not affect the image");
            }
            candle_frame = Some((at(185).clone(), at(220).clone()));
            assert!(at(0) == at(100) && at(0) != at(30) && at(30) != at(230));
            assert!(lines.iter().any(|l| l.contains("#152400")));
            assert_eq!(lines.iter().filter(|l| l.contains("BP_CameraShake_CameraHand.uasset ×")).count(), 7);
            assert!(at(220).as_chunks::<4>().0.iter().collect::<std::collections::HashSet<_>>().len() > 60);
        } else {
            assert!(at(5) != at(12));
            assert!(lines.iter().any(|l| l.contains("PlaySE_ShuffleGlass: Blueprint returns without playing sound")));
        }
    }
    Ok(())
}

#[test]
#[ignore]
fn stage_blueprints() -> Result<()> {
    let store = game::Store::open(&game()?, &Task::silent())?;
    let mut templates = 0;
    let mut events = 0;
    for k in store.files.keys().filter(|k| k.starts_with("Bacchus/Gameplay/") && k.ends_with(".uasset")) {
        let x = store.get(k, 64 << 20)?;
        let p = zen::Package::parse(&x, &store.classes)?;
        if p.has("TimelineTemplate") {
            let lines = blueprint::describe(&p, &x).map_err(|err| anyhow::anyhow!("{k}: {err:#}"))?;
            let n = lines.iter().filter(|l| l.starts_with("Timeline · ")).count();
            assert_eq!(n, lines.iter().filter(|l| l.contains("__UpdateFunc → ") && l.ends_with("__FinishedFunc")).count());
            templates += n;
            events += lines.iter().filter(|s| s.starts_with("    Event · ")).count();
        }
    }
    assert_eq!((templates, events), (18, 3));
    Ok(())
}
