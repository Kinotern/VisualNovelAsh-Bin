//! Ordinary Unity Player installations. Game-specific rules stay in their adapters.
#[macro_use]
extern crate vnab_core;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use vnab_core::Task;
use vnab_core::engine::{Engine, Game, MenuEntry, Shelf, Support};
use vnab_unity_browser::{Adapter, game::UnityGame};

#[derive(Debug)]
pub struct UnityEngine;
register_engine!(UnityEngine);
mod avatar;
mod catalog;
mod catboys;
mod dicing;
mod discovery;
mod gallery;

/// The executable and its matching data directory must belong to this exact level.
/// Never choose the first of several installations or search another game's children.
fn data_dir(root: &Path) -> Result<Option<PathBuf>> {
    if !root.join("UnityPlayer.dll").is_file() {
        return Ok(None);
    }
    let mut found = None;
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_file() || !path.extension().is_some_and(|s| s.eq_ignore_ascii_case("exe")) {
            continue;
        }
        let Some(stem) = path.file_stem() else { continue };
        let mut name = stem.to_os_string();
        name.push("_Data");
        let data = root.join(name);
        if data.join("globalgamemanagers").is_file() {
            if found.is_some() {
                return Ok(None);
            }
            found = Some(data);
        }
    }
    Ok(found)
}

fn resource_dir(root: &Path) -> Option<(&'static str, PathBuf)> {
    data_dir(root).ok().flatten().map(|data| ("Unity", data))
}

fn gallery_paths(root: &Path, task: &Task) -> Result<Vec<PathBuf>> {
    let dir = data_dir(root)?.context("未找到本层 Unity 资源目录")?;
    crate::discovery::files(&dir, task)
}

fn classify(_title: &str, dir: &Path, path: &Path, _name: &str, _class_id: i32) -> (Shelf, String) {
    // A raw texture is not evidence of a complete CG or a character composition.
    (Shelf::Other, path.strip_prefix(dir).unwrap_or(path).to_string_lossy().replace('\\', "/"))
}

static ADAPTER: Adapter = Adapter {
    engine: &UnityEngine,
    resource_dir,
    gallery_paths,
    classify,
    crypto: &[],
    compiled_text: None,
    gallery: crate::gallery::create,
    include_textures: true,
};

impl Engine for UnityEngine {
    fn id(&self) -> &'static str {
        "unity"
    }
    fn name(&self) -> &'static str {
        "Unity"
    }
    fn description(&self) -> String {
        tr!("Unity Player 资源查看器", "Unity Player asset browser").into()
    }
    fn layout_evidence(&self, root: &Path) -> Result<Option<String>> {
        Ok(data_dir(root)?.map(|data| format!("UnityPlayer.dll · {}", data.file_name().unwrap_or_default().to_string_lossy())))
    }
    fn local_layout_evidence(&self, root: &Path) -> Result<Option<String>> {
        self.layout_evidence(root)
    }
    fn subdirs(&self) -> &'static [&'static str] {
        &["*_data"]
    }
    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        ensure!(data_dir(root)?.is_some(), "目录与 Unity Player 安装不匹配");
        Ok(Arc::new(UnityGame::new(root, &ADAPTER)))
    }
    fn support(&self) -> Support {
        Support {
            archive: vec!["UnityFS", "SerializedFile", ".assets", ".resS", ".resource"],
            image: vec!["Texture2D", "Sprite"],
            audio: vec!["AudioClip"],
            video: vec!["VideoClip", "StreamingAssets"],
            script: vec!["TextAsset", "TypeTree", "PPtr / PathID"],
        }
    }
    fn run(&self, _args: &[String], _task: &Task) -> Result<()> {
        Ok(())
    }
    fn help(&self) -> String {
        String::new()
    }
    fn menu(&self) -> Vec<MenuEntry> {
        vec![]
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod audit;
