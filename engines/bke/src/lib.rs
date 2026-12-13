#[macro_use]
extern crate vnab_core;

mod archive;
mod catalog;
mod format;
mod gallery;
mod gallery_layout;
mod game;
mod names;
mod script;

#[cfg(test)]
mod sample_tests;

use anyhow::Result;
use std::path::Path;
use std::sync::Arc;
use vnab_core::{
    Task,
    browse::{SettingField, SettingKind},
    engine::{Engine, Game, MenuEntry, Support},
};

struct Bke;
register_engine!(Bke);

impl Engine for Bke {
    fn id(&self) -> &'static str {
        "bke"
    }
    fn name(&self) -> &'static str {
        "BKEngine"
    }
    fn description(&self) -> String {
        tr!("BKEngine 哈希封包与资源查看器", "BKEngine hash archives and resource viewer").into()
    }
    fn pe_evidence(&self, pe: &vnab_core::pe::PeImage) -> bool {
        pe.has(b".?AVBKA_BKARC@@") && pe.has(b".?AVBKA_BKARCSource@@")
    }
    fn layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        if dir.is_dir() {
            for ent in std::fs::read_dir(dir)? {
                if archive::probe(&ent?.path()) {
                    return Ok(Some("BKARC v2 hash archives".into()));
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
            archive: vec![".bkarc (BKARC v2.1 hash layout)"],
            image: vec!["PNG", "JPEG", "BMP"],
            audio: vec!["MP3", "Ogg Vorbis", "WAVE"],
            video: vec![],
            script: vec!["UTF-16/UTF-8 text and tables", ".bkbin / bkc (text, macros and typed commands)"],
        }
    }
    fn settings(&self) -> Vec<SettingField> {
        vec![SettingField {
            key: "gallery_language",
            title: tr!("图库语言", "Gallery language").into(),
            note: tr!("选择图库使用的语言资源。", "Choose the language resources used by the gallery.").into(),
            kind: SettingKind::Choice {
                options: vec![
                    ("auto".into(), tr!("自动", "Automatic").into()),
                    ("schinese".into(), "简体中文".into()),
                    ("tchinese".into(), "繁體中文".into()),
                    ("english".into(), "English".into()),
                ],
                default: "auto".into(),
            },
        }]
    }
    fn help(&self) -> String {
        "vnab bke list <archive.bkarc>\nvnab bke gallery <game-dir>".into()
    }
    fn run(&self, args: &[String], task: &Task) -> Result<()> {
        match args {
            [cmd, path] if cmd == "list" => {
                let pack = archive::Archive::open(Path::new(path), task)?;
                for e in &pack.entries {
                    task.check()?;
                    task.line(&format!("{:08X}\t{}\t{}", e.hash, e.size, e.stored));
                }
            }
            [cmd, path] if cmd == "gallery" => {
                let catalog = Arc::new(catalog::Catalog::open(Path::new(path), task)?);
                let gallery = gallery::Library::build(catalog, "auto", task)?;
                use vnab_core::engine::Gallery;
                for group in gallery.index() {
                    for item in group.items {
                        task.line(&format!("{}\t{}\t{}", group.name, item.label, item.count.unwrap_or(0)));
                    }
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
