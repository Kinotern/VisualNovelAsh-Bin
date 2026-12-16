//! 固定画布中的完整KAGEX CG；互斥动作只替换一个演员。
pub(crate) mod layout;
mod number;
mod profile;
mod render;

use crate::{compose::Cache, game::Game, images::Image, motion_catalog::CgScene};
use anyhow::Result;
use std::sync::Arc;
use vnab_core::Task;

pub(crate) fn numeric(text: &str) -> Option<f64> {
    number::parse(text)
}
#[derive(Debug, Clone)]
pub(crate) struct Scene {
    pub source: Arc<CgScene>,
    pub canvas: [u32; 2],
    pub raw_pixels: bool,
    /// 只改变此演员的时间线；其余演员、背景、相机保持当前镜头。
    pub selection: Option<(usize, String)>,
}
impl Scene {
    #[cfg(test)]
    pub fn new(game: &Game, source: &CgScene) -> Result<Self> {
        Ok(Self { source: Arc::new(source.clone()), canvas: layout::canvas(game)?, raw_pixels: false, selection: None })
    }
    pub fn render(&self, game: &Game, cache: &Cache, max: u32, animated: bool, task: &Task) -> Result<(Vec<Image>, u32)> {
        render::render(self, game, cache, max, animated, task)
    }
    pub fn still(&self, game: &Game, cache: &Cache, max: u32, task: &Task) -> Result<Image> {
        Ok(self.render(game, cache, max, false, task)?.0.remove(0))
    }
    pub fn valid_selection(&self, game: &Game, cache: &Cache) -> bool {
        let Some((actor, name)) = &self.selection else { return true };
        let Some(actor) = self.source.actors.get(*actor) else { return false };
        let state = actor_state(actor);
        state.package(game, cache, &Task::silent()).and_then(|p| crate::motion_preview::play(&p, Some(name))).is_ok()
    }
}
fn actor_state(actor: &crate::motion_catalog::Actor) -> crate::motion_preview::State {
    crate::motion_preview::State {
        files: actor.files.iter().map(|f| (f.archive, f.index)).collect(),
        values: actor.values.clone(),
        timeline: None,
        initial_timeline: actor.timeline.clone(),
        problem: (!actor.problem.is_empty()).then(|| actor.problem.join("; ")),
    }
}
