//! Read-only exhaustive independent declared-choice regression.
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
};
use vnab_core::Task;

#[test]
#[ignore = "requires VNAB_CS_AUDIT_GAME; independently covers each stage under each outfit"]
fn sample_declared_model_choices() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("game")?);
    let task = Task::silent();
    let table = crate::game::load_vpaths(&root)?;
    let merged = crate::merged::Merged::build(&root, &table, &task)?;
    let backend = crate::model_gallery::Backend::load(&root, &merged, &table, &task)?;
    let bytes = crate::tables::TablePaths::read_from_merged(&merged, &root, &table, "config.int/CharList.cl")?;
    let cp = if vnab_core::encoding::clean(&bytes, crate::text::Codepage::Utf8) { crate::text::Codepage::Utf8 } else { crate::text::Codepage::Cp932 };
    let list = crate::charlist3::CharList::parse(&bytes, cp)?;
    let mut cases = BTreeMap::<String, Vec<(String, String, crate::model_gallery::Selected)>>::new();
    let mut failures = Vec::new();
    let mut unavailable = BTreeMap::<String, usize>::new();
    let mut poses = 0;
    let mut declared = 0;
    let mut hg = Vec::new();
    let mut skipped_cases = 0;
    let mut skipped_members = 0;
    let mut lines = String::from("item\tvariant\tmodel\tmotion\tvalues\tnative_skipped_layers\n");
    for (ri, resource) in list.roots.iter().enumerate() {
        for pi in 0..list.section(resource).context("root section")?.rows.len() {
            let item = format!("t{poses}");
            poses += 1;
            let paths = representative_paths(&list, ri, pi)?;
            declared += paths.len();
            let mut variants = BTreeSet::new();
            for rows in paths {
                let motions = backend.motion_ids(&item, &rows)?;
                for motion in motions {
                    variants.insert(format!("{};{motion}", rows.iter().map(usize::to_string).collect::<Vec<_>>().join(",")));
                }
            }
            for variant in variants {
                match backend.selected(&item, &variant) {
                    Ok(selected) => {
                        if !selected.skipped_layers.is_empty() {
                            skipped_cases += 1;
                            skipped_members += selected.skipped_layers.len();
                            println!("NATIVE_SKIPPED {item} {variant}: {:?}", selected.skipped_layers);
                        }
                        lines.push_str(&format!(
                            "{}\t{}\t{}\t{}\t{:?}\t{:?}\n",
                            item, variant, selected.file.name, selected.motion_label, selected.values, selected.skipped_layers
                        ));
                        if selected.layers.is_some() {
                            hg.push((item.clone(), variant, selected));
                        } else {
                            cases.entry(selected.file.name.clone()).or_default().push((item.clone(), variant, selected));
                        }
                    }
                    Err(e) => {
                        if let Some(missing) = e.downcast_ref::<crate::model_gallery::MissingModel>() {
                            // Missing source is reported separately, never replaced with
                            // a different outfit. If a member exists in another source,
                            // this remains a resolver failure requiring investigation.
                            if !merged.files.iter().any(|f| f.name.eq_ignore_ascii_case(&missing.0)) {
                                *unavailable.entry(missing.0.clone()).or_default() += 1;
                                lines.push_str(&format!("{item}\t{variant}\t{}\tUNAVAILABLE\t\t\n", missing.0));
                                continue;
                            }
                        }
                        failures.push(format!("SELECT {item} {variant}: {e:#}"));
                    }
                }
            }
        }
    }
    let selected_count: usize = cases.values().map(Vec::len).sum::<usize>() + hg.len();
    let do_render = std::env::var_os("VNAB_CS_COVERAGE_RENDER").is_some();
    let mut rendered = 0;
    for (name, entries) in &cases {
        let run = (|| -> Result<()> {
            let bytes = entries[0].2.file.read()?;
            let psb = Arc::new(crate::psb::parse(&bytes)?);
            let model = vnab_psb::emote::Model::open(&psb)?;
            let package = vnab_psb::emote::Package { psb, model };
            let mut by_motion = BTreeMap::<String, Vec<&(String, String, crate::model_gallery::Selected)>>::new();
            for entry in entries {
                by_motion.entry(entry.2.motion_label.clone()).or_default().push(entry);
            }
            for (label, states) in by_motion {
                let play = match states[0].2.play(&package.model) {
                    Ok(play) => play,
                    Err(error) => {
                        failures.push(format!("ACTION {name}: {label} ({}) cases: {error:#}", states.len()));
                        continue;
                    }
                };
                if !do_render {
                    continue;
                }
                for batch in states.chunks(64) {
                    let values: Vec<_> = batch.iter().map(|entry| entry.2.values.clone()).collect();
                    match package.stills_with_values(&play, &values, 128, &task) {
                        Ok(frames) => {
                            ensure!(frames.len() == batch.len(), "batch frame count mismatch");
                            for (frame, entry) in frames.iter().zip(batch) {
                                ensure!(frame.rgba.len() == frame.width as usize * frame.height as usize * 4, "invalid RGBA");
                                if !frame.rgba.chunks_exact(4).any(|p| p[3] != 0) {
                                    failures.push(format!("EMPTY {} {} {name}", entry.0, entry.1));
                                }
                                rendered += 1;
                            }
                        }
                        Err(_) => {
                            for entry in batch {
                                match package.still_with_values(&play, &entry.2.values, 128, &task) {
                                    Ok(frame) => {
                                        if !frame.rgba.chunks_exact(4).any(|p| p[3] != 0) {
                                            failures.push(format!("EMPTY {} {} {name}", entry.0, entry.1));
                                        }
                                        rendered += 1;
                                    }
                                    Err(e) => failures.push(format!("RENDER {} {} {name}: {e:#}", entry.0, entry.1)),
                                }
                            }
                        }
                    }
                }
            }
            Ok(())
        })();
        if let Err(e) = run {
            failures.push(format!("MODEL {name}: {e:#}"));
        }
        println!("MODEL_COVERAGE {name} cases={}", entries.len());
    }
    if do_render {
        let composer = crate::viewer::Composer::from_merged(&root, &merged);
        for (item, variant, selected) in &hg {
            match composer.compose(selected.layers.as_ref().context("HG layers")?) {
                Ok(frame) => {
                    ensure!(frame.width > 0 && frame.height > 0 && frame.pixels.len() == frame.width as usize * frame.height as usize * 4, "invalid HG RGBA");
                    if !frame.pixels.chunks_exact(4).any(|p| p[3] != 0) {
                        failures.push(format!("EMPTY_HG {item} {variant}"));
                    }
                    rendered += 1;
                }
                Err(e) => failures.push(format!("HG {item} {variant}: {e:#}")),
            }
        }
    }
    println!("UNAVAILABLE_MODEL_SOURCES {unavailable:?}");
    println!("HG_COVERAGE cases={} native_skipped_cases={skipped_cases} native_skipped_members={skipped_members}", hg.len());
    if let Some(path) = std::env::var_os("VNAB_CS_COVERAGE_OUT") {
        std::fs::write(path, lines)?;
    }
    println!(
        "DECLARED_COVERAGE {} poses={poses} facet_options={declared} valid_cases={selected_count} models={} rendered={rendered} failures={}",
        root.display(),
        cases.len(),
        failures.len()
    );
    for failure in &failures {
        println!("COVERAGE_FAILURE {failure}");
    }
    ensure!(failures.is_empty(), "{} declared option failures", failures.len());
    Ok(())
}

// Cover every row of each reachable section under every outfit. Each section
// needs only one representative prefix per outfit; all its rows receive a full
// legal default tail. Distinct next branches are visited separately.
fn representative_paths(list: &crate::charlist3::CharList, root: usize, pose: usize) -> Result<BTreeSet<Vec<usize>>> {
    fn complete(list: &crate::charlist3::CharList, mut next: Option<String>, mut rows: Vec<usize>) -> Result<Vec<usize>> {
        while let Some(name) = next {
            ensure!(rows.len() <= 64, "coverage path too deep");
            let row = list.section(&name).context("coverage section")?.rows.first().context("empty coverage section")?;
            rows.push(0);
            next = row.next.clone();
        }
        Ok(rows)
    }
    fn cover(
        list: &crate::charlist3::CharList, next: Option<&str>, prefix: &[usize], seen: &mut BTreeSet<String>, out: &mut BTreeSet<Vec<usize>>,
    ) -> Result<()> {
        let Some(name) = next else {
            out.insert(prefix.to_vec());
            return Ok(());
        };
        if !seen.insert(name.into()) {
            return Ok(());
        }
        let section = list.section(name).context("coverage branch")?;
        for (i, row) in section.rows.iter().enumerate() {
            let mut path = prefix.to_vec();
            path.push(i);
            out.insert(complete(list, row.next.clone(), path.clone())?);
            cover(list, row.next.as_deref(), &path, seen, out)?;
        }
        Ok(())
    }
    let mut out = BTreeSet::new();
    let pose_row = list.section(&list.roots[root]).context("coverage root")?.rows.get(pose).context("coverage pose")?;
    if let Some(wear) = pose_row.next.as_deref() {
        for (wi, row) in list.section(wear).context("coverage wear")?.rows.iter().enumerate() {
            let prefix = vec![pose, wi];
            out.insert(complete(list, row.next.clone(), prefix.clone())?);
            cover(list, row.next.as_deref(), &prefix, &mut BTreeSet::new(), &mut out)?;
        }
    } else {
        out.insert(vec![pose]);
    }
    Ok(out)
}

#[test]
fn representative_paths_visit_dependent_rows_under_each_outfit() -> Result<()> {
    let list = crate::charlist3::CharList::parse_text(
        "#_TOP_\n@ pose\n#pose\np wear\n#wear\n@,a face\n@,b face\n#face\n@,@,1 accessory_a\n@,@,2 accessory_b\n#accessory_a\n@,@,@,x\n@,@,@,y\n#accessory_b\n@,@,@,z\n",
    )?;
    let paths = representative_paths(&list, 0, 0)?;
    ensure!(paths.len() == 6, "independent branch rows should produce 3 cases per outfit");
    for outfit in 0..2 {
        ensure!(paths.contains(&vec![0, outfit, 0, 0]), "first accessory");
        ensure!(paths.contains(&vec![0, outfit, 0, 1]), "second accessory");
        ensure!(paths.contains(&vec![0, outfit, 1, 0]), "dependent second face branch");
    }
    for path in paths {
        list.select(0, &path)?;
    }
    Ok(())
}

#[test]
#[ignore = "read-only all active PSZ default and named timelines, first/middle/last actual frames"]
fn sample_raw_model_timelines() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("game")?);
    let task = Task::silent();
    let table = crate::game::load_vpaths(&root)?;
    let merged = crate::merged::Merged::build(&root, &table, &task)?;
    let mut files = BTreeMap::new();
    for file in merged.files.iter().filter(|f| f.ext() == "psz" && (f.ns.eq_ignore_ascii_case("m2psb") && !f.extra || f.patch)) {
        files.entry(file.name.to_lowercase()).or_insert(file);
    }
    if let Ok(filter) = std::env::var("VNAB_CS_MODEL_FILTER") {
        files.retain(|name, _| name.eq_ignore_ascii_case(&filter));
    }
    ensure!(!files.is_empty(), "no active PSZ models");
    let mut failures = Vec::new();
    let (mut models, mut timelines, mut frame_count, mut rendered_plays, mut transparent_frames) = (0, 0, 0, 0, 0);
    let start = std::time::Instant::now();
    let mut progress = start;
    let mut report = String::from("model\tplay\tticks\tstatus\n");
    for file in files.values() {
        let run = (|| -> Result<()> {
            let bytes = file.read()?;
            let psb = Arc::new(crate::psb::parse(&bytes)?);
            let model = vnab_psb::emote::Model::open(&psb)?;
            let plays = model.plays();
            ensure!(!plays.is_empty(), "no native model plays");
            timelines += plays.len();
            models += 1;
            println!("RAW_MODEL_META {}/{} {} plays={} elapsed={:?}", models, files.len(), file.name, plays.len(), start.elapsed());
            let package = vnab_psb::emote::Package { psb, model };
            if std::env::var_os("VNAB_CS_AUDIT_FULL_ANIMATION").is_some() {
                for (label, play) in &plays {
                    let still = package.still(play, 128, &task)?;
                    ensure!(still.rgba.chunks_exact(4).any(|p| p[3] != 0), "empty animation thumbnail");
                    let (frames, delay) = package.frames(play, 128, &task)?;
                    ensure!(frames.len() == package.sampling(play).1, "animation frame count");
                    ensure!(frames.iter().all(|f| f.rgba.len() == f.width as usize * f.height as usize * 4), "invalid full animation frame");
                    let transparent = frames.iter().filter(|f| f.rgba.chunks_exact(4).all(|p| p[3] == 0)).count();
                    let changes = frames.windows(2).filter(|f| f[0].rgba != f[1].rgba).count();
                    ensure!(frames.len() == 1 || changes > 0, "animation does not move");
                    println!(
                        "FULL_ANIMATION {} {label}: frames={} delay={delay} changes={changes} transparent={transparent} still={}x{}",
                        file.name,
                        frames.len(),
                        still.width,
                        still.height
                    );
                }
            }
            for (label, play) in plays {
                let (_, count) = package.sampling(&play);
                let ticks: Vec<_> = BTreeSet::from([0, (count - 1) / 2, count - 1]).into_iter().collect();
                match package.sample_frames_with_values(&play, &BTreeMap::new(), 128, &ticks, &task) {
                    Ok(frames) => {
                        let valid = frames.len() == ticks.len()
                            && frames.iter().all(|f| f.width > 0 && f.height > 0 && f.rgba.len() == f.width as usize * f.height as usize * 4)
                            && frames.iter().any(|f| f.rgba.chunks_exact(4).any(|p| p[3] != 0));
                        if valid {
                            transparent_frames += frames.iter().filter(|f| f.rgba.chunks_exact(4).all(|p| p[3] == 0)).count();
                            frame_count += frames.len();
                            rendered_plays += 1;
                        } else {
                            failures.push(format!("RAW_FRAME {} {label}: invalid/empty sample", file.name));
                        }
                        report.push_str(&format!("{}\t{label}\t{ticks:?}\t{}\n", file.name, if valid { "PASS" } else { "INVALID" }));
                    }
                    Err(e) => {
                        failures.push(format!("RAW_RENDER {} {label}: {e:#}", file.name));
                        report.push_str(&format!("{}\t{label}\t{ticks:?}\tERROR {e:#}\n", file.name));
                    }
                }
                if progress.elapsed().as_secs() >= 20 {
                    println!(
                        "RAW_PROGRESS models={models}/{} metadata_plays={timelines} rendered_plays={rendered_plays} frames={frame_count} transparent_frames={transparent_frames} failures={} elapsed={:?}",
                        files.len(),
                        failures.len(),
                        start.elapsed()
                    );
                    progress = std::time::Instant::now();
                }
            }
            Ok(())
        })();
        if let Err(e) = run {
            failures.push(format!("RAW_MODEL {}: {e:#}", file.name));
        }
    }
    if let Some(path) = std::env::var_os("VNAB_CS_COVERAGE_OUT") {
        std::fs::write(path, report)?;
    }
    println!(
        "RAW_COVERAGE active_models={} metadata_models={models} metadata_plays={timelines} rendered_plays={rendered_plays} frames={frame_count} transparent_frames={transparent_frames} failures={} elapsed={:?}",
        files.len(),
        failures.len(),
        start.elapsed()
    );
    for failure in &failures {
        println!("COVERAGE_FAILURE {failure}");
    }
    ensure!(failures.is_empty(), "{} raw model timeline failures", failures.len());
    Ok(())
}

#[test]
#[ignore = "read-only legacy profile motion/root diagnostic"]
fn sample_legacy_motion_root() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("game")?);
    let table = crate::game::load_vpaths(&root)?;
    let merged = crate::merged::Merged::build(&root, &table, &Task::silent())?;
    let backend = crate::model_gallery::Backend::load(&root, &merged, &table, &Task::silent())?;
    let item = backend.index().into_iter().flat_map(|g| g.items).next().context("pose")?;
    let variant = backend.variants_with(&item.key, &BTreeMap::new())[0].0.clone();
    let selected = backend.selected(&item.key, &variant)?;
    let psb = Arc::new(vnab_psb::psb::Psb::parse(&selected.file.read()?)?);
    let model = vnab_psb::emote::Model::open(&psb)?;
    println!(
        "LEGACY model={} label={} base={:?} objects={:?}",
        selected.file.name,
        selected.motion_label,
        model.base,
        model.objects.iter().map(|(g, m)| (g, m.keys().collect::<Vec<_>>())).collect::<Vec<_>>()
    );
    if let Some((c, m)) = &model.base {
        let root = &model.objects[c][m];
        println!("ROOT_REFS {:?}", root.layers.iter().flat_map(|l| l.frames.iter().map(|f| &f.source)).collect::<Vec<_>>());
    }
    let play = selected.play(&model)?;
    let package = vnab_psb::emote::Package { psb, model };
    let selected_image = package.still_with_values(&play, &selected.values, 64, &Task::silent())?;
    println!("selected={play:?} still={}x{}", selected_image.width, selected_image.height);
    if let Some((c, m)) = &package.model.base {
        let base = vnab_psb::emote::Play::Motion(c.clone(), m.clone());
        let image = package.still_with_values(&base, &selected.values, 64, &Task::silent())?;
        ensure!(image.rgba.chunks_exact(4).any(|p| p[3] != 0), "base empty");
        println!("BASE_STILL {}x{}", image.width, image.height);
    }
    Ok(())
}
