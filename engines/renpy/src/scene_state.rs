//! A bounded, non-executing state machine for static Ren'Py scene traces.
//!
//! This module deliberately knows nothing about Ren'Py expressions.  The AST
//! reader lowers only already-safe literal image/show information into
//! [`Event`] values; this module then tracks layer identity and ordering.

use anyhow::{Result, ensure};
use vnab_core::Task;

const MAX_STATES: usize = 64;
const MAX_EVENTS: usize = 100_000;
const MAX_DEPTH: usize = 64;
const MAX_SNAPSHOTS: usize = 4_096;
const MAX_LAYERS: usize = 4_096;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Opacity {
    Known(f32),
    Unknown,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayerSpec {
    pub name: String,
    pub tag: String,
    pub layer: String,
    pub z: Option<i32>,
    pub behind: Vec<String>,
    pub alpha: Option<Opacity>,
    pub transforms: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Scene { layer: String, image: Option<LayerSpec> },
    Show(LayerSpec),
    Hide { layer: String, tag: String },
    Capture { line: u32 },
    Branch(Vec<(String, Vec<Event>)>),
    Barrier,
    End,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    pub name: String,
    pub tag: String,
    pub layer: String,
    pub z: i32,
    pub behind: Vec<String>,
    pub alpha: Option<f32>,
    pub transforms: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub scene: Option<String>,
    pub layers: Vec<Layer>,
    pub line: u32,
    pub conditions: Vec<String>,
}

#[derive(Clone, Debug, Default)]
struct State {
    master_known: bool,
    scene: Option<String>,
    layers: Vec<Layer>,
    conditions: Vec<String>,
}

#[derive(Default)]
struct Budget {
    events: usize,
    snapshots: usize,
}

/// Trace safe, pre-lowered scene events into independent snapshots.
///
/// Unknown initial state is intentionally not captured.  A `Barrier` drops all
/// known display state; a subsequent `Scene { layer: "master", .. }` is needed
/// before another capture can become a product candidate.
pub fn trace(events: &[Event], task: &Task) -> Result<Vec<Snapshot>> {
    let mut budget = Budget::default();
    let mut out = Vec::new();
    run(vec![State::default()], events, task, 0, &mut budget, &mut out)?;
    Ok(out)
}

fn run(mut states: Vec<State>, events: &[Event], task: &Task, depth: usize, budget: &mut Budget, snapshots: &mut Vec<Snapshot>) -> Result<Vec<State>> {
    ensure!(depth <= MAX_DEPTH, "RenPy scene branch depth limit");
    for event in events {
        task.check()?;
        budget.events = budget.events.saturating_add(1);
        ensure!(budget.events <= MAX_EVENTS, "RenPy scene event limit");
        match event {
            Event::Scene { layer, image } => {
                for state in &mut states {
                    scene(state, layer, image.as_ref())?;
                }
            }
            Event::Show(spec) => {
                for state in &mut states {
                    show(state, spec)?;
                }
            }
            Event::Hide { layer, tag } => {
                for state in &mut states {
                    state.layers.retain(|item| item.layer != *layer || item.tag != *tag);
                }
            }
            Event::Capture { line } => {
                for state in &mut states {
                    if !state.master_known {
                        continue;
                    }
                    budget.snapshots = budget.snapshots.saturating_add(1);
                    ensure!(budget.snapshots <= MAX_SNAPSHOTS, "RenPy scene snapshot limit");
                    snapshots.push(Snapshot { scene: state.scene.clone(), layers: state.layers.clone(), line: *line, conditions: state.conditions.clone() });
                }
            }
            Event::Branch(branches) => {
                ensure!(states.len().saturating_mul(branches.len()) <= MAX_STATES, "RenPy scene state limit");
                let mut branched = Vec::new();
                for state in states.into_iter() {
                    for (condition, branch_events) in branches {
                        let mut branch_state = state.clone();
                        if !condition.is_empty() {
                            branch_state.conditions.push(condition.clone());
                        }
                        let branch_states = run(vec![branch_state], branch_events, task, depth + 1, budget, snapshots)?;
                        branched.extend(branch_states);
                        ensure!(branched.len() <= MAX_STATES, "RenPy scene state limit");
                    }
                }
                states = branched;
            }
            Event::Barrier => {
                for state in &mut states {
                    state.master_known = false;
                    state.scene = None;
                    state.layers.clear();
                }
            }
            Event::End => states.clear(),
        }
        ensure!(states.len() <= MAX_STATES, "RenPy scene state limit");
    }
    Ok(states)
}

fn scene(state: &mut State, layer_name: &str, spec: Option<&LayerSpec>) -> Result<()> {
    state.layers.retain(|item| item.layer != layer_name);
    if layer_name == "master" {
        state.master_known = true;
        state.scene = spec.map(|item| item.name.clone());
    }
    if let Some(item) = spec {
        let mut rendered = materialize(item, None);
        rendered.layer = layer_name.to_owned();
        insert_layer(&mut state.layers, rendered)?;
    }
    Ok(())
}

fn show(state: &mut State, spec: &LayerSpec) -> Result<()> {
    let old = state.layers.iter().find(|item| item.layer == spec.layer && item.tag == spec.tag).cloned();
    let layer = materialize(spec, old.as_ref());
    insert_layer(&mut state.layers, layer)
}

fn materialize(spec: &LayerSpec, inherited: Option<&Layer>) -> Layer {
    let alpha = match spec.alpha {
        Some(Opacity::Known(value)) => Some(value),
        Some(Opacity::Unknown) => None,
        None => match inherited {
            Some(value) => value.alpha,
            None => Some(1.0),
        },
    };
    Layer {
        name: spec.name.clone(),
        tag: spec.tag.clone(),
        layer: spec.layer.clone(),
        z: spec.z.unwrap_or_else(|| inherited.map_or(0, |old| old.z)),
        behind: spec.behind.clone(),
        alpha,
        transforms: spec.transforms.clone(),
    }
}

fn insert_layer(layers: &mut Vec<Layer>, new: Layer) -> Result<()> {
    ensure!(layers.len() < MAX_LAYERS || layers.iter().any(|item| item.layer == new.layer && item.tag == new.tag), "RenPy scene layer limit");
    let old_index = layers.iter().position(|item| item.layer == new.layer && item.tag == new.tag);
    // Ren'Py SceneLists.find_index: behind applies only within equal zorder.
    let mut index = layers
        .iter()
        .position(|item| item.layer == new.layer && (item.z > new.z || (item.z == new.z && (item.tag == new.tag || new.behind.contains(&item.tag)))))
        .unwrap_or_else(|| layers.iter().rposition(|item| item.layer == new.layer).map_or(layers.len(), |i| i + 1));
    if let Some(old) = old_index {
        layers.remove(old);
        if old < index {
            index -= 1;
        }
    }
    layers.insert(index, new);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Context, Result};

    fn spec(name: &str, tag: &str) -> LayerSpec {
        LayerSpec { name: name.into(), tag: tag.into(), layer: "master".into(), z: None, behind: Vec::new(), alpha: None, transforms: Vec::new() }
    }

    fn names(snapshot: &Snapshot) -> Vec<&str> {
        snapshot.layers.iter().map(|item| item.name.as_str()).collect()
    }

    #[test]
    fn natsuki_layers_keep_exp1_and_exp2_together() -> Result<()> {
        let events = vec![
            Event::Scene { layer: "master".into(), image: Some(spec("n_cg2_bg", "n_cg2_bg")) },
            Event::Show(spec("n_cg2_base", "n_cg2_base")),
            Event::Show(spec("n_cg2_exp1", "n_cg2_exp1")),
            Event::Show(spec("n_cg2_exp2", "n_cg2_exp2")),
            Event::Capture { line: 438 },
            Event::Hide { layer: "master".into(), tag: "n_cg2_exp2".into() },
            Event::Capture { line: 455 },
        ];
        let snapshots = trace(&events, &Task::silent())?;
        ensure!(snapshots.len() == 2);
        ensure!(names(snapshots.first().context("first snapshot missing")?) == ["n_cg2_bg", "n_cg2_base", "n_cg2_exp1", "n_cg2_exp2"]);
        ensure!(names(snapshots.get(1).context("second snapshot missing")?) == ["n_cg2_bg", "n_cg2_base", "n_cg2_exp1"]);
        Ok(())
    }

    #[test]
    fn same_tag_replaces_in_place_and_inherits_alpha() -> Result<()> {
        let mut first = spec("body", "natsuki");
        first.alpha = Some(Opacity::Known(0.25));
        let second = spec("face", "natsuki");
        let events = vec![
            Event::Scene { layer: "master".into(), image: None },
            Event::Show(first),
            Event::Show(spec("other", "other")),
            Event::Show(second),
            Event::Capture { line: 4 },
        ];
        let snapshots = trace(&events, &Task::silent())?;
        let snapshot = snapshots.first().context("snapshot missing")?;
        ensure!(names(snapshot) == ["face", "other"]);
        ensure!(snapshot.layers.first().context("face missing")?.alpha == Some(0.25));
        Ok(())
    }

    #[test]
    fn unknown_alpha_does_not_become_opaque_on_replacement() -> Result<()> {
        let mut first = spec("body", "natsuki");
        first.alpha = Some(Opacity::Unknown);
        let events =
            vec![Event::Scene { layer: "master".into(), image: None }, Event::Show(first), Event::Show(spec("face", "natsuki")), Event::Capture { line: 3 }];
        let snapshot = trace(&events, &Task::silent())?.first().cloned().context("snapshot missing")?;
        ensure!(snapshot.layers.first().context("face missing")?.alpha.is_none());
        Ok(())
    }

    #[test]
    fn branches_are_independent_and_conditions_are_retained() -> Result<()> {
        let mut left = spec("left", "face");
        left.alpha = Some(Opacity::Known(0.2));
        let right = spec("right", "face");
        let events = vec![
            Event::Scene { layer: "master".into(), image: None },
            Event::Branch(vec![
                ("left".into(), vec![Event::Show(left), Event::Capture { line: 10 }]),
                ("right".into(), vec![Event::Show(right), Event::Capture { line: 11 }]),
            ]),
            Event::Capture { line: 20 },
        ];
        let snapshots = trace(&events, &Task::silent())?;
        ensure!(snapshots.len() == 4);
        ensure!(snapshots.iter().filter(|item| item.line == 10).all(|item| item.conditions == ["left"]));
        ensure!(snapshots.iter().filter(|item| item.line == 11).all(|item| item.conditions == ["right"]));
        ensure!(snapshots.iter().filter(|item| item.line == 20).all(|item| item.layers.len() == 1));
        ensure!(snapshots.iter().filter(|item| item.line == 20).any(|item| names(item) == ["left"]));
        ensure!(snapshots.iter().filter(|item| item.line == 20).any(|item| names(item) == ["right"]));
        Ok(())
    }

    #[test]
    fn returned_branch_does_not_rejoin_following_scene() -> Result<()> {
        let events = vec![
            Event::Branch(vec![("returned".into(), vec![Event::End]), ("continued".into(), Vec::new())]),
            Event::Scene { layer: "master".into(), image: Some(spec("cg", "cg")) },
            Event::Capture { line: 4 },
        ];
        let snapshots = trace(&events, &Task::silent())?;
        ensure!(snapshots.len() == 1 && snapshots[0].conditions == ["continued"]);
        Ok(())
    }

    #[test]
    fn unknown_initial_state_and_barrier_are_not_capturable() -> Result<()> {
        let events = vec![
            Event::Show(spec("orphan", "orphan")),
            Event::Capture { line: 1 },
            Event::Scene { layer: "overlay".into(), image: Some(spec("overlay", "overlay")) },
            Event::Capture { line: 2 },
            Event::Barrier,
            Event::Capture { line: 3 },
            Event::Scene { layer: "master".into(), image: Some(spec("bg", "bg")) },
            Event::Capture { line: 4 },
        ];
        let snapshots = trace(&events, &Task::silent())?;
        ensure!(snapshots.iter().map(|item| item.line).collect::<Vec<_>>() == [4]);
        ensure!(names(snapshots.first().context("snapshot missing")?) == ["bg"]);
        Ok(())
    }

    #[test]
    fn zorder_and_behind_are_stable() -> Result<()> {
        let mut low = spec("low", "low");
        low.z = Some(-1);
        let mut high = spec("high", "high");
        high.z = Some(2);
        let mut middle = spec("middle", "middle");
        middle.z = Some(1);
        let mut behind = spec("behind", "behind");
        behind.z = Some(2);
        behind.behind = vec!["high".into()];
        let events = vec![
            Event::Scene { layer: "master".into(), image: None },
            Event::Show(high),
            Event::Show(low),
            Event::Show(middle),
            Event::Show(behind),
            Event::Capture { line: 9 },
        ];
        let snapshot = trace(&events, &Task::silent())?.first().cloned().context("snapshot missing")?;
        ensure!(names(&snapshot) == ["low", "middle", "behind", "high"]);
        Ok(())
    }
}
