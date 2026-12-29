//! Shared Unity browsing infrastructure. Game identity and rules belong to adapters.
#[macro_use]
extern crate vnab_core;
pub mod bundle;
pub mod containers;
mod cri;
pub mod gallery;
pub mod game;
pub mod metadata;
mod sprite2018;
mod sprite_mesh;
mod streams;
pub mod tables;
use anyhow::Result;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use vnab_core::{
    Task,
    engine::{Engine, Gallery, Shelf},
};
pub type CompiledTextReader = fn(&[u8]) -> Option<Vec<String>>;

/// Game-owned policy passed to the shared browser. This crate registers no engine.
pub struct Adapter {
    pub engine: &'static dyn Engine,
    pub resource_dir: fn(&Path) -> Option<(&'static str, PathBuf)>,
    pub gallery_paths: fn(&Path, &Task) -> Result<Vec<PathBuf>>,
    pub classify: fn(&str, &Path, &Path, &str, i32) -> (Shelf, String),
    pub crypto: &'static [bundle::CryptoProfile],
    pub compiled_text: Option<CompiledTextReader>,
    pub gallery: fn(&game::UnityGame, &Task) -> Result<Arc<dyn Gallery>>,
    pub include_textures: bool,
}
impl std::fmt::Debug for Adapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Adapter").field("engine", &self.engine.id()).finish()
    }
}
pub fn plain_text(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    (!bytes.iter().any(|&b| b == 0 || b < 32 && !matches!(b, b'\n' | b'\r' | b'\t'))).then_some(text)
}
/// Scan the platform's ordinary assets and StreamingAssets; adapters filter bundles.
pub fn scan_files(dir: &Path, profiles: &[bundle::CryptoProfile], task: &Task) -> Result<Vec<PathBuf>> {
    fn walk(dir: &Path, profiles: &[bundle::CryptoProfile], task: &Task, out: &mut Vec<PathBuf>) -> Result<()> {
        for entry in std::fs::read_dir(dir)? {
            task.check()?;
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                if path.file_name().is_some_and(|n| n == "OSX") {
                    continue;
                }
                if path.file_name().is_some_and(|n| n == "StreamingAssets" || n == "Resources")
                    || dir.components().any(|n| n.as_os_str() == "StreamingAssets" || n.as_os_str() == "Resources")
                {
                    walk(&path, profiles, task, out)?
                }
            } else if game::is_bundle(&path, profiles) || game::is_serialized(&path) {
                out.push(path)
            }
        }
        Ok(())
    }
    let mut out = vec![];
    walk(dir, profiles, task, &mut out)?;
    out.sort();
    Ok(out)
}
