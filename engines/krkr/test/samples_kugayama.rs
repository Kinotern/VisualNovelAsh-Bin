//! Optional installed-game check. All output goes to an external work directory.
use super::*;

#[test]
#[ignore = "requires VNAB_KUGAYAMA_GAME and VNAB_KUGAYAMA_OUT"]
fn kugayama_facegroups_and_gallery() -> Result<()> {
    let root = std::env::var_os("VNAB_KUGAYAMA_GAME").context("VNAB_KUGAYAMA_GAME")?;
    let out = std::path::PathBuf::from(std::env::var_os("VNAB_KUGAYAMA_OUT").context("VNAB_KUGAYAMA_OUT")?);
    std::fs::create_dir_all(&out)?;
    let game = Arc::new(Game::open(Some(root.into()), Some(out.join("work")))?);
    let mut definitions = 0;
    for (name, at) in game.members() {
        if ext_of(name) == "sinfo" {
            let info = Sinfo::parse(&read_text(&game, at)?).with_context(|| name.to_owned())?;
            for (dress, pose) in info.dresses() {
                let faces = info.faces(&dress, &pose);
                ensure!(!faces.is_empty(), "no expressions: {name}");
                if name.ends_with("evcg15.sinfo") {
                    ensure!(faces.len() == 36, "evcg15: {}", faces.len());
                }
            }
            definitions += 1;
        }
    }
    let viewer = Viewer::new(&game)?;
    let mut checked = 0;
    let mut rendered = 0;
    let mut empty = 0;
    let mut failures = Vec::new();
    for group in &viewer.groups {
        for item in &group.items {
            let pics: Vec<_> = item.pictures.iter().filter(|p| matches!(p.shape, Shape::Stand { .. })).collect();
            if pics.is_empty() {
                continue;
            }
            for (i, pic) in pics.iter().enumerate() {
                if !item.title.contains("evcg15") && i != 0 && i != pics.len() - 1 {
                    continue;
                }
                let result = (|| -> Result<()> {
                    let plan = viewer.plan(pic)?;
                    let is_empty = plan.parts.is_empty();
                    let image = compose::render(&game, &viewer.cache, &plan)?;
                    let visible = image.rgba.chunks_exact(4).any(|p| p[3] != 0);
                    if is_empty {
                        ensure!(!visible, "empty selection produced pixels");
                        empty += 1;
                    } else {
                        ensure!(visible, "empty alpha");
                    }
                    if rendered < 3 {
                        std::fs::write(out.join(format!("representative-{rendered}.png")), images::to_png(&image)?)?;
                    }
                    rendered += 1;
                    Ok(())
                })();
                checked += 1;
                if let Err(e) = result {
                    failures.push(format!("{} / {} / {}: {e:#}", group.title, item.title, pic.name));
                }
            }
        }
    }
    std::fs::write(out.join("failures.txt"), failures.join("\n"))?;
    println!(
        "KUGAYAMA definitions={definitions} groups={} checked={checked} rendered={rendered} empty={empty} failures={}",
        viewer.groups.len(),
        failures.len()
    );
    ensure!(definitions > 40 && checked > 20, "insufficient coverage");
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

#[test]
#[ignore = "requires VNAB_KUGAYAMA_GAME and VNAB_KUGAYAMA_OUT"]
fn kugayama_independent_face_controls() -> Result<()> {
    let root = std::env::var_os("VNAB_KUGAYAMA_GAME").context("VNAB_KUGAYAMA_GAME")?;
    let out = std::path::PathBuf::from(std::env::var_os("VNAB_KUGAYAMA_OUT").context("VNAB_KUGAYAMA_OUT")?);
    std::fs::create_dir_all(&out)?;
    let game = Arc::new(Game::open(Some(root.into()), Some(out.join("work")))?);
    let viewer = Viewer::new(&game)?;
    let mut items = 0;
    let mut rendered = 0;
    let mut ev15 = 0;
    let mut large = 0;
    let mut failures = Vec::new();
    for group in viewer.index() {
        for item in group.items {
            let facets = viewer.facets(&item.key);
            if facets.is_empty() {
                continue;
            }
            items += 1;
            let mut cases = vec![facets.iter().filter_map(|(key, _, choices)| choices.last().map(|v| (key.clone(), v.0.clone()))).collect::<BTreeMap<_, _>>()];
            if item.label.starts_with("evcg15 ") {
                cases = vec![BTreeMap::new()];
                for (key, _, choices) in &facets {
                    cases = cases
                        .into_iter()
                        .flat_map(|case| {
                            choices.iter().map(move |choice| {
                                let mut next = case.clone();
                                next.insert(key.clone(), choice.0.clone());
                                next
                            })
                        })
                        .collect();
                }
                ensure!(cases.len() == 36, "evcg15 expected 36 choices");
                ev15 += cases.len();
            }
            for selection in cases {
                let result = (|| -> Result<()> {
                    let variants = viewer.variants_with(&item.key, &selection);
                    ensure!(variants.len() == 1, "more than current composition generated");
                    let key = &variants[0].0;
                    let (_, _, picture) = viewer.picture(&item.key, key)?;
                    if item.label.starts_with("evcg20 ") {
                        let Shape::Stand { sinfo, dress, diff, face, .. } = &picture.shape else { anyhow::bail!("not a stand") };
                        ensure!(!sinfo.faces(dress, diff).contains(face), "did not test a genuinely arbitrary combination");
                        large += 1;
                    }
                    let plan = viewer.plan(&picture)?;
                    let image = compose::render(&game, &viewer.cache, &plan)?;
                    ensure!(image.width > 0 && image.height > 0, "invalid canvas");
                    if !plan.parts.is_empty() {
                        ensure!(image.rgba.chunks_exact(4).any(|p| p[3] != 0), "unexpected blank image");
                    }
                    rendered += 1;
                    Ok(())
                })();
                if let Err(e) = result {
                    failures.push(format!("{}: {e:#}", item.label));
                }
            }
        }
    }
    std::fs::write(out.join("free-control-failures.txt"), failures.join("\n"))?;
    println!("KUGAYAMA_FREE items={items} rendered={rendered} evcg15={ev15} beyond_representatives={large} failures={}", failures.len());
    ensure!(items > 50 && ev15 == 72 && large > 0, "incomplete control coverage");
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}
