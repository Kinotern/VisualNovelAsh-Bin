#[macro_use]
extern crate vnab_core;
mod archive;
mod asb;
mod catalog;
#[cfg(test)]
mod catalog_tests;
mod cg_story;
mod gallery;
mod game;
mod ipt;
mod ipt_animation;
mod lua;
mod png_position;
mod sprites;
#[cfg(test)]
mod tests;

use anyhow::Result;
use std::{path::Path, sync::Arc};
use vnab_core::{
    Task,
    engine::{Engine, Game, MenuEntry, Support},
};

struct Artemis;
register_engine!(Artemis);
impl Engine for Artemis {
    fn id(&self) -> &'static str {
        "artemis"
    }
    fn name(&self) -> &'static str {
        "Artemis"
    }
    fn description(&self) -> String {
        tr!("Artemis PFS 封包与资源", "Artemis PFS archives and resources").into()
    }
    fn pe_evidence(&self, pe: &vnab_core::pe::PeImage) -> bool {
        pe.has(b"CArtemis@artemis@@") && pe.has(b"Artemis Engine Rev.")
    }
    fn layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        for e in std::fs::read_dir(dir)? {
            let e = e?;
            if e.file_type()?.is_file() && archive::probe(&e.path()) {
                return Ok(Some("PFS pf6/pf8".into()));
            }
        }
        Ok(None)
    }
    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(game::Browser::new(root)))
    }
    fn support(&self) -> Support {
        Support {
            archive: vec!["PFS pf6", "PFS pf8 (SHA-1 XOR)"],
            image: vec!["PNG", "JPEG", "IPT diff / cut / anime_full", "PSB E-mote / BC7"],
            audio: vec!["OGG Vorbis", "WAVE"],
            video: vec!["OGV", "ASF / WMV (including DAT)"],
            script: vec!["AST / Lua / IPT / IET / TBL (UTF-8)", "ASB command stream"],
        }
    }
    fn help(&self) -> String {
        "vnab artemis list <archive.pfs[.NNN]>".into()
    }
    fn menu(&self) -> Vec<MenuEntry> {
        Vec::new()
    }
    fn run(&self, args: &[String], task: &Task) -> Result<()> {
        match args {
            [cmd, path] if cmd == "list" => {
                for e in archive::Archive::open(Path::new(path), task)?.entries {
                    task.check()?;
                    task.line(&format!("{}\t{}", e.name, e.size));
                }
            }
            _ => task.line(&self.help()),
        }
        Ok(())
    }
}

#[cfg(test)]
mod nukitashi_tests;

#[cfg(test)]
mod nukitashi2_tests;
