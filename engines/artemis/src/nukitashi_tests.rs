//! Opt-in compatibility audit; installed game stays read-only.
use super::*;
use std::{collections::BTreeMap, path::PathBuf};
#[test]
#[ignore = "requires VNAB_NUKITASHI_GAME and VNAB_NUKITASHI_OUT"]
fn nukitashi_inspect_definitions() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_NUKITASHI_GAME").ok_or_else(|| anyhow::anyhow!("VNAB_NUKITASHI_GAME"))?);
    let out = PathBuf::from(std::env::var_os("VNAB_NUKITASHI_OUT").ok_or_else(|| anyhow::anyhow!("VNAB_NUKITASHI_OUT"))?);
    std::fs::create_dir_all(&out)?;
    let task = Task::silent();
    let catalog = crate::catalog::Catalog::open(&root, &task)?;
    let mut names: Vec<_> = catalog.names().map(str::to_owned).collect();
    names.sort();
    let mut modes = BTreeMap::new();
    let mut ipt = 0;
    let mut text = 0;
    for name in names {
        let ext = crate::game::extension(&name);
        if !matches!(ext.as_str(), "lua" | "tbl" | "ipt" | "ast" | "ini" | "iet" | "csv") {
            continue;
        }
        let data = catalog.read(&name, &task)?;
        if ext == "ipt" {
            ipt += 1;
            *modes.entry(crate::ipt::is_image(&data)).or_insert(0usize) += 1;
        }
        let path = out.join("definitions").join(&name);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, &data)?;
        text += 1;
    }
    println!("NUKITASHI packs={} text={text} ipt={ipt} recognized={modes:?}", catalog.packs.len());
    match crate::gallery::Library::from_catalog(std::sync::Arc::new(catalog), &task) {
        Ok(lib) => {
            use vnab_core::engine::Gallery;
            for g in lib.index() {
                println!("SHELF {:?} {} {}", g.shelf, g.name, g.items.len());
            }
        }
        Err(e) => println!("GALLERY_ERROR {e:#}"),
    }
    Ok(())
}

#[test]
#[ignore = "requires VNAB_NUKITASHI_GAME; all compositions and individual sprite choices, in-memory only"]
fn nukitashi_composition_audit() -> Result<()> {
    use vnab_core::engine::{Gallery, Shelf};
    let task = Task::silent();
    let root = PathBuf::from(std::env::var_os("VNAB_NUKITASHI_GAME").ok_or_else(|| anyhow::anyhow!("VNAB_NUKITASHI_GAME"))?);
    let start = std::time::Instant::now();
    let catalog = std::sync::Arc::new(crate::catalog::Catalog::open(&root, &task)?);
    let sprites = crate::sprites::Sprites::load(&catalog, &task)?;
    for p in &sprites.problems {
        println!("SPRITE_PROBLEM {p}");
    }
    // Installed release retains one trial-script reference absent from every volume.
    // Keep it visible as a diagnosed missing input, never substitute another body.
    let expected = "script/01_ex_taiken1.ast: PFS member not found: image/fg/hinami_02l/hinami_02l_00004.png";
    anyhow::ensure!(sprites.problems.iter().all(|p| p == expected), "unexpected sprite declaration failures");
    println!("SPRITE_RECORDS {}", sprites.records);
    let cg = crate::gallery::declared_cg(&catalog, &task)?.ok_or_else(|| anyhow::anyhow!("CG declarations missing"))?;
    for p in &cg.missing {
        println!("CG_MISSING {p}");
    }
    println!("CG sets={} resources={} missing={}", cg.sets, cg.resources.len(), cg.missing.len());
    anyhow::ensure!(cg.missing.len() == 16, "installed declaration gap changed; investigate missing CG sources");
    let lib = crate::gallery::Library::from_catalog(catalog.clone(), &task)?;
    println!("GALLERY_READY {:?}", start.elapsed());
    let mut failures = Vec::new();
    let mut names: Vec<_> = catalog.names().filter(|n| n.ends_with(".ipt") || n.ends_with(".png")).map(str::to_owned).collect();
    names.extend(cg.resources.into_iter().filter(|n| !n.ends_with(".ipt")));
    names.sort();
    names.dedup();
    let mut frames = 0;
    for (i, name) in names.iter().enumerate() {
        match catalog.render(name, &task) {
            Ok(v) => {
                for f in &v {
                    f.check()?;
                }
                anyhow::ensure!(!v.is_empty(), "empty image {name}");
                frames += v.len();
            }
            Err(e) => {
                println!("COMPOSITION_FAIL {name}: {e:#}");
                failures.push(name.clone());
            }
        }
        if i % 100 == 0 {
            println!("COMPOSITION {i}/{} {:?}", names.len(), start.elapsed());
        }
    }
    let mut bodies = 0;
    let mut selections = 0;
    for g in lib.index().into_iter().filter(|g| g.shelf == Shelf::Sprite) {
        for item in g.items {
            bodies += 1;
            let facets = lib.facets(&item.key);
            let mut saved = BTreeMap::new();
            let mut seen = std::collections::BTreeSet::new();
            // Each alternative is selected alone against the first actual script command.
            // This exercises every source without materializing a Cartesian product.
            for option in std::iter::once(None).chain(facets.iter().flat_map(|(key, _, choices)| choices.iter().map(move |(n, _)| Some((key, n))))) {
                saved.clear();
                if let Some((key, n)) = option {
                    saved.insert(key.clone(), n.clone());
                }
                let variants = lib.variants_with(&item.key, &saved);
                anyhow::ensure!(variants.len() == 1, "sprite has no current selection");
                let variant = &variants[0].0;
                if !seen.insert(variant.clone()) {
                    continue;
                }
                let result = (|| -> Result<()> {
                    let rendered = lib.render(&item.key, variant, &task)?;
                    anyhow::ensure!(rendered.len() == 1, "unexpected sprite frame count");
                    rendered[0].check()?;
                    let info = lib.info(&item.key, variant).ok_or_else(|| anyhow::anyhow!("sprite info missing"))?;
                    anyhow::ensure!(info.canvas == (rendered[0].width, rendered[0].height), "sprite metadata/render size mismatch");
                    Ok(())
                })();
                if let Err(e) = result {
                    println!("SPRITE_FAIL {} {variant}: {e:#}", item.label);
                    failures.push(format!("{} {variant}", item.key));
                }
                selections += 1;
            }
        }
        println!("SPRITES {} bodies={bodies} selections={selections} {:?}", g.name, start.elapsed());
    }
    println!(
        "AUDIT_DONE compositions={} frames={frames} bodies={bodies} selections={selections} failures={} elapsed={:?}",
        names.len(),
        failures.len(),
        start.elapsed()
    );
    failures.sort();
    anyhow::ensure!(
        bodies > 0 && selections > bodies && failures == ["image/cg/kcg10/kcg1002.ipt", "image/cg/kcg11/kcg1102.ipt"],
        "unexpected composition failures: {failures:?}"
    );
    Ok(())
}

#[test]
#[ignore = "requires VNAB_NUKITASHI_GAME and workspace media DLL; stream decoding and seek, no device playback"]
fn nukitashi_streaming_audit() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_NUKITASHI_GAME").ok_or_else(|| anyhow::anyhow!("VNAB_NUKITASHI_GAME"))?);
    streaming_audit(&root, 32)
}
pub(super) fn streaming_audit(root: &std::path::Path, expected_movies: usize) -> Result<()> {
    use vnab_core::browse::{Body, EngineSettings, Loc};
    use vnab_media::video::{Decoder, Item};
    let task = Task::silent();
    let catalog = crate::catalog::Catalog::open(root, &task)?;
    let browser = crate::game::Browser::new(root);
    let mut sources = Vec::new();
    for entry in std::fs::read_dir(root.join("movie"))? {
        let p = entry?.path();
        if p.extension().is_some_and(|e| e == "dat") {
            let content = browser.load(&Loc::Path(p.clone()), &EngineSettings::default(), &task)?;
            anyhow::ensure!(content.bytes.is_empty(), "movie was buffered entirely");
            let Body::Video(source) = content.body else { anyhow::bail!("ASF DAT not recognized") };
            sources.push((p.file_name().unwrap().to_string_lossy().into_owned(), source));
        }
    }
    for name in catalog.names().filter(|n| n.ends_with(".ogv")) {
        let m = catalog.resolve(name)?;
        sources.push((name.to_owned(), vnab_core::browse::MovieSource::Open(std::sync::Arc::new(move || Ok(Box::new(m.stream()?))))));
    }
    sources.sort_by(|a, b| a.0.cmp(&b.0));
    anyhow::ensure!(sources.len() == expected_movies, "expected {expected_movies} streaming movies");
    for (name, source) in sources {
        let mut decoder = Decoder::open(vnab_media::video::open_source(&source)?, 48000, 2)?;
        let start = std::time::Instant::now();
        let (mut frames, mut samples, mut last) = (0, 0, -f64::INFINITY);
        for _ in 0..600 {
            match decoder.next_item()? {
                Some(Item::Video { pts, width, height, rgba }) => {
                    anyhow::ensure!(
                        pts.is_finite() && pts >= last - 0.001 && width > 0 && height > 0 && rgba.len() == width as usize * height as usize * 4,
                        "invalid video frame {name}"
                    );
                    last = pts;
                    frames += 1;
                }
                Some(Item::Audio { pts, samples: pcm }) => {
                    anyhow::ensure!(pts.is_finite() && pcm.iter().all(|n| n.is_finite()), "invalid audio {name}");
                    samples += pcm.len();
                }
                None => break,
            }
            if frames >= 30 && (!decoder.info.has_audio || samples > 0) {
                break;
            }
        }
        anyhow::ensure!(frames > 0 && (!decoder.info.has_audio || samples > 0), "no decoded audio/video {name}");
        anyhow::ensure!(decoder.info.seconds.is_finite(), "movie duration is not finite");
        decoder.seek((decoder.info.seconds * 0.5).clamp(0.0, 5.0))?;
        let mut seek_frame = false;
        for _ in 0..600 {
            match decoder.next_item()? {
                Some(Item::Video { pts, .. }) => {
                    anyhow::ensure!(pts.is_finite(), "invalid seek time");
                    seek_frame = true;
                    break;
                }
                Some(_) => {}
                None => break,
            }
        }
        anyhow::ensure!(seek_frame, "no video after seek {name}");
        println!(
            "MOVIE {name} {}x{} fps={} frames={frames} samples={samples} seek=ok elapsed={:?} detail={:?}",
            decoder.info.width,
            decoder.info.height,
            decoder.info.fps,
            start.elapsed(),
            decoder.info.detail
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires VNAB_NUKITASHI_GAME; text/font validation, all OGG headers and representative audio decode"]
fn nukitashi_other_resources_audit() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_NUKITASHI_GAME").ok_or_else(|| anyhow::anyhow!("VNAB_NUKITASHI_GAME"))?);
    other_resources_audit(&root)
}
pub(super) fn other_resources_audit(root: &std::path::Path) -> Result<()> {
    use std::io::Read;
    let task = Task::silent();
    let c = crate::catalog::Catalog::open(root, &task)?;
    let (mut text, mut escaped, mut asb, mut fonts, mut ogg) = (0, 0, 0, 0, 0);
    let mut audio = BTreeMap::new();
    let mut names: Vec<_> = c.names().collect();
    names.sort();
    for name in names {
        match crate::game::extension(name).as_str() {
            "ast" | "lua" | "tbl" | "csv" | "ini" | "iet" | "glsl" | "hlsl" | "ps1" | "bat" | "h" => {
                let bytes = c.read(name, &task)?;
                let (s, marked) = crate::game::readable_text(&bytes);
                if marked {
                    escaped += 1;
                    println!("BYTE_ESCAPES {name}");
                }
                anyhow::ensure!(!s.chars().any(|v| v.is_control() && !matches!(v, '\r' | '\n' | '\t' | '\u{feff}')), "unescaped text control {name}");
                anyhow::ensure!(vnab_core::encoding::encode(&s, vnab_core::encoding::Codepage::Utf8)? == bytes, "text bytes lost {name}");
                text += 1;
            }
            "asb" => {
                crate::asb::lines(&c.read(name, &task)?)?;
                asb += 1;
            }
            "ttf" | "otf" => {
                vnab_media::font::read(std::sync::Arc::new(c.read(name, &task)?))?;
                fonts += 1;
            }
            "ogg" => {
                let mut h = [0u8; 27];
                c.resolve(name)?.stream()?.read_exact(&mut h)?;
                anyhow::ensure!(&h[..4] == b"OggS" && h[4] == 0, "invalid OGG header {name}");
                ogg += 1;
                audio.entry(name.split('/').take(2).collect::<Vec<_>>().join("/")).or_insert(name.to_owned());
            }
            _ => {}
        }
    }
    for name in audio.values() {
        let (pcm, fmt) = vnab_media::audio::decode_any(&c.read(name, &task)?)?;
        anyhow::ensure!(pcm.rate > 0 && pcm.frames() > 0 && pcm.channels.iter().flatten().all(|n| n.is_finite()), "invalid audio {name}");
        println!("AUDIO {name} {fmt} rate={} channels={} seconds={:.2}", pcm.rate, pcm.channels.len(), pcm.seconds());
    }
    println!("RESOURCES_DONE text={text} escaped={escaped} asb={asb} fonts={fonts} ogg_headers={ogg} decoded_audio={}", audio.len());
    Ok(())
}

#[test]
#[ignore = "requires VNAB_NUKITASHI_GAME; installed IPT rendering and reference-preflight agreement"]
fn nukitashi_ipt_regression() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_NUKITASHI_GAME").ok_or_else(|| anyhow::anyhow!("VNAB_NUKITASHI_GAME"))?);
    let task = Task::silent();
    let c = crate::catalog::Catalog::open(&root, &task)?;
    let mut names: Vec<_> = c.names().filter(|n| n.ends_with(".ipt")).collect();
    names.sort();
    let (mut passed, mut frames) = (0, 0);
    let mut missing = Vec::new();
    for (i, name) in names.iter().enumerate() {
        anyhow::ensure!(crate::ipt::is_image(&c.read(name, &task)?), "unrecognized installed IPT {name}");
        let sources = c.check_image_sources(name, &task);
        let result = c.render(name, &task);
        match (sources, result) {
            (Ok(()), Ok(images)) => {
                anyhow::ensure!(!images.is_empty(), "empty IPT {name}");
                for im in &images {
                    im.check()?;
                }
                frames += images.len();
                passed += 1;
            }
            (Err(source), Err(render)) => {
                println!("KNOWN_MISSING {name}: preflight={source:#}; render={render:#}");
                missing.push(name.to_string());
            }
            (source, result) => anyhow::bail!("IPT preflight/render disagree for {name}: preflight={:?}, render={:?}", source.err(), result.err()),
        }
        if i % 100 == 0 {
            println!("IPT_PROGRESS {i}/{}", names.len());
        }
    }
    println!("IPT_REGRESSION total={} rendered={passed} frames={frames} missing={}", names.len(), missing.len());
    anyhow::ensure!(
        names.len() == 926 && passed == 924 && missing == ["image/cg/kcg10/kcg1002.ipt", "image/cg/kcg11/kcg1102.ipt"],
        "installed IPT results changed"
    );
    Ok(())
}
