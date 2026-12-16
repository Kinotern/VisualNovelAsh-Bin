#[macro_use]
extern crate vnab_core;
mod archive;
mod avif;
mod catalog;
mod displayable;
mod gallery;
mod gallery_classify;
mod gallery_composite;
mod gallery_scene;
mod game;
mod pickle;
#[cfg(test)]
mod sample_tests;
mod scene_script;
mod scene_state;
mod scene_transform;
mod script;
#[cfg(test)]
mod tests;

use anyhow::Result;
use std::{path::Path, sync::Arc};
use vnab_core::{
    Task,
    engine::{Engine, Game, MenuEntry, Support},
};
struct Renpy;
register_engine!(Renpy);
impl Engine for Renpy {
    fn id(&self) -> &'static str {
        "renpy"
    }
    fn name(&self) -> &'static str {
        "Ren’Py"
    }
    fn description(&self) -> String {
        tr!("Ren’Py 封包、脚本与图库", "Ren’Py archives, scripts and gallery").into()
    }
    fn layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        let game = catalog::game_dir(dir);
        let base = if dir.file_name().is_some_and(|s| s == "game") { dir.parent().unwrap_or(dir) } else { dir };
        if game.is_dir() && base.join("renpy/script.py").is_file() && base.join("renpy/loader.py").is_file() {
            return Ok(Some("Ren’Py runtime + game directory".into()));
        }
        Ok(None)
    }
    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(game::Browser::new(root)))
    }
    fn support(&self) -> Support {
        Support {
            archive: vec!["RPA-2.0", "RPA-3.0"],
            image: vec!["PNG", "JPEG", "WebP", "AVIF (software)", "BMP"],
            audio: vec!["Opus", "Vorbis", "WAVE", "MP3", "FLAC"],
            video: vec!["WebM", "MP4", "OGV"],
            script: vec![".rpy / .rpym (UTF-8)", ".rpyc / .rpymc (legacy zlib / RENPY RPC2 AST)"],
        }
    }
    fn help(&self) -> String {
        "vnab renpy list <archive.rpa>".into()
    }
    fn run(&self, args: &[String], task: &Task) -> Result<()> {
        match args {
            [cmd, path] if cmd == "list" => {
                for e in archive::Archive::open(Path::new(path), task)?.entries {
                    task.line(&format!("{}\t{}", e.name, e.size));
                }
            }
            _ => task.line(&self.help()),
        }
        Ok(())
    }
    fn menu(&self) -> Vec<MenuEntry> {
        Vec::new()
    }
}
