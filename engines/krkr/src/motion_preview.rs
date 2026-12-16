//! 浏览器与图库共用的声明式 E-mote 组合加载。

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use vnab_core::Task;

use crate::compose::Cache;
use crate::emote::{self, Package, Play};
use crate::game::Game;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct State {
    pub files: Vec<(usize, usize)>,
    pub values: BTreeMap<String, f64>,
    pub timeline: Option<String>,
    /// 脚本的初始请求；与用户主动选择的严格时间线分开。
    #[serde(default)]
    pub initial_timeline: Option<String>,
    pub problem: Option<String>,
}

impl State {
    pub fn play(&self, package: &Package) -> Result<Play> {
        if self.timeline.is_some() {
            return play(package, self.timeline.as_deref());
        }
        if let Some(initial) = self.initial_timeline.as_deref()
            && let Ok(selected) = play(package, Some(initial))
        {
            return Ok(selected);
        }
        play(package, None)
    }

    pub fn has_timeline(&self) -> bool {
        self.timeline.is_some() || self.initial_timeline.is_some()
    }

    pub fn package(&self, game: &Game, cache: &Cache, task: &Task) -> Result<Arc<Package>> {
        if let Some(problem) = &self.problem {
            anyhow::bail!("{problem}");
        }
        package(game, cache, &self.files, task)
    }
}

pub(crate) fn package(game: &Game, cache: &Cache, files: &[(usize, usize)], task: &Task) -> Result<Arc<Package>> {
    ensure!(!files.is_empty(), "{}", tr!("没有模型文件", "no model files"));
    let key = cache_key(game, files, "bundle-v2", task)?;
    emote::cached(&key, || {
        let parts = files
            .iter()
            .map(|&(a, i)| {
                task.check()?;
                cache.psb(game, a, i)
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Arc::new(emote::bundle::combine(&parts)?))
    })
}

fn cache_key(game: &Game, files: &[(usize, usize)], mode: &str, task: &Task) -> Result<String> {
    let mut key = format!("{mode}|{:?}", game.psb_key);
    for &(a, i) in files {
        task.check()?;
        let archive = game.archive(a)?;
        let metadata = std::fs::metadata(&archive.path)?;
        key.push_str(&format!("|{}:{i}:{}:{:?}:{:?}", archive.path.display(), metadata.len(), metadata.modified()?, game.picture_tag(a, i)));
    }
    Ok(key)
}

/// 未关联模型仍可显示自身部件。完整模型保持原样，纯控制器仍返回原始依赖错误。
pub(crate) fn member_package(game: &Game, cache: &Cache, at: (usize, usize), task: &Task) -> Result<Arc<Package>> {
    let key = cache_key(game, &[at], "member-part-v3", task)?;
    emote::cached(&key, || {
        let original = cache.psb(game, at.0, at.1)?;
        if emote::Model::open(&original).is_ok() {
            return Ok(original);
        }
        Ok(emote::part::preview(original.clone())?.map(Arc::new).unwrap_or(original))
    })
}

pub(crate) fn play(package: &Package, timeline: Option<&str>) -> Result<Play> {
    let plays = package.model.plays();
    match timeline {
        Some(name) => plays
            .into_iter()
            .find(|(label, _)| label == name)
            .map(|(_, play)| play)
            .with_context(|| trf!("模型没有时间线 {name}", "the model has no timeline {name}")),
        None => plays.into_iter().next().map(|(_, play)| play).context(tr!("模型没有默认动作", "the model has no default motion")),
    }
}

/// 部件预览选择一个明确引用它的完整服装；其他服装仍由图库逐项选择。
pub(crate) fn state_for_member(game: &Game, member: (usize, usize), task: &Task) -> Result<Option<(String, State)>> {
    let catalog = game.motion_catalog(task)?;
    let best = catalog
        .entries
        .iter()
        .filter(|entry| entry.scene.is_none() && entry.files.iter().any(|file| (file.archive, file.index) == member))
        .min_by_key(|entry| (!entry.problem.is_empty(), entry.files.first().is_none_or(|file| (file.archive, file.index) != member)));
    Ok(best.map(|entry| {
        (
            entry.title.clone(),
            State {
                files: entry.files.iter().map(|file| (file.archive, file.index)).collect(),
                values: entry.values.clone(),
                timeline: entry.timeline.clone(),
                initial_timeline: None,
                problem: (!entry.problem.is_empty()).then(|| entry.problem.join("；")),
            },
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_request_falls_back_but_selected_timeline_remains_strict() {
        let psb = Arc::new(crate::emote::tests::sample());
        let package = Package { model: emote::Model::open(&psb).unwrap(), psb };
        let (_, expected) = package.model.plays().into_iter().find(|(_, p)| matches!(p, Play::Timeline(_))).unwrap();
        let (label, _) = package.model.plays().into_iter().find(|(_, p)| p == &expected).unwrap();
        let mut state = State { files: Vec::new(), values: BTreeMap::new(), timeline: None, initial_timeline: Some(label), problem: None };
        assert_eq!(state.play(&package).unwrap(), expected);
        state.initial_timeline = Some("not_in_this_model".into());
        assert_eq!(state.play(&package).unwrap(), play(&package, None).unwrap());
        state.timeline = Some("not_in_this_model".into());
        assert!(state.play(&package).is_err());
    }
}
