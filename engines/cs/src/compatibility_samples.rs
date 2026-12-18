//! Optional read-only installation regression; no game assets are checked in.
#[test]
#[ignore = "requires VNAB_CS_AUDIT_GAME with standalone EVB"]
fn sample_evb_config() -> anyhow::Result<()> {
    use vnab_core::engine::Game as _;
    let root = std::path::PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").ok_or_else(|| anyhow::anyhow!("set VNAB_CS_AUDIT_GAME"))?);
    let bytes = std::fs::read(root.join("chsconfig.int"))?;
    let files = vnab_core::unpack::read_evb_container(&bytes)?;
    assert!(!files.is_empty());
    for f in files {
        println!("EVB {} bytes={} prefix={:?}", f.path, f.data.len(), &f.data[..f.data.len().min(100)]);
        std::str::from_utf8(&f.data)?;
        if let Some(dir) = std::env::var_os("VNAB_CS_EVB_DUMP") {
            vnab_core::fsx::check_rel_path(&f.path)?;
            vnab_core::fsx::write_atomic_with(&std::path::PathBuf::from(dir).join(&f.path), |out| {
                use std::io::Write;
                out.write_all(&f.data)?;
                Ok(())
            })?;
        }
    }
    let game = crate::browse::CsGame::new(&crate::engine::ENGINE, &root, None);
    let settings = vnab_core::browse::EngineSettings::default();
    let children = game.children(&vnab_core::browse::Loc::Path(root.join("chsconfig.int")), &settings)?;
    let config = children.iter().find(|c| c.name == "config").context("EVB config folder missing")?;
    let files = game.children(&config.loc, &settings)?;
    let xml = files.iter().find(|f| f.name == "startup.xml").context("EVB XML missing")?;
    let content = game.load(&xml.loc, &settings, &Task::silent())?;
    assert!(matches!(content.body, vnab_core::browse::Body::Text { .. }));
    assert_eq!(content.bytes.len(), 32524);
    Ok(())
}
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use vnab_core::{Task, engine::Gallery};

#[test]
#[ignore = "requires VNAB_CS_AUDIT_GAME; read-only preset survey"]
fn sample_chtable3_sources() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("game")?);
    let key = crate::int::game_key_source(&root)?.context("key")?.0;
    for path in crate::game::archives(&root)?
        .into_iter()
        .filter(|p| matches!(p.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase().as_str(), "config.int" | "m2config.int" | "fes.int"))
    {
        let map = std::fs::read(&path)?;
        let arc = crate::int::Archive::parse(&map, Some(key))?;
        for (i, e) in arc.entries.iter().enumerate() {
            let lower = e.name.to_lowercase();
            if lower.ends_with("charlist.cl") || lower.ends_with(".fes") {
                let data = arc.read(&map, i)?;
                println!("SOURCE {} {} {} bytes", path.display(), e.name, data.len());
                if lower.ends_with(".fes") {
                    let f = crate::fes::Fes::parse_with(&data, crate::text::Codepage::Gbk)?;
                    for line in f.text.lines().filter(|l| l.contains("CHTABLE") || l.contains("CharList")) {
                        println!("{line}");
                    }
                } else {
                    let list = crate::charlist3::CharList::parse(&data, crate::text::Codepage::Cp932)?;
                    println!(
                        "CHTABLE3 roots={} sections={} rows={}",
                        list.roots.len(),
                        list.sections.len(),
                        list.sections.iter().map(|s| s.rows.len()).sum::<usize>()
                    );
                    if let Some(dir) = std::env::var_os("VNAB_CS_EVB_DUMP") {
                        vnab_core::fsx::write_atomic_with(
                            &PathBuf::from(dir).join(format!("{}.CharList.cl", path.file_name().unwrap_or_default().to_string_lossy())),
                            |f| {
                                use std::io::Write;
                                f.write_all(&data)?;
                                Ok(())
                            },
                        )?;
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires VNAB_CS_AUDIT_GAME"]
fn sample_gallery_compatibility() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("VNAB_CS_AUDIT_GAME")?);
    let task = Task::silent();
    let start = std::time::Instant::now();
    let paths = crate::game::archives(&root)?;
    let key = crate::int::game_key_source(&root)?.context("no key")?;
    let maps = crate::int::map_all(&paths)?;
    crate::int::verify_key(&maps.iter().map(|m| &m[..]).filter(|m| crate::int::is_encrypted(m)).collect::<Vec<_>>(), key.0)?;
    let mut total = 0;
    let mut types = BTreeMap::<String, usize>::new();
    for (path, map) in paths.iter().zip(&maps) {
        let arc = crate::int::Archive::parse(map, Some(key.0)).with_context(|| path.display().to_string())?;
        total += arc.entries.len();
        for entry in &arc.entries {
            *types.entry(crate::game::ext_of(&entry.name)).or_default() += 1;
        }
    }
    println!("INDEX {} archives={} members={total} types={types:?} took={:?}", root.display(), paths.len(), start.elapsed());
    let loaded = crate::viewer::load(&root, &task)?;
    println!(
        "PLANS sprites={} CG={} backgrounds={} models={} missing={}",
        loaded.data.sprites.len(),
        loaded.data.cg.len(),
        loaded.data.backgrounds.len(),
        loaded.models.len(),
        loaded.data.missing.len()
    );
    for message in loaded.data.missing.iter().take(12) {
        println!("MISSING {message}");
    }
    let gallery = crate::viewer::CsGallery::new(loaded, root.join("workplace"));
    for group in gallery.index() {
        println!("GROUP {:?} {} items={}", group.shelf, group.name, group.items.len());
        for item in group.items.iter().take(3) {
            let variants = gallery.variants(&item.key);
            let (variant, label) = variants.first().with_context(|| format!("no variants for {}", item.label))?;
            let frame = match gallery.thumb(&item.key, variant, 256)? {
                Some(frame) => frame,
                None => gallery.render(&item.key, variant, &task)?.into_iter().next().context("empty render")?,
            };
            frame.check()?;
            println!("FRAME {} / {label} {}x{} variants={}", item.label, frame.width, frame.height, variants.len());
        }
    }
    println!("GALLERY PASS {:?}", start.elapsed());
    Ok(())
}

#[test]
#[ignore = "requires VNAB_CS_AUDIT_GAME"]
fn sample_resource_compatibility() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("VNAB_CS_AUDIT_GAME")?);
    let start = std::time::Instant::now();
    let key = crate::int::game_key_source(&root)?.context("no INT name key")?;
    println!("KEY recovered from {:?} in {:?}", key.1, start.elapsed());
    let paths = crate::game::archives(&root)?;
    let maps = crate::int::map_all(&paths)?;
    let slices = maps.iter().map(|m| &m[..]).filter(|m| crate::int::is_encrypted(m)).collect::<Vec<_>>();
    crate::int::verify_key(&slices, key.0)?;
    let task = Task::silent();
    let mut counts = BTreeMap::<String, usize>::new();
    let mut failures = Vec::new();
    let mut models = 0;
    for (path, map) in paths.iter().zip(&maps) {
        let arc = crate::int::Archive::parse(map, Some(key.0))?;
        let mut audio_sampled = false;
        println!("ARCHIVE {} {}", crate::game::file_name(path), arc.entries.len());
        for (i, entry) in arc.entries.iter().enumerate() {
            let ext = crate::game::ext_of(&entry.name);
            *counts.entry(ext.clone()).or_default() += 1;
            let result = (|| -> Result<()> {
                let mut head = [0u8; 16];
                let n = arc.read_at(map, i, 0, &mut head)?;
                let head = &head[..n];
                match ext.as_str() {
                    "ogg" | "wav" => {
                        ensure!(head.starts_with(if ext == "ogg" { b"OggS" } else { b"RIFF" }), "bad audio head");
                        if !audio_sampled || ext == "wav" {
                            let (audio, _) = vnab_core::media::decode_audio(&arc.read(map, i)?)?;
                            ensure!(audio.rate > 0 && !audio.channels.is_empty() && audio.channels.iter().any(|c| !c.is_empty()), "empty decoded audio");
                            audio_sampled = true;
                        }
                    }
                    "mpg" => ensure!(head.starts_with(&[0, 0, 1, 0xba]), "bad MPEG head"),
                    "cst" => {
                        crate::cst::Scene::parse_with(&arc.read(map, i)?, crate::text::Codepage::Gbk)?;
                    }
                    "kcs" => {
                        crate::kcs::Script::parse(&arc.read(map, i)?)?;
                    }
                    "lpb" => {
                        crate::lip::Lip::parse(&arc.read(map, i)?)?;
                    }
                    "psz" => {
                        use vnab_psb::emote;
                        let bytes = arc.read(map, i)?;
                        let psb = crate::psb::parse(&bytes)?;
                        let model = emote::Model::open(&psb)?;
                        let plays = model.plays();
                        let (_, play) = plays.first().context("model has no play")?;
                        let package = emote::Package { psb: Arc::new(psb), model };
                        let image = package.still(play, 128, &task)?;
                        ensure!(
                            image.width > 0 && image.height > 0 && image.rgba.len() == image.width as usize * image.height as usize * 4,
                            "invalid model pixels"
                        );
                        models += 1;
                    }
                    _ => {}
                }
                Ok(())
            })();
            if let Err(e) = result {
                failures.push(format!("{}:{}: {e:#}", crate::game::file_name(path), entry.name));
            }
        }
    }
    println!("COUNTS {counts:?}; rendered {models} models; {} failures", failures.len());
    for message in failures.iter().take(16) {
        eprintln!("FAILED {message}");
    }
    // Check the same entry point used by the GUI, not only standalone files.
    let loaded = crate::viewer::load(&root, &task);
    match loaded {
        Ok(loaded) => {
            let gallery = crate::viewer::CsGallery::new(loaded, root.join("workplace"));
            let groups = gallery.index();
            println!("GALLERY groups={} items={}", groups.len(), groups.iter().map(|g| g.items.len()).sum::<usize>());
            let items = groups.iter().flat_map(|g| &g.items).collect::<Vec<_>>();
            ensure!(!items.is_empty(), "empty model gallery");
            for index in [0, items.len() / 2, items.len() - 1] {
                let item = items[index];
                let variants = gallery.variants(&item.key);
                let (variant, _) = variants.first().context("model gallery has no variants")?;
                let frame = gallery.thumb(&item.key, variant, 512)?.context("missing model thumb")?;
                frame.check()?;
                for (variant, label) in &variants {
                    gallery.thumb(&item.key, variant, 128)?.with_context(|| format!("missing thumbnail {label}"))?.check()?;
                }
                println!("GALLERY sample {} variants={} {}x{}", item.label, variants.len(), frame.width, frame.height);
                if let Some(out) = std::env::var_os("VNAB_CS_AUDIT_OUT") {
                    let out = PathBuf::from(out);
                    std::fs::create_dir_all(&out)?;
                    std::fs::write(out.join(format!("model-{index}.png")), crate::hg::png_encode(&frame.pixels, frame.width, frame.height)?)?;
                }
            }
        }
        Err(e) => failures.push(format!("gallery: {e:#}")),
    }
    println!("TOTAL {:?}", start.elapsed());
    ensure!(failures.is_empty(), "{} compatibility failures; first: {}", failures.len(), failures.first().map(String::as_str).unwrap_or_default());
    Ok(())
}

#[test]
#[ignore = "requires VNAB_CS_AUDIT_GAME"]
fn sample_archive_payloads() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("VNAB_CS_AUDIT_GAME")?);
    let key = crate::int::game_key(&root)?;
    let mut counts = BTreeMap::<String, usize>::new();
    for path in crate::game::archives(&root)? {
        let arc = crate::game::OpenInt::open(&path, key)?;
        let mut seen = std::collections::HashSet::new();
        for (i, entry) in arc.archive.entries.iter().enumerate() {
            let ext = crate::game::ext_of(&entry.name);
            if !matches!(ext.as_str(), "ogg" | "wav" | "cst" | "kcs" | "fes" | "lpb" | "tag" | "hg3" | "psz") || !seen.insert(ext.clone()) {
                continue;
            }
            let result = (|| -> Result<()> {
                let bytes = arc.read(i)?;
                match ext.as_str() {
                    "ogg" | "wav" => {
                        let (audio, _) = vnab_core::media::decode_audio(&bytes)?;
                        ensure!(audio.rate > 0 && audio.channels.iter().any(|c| !c.is_empty()), "empty audio");
                    }
                    "cst" => {
                        crate::cst::Scene::parse_read(&bytes, crate::text::Read::Auto(Some(&root)))?;
                    }
                    "kcs" => {
                        crate::kcs::Script::parse(&bytes)?;
                    }
                    "fes" => {
                        crate::fes::Fes::parse_read(&bytes, crate::text::Read::Auto(Some(&root)))?;
                    }
                    "lpb" => {
                        crate::lip::Lip::parse(&bytes)?;
                    }
                    "tag" => {
                        crate::tag::parse(&bytes)?;
                    }
                    "hg3" => {
                        crate::hg::Image::parse(&bytes)?.decode(0)?;
                    }
                    "psz" => {
                        let psb = vnab_psb::psb::Psb::parse(&bytes)?;
                        vnab_psb::emote::Model::open(&psb)?;
                    }
                    _ => unreachable!(),
                }
                Ok(())
            })();
            result.with_context(|| format!("{}:{}", arc.name(), entry.name))?;
            *counts.entry(ext).or_default() += 1;
        }
    }
    println!("PAYLOAD PASS {} {counts:?}", root.display());
    Ok(())
}

// Temporary ignored probe body for engines/cs/src/compatibility_samples.rs.
// Insert inside the existing test module, then run with VNAB_CS_AUDIT_GAME set to SS.
#[test]
#[ignore = "read-only SS background-table source survey"]
fn sample_ss_background_sources() -> anyhow::Result<()> {
    use anyhow::Context;
    use std::path::PathBuf;
    use vnab_core::Task;

    let root = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("VNAB_CS_AUDIT_GAME")?);
    let task = Task::silent();
    let table = crate::game::load_vpaths(&root)?;
    let merged = crate::merged::Merged::build(&root, &table, &task)?;
    let cp = crate::game::text_codepage(&root)?;
    println!("PATCHES {:?}\nTEXT CP {cp:?}", merged.patches);

    for f in merged.files.iter().filter(|f| f.ext() == "fes") {
        let bytes = f.read()?;
        if let Ok(fes) = crate::fes::Fes::parse_with(&bytes, cp) {
            for line in fes.text.lines().filter(|l| l.to_ascii_uppercase().contains("BGTABLE")) {
                println!("FES {} patch={} :: {line}", f.source(), f.patch);
            }
        }
        for src in &f.over {
            let label = match src {
                crate::merged::Src::Loose(p) => p.display().to_string(),
                crate::merged::Src::Member(a, i) => format!("{}:{}", a.name(), a.archive.entries[*i].name),
            };
            if let Ok(fes) = crate::fes::Fes::parse_with(&src.read()?, cp) {
                for line in fes.text.lines().filter(|l| l.to_ascii_uppercase().contains("BGTABLE")) {
                    println!("FES OVERRIDDEN {label} :: {line}");
                }
            }
        }
    }

    let paths = crate::tables::TablePaths::of_game(&merged, cp, &task)?;
    println!("TABLE PATHS bglist={:?}", paths.bglist);
    for f in merged.files.iter().filter(|f| f.name.eq_ignore_ascii_case("BGList.csv")) {
        let overridden: Vec<String> = f
            .over
            .iter()
            .map(|src| match src {
                crate::merged::Src::Loose(p) => p.display().to_string(),
                crate::merged::Src::Member(a, i) => format!("{}:{}", a.name(), a.archive.entries[*i].name),
            })
            .collect();
        let bytes = f.read()?;
        println!("BGLIST source={} ns={} patch={} bytes={} overridden={overridden:?}", f.source(), f.ns, f.patch, bytes.len());
        println!("BGLIST HEX {:02x?}", &bytes[..bytes.len().min(4096)]);
        for encoding in [crate::text::Codepage::Cp932, crate::text::Codepage::Gbk, crate::text::Codepage::Utf8] {
            if vnab_core::encoding::clean(&bytes, encoding) {
                let text = crate::text::decode(&bytes, encoding);
                let parsed = crate::gallery::parse_backgrounds(&text);
                println!("BGLIST encoding={encoding:?} parsed={parsed:?}\n{}", text.chars().take(20000).collect::<String>());
            }
        }
        println!("BGLIST preferred={:?}", crate::gallery::parse_backgrounds_with_encoding(&bytes, cp)?);
    }
    if let Some(path) = &paths.bglist {
        let bytes = crate::tables::TablePaths::read_from_merged(&merged, &root, &table, path)?;
        println!("BGLIST RESOLVED path={path} bytes={} hex={:02x?}", bytes.len(), &bytes[..bytes.len().min(4096)]);
    }
    Ok(())
}

#[test]
#[ignore = "read-only Amakano SS archive index survey"]
fn sample_related_cg_resources() -> Result<()> {
    let root_path = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("VNAB_CS_AUDIT_GAME")?);
    let root = root_path.as_path();
    let key = crate::int::game_key_source(root)?.context("game key")?.0;
    let needles = ["e_hon02a", "e_kan08a", "e_kan02a", "e_rui02a"];
    let mut found = Vec::new();
    for path in crate::game::archives(root)? {
        let archive = crate::game::OpenInt::open(&path, Some(key)).with_context(|| path.display().to_string())?;
        for entry in &archive.archive.entries {
            let lower = entry.name.to_lowercase();
            if needles.iter().any(|needle| lower.contains(needle)) {
                found.push(format!("{}\t{}\t{}", path.file_name().unwrap_or_default().to_string_lossy(), entry.name, entry.size));
            }
        }
    }
    found.sort();
    let report = found.join("\n");
    println!("{} matching archive members\n{}", found.len(), report);
    Ok(())
}

// Read-only temporary probe body for compatibility_samples.rs.
#[test]
#[ignore = "read-only SS CST background command survey"]
fn sample_ss_cst_backgrounds() -> anyhow::Result<()> {
    use anyhow::Context;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;
    use vnab_core::Task;

    let root = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("VNAB_CS_AUDIT_GAME")?);
    let task = Task::silent();
    let vpaths = crate::game::load_vpaths(&root)?;
    let merged = crate::merged::Merged::build(&root, &vpaths, &task)?;
    let cp = crate::game::text_codepage(&root)?;

    // `bg 0 <resource>` and `bg 1 <resource>` share an opcode: both backgrounds and
    // CG overlays occur in scenes. Count only argument positions whose literal names
    // match an actual image member, and exclude non-scene namespaces such as ptclpi.
    let images: Vec<_> = merged
        .files
        .iter()
        .filter(|f| !f.extra && f.ns.eq_ignore_ascii_case("image") && matches!(f.ext().as_str(), "hg3" | "hg2"))
        .map(|f| (f.stem().rsplit(['/', '\\']).next().unwrap_or_default().to_lowercase(), f.source()))
        .collect();
    let mut slots = BTreeMap::<String, BTreeSet<String>>::new();
    let mut slot_name_hits = BTreeMap::<String, BTreeMap<String, usize>>::new();
    let mut slot_name_files = BTreeMap::<(String, String), BTreeSet<String>>::new();
    let mut scene_count = 0usize;
    let mut bg_count = 0usize;
    for f in merged.files.iter().filter(|f| !f.extra && f.ns.eq_ignore_ascii_case("scene") && f.ext() == "cst") {
        scene_count += 1;
        let scene = crate::cst::Scene::parse_with(&f.read()?, cp).with_context(|| f.source())?;
        for record in &scene.records {
            let crate::cst::Record::Command(raw) = record else { continue };
            let cmd = crate::gallery::strip_condition(raw);
            let mut words = cmd.split_whitespace();
            if !words.next().is_some_and(|c| c.eq_ignore_ascii_case("bg")) {
                continue;
            }
            bg_count += 1;
            let args: Vec<&str> = words.collect();
            if args.len() >= 2 {
                let slot = args[0].to_string();
                let name = args[1].split(',').next().unwrap_or_default().to_lowercase();
                if images.iter().any(|(stem, _)| stem == &name) {
                    slots.entry(slot.clone()).or_default().insert(name.clone());
                    *slot_name_hits.entry(slot.clone()).or_default().entry(name.clone()).or_default() += 1;
                    slot_name_files.entry((slot, name)).or_default().insert(f.source());
                }
            }
        }
    }
    println!(
        "SCENES ns=scene count={scene_count} bg_commands={bg_count} exact-image-slots={:?}",
        slot_name_hits.iter().map(|(slot, hits)| (slot, hits.len(), hits.values().sum::<usize>())).collect::<Vec<_>>()
    );
    for (slot, names) in &slots {
        println!("SLOT {slot} exact_names={} names={:?}", names.len(), names);
    }

    let table_paths = crate::tables::TablePaths::of_game(&merged, cp, &task)?;
    let mut cg_files = BTreeSet::new();
    for path in table_paths.cglist.iter().chain(&table_paths.cglist_extra) {
        let bytes = crate::tables::TablePaths::read_from_merged(&merged, &root, &vpaths, path)?;
        for group in crate::cglist::CgList::parse(&bytes)?.groups(cp) {
            for variant in &group.variants {
                for file in variant.files_with(&variant.base) {
                    cg_files.insert(file.to_lowercase());
                }
            }
        }
    }
    println!("CGLIST path={:?} files={}", table_paths.cglist, cg_files.len());
    for (slot, names) in &slots {
        for name in names {
            let cg = cg_files.contains(name);
            let files: Vec<_> = images.iter().filter(|(stem, _)| stem == name).map(|(_, src)| src.as_str()).collect();
            println!("MATCH slot={slot} name={name} cglisted={cg} resources={files:?} commands={}", slot_name_hits[slot][name]);
        }
    }
    Ok(())
}

#[test]
#[ignore = "read-only Amakano SS CST reference survey"]
fn dump_missing_cg_scene_commands() -> Result<()> {
    let root_path = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("VNAB_CS_AUDIT_GAME")?);
    let root = root_path.as_path();
    let key = crate::int::game_key_source(root)?.context("game key")?.0;
    let names = ["e_hon02a", "e_kan08a", "e_kan02a", "e_rui02a"];
    let mut lines = Vec::new();
    for path in crate::game::archives(root)? {
        let archive = crate::game::OpenInt::open(&path, Some(key))?;
        for (i, e) in archive.archive.entries.iter().enumerate() {
            let lower = e.name.to_lowercase();
            if !lower.ends_with(".cst") || !names.iter().any(|n| lower.contains(n)) {
                continue;
            }
            let bytes = archive.read(i)?;
            let scene = crate::cst::Scene::parse(&bytes).with_context(|| format!("{}:{}", path.display(), e.name))?;
            for (ri, record) in scene.records.iter().enumerate() {
                if let crate::cst::Record::Command(command) = record {
                    lines.push(format!("{}\t{}\t{ri}\t{command}", path.file_name().unwrap_or_default().to_string_lossy(), e.name));
                }
            }
        }
    }
    lines.sort();
    println!("{} commands\n{}", lines.len(), lines.join("\n"));
    Ok(())
}
