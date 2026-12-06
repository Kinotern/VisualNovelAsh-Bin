//! 命令输出的小工具：编码警告、失败、回封结果。输出本身走 [`Task`]（终端或图形界面的控制台）。

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use vnab_core::Task;
use vnab_core::log::{Cat, Line, count};

use crate::game::{Change, Game, Target};

/// 整个游戏导入时：目录里有不匹配任何资源的文件就报错（改了也不会用到）。`used` 是用得到的文件，`dirs` 是整个用得到的目录。
pub fn no_leftovers(from: &Path, used: &[PathBuf], dirs: &[PathBuf]) -> anyhow::Result<()> {
    if !from.is_dir() {
        return Ok(());
    }
    let low = |p: &Path| p.to_string_lossy().replace('/', "\\").to_lowercase();
    let used: HashSet<String> = used.iter().map(|p| low(p)).collect();
    let dirs: HashSet<String> = dirs.iter().map(|p| low(p)).collect();
    let left: Vec<String> = crate::game::walk(from)?
        .iter()
        .filter(|p| !used.contains(&low(p)) && !p.ancestors().any(|a| dirs.contains(&low(a))))
        .map(|p| p.display().to_string())
        .collect();
    anyhow::ensure!(
        left.is_empty(),
        "{}",
        tr!(
            format!(
                "{} 个文件不匹配游戏里的任何资源，不会用到；改好位置、删掉，或者在命令里写明要导入哪些：\n{}",
                count(left.len()),
                left.iter().take(10).cloned().collect::<Vec<_>>().join("\n")
            ),
            format!(
                "{} {} {} no resource of the game and would not be used; fix their location, remove them, or name what to import:\n{}",
                count(left.len()),
                vnab_core::log::noun(left.len(), "files"),
                vnab_core::log::verb(left.len(), "matches", "match"),
                left.iter().take(10).cloned().collect::<Vec<_>>().join("\n")
            )
        )
    );
    Ok(())
}

/// 导出的一个文件里解不出的字节：资源名、读取编码、几处、第一处的转义。
pub struct Undecodable {
    pub item: String,
    pub cp: crate::text::Codepage,
    pub tokens: Vec<String>,
}

impl Undecodable {
    /// 有解不出的字节才有。
    pub fn of(item: String, cp: crate::text::Codepage, tokens: Vec<String>) -> Option<Self> {
        (!tokens.is_empty()).then_some(Self { item, cp, tokens })
    }
}

/// 导出的文本里有解不出的字节的：命令结尾按读取编码各报一条。
///
/// 写回时 `{\xHH}` 一律报错（`crate::text::check_decodable` / `to_bytes`：CST 回注、反汇编回编、KCS、QDB、CSV、SET、
/// cglist、FES、存档改过的记录都走它），所以是 [`vnab_kit::cli::Back::Refused`]。
pub fn report_undecodable(task: &Task, list: &[Undecodable]) {
    let mut by_cp: BTreeMap<&'static str, (usize, Vec<String>)> = BTreeMap::new();
    for u in list {
        let e = by_cp.entry(u.cp.name()).or_default();
        e.0 += u.tokens.len();
        let first = u.tokens.first().map_or("", String::as_str);
        e.1.push(tr!(
            format!("{} — {} 处，第一处 {first}", u.item, count(u.tokens.len())),
            format!("{} — {} {}, first {first}", u.item, count(u.tokens.len()), vnab_core::log::noun(u.tokens.len(), "bytes"))
        ));
    }
    for (cp, (n, mut lines)) in by_cp {
        lines.sort();
        vnab_kit::cli::undecodable(task, n, cp, vnab_kit::cli::Back::Refused, "--encoding", &lines);
    }
}

/// 并行处理里的一项：先查取消，`f` 出错时记进 `task` 接着做（取消则返回 Err），最后进度加一。
pub fn item<T>(task: &Task, label: impl std::fmt::Display, f: impl FnOnce() -> anyhow::Result<T>) -> Result<Option<T>, vnab_core::Cancelled> {
    let r = task.each(label, f);
    task.advance(1);
    r
}

/// 写回类命令：有项失败时先写“N 项失败，什么都没写”，再列出失败的并返回错误。
pub fn stop_on_failures(task: &Task, cat: Cat) -> anyhow::Result<()> {
    let n = task.errors().len();
    if n == 0 {
        return Ok(());
    }
    task.put(Line::error(cat, vnab_kit::cli::nothing_written(n)));
    task.summary()
}

/// 回封改动（[`Game::write_out`]）并写结果：每个写出的封包一行（换了几个成员），散文件 / 存档一行，最后一行合计。
pub fn pack(game: &mut Game, edits: Vec<Change>) -> anyhow::Result<()> {
    let task = game.task.clone();
    let mut per_int: BTreeMap<String, usize> = BTreeMap::new();
    for (t, _) in &edits {
        if let Target::Member { int, .. } = t {
            *per_int.entry(int.name().to_lowercase()).or_default() += 1;
        }
    }
    let members = edits.iter().filter(|(t, _)| matches!(t, Target::Member { .. })).count();
    let written = game.write_out(edits)?;
    let [work, root] = game.bases();
    let bases = [work.as_path(), root.as_path()];
    let mut ints = 0;
    for p in &written {
        let name = crate::game::file_name(p);
        match per_int.get(&name.to_lowercase()) {
            Some(&n) if crate::game::ext_of(&name) == "int" => {
                ints += 1;
                task.put(Line::ok(Cat::Pack, name).to(p, &bases).value(trf!("替换 {}", "{} replaced", crate::many(n, "成员", "members"))));
            }
            _ => task.put(Line::ok(Cat::Pack, name).to(p, &bases)),
        }
    }
    let loose = written.len() - ints;
    let text = if loose == 0 {
        trf!("{} · 替换 {}", "{} · {} replaced", crate::many(ints, "封包", "archives"), crate::many(members, "成员", "members"))
    } else if ints == 0 {
        crate::many(loose, "散文件", "loose files")
    } else {
        trf!(
            "{} · 替换 {} · {}",
            "{} · {} replaced · {}",
            crate::many(ints, "封包", "archives"),
            crate::many(members, "成员", "members"),
            crate::many(loose, "散文件", "loose files")
        )
    };
    task.total(Line::ok(Cat::Pack, text));
    Ok(())
}
