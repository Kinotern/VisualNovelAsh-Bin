//! Opt-in installed-game coverage and timing. Never writes into the game folder.
use super::*;
use std::time::Instant;

struct Stages(Mutex<(Instant, String)>);
impl vnab_core::task::Sink for Stages {
    fn stage(&self, title: &str, total: u64) {
        let mut old = self.0.lock().unwrap();
        println!("STAGE {:.3}s {} -> {title} total={total}", old.0.elapsed().as_secs_f64(), old.1);
        *old = (Instant::now(), title.to_owned());
    }
}

#[test]
#[ignore = "requires VNAB_CAFE_GAME and isolated VNAB_CACHE_DIR"]
fn cafestella_gallery_coverage_and_timing() -> Result<()> {
    let root = std::env::var_os("VNAB_CAFE_GAME").context("VNAB_CAFE_GAME")?;
    let out = std::path::PathBuf::from(std::env::var_os("VNAB_CAFE_OUT").context("VNAB_CAFE_OUT")?);
    std::fs::create_dir_all(&out)?;
    let task = Task::new(Stages(Mutex::new((Instant::now(), "open".into()))));
    let start = Instant::now();
    let game = Arc::new(Game::open_options(Some(root.into()), Some(out.join("work")), Default::default(), &task)?);
    println!("TIMING game_open {:.3}", start.elapsed().as_secs_f64());
    let start = Instant::now();
    let catalog = game.motion_catalog(&task)?;
    println!("TIMING motion_catalog {:.3} entries={} problems={}", start.elapsed().as_secs_f64(), catalog.entries.len(), catalog.problems.len());
    let start = Instant::now();
    let definitions = Stands::load_task(&game, &task)?;
    println!("TIMING stand_definitions {:.3}", start.elapsed().as_secs_f64());
    let start = Instant::now();
    let viewer = Viewer::new_task(&game, &task)?;
    println!("TIMING viewer_cold_remainder {:.3}", start.elapsed().as_secs_f64());
    let start = Instant::now();
    let hot = Viewer::new_task(&game, &task)?;
    println!("TIMING viewer_hot {:.3}", start.elapsed().as_secs_f64());
    assert_eq!(viewer.groups.len(), hot.groups.len());
    for base in ["ナツメa_4077", "ナツメa_0_4077"] {
        for ext in ["png", "tlg"] {
            if let Some((a, i)) = game.find(&format!("{base}.{ext}")) {
                println!(
                    "MATCH {base}.{ext} archive={} member={} rank={} bytes={}",
                    game.archives[a].path.display(),
                    game.archives[a].entries[i].name,
                    game.mount_rank(a, i),
                    game.archives[a].entries[i].size
                );
            }
        }
    }
    for (name, (a, i)) in game.members() {
        if matches!(ext_of(name).as_str(), "stand" | "sinfo")
            || ["system/standimage.tjs", "system/standinformation.tjs", "sysscn/diffimage2.tjs", "startup.tjs"].iter().any(|s| name.ends_with(s))
        {
            let path = out.join("definitions").join(name.replace(['/', '>', ':', '\\'], "_"));
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(path, game.archive(a)?.read(i)?)?;
        }
    }
    if std::env::var_os("VNAB_CAFE_FULL_PLANS").is_some() {
        let mut cg = std::collections::BTreeSet::new();
        for group in viewer.groups.iter().filter(|g| g.shelf == Shelf::Cg) {
            for p in group.items.iter().flat_map(|i| &i.pictures) {
                let at = match p.shape {
                    Shape::Member(a, i) => Some((a, i)),
                    Shape::PimgVariant { at, .. } => Some(at),
                    _ => None,
                };
                if let Some(at) = at.filter(|&at| member_ext(&game, at) == "pimg") {
                    cg.insert(at);
                }
            }
        }
        let (mut prefixes, mut bytes, mut checked) = (0u64, 0u64, 0);
        for (a, i) in cg {
            let head = game.picture_head(a, i, 64)?;
            let size = game.archives[a].entries[i].size;
            if let Some(end) = crate::psb::Psb::metadata_len(&head, size) {
                let metadata = sheet::pimg_metadata(&game, &Cache::default(), a, i)?.context("fast PIMG")?;
                let complete = sheet::open(&game, &Cache::default(), a, i)?.context("complete PIMG")?;
                ensure!(metadata == complete.pimg, "CG metadata mismatch: {}", game.archives[a].entries[i].name);
                checked += 1;
                prefixes += end as u64;
                bytes += size;
            }
        }
        println!("CAFE_CG_METADATA checked={checked} prefix_bytes={prefixes} file_bytes={bytes}");
        ensure!(checked > 0, "no actual CG prefix checked");
    }
    let baseline = std::env::var_os("VNAB_CAFE_BASELINE").is_some();
    let full_plans = std::env::var_os("VNAB_CAFE_FULL_PLANS").is_some();
    let mut failures = Vec::new();
    let (mut items, mut variants, mut rendered, mut plans) = (0, 0, 0, 0);
    let mut poses = std::collections::BTreeSet::new();
    let mut sheets = HashMap::new();
    let mut bindings = HashMap::new();
    let expected: std::collections::BTreeSet<_> =
        definitions.by_image.keys().filter_map(|base| ["pimg", "pbd", "txt"].iter().find_map(|ext| game.find(&format!("{base}.{ext}")))).collect();
    let mut rows = vec!["group\titem\tvariants\tchecked\terrors".to_owned()];
    let start = Instant::now();
    for group in &viewer.groups {
        for item in &group.items {
            let pictures: Vec<_> = item.pictures.iter().filter(|p| matches!(p.shape, Shape::Stand { .. })).collect();
            if pictures.is_empty() {
                continue;
            }
            items += 1;
            variants += pictures.len();
            let before = failures.len();
            let mut checked = 0;
            for (n, picture) in pictures.iter().enumerate() {
                let Shape::Stand { at, .. } = picture.shape else { unreachable!() };
                poses.insert(at);
                if !full_plans && n != 0 && n != pictures.len() - 1 {
                    continue;
                }
                checked += 1;
                let result = (|| -> Result<()> {
                    if full_plans {
                        if !sheets.contains_key(&at) {
                            sheets.insert(at, sheet::open(&game, &viewer.cache, at.0, at.1)?.context("portrait table")?);
                        }
                        let table = &sheets[&at];
                        let Shape::Stand { sinfo, dress, diff, face, .. } = &picture.shape else { unreachable!() };
                        let shown = sinfo.shown(&table.pimg, dress, diff, face)?;
                        let layers = table.pimg.painted(&shown);
                        ensure!(!layers.is_empty(), "empty visible layer selection");
                        for i in layers {
                            if let Some(name) = table.pimg.layers[i].resource.as_ref() {
                                let found = bindings.entry(name.clone()).or_insert_with(|| compose::find_image(&game, name).ok().flatten());
                                ensure!(found.is_some(), "missing selected image {name}");
                            }
                        }
                    }
                    plans += 1;
                    if n == 0 || n == pictures.len() - 1 {
                        let plan = viewer.plan(picture)?;
                        ensure!(!plan.parts.is_empty(), "empty composition plan");
                        let image = compose::render(&game, &viewer.cache, &plan)?;
                        ensure!(image.rgba.chunks_exact(4).any(|p| p[3] != 0), "empty alpha");
                        if rendered < 3 {
                            std::fs::write(out.join(format!("preview-{rendered}.png")), images::to_png(&image)?)?;
                        }
                        rendered += 1;
                    }
                    Ok(())
                })();
                if let Err(e) = result {
                    failures.push(format!("{} / {} / {}: {e:#}", group.title, item.title, picture.name));
                }
                if baseline && failures.len() >= 3 {
                    break;
                }
            }
            rows.push(format!("{}\t{}\t{}\t{checked}\t{}", group.title, item.title, pictures.len(), failures.len() - before));
            if baseline && failures.len() >= 3 {
                break;
            }
        }
        if baseline && failures.len() >= 3 {
            break;
        }
    }
    std::fs::write(out.join("coverage.tsv"), rows.join("\n"))?;
    std::fs::write(out.join("failures.txt"), failures.join("\n"))?;
    println!(
        "CAFE_AUDIT baseline={baseline} poses={} items={items} variants={variants} plans={plans} rendered={rendered} failures={} secs={:.3}",
        poses.len(),
        failures.len(),
        start.elapsed().as_secs_f64()
    );
    for f in failures.iter().take(5) {
        println!("FAIL {f}");
    }
    if !baseline {
        ensure!(expected.is_subset(&poses), "some declared stand poses were not visited");
        println!("CAFE_DECLARATIONS expected={} visited={} unique_image_bindings={}", expected.len(), poses.len(), bindings.len());
        ensure!(failures.is_empty(), "CafeStella portrait coverage failures");
    }
    Ok(())
}
