//! Opt-in installed Amakano3 audit. Reads game inputs; renders only in memory.
use anyhow::{Context, Result};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};
use vnab_core::{
    Task,
    engine::{Gallery, Shelf},
};
use vnab_psb::{
    emote::{Model, Package, Play},
    psb::Psb,
};

fn root() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("VNAB_ARTEMIS_GAME").context("set VNAB_ARTEMIS_GAME")?))
}

#[test]
#[ignore = "requires VNAB_ARTEMIS_GAME; all named timelines, in-memory sparse renders only"]
fn local_all_timelines() -> Result<()> {
    let task = Task::silent();
    let catalog = crate::catalog::Catalog::open(&root()?, &task)?;
    let mut names: Vec<_> = catalog.names().filter(|n| n.ends_with(".psb")).map(str::to_owned).collect();
    names.sort();
    let filter = std::env::var("VNAB_ARTEMIS_MODEL").ok();
    if let Some(needle) = &filter {
        names.retain(|n| n.contains(needle));
    }
    anyhow::ensure!(!names.is_empty(), "no selected models");
    let requested = names.len();
    let mut models = 0;
    let mut named = 0;
    let mut samples = 0;
    let mut transparent = 0;
    let mut failures = Vec::new();
    for name in names {
        let begin = std::time::Instant::now();
        let result = (|| -> Result<()> {
            // Deliberately bypass Package's global keep-one cache. Each model is
            // dropped before reading the next model; output images are discarded.
            let psb = Arc::new(Psb::parse(&catalog.read(&name, &task)?)?);
            let package = Package { model: Model::open(&psb)?, psb };
            let plays = package.model.plays();
            let timeline_count = plays.iter().filter(|(_, p)| matches!(p, Play::Timeline(_))).count();
            let mut passed = 0;
            for (label, play) in &plays {
                let length = package.model.length(play);
                if length > 7200 {
                    failures.push(format!("{name} [{label}] length {length} exceeds explicit audit bound"));
                    continue;
                }
                let last = length.saturating_sub(1);
                let mut ticks = vec![0, last / 2, last];
                ticks.sort_unstable();
                ticks.dedup();
                match package.sample_frames_with_values(play, &BTreeMap::new(), 48, &ticks, &task) {
                    Ok(images) => {
                        anyhow::ensure!(images.len() == ticks.len(), "sample count mismatch");
                        for (image, tick) in images.into_iter().zip(&ticks) {
                            anyhow::ensure!(image.width > 0 && image.height > 0 && image.width.max(image.height) <= 48, "invalid sample dimensions");
                            anyhow::ensure!(image.rgba.len() == image.width as usize * image.height as usize * 4, "invalid sample raster length");
                            if !image.rgba.as_chunks::<4>().0.iter().any(|p| p[3] != 0) {
                                transparent += 1;
                                println!("TRANSPARENT {name} [{label}] tick={tick}");
                            }
                            samples += 1;
                        }
                        passed += 1;
                    }
                    Err(e) => failures.push(format!("{name} [{label}] ticks={ticks:?}: {e:#}")),
                }
            }
            named += timeline_count;
            models += 1;
            println!("TIMELINES model={models} {name} named={timeline_count} plays={} passed={passed} elapsed={:?}", plays.len(), begin.elapsed());
            Ok(())
        })();
        if let Err(e) = result {
            failures.push(format!("{name}: {e:#}"));
        }
    }
    for fail in &failures {
        println!("FAIL {fail}");
    }
    println!("ALL_TIMELINES models={models} named={named} samples={samples} transparent={transparent} failures={}", failures.len());
    anyhow::ensure!(models == requested, "only parsed {models}/{requested} selected models");
    if filter.is_none() {
        anyhow::ensure!(models == 132, "expected installed Amakano3's 132 models, got {models}");
    }
    anyhow::ensure!(failures.is_empty(), "{} timeline failures", failures.len());
    Ok(())
}

#[test]
#[ignore = "requires VNAB_ARTEMIS_GAME; all image IPT and CG renders, no image export"]
fn local_all_compositions_and_categories() -> Result<()> {
    let task = Task::silent();
    let lib = crate::gallery::Library::open(&root()?, &task)?;
    let declarations = crate::gallery::declared_cg(&lib.catalog, &task)?.context("installed game has no official CG declarations")?;
    for missing in &declarations.missing {
        println!("MISSING_DECLARED_CG {missing}");
    }
    println!(
        "OFFICIAL_CG sets={} declared={} resolved={} missing={}",
        declarations.sets,
        declarations.resources.len() + declarations.missing.len(),
        declarations.resources.len(),
        declarations.missing.len()
    );
    let mut failures = Vec::new();
    let mut compositions = 0;
    let mut non_image_ipt = 0;
    let mut names: Vec<_> = lib.catalog.names().filter(|n| n.ends_with(".ipt")).map(str::to_owned).collect();
    names.sort();
    for name in names {
        if !crate::ipt::is_image(&lib.catalog.read(&name, &task)?) {
            non_image_ipt += 1;
            continue;
        }
        match lib.catalog.render(&name, &task).and_then(|frames| {
            anyhow::ensure!(!frames.is_empty(), "no frames");
            for frame in frames {
                frame.check()?;
            }
            Ok(())
        }) {
            Ok(()) => compositions += 1,
            Err(e) => failures.push(format!("{name}: {e:#}")),
        }
    }
    let mut cg = 0;
    let mut raw = 0;
    for group in lib.index() {
        println!("CATEGORY {:?} {} {}", group.shelf, group.name, group.items.len());
        if group.name == "CG 原始切片" {
            raw += group.items.len();
        }
        if group.shelf == Shelf::Cg {
            for item in group.items {
                cg += 1;
                if item.key.ends_with(".ipt") {
                    continue;
                }
                if let Err(e) = lib.catalog.render(&item.key, &task).and_then(|frames| {
                    for f in frames {
                        f.check()?;
                    }
                    Ok(())
                }) {
                    failures.push(format!("CG {}: {e:#}", item.key));
                }
            }
        }
    }
    anyhow::ensure!(cg == declarations.resources.len(), "official CG shelf differs from native declarations");
    anyhow::ensure!(declarations.sets == 117 && cg == 1007 && declarations.missing.len() == 4, "installed official CG inventory changed");
    for fail in &failures {
        println!("FAIL {fail}");
    }
    println!(
        "ALL_COMPOSITIONS image_ipt={compositions} other_ipt={non_image_ipt} cg={cg} raw_patches={raw} backgrounds={} failures={}",
        lib.backgrounds().len(),
        failures.len()
    );
    anyhow::ensure!(failures.is_empty(), "{} composition/category failures", failures.len());
    Ok(())
}

#[test]
fn official_cg_table_selects_ipt_restores_sd_and_reports_missing() -> Result<()> {
    use std::sync::atomic::Ordering;
    let root = std::env::temp_dir().join(format!("vnab-artemis-official-cg-{}-{}", std::process::id(), super::NEXT.fetch_add(1, Ordering::Relaxed)));
    anyhow::ensure!(!root.exists(), "fixture exists");
    std::fs::create_dir(&root)?;
    let result = (|| -> Result<()> {
        for dir in ["system/table", "image/ev/ev_a", "image/sd/sd_a"] {
            std::fs::create_dir_all(root.join(dir))?;
        }
        std::fs::write(
            root.join("system/table/list_windows.tbl"),
            b"csv={\nextra_cgmode={\nev_a={1,1,\"ev_a_01\",\"ev_a_02\"},\nsd_a={1,2,\"sd_a_01\"},\n},\n}",
        )?;
        std::fs::write(root.join("image/ev/ev_a/ev_a_01.ipt"), b"ipt={mode='cut',base={w=1,h=1},{file='ev_a_01',x=0,y=0}}")?;
        std::fs::write(root.join("image/ev/ev_a/ev_a_01.png"), b"patch")?;
        std::fs::write(root.join("image/ev/ev_a/unlisted.png"), b"other")?;
        std::fs::write(root.join("image/sd/sd_a/sd_a_01.png"), b"sd")?;
        let task = Task::silent();
        let lib = crate::gallery::Library::open(&root, &task)?;
        let declarations = crate::gallery::declared_cg(&lib.catalog, &task)?.unwrap();
        assert_eq!(declarations.sets, 2);
        assert_eq!(declarations.missing, ["image/ev/ev_a/ev_a_02"]);
        let cg: Vec<_> = lib.index().into_iter().filter(|g| g.shelf == Shelf::Cg).flat_map(|g| g.items.into_iter().map(|i| i.key)).collect();
        assert_eq!(cg, ["image/ev/ev_a/ev_a_01.ipt", "image/sd/sd_a/sd_a_01.png"]);
        Ok(())
    })();
    // Only remove the unique directory this test just created under the temp root.
    if root.parent() == Some(std::env::temp_dir().as_path()) {
        std::fs::remove_dir_all(&root)?;
    }
    result
}
