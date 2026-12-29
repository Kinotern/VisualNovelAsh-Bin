use super::*;
use serde_json::{Value as Json, json};
fn v(j: Json) -> Value {
    match j {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Bool(b),
        Json::Number(n) => n.as_i64().map(Value::Int).unwrap_or_else(|| Value::Double(n.as_f64().unwrap())),
        Json::String(s) => Value::Str(s),
        Json::Array(a) => Value::Arr(a.into_iter().map(v).collect()),
        Json::Object(o) => Value::Obj(o.into_iter().map(|(k, a)| (k, v(a))).collect()),
    }
}
fn num(n: f64) -> Json {
    json!({"instructions":[{"type":1,"argumentIndex":0}],"constantFloats":[n]})
}
#[test]
fn real_bytecode_loop_uses_absolute_time_and_keeps_one_image() {
    let block = v(
        json!({"contents":[{"type":21,"index":0},{"type":23,"index":0},{"type":21,"index":1},{"type":20,"index":0},{"type":14,"index":0}],"images":[{"key":"first","fullImageDetails":"first.png"},{"key":"second","fullImageDetails":"second.png"}],"times":[{"expression":num(1.)}],"pauses":[{"expression":num(0.5)}],"gotoLineContents":[{"targetLine":0}]}),
    );
    let mut a = Atl::new(Arc::new([("test".into(), block)].into()), "test", &[], "main", Placement::default(), 1).unwrap();
    let e = a.advance(0.).unwrap();
    assert!(matches!(&e[0],Event::Load(k) if k=="first"));
    assert!(a.advance(0.5).unwrap().is_empty());
    let e = a.advance(0.5).unwrap();
    assert!(matches!(&e[0],Event::Load(k) if k=="second"));
    let e = a.advance(0.5).unwrap();
    assert!(matches!(&e[0],Event::Load(k) if k=="first"));
    // time 1 is already past on the second loop, so it must not wait another second.
    assert!(e.iter().any(|e| matches!(e,Event::Load(k) if k=="second")));
}
#[test]
fn expression_does_not_execute_arbitrary_function() {
    let expr = v(
        json!({"instructions":[{"type":1,"argumentIndex":0},{"type":1,"argumentIndex":0},{"type":8,"argumentIndex":0}],"constantFloats":[0.],"constantStrings":["system"]}),
    );
    assert!(expression::parse(&expr).is_err());
    assert_eq!(expression::color("#f08").unwrap(), [1., 0., 136. / 255., 1.]);
}
#[test]
fn time_uses_runner_origin_across_an_ordinary_call() {
    let root = v(
        json!({"contents":[{"type":20,"index":0},{"type":12,"index":0}],"pauses":[{"expression":num(0.5)}],"gotoContents":[{"targetLabel":"child","isCall":1}]}),
    );
    let child = v(
        json!({"contents":[{"type":23,"index":0},{"type":21,"index":0}],"times":[{"expression":num(1.)}],"images":[{"key":"ready","fullImageDetails":"ready.png"}]}),
    );
    let mut a = Atl::new(Arc::new([("root".into(), root), ("child".into(), child)].into()), "root", &[], "main", Placement::default(), 1).unwrap();
    assert!(a.advance(0.).unwrap().is_empty());
    assert!(a.advance(0.5).unwrap().is_empty());
    assert!(a.advance(0.5).unwrap().iter().any(|e| matches!(e,Event::Load(k) if k=="ready")));
}
#[test]
fn replacing_child_tag_drops_old_face_instead_of_stacking() {
    let show = |name: &str| json!({"show":{"ImageName":name,"Variant":"face","HasParent":1,"Parent":"root"}});
    let root = v(json!({"contents":[{"type":1,"index":0},{"type":1,"index":1}],"showContents":[show("one"),show("two")]}));
    let leaf = |key: &str| v(json!({"contents":[{"type":21,"index":0}],"images":[{"key":key,"fullImageDetails":format!("{key}.png") }]}));
    let p = Program {
        blocks: Arc::new([("root".into(), root), ("one face".into(), leaf("one")), ("two face".into(), leaf("two"))].into()),
        prefabs: [("one".into(), Ok(Plan { size: [10, 10], parts: vec![] })), ("two".into(), Ok(Plan { size: [10, 10], parts: vec![] }))].into(),
        paths: HashMap::new(),
        sizes: Arc::new([("one".into(), [10, 10]), ("two".into(), [10, 10])].into()),
    };
    let node = Node::new(&p, &Root::image("root"), 1, 0).unwrap();
    assert_eq!(node.children.len(), 1);
    assert_eq!(node.children[0].tag, "face");
    assert!(matches!(&node.children[0].node.visual,Some(Visual::Native(p)) if p.size==[10,10]));
}
#[test]
fn failed_tick_cannot_resume_a_partially_advanced_tree() {
    let block = v(json!({
        "contents":[{"type":20,"index":0},{"type":99,"index":0}],
        "pauses":[{"expression":num(0.05)}]
    }));
    let program = Program { blocks: Arc::new([("bad".into(), block)].into()), prefabs: HashMap::new(), paths: HashMap::new(), sizes: Arc::new(HashMap::new()) };
    let mut run = Run::new(&program, &[Root::image("bad")], 1).unwrap();
    let task = Task::silent();
    let first = run.advance_to(&program, 60, &task).unwrap_err().to_string();
    let tick = run.tick;
    let second = run.advance_to(&program, 61, &task).unwrap_err().to_string();
    assert!(first.contains("instruction type 99"));
    assert_eq!(first, second);
    assert_eq!(run.tick, tick);
}

#[test]
fn audio_waits_are_discovered_through_shared_layers_and_calls() {
    let program = Program {
        blocks: Arc::new(
            [
                ("layer".into(), v(json!({"gotoContents":[{"targetLabel":"wait"}]}))),
                ("wait".into(), v(json!({"clrFlags":[{"flag":"hb"}],"gotoContents":[{"targetLabel":"layer"}]}))),
            ]
            .into(),
        ),
        prefabs: HashMap::new(),
        paths: HashMap::new(),
        sizes: Arc::new(HashMap::new()),
    };
    let mut root = Root::image("unused");
    root.layer_runtime = Some(layer::Spec { name: "master".into(), transform: "layer".into(), args: vec![], initial: Placement::default() });
    assert_eq!(program.audio_flags(&[root.clone(), root]), ["hb"]);
}

#[test]
#[ignore = "requires local DDLC Plus and D3D11"]
fn ddlcplus_runtime_samples() -> Result<()> {
    let root = std::path::PathBuf::from(std::env::var("VNAB_DDLCPLUS_GAME")?);
    let game = vnab_unity_browser::game::UnityGame::new(&root, &crate::engine::ADAPTER);
    let task = Task::silent();
    let blocks = super::super::blocks::load(&game, &task)?;
    let keys = super::super::blocks::image_keys(&blocks);
    let raw = Arc::new(UnityGallery::build(&game, &task)?);
    let prefabs = super::super::prefab::collect(&raw, &keys, &task)?;
    let defs = Definitions::new(blocks, prefabs);
    let program = Arc::new(Program::new(&defs));
    let mut failures = vec![];
    let mut keys = program.keys();
    keys.extend(["end_glitch1".into(), "yuri oneeye".into(), "monika 1a / dizzy".into(), "layer:rewind".into(), "layer:heartbeat".into()]);
    keys.sort();
    keys.dedup();
    for key in &keys {
        let key = key.as_str();
        let result = (|| -> Result<()> {
            let mut root = Root::image(if key == "monika 1a / dizzy" || key.starts_with("layer:") { "monika 1a" } else { key });
            if let Some(transform) = key.strip_prefix("layer:") {
                root.layer_runtime = Some(layer::Spec { name: "master".into(), transform: transform.into(), args: vec![], initial: Placement::default() })
            }
            if key == "monika 1a / dizzy" {
                root.transform = "dizzy".into();
                root.args = vec![v(json!({"expression":num(1.)})), v(json!({"expression":num(1.)}))];
            }
            let scene = program.open(raw.clone(), vec![root], [1280, 720])?;
            let mut gpu = vnab_scene::Renderer::new(scene.size, 384)?;
            let mut first = None;
            let mut first_draws = None;
            let mut differing = false;
            for time in [0., 0.5, 2., 10., 1., 1.] {
                let sample = scene.source.sample(scene::Request { inputs: Vec::new(), time, seed: 1 }, &task)?;
                if let Some(previous) = &first_draws {
                    differing |= previous != &sample
                } else {
                    first_draws = Some(sample.clone())
                }
                let frame = gpu.render(&sample, scene.source.as_ref(), &task)?;
                frame.check()?;
                if let Some(previous) = &first {
                    differing |= previous != &frame.pixels
                } else {
                    first = Some(frame.pixels.clone())
                }
                println!("RUNTIME {key} t={time} draws={}", sample.draws.len());
            }
            let a = scene.source.sample(scene::Request { inputs: Vec::new(), time: 1., seed: 1 }, &task)?;
            let b = scene.source.sample(scene::Request { inputs: Vec::new(), time: 1., seed: 1 }, &task)?;
            ensure!(a == b, "paused state changes");
            if ["mask_test2", "veins", "n_rects1", "m_rectstatic", "m_rectstatic2", "m_rectstatic3", "monika 1a / dizzy", "layer:rewind"].contains(&key) {
                ensure!(differing, "procedural sample never changes")
            }
            Ok(())
        })();
        if let Err(e) = result {
            failures.push(format!("{key}: {e:#}"))
        }
    }
    // Ten minutes of logical playback stores only current noise/ATL state.
    let scene = program.open(raw, vec![Root::image("m_rectstatic")], [1280, 720])?;
    let initial = scene.source.sample(scene::Request { inputs: Vec::new(), time: 0., seed: 17 }, &task)?;
    for time in (10..=600).step_by(10) {
        let sample = scene.source.sample(scene::Request { inputs: Vec::new(), time: time as f64, seed: 17 }, &task)?;
        ensure!(sample.draws.len() == 32, "noise draw count grew over time")
    }
    let rewind = scene.source.sample(scene::Request { inputs: Vec::new(), time: 0., seed: 17 }, &task)?;
    ensure!(initial == rewind, "reset did not reproduce RNG and placement");
    println!("RUNTIME {}/{} samples validated; 600s logical noise loop retained 32 draws", keys.len() - failures.len(), keys.len());
    for f in &failures {
        eprintln!("RUNTIME FAILED {f}")
    }
    ensure!(failures.is_empty(), "{} runtime sample failures", failures.len());
    Ok(())
}
