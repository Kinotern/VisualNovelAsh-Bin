//! `names`：Hxv4 封包的文件名（见 [`crate::names`]）。

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Subcommand;
use vnab_core::Task;
use vnab_core::log::{Cat, Group, Line, Table, count, ratio};

use crate::fsx;
use crate::game::{Game, hxv4_id};
use crate::names::{self, Extra, Names, Report, Source};

#[derive(Subcommand)]
pub enum NamesCmd {
    /// 从游戏自己的脚本和文本里再找一遍文件名，再试编号变体、跨游戏名字池、同目录的分段重组
    Recover,
    /// 认出来的文件名写成名单 <工作目录>\analysis\names.txt（每行 哈希:名字）
    Export,
    /// 导入名单（每行 哈希:名字；哈希不匹配的不要）
    Import {
        /// 名单文件，可多个（省略时默认读取 <工作目录>\analysis\names.txt）
        files: Vec<PathBuf>,
    },
}

pub fn run(game: &Game, cmd: NamesCmd, task: &Task) -> Result<()> {
    let id = hxv4_id(&game.found)
        .filter(|_| game.archives.iter().any(|a| a.is_hxv4()))
        .with_context(|| tr!("这个游戏的封包里就有文件名（不是 Hxv4），用不着恢复", "the archives of this game store file names (not Hxv4)"))?;
    match cmd {
        NamesCmd::Recover => {
            let before = game.names.len();
            let names = recover(game, &game.names, &id, task)?;
            report(game, &names, task);
            let n = names.len().saturating_sub(before);
            task.total(Line::ok(Cat::Key, trf!("新增还原 {} 项", "{} newly recovered", count(n))));
        }
        NamesCmd::Export => {
            let out = vnab_core::workplace::ANALYSIS_NAMES.under(&game.work);
            fsx::write(&out, game.names.to_text().as_bytes())?;
            report(game, &game.names, task);
            task.total(Line::ok(Cat::Export, trf!("{} 项", "{} entries", count(game.names.len()))).to(&out, &game.bases()));
        }
        NamesCmd::Import { files } => {
            let list = if files.is_empty() { vec![vnab_core::workplace::ANALYSIS_NAMES.under(&game.work)] } else { files };
            let mut names = game.names.clone();
            for f in &list {
                let n = names.merge(&fsx::read_text(f)?);
                let line = Line::ok(Cat::Import, vnab_core::log::path(f, &game.bases())).full_path(f);
                task.put(line.value(trf!("新增 {} 项", "{} added", count(n))));
            }
            // 有了新名字，可能带出更多。
            let names = recover(game, &names, &id, task)?;
            names.save(&id)?;
            report(game, &names, task);
            task.total(Line::ok(Cat::Import, trf!("清单共 {} 项", "{} entries in list", count(names.len()))));
        }
    }
    task.summary()
}

/// 恢复一遍（封包外的文件、名字池都用上），写出用了什么、分段重组超了上限没做的组；认出的名字并进名字池。
fn recover(game: &Game, seed: &Names, id: &str, task: &Task) -> Result<Names> {
    let mut notes = Vec::new();
    let started = std::time::Instant::now();
    let extra = Extra::gather(&game.root, &game.work, &mut notes);
    for n in &notes {
        task.put(Line::warn(Cat::Read, n.clone()));
    }
    task.put(
        Line::info(
            Cat::Read,
            trf!("外部文件 {} 个，跨游戏名称池 {} 项", "{} external files, {} pool entries", count(extra.outside_files), count(extra.pool.len())),
        )
        .value(vnab_core::log::secs(started.elapsed().as_secs_f64())),
    );
    let (names, Report { tried, skipped }) = names::recover(&game.archives, seed, id, &extra, task)?;
    if !skipped.is_empty() {
        let items: Vec<String> = skipped
            .iter()
            .map(|s| {
                trf!(
                    "{} — 按 {} 分 {}，{}",
                    "{} — split at {} into {}, {}",
                    if s.dir.is_empty() { "/" } else { &s.dir },
                    s.sep,
                    vnab_core::log::items(s.parts, "段", "segments"),
                    vnab_core::log::items(s.combos, "个组合", "combinations")
                )
            })
            .collect();
        let groups = vnab_core::log::items(skipped.len(), "组分段重组", "groups of recombined segments");
        let verb = vnab_core::log::verb(skipped.len(), "exceeds", "exceed");
        let were = vnab_core::log::verb(skipped.len(), "was", "were");
        let limit = count(names::segments::LIMIT);
        task.warn_list(
            Cat::Key,
            trf!(
                "{groups}的组合超过 {limit} 个，已跳过 — 这些目录里未识别的名字需另行提供名单",
                "{groups} {verb} {limit} combinations and {were} skipped — give a list for the names left there"
            ),
            &items,
        );
    }
    let mut table = Table::new(&[tr!("来源", "Source"), tr!("目录>", "Dirs>"), tr!("文件>", "Files>")]);
    let by = names.by_source();
    for s in Source::ALL {
        if let Some((d, f)) = by.get(&s) {
            table.row([s.label().to_owned(), count(*d), count(*f)]);
        }
    }
    let head = Line::info(Cat::Key, tr!("名称来源汇总", "Name sources")).value(trf!("分段尝试 {} 次", "{} segment tries", count(tried)));
    task.put(Group::new(head).all().with(table));
    match names::pool::path().and_then(|p| p.map(|p| names::pool::remember(&game.archives, &names, &p)).transpose()) {
        Ok(None) => {}
        Ok(Some((added, size))) => {
            task.put(Line::ok(Cat::Save, trf!("名称池新增 {} 项", "{} added to pool", count(added))).value(trf!("共 {}", "{} total", count(size))))
        }
        Err(e) => task.put(Line::warn(Cat::Save, format!("{e:#}"))),
    }
    Ok(names)
}

/// 各封包认出了多少：一组，展开是表（封包、已还原 / 成员）。
fn report(game: &Game, names: &Names, task: &Task) {
    let mut table = Table::new(&[tr!("封包", "Archive"), tr!("已还原>", "Recovered>")]);
    let (mut known_all, mut all_all) = (0, 0);
    for a in game.archives.iter().filter(|a| a.is_hxv4()) {
        let all: Vec<_> = a.entries.iter().filter(|e| !e.notice).collect();
        let known = all.iter().filter(|e| e.bindings.iter().any(|b| names.known(b))).count();
        table.row([game.shown(&a.path), ratio(known, all.len())]);
        (known_all, all_all) = (known_all + known, all_all + all.len());
    }
    let head = Line::info(Cat::Key, tr!("Hxv4 封包名称还原", "Hxv4 archive recovery")).value(ratio(known_all, all_all));
    task.put(Group::new(head).all().with(table));
}
