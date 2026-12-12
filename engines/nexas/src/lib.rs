#[macro_use]
extern crate vnab_core;

mod archive;
mod composite;
mod data;
mod gallery;
mod game;
mod huffman;
mod movie;
mod preview;
mod render;
mod resources;

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use vnab_core::Task;
use vnab_core::engine::{Engine, Game, MenuEntry, Support};

struct Nexas;
register_engine!(Nexas);

impl Engine for Nexas {
    fn id(&self) -> &'static str {
        "nexas"
    }
    fn name(&self) -> &'static str {
        "NeXAS"
    }
    fn description(&self) -> String {
        tr!("NeXAS PAC 封包与资源预览", "NeXAS PAC archives and resource preview").into()
    }
    fn pe_evidence(&self, pe: &vnab_core::pe::PeImage) -> bool {
        pe.has(b".?AVCNeXASMoviePlayer@@") && pe.has(b".?AVCNeXASMovieStream@@")
    }
    fn layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        if dir.is_dir() {
            for entry in std::fs::read_dir(dir)? {
                let path = entry?.path();
                if archive::probe(&path).is_some() {
                    return Ok(Some(format!("NeXAS PAC · {}", path.display())));
                }
            }
        }
        Ok(None)
    }
    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(game::Browser::new(root)))
    }
    fn support(&self) -> Support {
        Support {
            archive: vec!["NeXAS PAC (type 7, Huffman index, Zstandard)"],
            image: vec!["PNG", "BMP", "FIL alpha glyph", "SPM VER-2.00/2.02"],
            audio: vec!["Ogg Vorbis", "WAV"],
            video: vec!["WMV"],
            script: vec![".lngt (UTF-8)", "VER-1.00 UTF-8 string pool", "DAT typed tables (1/2/6)", "CP932 sound catalogs"],
        }
    }
    fn help(&self) -> String {
        "vnab nexas list <archive.pac>".into()
    }
    fn run(&self, args: &[String], task: &Task) -> Result<()> {
        match args {
            [cmd, path] if cmd == "list" => {
                let pac = archive::Archive::open(Path::new(path))?;
                for entry in &pac.entries {
                    task.check()?;
                    task.line(&format!("{}\t{}", entry.size, entry.name));
                }
            }
            [] => task.line(&self.help()),
            [cmd] if cmd == "--help" || cmd == "-h" => task.line(&self.help()),
            _ => anyhow::bail!("{}", self.help()),
        }
        Ok(())
    }
    fn menu(&self) -> Vec<MenuEntry> {
        Vec::new()
    }
}
