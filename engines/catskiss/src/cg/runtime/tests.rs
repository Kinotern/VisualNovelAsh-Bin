use super::*;
use vnab_core::engine::Gallery;
fn event_context(row: &super::super::game_tables::Row) -> Result<rules::Context> {
    let mut ctx = rules::Context {
        friendliness: match row.get("好感值") {
            "低" => 0,
            "中" => 250,
            _ => 350,
        },
        awake: row.get("觸發時間") != "睡眠",
        ..Default::default()
    };
    for (key, target) in [("清醒度", &mut ctx.wake), ("女f", &mut ctx.gf), ("男f", &mut ctx.bf)] {
        let value = row.get(key);
        if !value.is_empty() && value != "all" {
            let r = Range::parse(value)?;
            *target = (0..=100).find(|&n| r.matches(n as f32)).context("condition has no state in game bounds")?;
        }
    }
    if row.get("重複方式") == "ONE_AFTER_ORGASM" {
        ctx.orgasms = 1;
    }
    if !row.get("部位道具編號").is_empty() {
        ctx.trigger = row.get("部位道具編號").split(',').next().unwrap().parse()?;
    }
    Ok(ctx)
}
#[test]
#[ignore = "requires local CatKiss; replays all declared night-event entries without image decoding"]
fn replay_all_declared_events() -> Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("VNAB_CATSKISS_GAME").context("game root")?);
    let game = crate::engine::game(&root);
    let task = Task::silent();
    let gallery = super::super::CatsGallery::build(&game, crate::gallery::build(&game, &task)?, &task)?;
    let runtime = &gallery.runtime;
    let table = runtime.catalog.tables.get("NightEvent")?;
    let mut failures = Vec::new();
    let mut completed = 0;
    for (event, row) in table.rows.iter().enumerate() {
        let Some((model_key, model)) = gallery.models.iter().find(|(_, m)| m.label == row.get("cg編號")) else {
            anyhow::bail!("event model missing");
        };
        let ctx = event_context(row)?;
        let item = format!("{model_key}:play");
        let key = Runtime::encode(&item, event as i32, &ctx, false);
        let scene = runtime.open(model.clone(), &item, &key)?;
        let mut paths = 0;
        for seed in [1, 2, 13] {
            let mut pending = vec![Request { time: 0., seed, inputs: Vec::new() }];
            let mut explored = 0;
            while let Some(mut request) = pending.pop() {
                explored += 1;
                ensure!(explored <= 256, "event branch count exceeds test bound");
                let mut done = false;
                for _ in 0..4096 {
                    let sample = match scene.source.sample(request.clone(), &task) {
                        Ok(s) => s,
                        Err(e) => {
                            failures.push(format!("{} seed={seed}: {e:#}", row.get("劇情編號")));
                            break;
                        }
                    };
                    sample.check()?;
                    if let Some(wait) = sample.wait.clone() {
                        let shown = Request { time: wait.at, ..request.clone() };
                        ensure!(scene.source.sample(shown, &task)? == sample, "presented-time replay differs");
                        if wait.choices.is_empty() {
                            done = true;
                            break;
                        }
                        if request.time + 1e-8 < wait.until {
                            request.time = wait.until;
                            continue;
                        }
                        for choice in (1..wait.choices.len()).rev() {
                            let mut branch = request.clone();
                            branch.inputs.push(scene::Input { at: wait.at, choice: choice as u32 });
                            branch.time = wait.at;
                            pending.push(branch);
                        }
                        request.inputs.push(scene::Input { at: wait.at, choice: 0 });
                        request.time = wait.at;
                    } else {
                        request.time += 0.5;
                        if request.time > 3600. {
                            failures.push(format!("{}: timeline exceeded limit", row.get("劇情編號")));
                            break;
                        }
                    }
                }
                ensure!(done, "event path did not end: {} seed={seed}", row.get("劇情編號"));
                paths += 1;
            }
        }
        println!("EVENT_PATHS row={} label={} paths={paths}", event + 1, row.get("劇情編號"));
        completed += 1;
    }
    for e in &failures {
        println!("EVENT_REPLAY_FAILURE {e}");
    }
    println!("EVENT_REPLAY completed={completed}/{} failures={}", table.rows.len(), failures.len());
    ensure!(completed == table.rows.len(), "some night events were not fully replayed");
    Ok(())
}

#[test]
#[ignore = "requires local CatKiss; native control visibility and action replay"]
fn replay_declared_controls() -> Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("VNAB_CATSKISS_GAME").context("game root")?);
    let game = crate::engine::game(&root);
    let task = Task::silent();
    let gallery = super::super::CatsGallery::build(&game, crate::gallery::build(&game, &task)?, &task)?;
    let mut total = 0;
    for (model_key, model) in &gallery.models {
        let defaults = gallery.runtime.facets(model, &BTreeMap::new()).into_iter().map(|(key, _, choices)| (key, choices[0].0.clone())).collect();
        ensure!(gallery.runtime.context(model, &defaults)? == rules::Context::default(), "UI facet defaults differ from runtime");

        for awake in [false, true] {
            let ctx = rules::Context { awake, wake: if awake { 100 } else { 40 }, ..Default::default() };
            for (event, name, _, _) in gallery.runtime.controls(model, &ctx)? {
                let item = format!("{model_key}:play");
                let key = Runtime::encode(&item, event, &ctx, false);
                let scene = gallery.runtime.open(model.clone(), &item, &key)?;
                let mut request = Request { time: 0., seed: 7, inputs: Vec::new() };
                let mut done = false;
                for _ in 0..4096 {
                    let sample = scene.source.sample(request.clone(), &task).with_context(|| format!("{} {name} awake={awake}", model.label))?;
                    sample.check()?;
                    if let Some(wait) = sample.wait {
                        if wait.choices.is_empty() {
                            done = true;
                            break;
                        }
                        if request.time + 1e-8 < wait.until {
                            request.time = wait.until;
                        } else {
                            request.inputs.push(scene::Input { at: wait.at, choice: 0 });
                            request.time = wait.at;
                        }
                    } else {
                        request.time += 0.5;
                    }
                }
                ensure!(done, "control did not finish: {name}");
                total += 1;
            }
        }
    }
    let mut item_total = 0;
    for (model_key, model) in &gallery.models {
        let rules = model.graph.datasets.values().find(|r| r.roots.contains(&model.definition.component)).context("rules missing")?;
        for id in rules.parts.keys() {
            let ctx = rules::Context { equipped: vec![*id], ..Default::default() };
            for (event, name, _, _) in gallery.runtime.item_controls(model, &ctx)? {
                let item = format!("{model_key}:play");
                let key = Runtime::encode(&item, event, &ctx, false);
                let scene = gallery.runtime.open(model.clone(), &item, &key)?;
                let mut request = Request { time: 0., seed: 11, inputs: Vec::new() };
                let mut done = false;
                for _ in 0..4096 {
                    let sample = scene.source.sample(request.clone(), &task).with_context(|| format!("item action {name}"))?;
                    if let Some(wait) = sample.wait {
                        if wait.choices.is_empty() {
                            done = true;
                            break;
                        }
                        if request.time + 1e-8 < wait.until {
                            request.time = wait.until;
                        } else {
                            request.inputs.push(scene::Input { at: wait.at, choice: 0 });
                            request.time = wait.at;
                        }
                    } else {
                        request.time += 0.5;
                    }
                }
                ensure!(done, "item action did not finish");
                item_total += 1;
            }
        }
    }
    println!("ITEM_ACTION_REPLAY selected-item-contexts={item_total}");
    ensure!(item_total > 0);
    println!("CONTROL_REPLAY active-context-actions={total}");
    ensure!(total > 0);
    Ok(())
}
#[cfg(windows)]
#[test]
#[ignore = "requires local CatKiss and D3D11; native current-frame and replay validation"]
fn gpu_current_frame_replay() -> Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("VNAB_CATSKISS_GAME").context("game root")?);
    let game = crate::engine::game(&root);
    let task = Task::silent();
    let start = std::time::Instant::now();
    let gallery = super::super::CatsGallery::build(&game, crate::gallery::build(&game, &task)?, &task)?;
    println!("GALLERY_OPEN metadata_ms={}", start.elapsed().as_millis());
    for (model_key, model) in &gallery.models {
        let ctx = rules::Context::default();
        let item = format!("{model_key}:play");
        let key = Runtime::encode(&item, -1, &ctx, false);
        let scene = gallery.runtime.open(model.clone(), &item, &key)?;
        if model.label == "AC04" {
            let export_root = std::path::PathBuf::from(std::env::var_os("VNAB_CATSKISS_AUDIT").context("audit path")?).join("composed/runtime_export_states");
            let alternate = rules::Context { gf: 50, ..ctx.clone() };
            let other = Runtime::encode(&item, -1, &alternate, false);
            ensure!(gallery.export(&[(item.clone(), key.clone()), (item.clone(), other.clone())], &export_root, &task)? == 2);
            let first = export_root.join("cg").join(super::super::runtime_export_name(&item, &key));
            let second = export_root.join("cg").join(super::super::runtime_export_name(&item, &other));
            ensure!(first != second && first.is_file() && second.is_file(), "state exports overwrote one another");
            for path in [&first, &second] {
                let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path)?));
                let reader = decoder.read_info()?;
                ensure!([reader.info().width, reader.info().height] == [1920, 1080], "export did not use native size");
            }
        }
        let request = Request { time: 0., seed: 17, inputs: Vec::new() };
        let sample = scene.source.sample(request.clone(), &task)?;
        assert_eq!(sample, scene.source.sample(request.clone(), &task)?);
        let mut textures = std::collections::HashMap::new();
        for draw in &sample.draws {
            if !textures.contains_key(&draw.texture) {
                textures.insert(draw.texture.clone(), scene.source.texture(&draw.texture, &task)?);
            }
        }
        let expected = vnab_scene::reference::render(scene.size, &sample, &textures, &task)?;
        let mut renderer = vnab_scene::Renderer::new(scene.size, 1920)?;
        let actual = renderer.render(&sample, scene.source.as_ref(), &task)?;
        ensure!([actual.width, actual.height] == [1920, 1080]);
        let mut sum = 0u64;
        let mut worst = 0;
        let mut outliers = 0;
        for (a, b) in actual.pixels.iter().zip(&expected.pixels) {
            let d = a.abs_diff(*b);
            sum += u64::from(d);
            worst = worst.max(d);
            if d > 4 {
                outliers += 1;
            }
        }
        let mean = sum as f64 / actual.pixels.len() as f64;
        println!("CG_GPU {} mean={mean:.5} worst={worst} outliers={outliers}", model.label);
        ensure!(mean < 0.5 && outliers < actual.pixels.len() / 200, "native GPU frame mismatch");
        let exported = renderer.render(&scene.source.sample(request.clone(), &task)?, scene.source.as_ref(), &task)?;
        ensure!(actual.pixels == exported.pixels, "same displayed request changed export");
        let mut preview = vnab_scene::Renderer::new(scene.size, 1280)?;
        let mut times = Vec::new();
        for i in 0..90 {
            let t = std::time::Instant::now();
            let s = scene.source.sample(Request { time: f64::from(i) / 60., ..request.clone() }, &task)?;
            preview.render(&s, scene.source.as_ref(), &task)?;
            times.push(t.elapsed().as_secs_f64() * 1000.);
        }
        times.sort_by(f64::total_cmp);
        println!("CG_GPU_TIMING {} median_ms={:.3} p95_ms={:.3}", model.label, times[45], times[85]);
        let cancelled = Task::silent();
        cancelled.cancel();
        ensure!(scene.source.sample(request, &cancelled).is_err());
    }
    Ok(())
}

#[test]
#[ignore = "requires local CatKiss; condition-derived action feedback entries"]
fn replay_action_feedback() -> Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("VNAB_CATSKISS_GAME").context("game root")?);
    let game = crate::engine::game(&root);
    let task = Task::silent();
    let gallery = super::super::CatsGallery::build(&game, crate::gallery::build(&game, &task)?, &task)?;
    let mut paths = 0;
    for model in gallery.models.values() {
        println!("ACTION_PARTS {} {:?}", model.label, Runtime::action_parts(model));
    }
    let model = gallery.models.values().find(|m| Runtime::action_parts(m).contains("10")).context("no model declares action part 10")?;
    let mut ctx = rules::Context { wake: 100, friendliness: 350, gf_change: 2, action_part: "10".into(), ..Default::default() };
    ensure!(gallery.runtime.histories(model, &ctx)?.len() == 4, "partial-history choices missing");
    ensure!(gallery.runtime.feedback(model, &ctx)?.iter().any(|e| e.label == "ACT058"));
    ctx.action_history.insert("ACT058".into());
    ensure!(gallery.runtime.feedback(model, &ctx)?.iter().any(|e| e.label == "ACT059"), "second first-scene was hidden by a single boolean");
    ctx.action_history.insert("ACT059".into());
    ensure!(gallery.runtime.feedback(model, &ctx)?.iter().all(|e| e.label != "ACT058" && e.label != "ACT059"));
    for (model_key, model) in &gallery.models {
        let mut unique = BTreeMap::new();
        for wake in [0, 40, 100] {
            for friendliness in [0, 250, 350] {
                for gf_change in 0..5 {
                    for action_part in Runtime::action_parts(model) {
                        for (history, _) in gallery
                            .runtime
                            .histories(model, &rules::Context { wake, friendliness, gf_change, action_part: action_part.clone(), ..Default::default() })?
                        {
                            let ctx = rules::Context {
                                wake,
                                friendliness,
                                gf_change,
                                action_part: action_part.clone(),
                                action_history: history.split(',').filter(|s| !s.is_empty()).map(str::to_owned).collect(),
                                awake: wake == 100,
                                ..Default::default()
                            };
                            for entry in gallery.runtime.feedback(model, &ctx)? {
                                unique.entry((entry.event, entry.label)).or_insert(ctx.clone());
                            }
                        }
                    }
                }
            }
        }
        for ((event, label), ctx) in unique {
            let item = format!("{model_key}:play");
            let key = Runtime::encode(&item, event, &ctx, false);
            let scene = gallery.runtime.open(model.clone(), &item, &key)?;
            let mut request = Request { time: 0., seed: 2, inputs: Vec::new() };
            let mut done = false;
            for _ in 0..4096 {
                let sample = scene.source.sample(request.clone(), &task).with_context(|| format!("{} feedback {label}", model.label))?;
                sample.check()?;
                if let Some(wait) = sample.wait {
                    if wait.choices.is_empty() {
                        done = true;
                        break;
                    }
                    if request.time + 1e-8 < wait.until {
                        request.time = wait.until;
                    } else {
                        request.inputs.push(scene::Input { at: wait.at, choice: 0 });
                        request.time = wait.at;
                    }
                } else {
                    request.time += 0.5;
                }
            }
            ensure!(done, "feedback did not end: {label}");
            paths += 1;
        }
    }
    println!("FEEDBACK_REPLAY model-row-labels={paths}");
    ensure!(paths > 0);
    Ok(())
}

#[cfg(windows)]
#[test]
#[ignore = "requires local CatKiss and D3D11; verifies a real timed command and native resampling"]
fn gpu_timed_story_frame() -> Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("VNAB_CATSKISS_GAME").context("game root")?);
    let game = crate::engine::game(&root);
    let task = Task::silent();
    let gallery = super::super::CatsGallery::build(&game, crate::gallery::build(&game, &task)?, &task)?;
    for (event, row) in gallery.runtime.catalog.tables.get("NightEvent")?.rows.iter().enumerate() {
        let (model_key, model) = gallery.models.iter().find(|(_, m)| m.label == row.get("cg編號")).context("model missing")?;
        let item = format!("{model_key}:play");
        let key = Runtime::encode(&item, event as i32, &event_context(row)?, false);
        let scene = gallery.runtime.open(model.clone(), &item, &key)?;
        let mut request = Request { time: 0., seed: 29, inputs: Vec::new() };
        for _ in 0..4096 {
            let before = scene.source.sample(request.clone(), &task)?;
            let later = Request { time: request.time + 0.05, ..request.clone() };
            let after = scene.source.sample(later.clone(), &task)?;
            if before.draws != after.draws {
                let mut preview = vnab_scene::Renderer::new(scene.size, 1280)?;
                let a = preview.render(&before, scene.source.as_ref(), &task)?;
                let b = preview.render(&after, scene.source.as_ref(), &task)?;
                ensure!(a.pixels != b.pixels, "timed draw changes did not reach visible pixels");
                let mut native = vnab_scene::Renderer::new(scene.size, 1920)?;
                let full = native.render(&after, scene.source.as_ref(), &task)?;
                ensure!([full.width, full.height] == [1920, 1080]);
                let repeated = scene.source.sample(later.clone(), &task)?;
                let exported = native.render(&repeated, scene.source.as_ref(), &task)?;
                ensure!(full.pixels == exported.pixels, "timed frame export changed the displayed state");
                println!(
                    "TIMED_GPU_FRAME model={} row={} from={:.3} to={:.3} native={}x{} inputs={}",
                    model.label,
                    event + 1,
                    request.time,
                    later.time,
                    full.width,
                    full.height,
                    later.inputs.len()
                );
                return Ok(());
            }
            if let Some(wait) = before.wait {
                if wait.choices.is_empty() {
                    break;
                }
                request.inputs.push(scene::Input { at: wait.at, choice: 0 });
                request.time = wait.at;
            } else {
                request = later;
            }
        }
    }
    anyhow::bail!("no declared timed visual command was exercised")
}
