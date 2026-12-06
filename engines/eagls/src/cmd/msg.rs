//! `msg`：翻译文本（◇◆ 双行格式，见 [`crate::msg`]）的导出与回注。
//!
//! 只处理脚本封包（`EAGLS.INI` 的 `ScriptClassName`）的成员：引擎只从它和脚本目录装载脚本。
//! 一个成员一个文本：导出写 `msg\txt\<封包>\<成员>.txt`（覆盖），回注读 `msg\wk\<封包>\`（没有的先从 txt 复制，已有的不动）。
//! 回注时目录里不匹配成员的 `.txt` 报错；有一个脚本失败就什么都不写。

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use super::counted;
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::log::{self, Cat, Line, count};
use vnab_core::workplace::Text;
use vnab_kit::cli::{Back, undecodable};

use crate::game::Game;
use crate::ini::Category;
use crate::script::Script;
use crate::text::{self, Codepage};
use crate::{fsx, msg};

#[derive(Subcommand)]
pub enum MsgCmd {
    /// 导出翻译文本（◇◆ 双行），写到 <工作目录>\msg\txt\<封包>\<成员>.txt（覆盖）
    Export {
        /// 封包名或 .idx 文件；只能是脚本封包，默认就是它
        arcs: Vec<String>,
        /// 读取编码（auto 从游戏里试出来，或任一编码名，如 gbk、utf-8、windows-1252、936）
        #[arg(long, value_name = "编码", default_value = "auto")]
        encoding: String,
        /// 只处理这个成员（成员名，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 读 <工作目录>\msg\wk\<封包>\ 的译文（没有的先从 msg\txt 复制）回注进脚本，回封到 <工作目录>\archive\out\（有一个脚本失败就什么都不写）
    Import {
        /// 封包名或 .idx 文件；只能是脚本封包，默认就是它
        arcs: Vec<String>,
        /// 原脚本的读取编码，auto 从游戏里试出来
        #[arg(long, value_name = "编码", default_value = "auto")]
        read: String,
        /// 写回编码（默认和读取编码相同）；译成中文一般用 gbk（要配改过首字节范围的 exe）
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
    },
}

pub fn run(game: &Game, cmd: MsgCmd, task: &Task) -> Result<()> {
    let read = |s: &str| -> Result<Codepage> { game.read_codepage(vnab_kit::cli::read_encoding(s)?) };
    match cmd {
        MsgCmd::Export { arcs, encoding, only } => export(game, &arcs, read(&encoding)?, &only, task),
        MsgCmd::Import { arcs, read: r, encoding } => {
            let from = read(&r)?;
            import(game, &arcs, from, encoding.as_deref().map(Codepage::parse).transpose()?.unwrap_or(from), task)
        }
    }
}

/// 脚本封包（写了封包名的要正好是它）。
fn script_archive(game: &Game, arcs: &[String]) -> Result<PathBuf> {
    let idx = game.archive_of(Category::Script).with_context(|| {
        trf!(
            "游戏里没有脚本封包 — 脚本目录是 {}",
            "the game has no script archive — the script folder is {}",
            game.loose_dir(Category::Script).map(|d| log::path(&d, &[game.root.as_path()])).unwrap_or_default()
        )
    })?;
    let picked = if arcs.is_empty() { Vec::new() } else { game.pick(arcs)? };
    let rel = |p: &std::path::Path| log::path(p, &[game.root.as_path()]);
    for p in picked {
        ensure!(
            game.category_of(&p) == Some(Category::Script),
            "{}",
            trf!("{} 不是脚本封包 — 翻译文本只处理 {}", "{} is not the script archive — translation text only covers {}", rel(&p), rel(&idx))
        );
    }
    Ok(idx)
}

/// 全游戏脚本的显示变量分析，并保留脚本封包各成员已解析的 [`Script`] 与解码正文供导出/回注直接复用。
struct LoadedScripts {
    display: msg::Display,
    /// 与 `arc.index.entries` 一一对应；解析失败的成员为 `None`（错误已记入 `task`）。
    entries: Vec<Option<(Script, String)>>,
}

/// 解析全部脚本一次（脚本封包成员 + 脚本目录散文件覆盖）构造 `Display`，并保留封包成员的解析结果。
fn bodies(game: &Game, arc: &crate::pak::Archive, cp: Codepage, task: &Task) -> Result<LoadedScripts> {
    let rel = arc.idx_path.strip_prefix(&game.root).unwrap_or(&arc.idx_path).to_string_lossy().replace('\\', "/");
    let parsed: Vec<Result<Option<(Script, String)>>> = arc
        .index
        .entries
        .par_iter()
        .enumerate()
        .map(|(i, e)| {
            task.check()?;
            let origin = format!("{rel}/{}", e.name);
            let s = task.each(&origin, || Script::parse(arc.read(i)?, &game.keys.data))?;
            Ok(s.map(|script| {
                let body = text::decode(&script.body, cp);
                (script, body)
            }))
        })
        .collect();
    let mut entries = Vec::with_capacity(parsed.len());
    for item in parsed {
        entries.push(item?);
    }
    let mut loose_bodies: Vec<(String, String)> = Vec::new();
    if let Some(dir) = game.loose_dir(Category::Script).filter(|d| d.is_dir()) {
        let mut loose = Vec::new();
        for e in std::fs::read_dir(&dir).with_context(|| dir.display().to_string())? {
            let p = e.with_context(|| dir.display().to_string())?.path();
            if p.is_file() && !matches!(crate::game::ext_of(&crate::game::file_name(&p)).as_str(), "idx" | "pak") {
                loose.push(p);
            }
        }
        loose.sort();
        let parsed_loose: Vec<Result<Option<(String, String)>>> = loose
            .par_iter()
            .map(|p| {
                task.check()?;
                let name = crate::game::file_name(p);
                let rel = p.strip_prefix(&game.root).unwrap_or(p).to_string_lossy().replace('\\', "/");
                let s = task.each(&rel, || Script::parse(&fsx::read(p)?, &game.keys.data))?;
                Ok(s.map(|script| (name, text::decode(&script.body, cp))))
            })
            .collect();
        for item in parsed_loose {
            if let Some(pair) = item? {
                loose_bodies.push(pair);
            }
        }
    }
    let loose_names: HashSet<String> = loose_bodies.iter().map(|(n, _)| n.to_lowercase()).collect();
    let all_bodies = arc
        .index
        .entries
        .iter()
        .zip(&entries)
        .filter_map(|(e, item)| (!loose_names.contains(&e.name.to_lowercase())).then(|| item.as_ref().map(|(_, b)| b.as_str()))?)
        .chain(loose_bodies.iter().map(|(_, b)| b.as_str()));
    let display = msg::Display::of(all_bodies, game.profile.comma_speaker);
    Ok(LoadedScripts { display, entries })
}

fn export(game: &Game, arcs: &[String], cp: Codepage, only: &[String], task: &Task) -> Result<()> {
    let bases = super::bases(game);
    let idx = script_archive(game, arcs)?;
    let arc = game.open_archive(&idx)?;
    super::check_only(only, &[&arc])?;
    super::check_names(&arc)?;
    let loaded = bodies(game, &arc, cp, task)?;
    let display = &loaded.display;
    let comma = game.profile.comma_speaker;
    let base = game.at(Text::Msg.txt()).join(crate::game::stem(&idx));
    let review = vnab_kit::pairs::Review::default();
    let (mut files, mut entries, mut places, mut stale, mut bad) = (0, 0, 0, Vec::new(), Vec::new());
    task.stage(&crate::game::stem(&idx), arc.index.entries.len() as u64);
    for (i, e) in arc.index.entries.iter().enumerate() {
        task.check()?;
        if !only.is_empty() && !only.iter().any(|o| o.eq_ignore_ascii_case(&e.name)) {
            continue;
        }
        let Some((_, body)) = loaded.entries.get(i).and_then(Option::as_ref) else {
            task.advance(1);
            continue;
        };
        let file = super::member_path(&base, &format!("{}.txt", e.name))?;
        let done = task.each(&e.name, || -> Result<Option<usize>> {
            let found = msg::spans(body, display, comma)?;
            // 没有要翻译的东西（只有命令、式子的例程脚本）：不出文件。
            let Some(txt) = msg::export_text(body, &found, &format!("{}/{}", arc.name(), e.name)) else { return Ok(None) };
            if let Some((n, item)) = super::bad_bytes(&e.name, body, cp) {
                places += n;
                bad.push(item);
            }
            fsx::write(&file, txt.as_bytes())?;
            review.check(&e.name, &txt);
            Ok(Some(found.len()))
        })?;
        match done {
            Some(Some(n)) => {
                files += 1;
                entries += n;
            }
            Some(None) if file.is_file() => stale.push(log::path(&file, &bases)),
            _ => {}
        }
        task.advance(1);
    }
    task.end_quiet();
    review.report(task);
    if !bad.is_empty() {
        undecodable(task, places, cp.name(), Back::Refused, "--encoding", &bad);
    }
    if !stale.is_empty() {
        let n = stale.len();
        task.warn_list(
            Cat::Note,
            tr!(
                format!("{} 个以前导出的文件对应的脚本现在没有可翻译的内容，没有删 — 回注前请删掉，回注时不匹配的文件会报错", count(n)),
                format!(
                    "{} previously exported {} {} to scripts that now have nothing to translate; not deleted — remove {} before importing, import rejects unmatched files",
                    count(n),
                    vnab_core::log::noun(n, "files"),
                    vnab_core::log::verb(n, "belongs", "belong"),
                    if n == 1 { "it" } else { "them" }
                )
            ),
            &stale,
        );
    }
    task.put(Line::ok(Cat::Export, counted(files, "脚本", "scripts")).to(&base, &bases).value(counted(entries, "条", "entries")));
    task.total(Line::ok(Cat::Export, format!("{} · {}", counted(files, "脚本", "scripts"), counted(entries, "条", "entries"))));
    task.summary()
}

fn import(game: &Game, arcs: &[String], from: Codepage, to: Codepage, task: &Task) -> Result<()> {
    let idx = script_archive(game, arcs)?;
    let base = super::wk_of(game, Text::Msg, &crate::game::stem(&idx), false, task)?.context(crate::game::stem(&idx))?;
    let arc = game.open_archive(&idx)?;
    let loaded = bodies(game, &arc, from, task)?;
    let display = &loaded.display;
    let comma = game.profile.comma_speaker;
    // 目录里的文本：每个都要对上一个成员。
    let mut texts: BTreeMap<String, PathBuf> = BTreeMap::new();
    for e in std::fs::read_dir(&base).with_context(|| base.display().to_string())? {
        let p = e.with_context(|| base.display().to_string())?.path();
        if p.is_file() {
            texts.insert(crate::game::file_name(&p).to_lowercase(), p);
        }
    }
    let mut changes = BTreeMap::new();
    let mut notes: Vec<String> = Vec::new();
    let mut changed = 0;
    for (i, e) in arc.index.entries.iter().enumerate() {
        task.check()?;
        let Some(path) = texts.remove(&format!("{}.txt", e.name).to_lowercase()) else { continue };
        let Some((original, body)) = loaded.entries.get(i).and_then(Option::as_ref) else { continue };
        let done = task.each(format!("{}.txt", e.name), || -> Result<Option<(Vec<u8>, usize)>> {
            let txt = fsx::read_text(&path)?;
            let found = msg::spans(body, display, comma)?;
            let got = msg::import_text(body, &found, &txt, comma)?;
            if got.changed == 0 && to == from {
                return Ok(None);
            }
            // 解不出的字节（`{\xHH}`）不还原成原字节，报错：读取编码不对，要重新导出。
            text::check_decodable(&got.body, from)?;
            let mut s = original.clone();
            s.body = text::encode(&text::recode(&got.body, from, to)?, to)?;
            let new = s.build_over(original, &game.keys.data)?;
            if original.to_ir_with(from).is_ok() {
                s.to_ir_with(to).context(tr!("回注后的脚本里有引擎无法解析的语句", "the injected script has statements the engine cannot read"))?;
            }
            notes.extend(super::engine_notes(game, &e.name, &s, to)?);
            let raw = arc.read(i)?;
            Ok((new != raw).then_some((new, got.changed)))
        })?;
        if let Some(Some((new, n))) = done {
            changes.insert(i, new);
            changed += n;
        }
    }
    super::leftovers(game, &texts, task)?;
    super::stop_on_failures(task, Cat::Import)?;
    let scripts = changes.len();
    let replaced = super::repack(game, &arc, changes, task)?;
    if !notes.is_empty() {
        task.warn_list(Cat::Note, counted(notes.len(), "处要注意", "notes"), &notes);
    }
    if replaced > 0 {
        task.total(Line::ok(Cat::Import, format!("{} · {}", counted(scripts, "脚本", "scripts"), counted(changed, "条译文", "translated entries"))));
    }
    task.summary()
}
