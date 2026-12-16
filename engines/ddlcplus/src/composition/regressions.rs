//! Independent regressions for verified runtime behavior.
use super::{
    Asset,
    definitions::{Definition, Definitions},
    placement::Placement,
    render::{ID, Part, Plan},
    scenes,
};
use serde_json::{Value as Json, json};
use std::{collections::HashMap, sync::Arc};
use vnab_core::Task;
use vnab_unity::Value;
fn value(v: Json) -> Value {
    match v {
        Json::Null => Value::Null,
        Json::Bool(v) => Value::Bool(v),
        Json::Number(v) => {
            if let Some(v) = v.as_i64() {
                Value::Int(v)
            } else {
                Value::Double(v.as_f64().unwrap())
            }
        }
        Json::String(v) => Value::Str(v),
        Json::Array(v) => Value::Arr(v.into_iter().map(value).collect()),
        Json::Object(v) => Value::Obj(v.into_iter().map(|(k, v)| (k, value(v))).collect()),
    }
}
fn dummy() -> Definition {
    Definition { plan: Arc::new(Plan { size: [1280, 720], parts: vec![] }), delta: Placement::default(), notes: vec![] }
}
#[test]
fn verified_light_function_has_distinct_initial_and_peak_frames() {
    let block = value(
        json!({"contents":[{"type":8,"index":0}],"functionContents":[{"m_Function":{"FunctionData":"function monika_alpha","FunctionName":"_UnhandledExpression_1608185468"}}]}),
    );
    let mut defs = Definitions::new([("pulse".into(), block)].into(), HashMap::new());
    let (initial, _) = defs.transform("pulse", &[], &dummy(), "main").unwrap();
    assert_eq!(initial.alpha(), 0.);
    defs.set_sample(std::f64::consts::PI * 4., 0).unwrap();
    let (peak, notes) = defs.transform("pulse", &[], &dummy(), "main").unwrap();
    assert_eq!(peak.alpha(), 1.);
    assert!(notes.iter().any(|n| n.contains("12.5664")));
    assert!(defs.set_sample(f64::NAN, 0).is_err());
}
#[test]
fn random_choice_evaluates_one_declared_branch() {
    let expression = |n| json!({"instructions":[{"type":1,"argumentIndex":0}],"constantFloats":[n]});
    let transform = |n| json!({"TransformData":{"HasAlpha":1,"AlphaExpr":expression(n)}});
    let condition = json!({"instructions":[{"type":7,"argumentIndex":0},{"type":1,"argumentIndex":0},{"type":9,"argumentIndex":0}],"constantFloats":[0],"constantStrings":["randrangevalue"]});
    let block = value(
        json!({"contents":[{"type":24,"index":0},{"type":15,"index":0},{"type":18,"index":0},{"type":13,"index":0},{"type":18,"index":1}],"setRandomRanges":[{"Range":2}],"gotoLineUnlessContents":[{"targetLine":4,"compiledExpression":condition}],"immediateTransforms":[transform(0),transform(1)]}),
    );
    let mut defs = Definitions::new([("random".into(), block)].into(), HashMap::new());
    for choice in [0, 1] {
        defs.set_sample(0., choice).unwrap();
        let (p, n) = defs.transform("random", &[], &dummy(), "main").unwrap();
        assert_eq!(p.alpha(), choice as f64);
        assert!(n.iter().any(|s| s.contains(&format!("取值 {choice}"))));
    }
}
#[test]
fn missing_static_call_keeps_the_current_cg_but_unknown_expression_does_not() {
    for dynamic in [false, true] {
        let image = value(json!({"contents":[{"type":21,"index":0}],"images":[{"key":"native","fullImageDetails":"cg/test_base.png"}]}));
        let story = value(
            json!({"isMainLabel":1,"contents":[{"type":3,"index":0},{"type":12,"index":0},{"type":0,"index":0}],"sceneContents":[{"scene":{"Image":"cg","HasLayer":0}}],"gotoContents":[{"targetLabel":if dynamic{""}else{"screen_missing_hide"},"isCall":1}]}),
        );
        let prefab = Plan {
            size: [1280, 720],
            parts: vec![Part {
                asset: Asset { key: "native".into(), size: [1280, 720], alternatives: vec![] },
                name: "images/cg/test_base.png".into(),
                matrix: ID,
                parent_offset: None,
                color: [1.; 4],
            }],
        };
        let mut defs = Definitions::new([("cg".into(), image), ("story".into(), story)].into(), [("native".into(), Ok(prefab))].into());
        let result = scenes::collect(&mut defs, &Task::silent()).unwrap();
        assert!(!result.scenes.is_empty());
        assert_eq!(result.scenes.iter().any(|s| s.plan.is_err()), dynamic);
    }
}
#[test]
fn unknown_image_functions_are_not_executed_or_silently_ignored() {
    let block =
        value(json!({"contents":[{"type":8,"index":0}],"functionContents":[{"m_Function":{"FunctionData":"function arbitrary","FunctionName":"arbitrary"}}]}));
    let defs = Definitions::new([("bad".into(), block)].into(), HashMap::new());
    assert!(defs.transform("bad", &[], &dummy(), "main").is_err());
}

#[test]
fn bounded_dynamic_calls_use_only_existing_numeric_labels() {
    let expression = value(
        json!({"instructions":[{"type":18,"argumentIndex":0},{"type":7,"argumentIndex":1},{"type":22,"argumentIndex":2},{"type":1,"argumentIndex":0},{"type":1,"argumentIndex":1},{"type":8,"argumentIndex":3},{"type":3,"argumentIndex":0}],"constantFloats":[1,0],"constantStrings":["ch30_reload_","persistent","monika_reload","str"]}),
    );
    let blocks = [
        ("ch30_reload_0".into(), value(json!({"isMainLabel":1}))),
        ("ch30_reload_2".into(), value(json!({"isMainLabel":1}))),
        ("ch30_reload_bad".into(), value(json!({"isMainLabel":1}))),
        ("other".into(), value(json!({"isMainLabel":1}))),
    ]
    .into();
    let (field, targets) = super::finite_calls::targets(&expression, &blocks).unwrap();
    assert_eq!(field, "persistent.monika_reload");
    assert_eq!(targets, vec![("ch30_reload_0".into(), 0), ("ch30_reload_2".into(), 2)]);
    assert!(super::finite_calls::targets(&Value::Null, &blocks).is_none());
}

#[test]
fn portrait_padding_keeps_hair_above_the_runtime_anchor_canvas() {
    let mut plan = Plan {
        size: [4, 4],
        parts: vec![Part {
            asset: Asset { key: "hair".into(), size: [4, 4], alternatives: vec![] },
            name: "hair".into(),
            matrix: [1., 0., 0., 1., 0., -2.],
            parent_offset: None,
            color: [1.; 4],
        }],
    };
    let scene = plan.clone();
    plan.portrait_canvas().unwrap();
    assert_eq!(plan.size, [4, 6]);
    assert_eq!(plan.parts[0].matrix, ID);
    assert_eq!(scene.size, [4, 4]);
    assert_eq!(scene.parts[0].matrix[5], -2.);
}

#[test]
fn child_world_offset_is_not_scaled_twice_when_parent_is_already_zoomed() {
    let mut part = Part {
        asset: Asset { key: "eye".into(), size: [1, 1], alternatives: vec![] },
        name: "eye".into(),
        matrix: [1., 0., 0., 1., 0., 120.],
        color: [1.; 4],
        parent_offset: Some([0., 120.]),
    };
    part.bind_parent([0.5, 0., 0., 0.5]).unwrap();
    assert_eq!(part.matrix[5], 240.);
    let world = super::render::mul([0.5, 0., 0., 0.5, 0., 0.], part.matrix);
    assert_eq!(world[5], 120.);
    assert!(part.parent_offset.is_none());
}
