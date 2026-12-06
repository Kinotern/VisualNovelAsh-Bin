//! `vnab params info`：游戏分析（与资源浏览器控制台“概览”同源，见 [`super::game::analyze`]）。

use std::collections::BTreeMap;

use anyhow::Result;
use vnab_core::Task;
use vnab_core::log::{Cat, Group, Line, Pairs, count};
use vnab_kit::cli::{InfoArchive, InfoArgs, InfoFact, InfoReport};

use super::game::{GameCtx, analyze, work_value};

pub fn info(game: &mut GameCtx, args: &InfoArgs, task: &Task) -> Result<()> {
    let root = game.root()?.to_path_buf();
    let o = analyze(&root, &game.work);
    if args.toml {
        let mut report = InfoReport {
            engine: "params".to_owned(),
            title: game.title(),
            game_dir: root,
            work_dir: game.work.clone(),
            extra_columns: vec![
                ("compression".to_owned(), tr!("压缩", "Compression").to_owned(), false),
                ("version".to_owned(), tr!("版本", "Version").to_owned(), false),
            ],
            ..InfoReport::default()
        };
        for f in &o.facts {
            report.facts.push(InfoFact::new(f.label.clone(), f.value.clone()).note(f.note.clone()).full(f.full.clone()).warn(f.warn));
        }
        for a in &o.archives {
            let mut extra = BTreeMap::new();
            match &a.parsed {
                Ok(s) => {
                    extra.insert("compression".to_owned(), s.compression.clone());
                    extra.insert("version".to_owned(), format!("LINK{}", s.version));
                    let enc = if s.encrypted > 0 { format!("XOR ({})", count(s.encrypted)) } else { tr!("无", "None").to_owned() };
                    report.archives.push(InfoArchive { path: a.name.clone(), members: s.entries, updated: 0, size: s.bytes, encryption: enc, extra });
                }
                Err(e) => {
                    extra.insert("version".to_owned(), tr!("无法打开", "cannot open").to_owned());
                    extra.insert("error".to_owned(), format!("{e:#}"));
                    report.archives.push(InfoArchive { path: a.name.clone(), extra, ..InfoArchive::default() });
                }
            }
        }
        report.warnings = o.archives.iter().filter_map(|a| a.problem()).collect();
        return report.emit(args, task);
    }

    let mut kv = Pairs::new(game.title());
    kv.add(tr!("游戏目录", "Game folder"), vnab_core::log::path(&root, &[&root])).full = root.display().to_string();
    kv.add(tr!("工作目录", "Work folder"), work_value(&root, &game.work)).full = game.work.display().to_string();
    for f in &o.facts {
        let p = kv.note(f.label.clone(), f.value.clone(), f.note.clone());
        p.full.clone_from(&f.full);
        p.warn = f.warn;
    }
    task.put(kv);

    let (table, total_members) = o.archives_table();
    if !o.archives.is_empty() {
        let head = Line::info(Cat::Read, crate::cmd::qty(o.archives.len(), "封包", "archives")).value(crate::cmd::qty(total_members, "成员", "members"));
        let mut g = Group::new(head).with(table);
        if args.all {
            g = g.all().open();
        }
        task.put(g);
    }
    for w in o.archives.iter().filter_map(|a| a.problem()) {
        task.warn(Cat::Note, w);
    }
    task.total(Line::ok(
        Cat::Overview,
        format!("{} · {}", crate::cmd::qty(o.archives.len(), "封包", "archives"), crate::cmd::qty(total_members, "成员", "members")),
    ));
    Ok(())
}
