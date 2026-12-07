//! Amuse Craft / Softpal engine registration.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use vnab_core::Task;
use vnab_core::engine::{Engine, Game, MenuEntry, Support};
use vnab_core::pe::PeImage;

use crate::game::SoftpalGame;

pub struct SoftpalEngine;
register_engine!(SoftpalEngine);

impl Engine for SoftpalEngine {
    fn id(&self) -> &'static str {
        "softpal"
    }
    fn name(&self) -> &'static str {
        "Amuse Craft / Softpal"
    }
    fn description(&self) -> String {
        tr!("Amuse Craft / Softpal 引擎（PAC 封包、GE-PGD 图片与 PGD3 差分）", "Amuse Craft / Softpal engine (PAC archives, GE-PGD images, PGD3 deltas)").into()
    }
    fn pe_evidence(&self, pe: &PeImage) -> bool {
        pe.has(b"AMUSE") && pe.has(b"pgd")
    }
    fn layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        let rd = match std::fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| dir.display().to_string()),
        };
        let mut found = Vec::new();
        for item in rd {
            let p = item?.path();
            if !p.is_file() || !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pac")) {
                continue;
            }
            let mut head = [0u8; 16];
            use std::io::Read as _;
            if std::fs::File::open(&p).and_then(|mut f| f.read_exact(&mut head)).is_ok() && crate::pac::probe_head(&head) {
                found.push(p.file_name().map_or_else(String::new, |x| x.to_string_lossy().into_owned()));
            }
        }
        if found.len() < 2 {
            return Ok(None);
        }
        Ok(Some(trf!("Amuse Craft PAC 封包 {} 个（例如 {}）", "{} Amuse Craft PAC archives (e.g. {})", found.len(), found[0])))
    }
    fn subdirs(&self) -> &'static [&'static str] {
        &["movie", "movie_cn", "movie_tc"]
    }
    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(SoftpalGame::open(root)?))
    }
    fn open_task(&self, root: &Path, task: &Task) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(SoftpalGame::open_task(root, task)?))
    }
    fn support(&self) -> Support {
        Support {
            archive: vec!["PAC ", "32-byte names / size / offset"],
            image: vec!["GE-PGD (methods 1, 3)", "PGD3 XOR delta", "BMP", "TGA"],
            audio: vec!["Ogg Vorbis"],
            video: vec!["MPEG"],
            script: vec!["CSV (Shift-JIS / UTF-8)"],
        }
    }
    fn run(&self, args: &[String], task: &Task) -> Result<()> {
        crate::game::run_cli(args, task)
    }
    fn help(&self) -> String {
        crate::game::cli_help()
    }
    fn menu(&self) -> Vec<MenuEntry> {
        Vec::new()
    }
}
