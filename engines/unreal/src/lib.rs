//! Unreal Engine Windows (IoStore v8 + PAK v12).
#[macro_use]
extern crate vnab_core;
mod archive;
mod assets;
mod binka;
mod blueprint;
mod environment;
mod extra;
mod gallery;
mod game;
mod level;
mod material;
mod mesh;
mod mouth;
mod placement;
mod playback;
mod read;
mod scene_mode;
mod sequence;
mod sequence_audio;
mod surface;
#[cfg(test)]
mod tests;
mod texture;
mod timeline;
mod zen;

use anyhow::{Result, bail};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};
use vnab_core::{
    Task,
    engine::{Engine, Game, MenuEntry, Support},
};
struct Unreal;
register_engine!(Unreal);

fn toc(path: &Path) -> bool {
    let mut head = [0; 17];
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("utoc"))
        && path.with_extension("ucas").is_file()
        && std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_ok()
        && &head[..16] == archive::MAGIC
        && head[16] == 8
}
fn locate(root: &Path) -> Option<PathBuf> {
    if !root.is_dir() {
        return None;
    }
    let valid = |d: &Path| {
        toc(&d.join("global.utoc"))
            && std::fs::read_dir(d).is_ok_and(|mut it| it.any(|e| e.is_ok_and(|e| !e.file_name().eq_ignore_ascii_case("global.utoc") && toc(&e.path()))))
    };
    for path in [root.to_owned(), root.join("Content/Paks"), root.join("Paks")] {
        if valid(&path) {
            return Some(path);
        }
    }
    let mut found = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .filter(|e| {
            e.file_type().is_ok_and(|t| t.is_dir())
                && e.file_name() != "Engine"
                && (root.join(e.file_name()).with_extension("exe").is_file() || root.file_name() == Some(e.file_name().as_os_str()))
        })
        .map(|e| e.path().join("Content/Paks"))
        .filter(|p| valid(p));
    let result = found.next()?;
    found.next().is_none().then_some(result)
}
impl Engine for Unreal {
    fn id(&self) -> &'static str {
        "unreal"
    }
    fn name(&self) -> &'static str {
        "Unreal Engine 5"
    }
    fn description(&self) -> String {
        tr!("虚幻引擎资源、动画与剧情", "Unreal Engine assets, animation and events").into()
    }
    fn layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        Ok(locate(dir).map(|p| format!("IoStore v8 · {}", p.display())))
    }
    fn local_layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        self.layout_evidence(dir)
    }
    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        self.open_task(root, &Task::silent())
    }
    fn open_task(&self, root: &Path, task: &Task) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(game::Browser::new(root, task)?))
    }
    fn settings(&self) -> Vec<vnab_core::browse::SettingField> {
        vec![scene_mode::Mode::setting(), sequence::setting()]
    }
    fn support(&self) -> Support {
        Support {
            archive: vec!["UE PAK v12", "IoStore v8 (.utoc/.ucas)", "Oodle"],
            image: vec!["Texture2D / Texture2DArray", "PaperSprite / PaperFlipbook", "PNG / SVG"],
            audio: vec!["SoundWave / BINKA (UEBA v1)"],
            video: vec!["FileMediaSource / MP4"],
            script: vec!["LocalizeTextData", "locres / locmeta", "ChobiScript (read only)"],
        }
    }
    fn help(&self) -> String {
        "vnab unreal list <game> | verify <game>".into()
    }
    fn run(&self, args: &[String], task: &Task) -> Result<()> {
        match args {
            [op, root] if op == "list" || op == "verify" => {
                let store = game::Store::open(Path::new(root), task)?;
                for a in &store.archives {
                    if op == "verify" {
                        a.verify(task)?;
                        task.line(&format!("{}: {} OK", a.path.display(), a.entries.len()));
                    } else {
                        for (key, e) in &a.entries {
                            task.check()?;
                            task.line(&format!("{}\t{key}", e.size));
                        }
                    }
                }
            }
            [] => task.line(&self.help()),
            _ => bail!("{}", self.help()),
        }
        Ok(())
    }
    fn menu(&self) -> Vec<MenuEntry> {
        vec![]
    }
}
