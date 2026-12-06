//! `vnab cs scr` 与 `vnab cs data`：脚本反汇编 / 回编（CST、KCS、ANM、FES），数据表导出 / 导入（QDB、SET、CGList、KX2、CSV）。
//!
//! 两者流程相同：导出成可编辑文本（脚本是 .txt，数据是 .toml），改完导入，和原文件不同的才回封。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Subcommand;
use rayon::prelude::*;

use crate::kinds::{self, Kind};
use crate::text::Codepage;
use vnab_core::workplace::{self, ANALYSIS_NATIVES, Text};

use vnab_core::log::{Cat, Group, Line, count};

use super::ui;
use crate::game::{Change, Game, Target};

#[derive(Subcommand)]
pub enum ScrCmd {
    /// 反汇编：CST 剧本、KCS 脚本、ANM 动画、FES 画面脚本 → 可编辑文本，写到 <工作目录>\scr\txt\<封包名>\（覆盖）
    Export {
        /// 封包名、成员名、文件或目录，可多个；默认游戏全部封包里的 .cst、.kcs、.fes、.anm
        input: Vec<String>,
        /// 字符串的读取编码：auto（默认：逐个试 cp932、gbk、utf-8，几种都解得开时拿游戏自己的数据核对，唯一才认），或任意编码的名字、WHATWG 标签、Windows 代码页号（cp932、gbk、big5、windows-1252、936……）
        #[arg(long, value_name = "编码", default_value = "auto")]
        encoding: String,
    },
    /// 回编：读 <工作目录>\scr\wk 里改过的文本（没有的先从 scr\txt 复制），编回原格式，回封到 <工作目录>\archive\out\（没改的原样保留）
    Import {
        /// 封包名、成员名、文件或目录，可多个；默认同 export
        input: Vec<String>,
        /// 写回编码（默认按文本里写的编码，也就是读取时的编码）
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
    },
    /// 导出 exe 里的宿主函数表（KCS 的 native 编号）：地址、共用、本游戏的用法、作用名 → <工作目录>\analysis\natives.toml
    Natives {
        /// 从这个 exe 导出；默认游戏目录里的引擎 exe（几个的表不同时要写明）
        #[arg(long, value_name = "exe")]
        exe: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
pub enum DataCmd {
    /// 导出：QDB 数据库、SET 树、cglist.dat、KX2 网格、CSV → TOML / 表格文本，写到 <工作目录>\data\txt\<封包名>\（覆盖）
    Export {
        /// 封包名、成员名、文件或目录，可多个；默认游戏全部封包里的 .qdb、.set、.dat、.kx2、.csv
        input: Vec<String>,
        /// 字符串的读取编码：auto（默认：逐个试 cp932、gbk、utf-8，几种都解得开时拿游戏自己的数据核对，唯一才认），或任意编码的名字、WHATWG 标签、Windows 代码页号（cp932、gbk、big5、windows-1252、936……）
        #[arg(long, value_name = "编码", default_value = "auto")]
        encoding: String,
    },
    /// 导入：读 <工作目录>\data\wk 里改好的文件（没有的先从 data\txt 复制），转回原格式，回封到 <工作目录>\archive\out\
    Import {
        /// 封包名、成员名、文件或目录，可多个；默认同 export
        input: Vec<String>,
        /// 写回编码（默认按文本里写的编码，也就是读取时的编码）
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum SaveCmd {
    /// 存档导出成 TOML，写到 <工作目录>\save\txt\（覆盖）
    Export {
        /// 存档文件或目录，可多个；默认 startup.xml 里写的存档目录里的全部
        files: Vec<PathBuf>,
        /// 这条记录是字符串（编号，嵌套里的写 7/3），可多次
        #[arg(long, value_name = "编号")]
        text: Vec<String>,
        /// 这条记录是数值变量区（编号=startup.xml <flag> 的区名，如 1024=local0），可多次
        #[arg(long, value_name = "编号=区名")]
        vars: Vec<String>,
        /// 这条记录是嵌套容器（编号），可多次
        #[arg(long, value_name = "编号")]
        nested: Vec<String>,
        /// 读取编码（auto 或任一编码名，如 cp932、gbk、utf-8、windows-1252、936），auto 是逐个试 cp932、gbk、utf-8，用游戏自己的数据核对
        #[arg(long, value_name = "编码", default_value = "auto")]
        encoding: String,
    },
    /// 读 <工作目录>\save\wk 里改过的 TOML（没有的先从 save\txt 复制）写回存档，写到 <工作目录>\save\out\
    Import {
        /// 存档文件或目录，可多个；默认 startup.xml 里写的存档目录里的全部
        files: Vec<PathBuf>,
        /// 写回编码（默认按文本里写的编码，也就是读取时的编码）
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
    },
}

/// 各命令处理的成员扩展名；不给输入时在游戏的全部封包里按它们筛。
pub const SCR_EXTS: &[&str] = &["cst", "kcs", "anm", "fes"];
pub const DATA_EXTS: &[&str] = &["qdb", "set", "dat", "kx2", "csv"];

pub fn run_scr(game: &mut Game, cmd: ScrCmd) -> Result<()> {
    match cmd {
        ScrCmd::Export { input, encoding } => export(game, &input, SCR_EXTS, Text::Scr, Cat::Export, vnab_kit::cli::read_encoding(&encoding)?, None),
        ScrCmd::Import { input, encoding } => {
            let write = encoding.as_deref().map(Codepage::parse).transpose()?;
            let whole = input.is_empty();
            import(game, &input, SCR_EXTS, Text::Scr, Cat::Build, write, whole)
        }
        ScrCmd::Natives { exe } => natives(game, exe),
    }
}

pub fn run_data(game: &mut Game, cmd: DataCmd) -> Result<()> {
    match cmd {
        DataCmd::Export { input, encoding } => export(game, &input, DATA_EXTS, Text::Data, Cat::Export, vnab_kit::cli::read_encoding(&encoding)?, None),
        DataCmd::Import { input, encoding } => {
            let write = encoding.as_deref().map(Codepage::parse).transpose()?;
            let whole = input.is_empty();
            import(game, &input, DATA_EXTS, Text::Data, Cat::Import, write, whole)
        }
    }
}

/// 要处理的存档（完整路径）：没写时是存档目录里的 CSS 容器；写了目录就是里面的；点名的文件要是存档。
fn saves(game: &Game, files: Vec<PathBuf>) -> Result<Vec<String>> {
    let is_save = crate::save::is_save_file;
    let mut list = Vec::new();
    for p in if files.is_empty() { vec![crate::game::save_dir(game.root()?)?] } else { files } {
        if p.is_dir() {
            for f in crate::game::walk(&p)? {
                if is_save(&f)? {
                    list.push(f);
                }
            }
        } else {
            anyhow::ensure!(is_save(&p)?, "{}", trf!("{} 不是存档（CSS 容器）", "{} is not a save (CSS container)", p.display()));
            list.push(p);
        }
    }
    anyhow::ensure!(!list.is_empty(), "{}", tr!("没有存档", "no saves"));
    list.into_iter().map(|p| Ok(std::path::absolute(&p).with_context(|| p.display().to_string())?.display().to_string())).collect()
}

pub fn run_save(game: &mut Game, cmd: SaveCmd) -> Result<()> {
    match cmd {
        SaveCmd::Export { files, text, vars, nested, encoding } => {
            let list = saves(game, files)?;
            let shapes = crate::save::Shapes::parse(&text, &vars, &nested)?;
            export(game, &list, &[], Text::Save, Cat::Export, vnab_kit::cli::read_encoding(&encoding)?, Some(&shapes))
        }
        SaveCmd::Import { files, encoding } => {
            // 没点名存档：存档目录里的全部，工作稿里有几个算几个（和整个游戏的回编一样）。
            let whole = files.is_empty();
            let list = saves(game, files)?;
            let write = encoding.as_deref().map(Codepage::parse).transpose()?;
            import(game, &list, &[], Text::Save, Cat::Import, write, whole)
        }
    }
}

/// 资源对应的文本文件：`<目录>\<封包名>\<成员名>.<txt|toml>`。
fn text_path(dir: &Path, t: &Target, kind: Kind) -> Result<PathBuf> {
    let name = format!("{}.{}", t.name(), kinds::text_ext(kind));
    crate::game::member_path(&dir.join(t.group()), &name)
        .with_context(|| trf!("成员名 {} 会写到输出目录外面", "Member name {} would escape the output folder", t.label()))
}

/// `scr natives`：exe 里的三张宿主函数表 + 本游戏脚本的实际用法 + 作用名 → 一个 TOML。
fn natives(game: &mut Game, exe: Option<PathBuf>) -> Result<()> {
    let task = game.task.clone();
    use crate::kcs::natives::{self, Label, Table};
    use std::collections::{BTreeMap, BTreeSet};
    use std::fmt::Write as _;

    let root = game.root()?.to_path_buf();
    let exes = match exe {
        Some(e) => vec![(e.clone(), crate::fsx::read(&e)?)],
        None => natives::engine_exes(&root)?,
    };
    let mut found: Vec<(PathBuf, Vec<natives::ExeTable>)> = Vec::new();
    for (p, b) in exes {
        let t = natives::exe_tables(&b).with_context(|| p.display().to_string())?;
        found.push((p, t));
    }
    let (exe, tables) = found.first().cloned().with_context(|| tr!("游戏目录里没有引擎 exe", "no engine exe in the game folder"))?;
    if found.iter().any(|(_, t)| *t != tables) {
        let list: Vec<String> = found.iter().map(|(p, _)| crate::game::file_name(p)).collect();
        anyhow::bail!(
            "{}",
            trf!(
                "几个引擎 exe 的表不同（{}），用 --exe 写明是哪个",
                "the engine executables have different tables ({}); pass --exe",
                list.join(tr!("、", ", "))
            )
        );
    }
    // 本游戏脚本里每个编号的 (参数字节数集合, 调用次数)：引擎用得到的 KCS，按所在类别认宿主函数表。
    let mut unknown: Vec<String> = Vec::new();
    let mut used: BTreeMap<(Table, u32), (BTreeSet<u32>, usize)> = BTreeMap::new();
    let vp = game.vpaths()?.clone();
    for f in crate::merged::Merged::build(&root, &vp, &task)?.files.iter().filter(|f| f.ext() == "kcs") {
        task.check()?;
        let Some(t) = Table::for_category(&f.ns) else {
            unknown.push(f.source());
            continue;
        };
        task.each(f.source(), || -> Result<()> {
            let s = crate::kcs::Script::parse(&f.read()?)?;
            for insn in crate::kcs::decode_all(&s.code)?.iter().filter(|x| x.op == 0x2B && x.args.iter().all(|a| a.flag == 3)) {
                let e = used.entry((t, insn.args[0].value)).or_default();
                e.0.insert(insn.args[1].value);
                e.1 += 1;
            }
            Ok(())
        })?;
    }
    if !unknown.is_empty() {
        task.warn_list(
            Cat::Note,
            tr!(
                format!("{} 个 KCS 不知道用哪张宿主函数表，没有统计", count(unknown.len())),
                format!(
                    "{} {} {} no known host function table; not counted",
                    count(unknown.len()),
                    vnab_core::log::noun(unknown.len(), "KCS files"),
                    vnab_core::log::verb(unknown.len(), "has", "have")
                )
            ),
            &unknown,
        );
    }
    let mut text = String::new();
    let _ = writeln!(
        text,
        "{}",
        trf!(
            "#! {} —— 宿主函数表（KCS 的 native 编号，vnab 导出）\n#! 来源：{}。表里只有函数地址；name 是按 2.6.1.90 的记录起的作用名（不是原名，没有对着这个 exe 的函数核对过）。\n#! function = 函数地址；same_as = 和哪个编号是同一个函数；args / calls = 本游戏脚本里的参数字节数与调用次数；\n#! note = 参数字节数和记录不同，或无法比对。\n",
            "#! {} — host function tables (KCS native numbers, exported by vnab)\n#! Source: {}. The tables only hold function addresses; `name` is a purpose name from a 2.6.1.90 record (not the original, and not checked against this exe's functions).\n#! function = function address; same_as = slot sharing the same function; args / calls = argument bytes and call count in this game's scripts;\n#! note = version differs (recorded argument bytes do not match).\n",
            game.title(),
            exe.display()
        )
    );
    let mut summary = Vec::new();
    for t in &tables {
        let key = match t.variant {
            Some(v) => format!("{}_{}", t.table.key(), v.replace('.', "_")),
            None => t.table.key().to_owned(),
        };
        let _ = writeln!(text, "[{key}]  # {}{}", t.table.title(), t.variant.map(|v| format!(" · {v}")).unwrap_or_default());
        let _ = writeln!(text, "address = 0x{:X}\ncount = {}", t.address, t.entries.len());
        let _ = writeln!(text, "slots = [");
        let alias = natives::aliases(&t.entries);
        let (mut named, mut unchecked, mut differs, mut calls_total) = (0, 0, 0, 0);
        for (i, &f) in t.entries.iter().enumerate() {
            let id = i as u32;
            let mut parts = vec![format!("id = {id}"), format!("function = 0x{f:X}")];
            if let Some(j) = alias.get(&i) {
                parts.push(format!("same_as = {j}"));
            }
            // 旧粒子表的用法记在 2.0 表上（同一批脚本按版本选表），这里只在主表上列。
            let u = if t.variant.is_none() { used.get(&(t.table, id)) } else { None };
            if let Some((args, calls)) = u {
                parts.push(format!("args = [{}]", args.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")));
                parts.push(format!("calls = {calls}"));
                calls_total += calls;
            }
            let args: Vec<u32> = u.map(|(a, _)| a.iter().copied().collect()).unwrap_or_default();
            match natives::label(t.table, id, &args)? {
                Label::Name(n) => {
                    parts.push(format!("name = {}", toml::Value::String(n.to_owned())));
                    named += 1;
                }
                Label::Unchecked(n) => {
                    parts.push(format!("name = {}", toml::Value::String(n.to_owned())));
                    parts.push(format!("note = {}", toml::Value::String(tr!("没有参数字节数可比对", "argument bytes cannot be compared").to_owned())));
                    unchecked += 1;
                }
                Label::Differs { name, expected } => {
                    parts.push(format!("name = {}", toml::Value::String(name.to_owned())));
                    let exp: Vec<String> = expected.iter().map(u32::to_string).collect();
                    parts.push(format!(
                        "note = {}",
                        toml::Value::String(trf!("版本不同：记录的参数字节数是 {}", "version differs: recorded argument bytes are {}", exp.join(" / ")))
                    ));
                    differs += 1;
                }
                Label::Unknown => {}
            }
            let _ = writeln!(text, "  {{ {} }},", parts.join(", "));
        }
        text.push_str("]\n\n");
        summary.push((key, t.address, t.entries.len(), alias.len(), [named, unchecked, differs], calls_total));
    }
    let out = game.at(ANALYSIS_NATIVES);
    crate::fsx::write(&out, text.as_bytes())?;
    let mut list = vnab_core::log::Table::new(&[
        tr!("表", "Table"),
        tr!("项>", "Slots>"),
        tr!("共用>", "Shared>"),
        tr!("已命名>", "Named>"),
        tr!("未核对>", "Unchecked>"),
        tr!("参数异>", "Differ>"),
        tr!("调用>", "Calls>"),
        tr!("地址", "Address"),
    ]);
    let n_tables = summary.len();
    let mut total_slots = 0usize;
    let mut total_calls = 0usize;
    for (key, addr, n, shared, [named, unchecked, differs], calls) in summary {
        total_slots += n;
        total_calls += calls;
        list.row([key, count(n), count(shared), count(named), count(unchecked), count(differs), count(calls), format!("0x{addr:08X}")]);
    }
    let [w, r] = game.bases();
    let head = Line::ok(Cat::Export, trf!("宿主函数表（{}）", "Host function tables ({})", crate::game::file_name(&exe))).to(&out, &[&w, &r]);
    task.put(Group::new(head.value(crate::many(n_tables, "表", "tables"))).all().open().with(list));
    task.total(Line::ok(
        Cat::Export,
        format!("{} · {} · {}", crate::many(n_tables, "表", "tables"), crate::many(total_slots, "项", "slots"), crate::many(total_calls, "调用", "calls")),
    ));
    task.summary()
}

fn export(game: &mut Game, input: &[String], exts: &[&str], text: Text, cat: Cat, read: Option<Codepage>, shapes: Option<&crate::save::Shapes>) -> Result<()> {
    let task = game.task.clone();
    let out = &game.at(text.txt());
    let targets = kinds_of(game, input, exts)?;
    let root = game.root.clone();
    let vp = game.vpaths()?.clone();
    // 剧本里命令写到的资源：反汇编里加 `; @resource` 注释（回编时跳过）。
    let catalog = match game.root.as_deref().filter(|_| targets.iter().any(|(t, _, _)| crate::game::ext_of(&t.name()) == "cst")) {
        Some(r) => Some(crate::game::resource_catalog(r)?),
        None => None,
    };
    task.stage(&crate::game::file_name(out), targets.len() as u64);
    let bad: std::sync::Mutex<Vec<ui::Undecodable>> = std::sync::Mutex::default();
    let results: Vec<Option<bool>> = targets
        .par_iter()
        .map(|(t, kind, bulk)| {
            ui::item(&task, t.label(), || -> Result<bool> {
                let bytes = t.read()?;
                let read = crate::text::Read::of(read, root.as_deref());
                let (text, cp) = match (shapes, kind) {
                    (Some(s), Kind::Save) => {
                        let save = crate::save::Save::parse(&bytes)?;
                        let samples = save.text_samples(s)?;
                        let slices: Vec<&[u8]> = samples.iter().map(Vec::as_slice).collect();
                        let cp = if slices.is_empty() {
                            match read {
                                crate::text::Read::Given(cp) => cp,
                                crate::text::Read::Auto(_) => crate::text::ENGINE,
                            }
                        } else {
                            read.resolve(&slices)?
                        };
                        (save.to_toml(&t.label(), cp, &vp.flags, s)?, cp)
                    }
                    _ => match kinds::to_text_with(*kind, &t.label(), &bytes, read, &vp)? {
                        Some(r) => r,
                        // 整个游戏 / 封包 / 目录按扩展名筛出来的里可能有别的文件（如 .dat），不归这个命令管；单文件显式点名才报错。
                        None if *bulk => return Ok(false),
                        None => anyhow::bail!("{}", tr!("未知种类，没有可编辑的文本形式", "unknown kind: it has no editable text form")),
                    },
                };
                let text = match (&catalog, kind) {
                    (Some(c), Kind::Cst) if !c.is_empty() => crate::resnotes::annotate_cst(&text, c),
                    _ => text,
                };
                if let Some(u) = ui::Undecodable::of(t.label(), cp, crate::text::undecodable_export_all(&text, cp)) {
                    bad.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(u);
                }
                crate::fsx::write(&text_path(out, t, *kind)?, text.as_bytes())?;
                Ok(true)
            })
        })
        .collect::<Result<_, _>>()?;
    let done = results.iter().filter(|r| matches!(r, Some(true))).count();
    let (label, unit_zh, unit_en) = match text {
        Text::Scr => (tr!("脚本", "Scripts"), "脚本", "scripts"),
        Text::Data => (tr!("数据表", "Data tables"), "数据表", "data tables"),
        Text::Save => (tr!("存档", "Saves"), "存档", "saves"),
        _ => (tr!("文件", "Files"), "文件", "files"),
    };
    let [w, r] = game.bases();
    task.end(Line::ok(cat, label).to(out, &[&w, &r]).value(crate::many(done, "文件", "files")));
    task.total(Line::ok(cat, crate::many(done, unit_zh, unit_en)));
    let bad = bad.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    ui::report_undecodable(&task, &bad);
    task.summary()
}

/// 这个命令行输入项是不是批量容器（封包、目录或类别，而非点名的单个文件 / 成员）。
fn is_bulk_input(game: &Game, s: &str) -> bool {
    if let Some((cat, rest)) = s.split_once(':')
        && cat.len() >= 2
        && rest.is_empty()
    {
        return true;
    }
    let p = Path::new(s);
    if p.is_dir() || game.root.as_ref().is_some_and(|r| r.join(p).is_dir()) {
        return true;
    }
    !s.contains(['/', '\\']) && crate::game::ext_of(s) == "int" || (crate::game::ext_of(s) == "int" && p.is_file())
}

/// 要处理的资源、种类与是否来自批量容器（没有签名的要看游戏的脚本，见 [`Game::kind_of`]）。读不出来的记成失败。
fn kinds_of(game: &mut Game, input: &[String], exts: &[&str]) -> Result<Vec<(Target, Kind, bool)>> {
    let task = game.task.clone();
    let mut out = Vec::new();
    let groups: Vec<(Vec<Target>, bool)> = if input.is_empty() {
        vec![(game.targets(&[], exts)?, true)]
    } else {
        let mut v = Vec::with_capacity(input.len());
        for one in input {
            let bulk = is_bulk_input(game, one);
            v.push((game.targets(std::slice::from_ref(one), exts)?, bulk));
        }
        v
    };
    for (targets, bulk) in groups {
        for t in targets {
            task.check()?;
            let kind = t.read().and_then(|b| game.kind_of(&t, &b));
            match kind {
                Ok(k) => out.push((t, k, bulk)),
                Err(e) => task.item_failed(t.label(), &e)?,
            }
        }
    }
    Ok(out)
}

/// 回读工作稿（[`Text::wk`]）。`whole`（整个游戏、全部存档）：txt 里有、wk 里没有的先复制过去，wk 里有几个算几个，不匹配任何资源的报错；
/// 点名的：每个都要有工作稿（wk 里没有就从 txt 复制，两边都没有报错）；封包 / 目录输入跳过不归本命令管的 `Kind::Other` 成员。
fn import(game: &mut Game, input: &[String], exts: &[&str], text: Text, cat: Cat, write: Option<Codepage>, whole: bool) -> Result<()> {
    let task = game.task.clone();
    let work = game.work.clone();
    let raw_targets = kinds_of(game, input, exts)?;
    let mut targets = Vec::with_capacity(raw_targets.len());
    for (t, kind, bulk) in raw_targets {
        if !kinds::has_text(kind) {
            if bulk {
                continue;
            }
            task.item_failed(t.label(), &anyhow::anyhow!("{}", tr!("未知种类，没有可编辑的文本形式", "unknown kind: it has no editable text form")))?;
            continue;
        }
        targets.push((t, kind));
    }
    ui::stop_on_failures(&task, cat)?;
    let from = &if whole { workplace::wk_dir(&work, text, Path::new(""), &task)? } else { text.wk().under(&work) };
    let places: Vec<PathBuf> = targets.iter().map(|(t, k)| text_path(from, t, *k)).collect::<Result<_>>()?;
    if whole {
        ui::no_leftovers(from, &places, &[])?;
    } else {
        for p in &places {
            workplace::wk_file(&work, text, p.strip_prefix(from)?, &task)?;
        }
    }
    task.stage(&crate::game::file_name(from), targets.len() as u64);
    let results: Vec<Option<Option<Change>>> = targets
        .par_iter()
        .zip(&places)
        .map(|((t, kind), path)| {
            ui::item(&task, t.label(), || -> Result<Option<Change>> {
                if !path.is_file() {
                    return Ok(None);
                }
                let orig = t.read()?;
                let text = crate::fsx::read_text(path)?;
                let new = kinds::from_text_with(*kind, &orig, &text, write).with_context(|| path.display().to_string())?;
                Ok((new != orig).then(|| (t.clone(), new)))
            })
        })
        .collect::<Result<_, _>>()?;
    task.end_quiet();
    ui::stop_on_failures(&task, cat)?;
    let edits: Vec<Change> = results.into_iter().flatten().flatten().collect();
    if edits.is_empty() {
        task.info(Cat::Skip, tr!("没有改动，不回封", "No changes; nothing packed"));
        return Ok(());
    }
    let names: Vec<String> = edits.iter().map(|(t, _)| t.label()).collect();
    task.put(Group::new(Line::ok(cat, trf!("{}改动", "{} changed", crate::many(names.len(), "文件", "files")))).list(&names));
    ui::pack(game, edits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::int::{Archive, Layout};
    use vnab_core::workplace::{ARCHIVE_OUT, SAVE_OUT};

    fn game(name: &str) -> (crate::samples::TempDir, Game) {
        let tmp = crate::samples::temp_dir(name);
        let root = tmp.0.join("game");
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("a.exe"), b"not a pe").unwrap();
        std::fs::write(
            root.join("config").join("startup.xml"),
            "<INT><int00><name>config</name><int>config.int</int><ext>xml</ext><dir>config</dir></int00></INT>\
             <GAME><flag><local0><start>0</start><count>2</count></local0></flag></GAME>",
        )
        .unwrap();
        let m = [("a.csv", &b"1,\x82\xa0\r\n"[..]), ("bad.csv", b"1,\xfd\r\n"), ("x.dat", b"????")];
        let m: Vec<(String, Vec<u8>)> = m.iter().map(|(n, d)| ((*n).to_owned(), d.to_vec())).collect();
        std::fs::write(root.join("config.int"), Archive::build(&m, Layout::Plain, None).unwrap()).unwrap();
        let g = Game::new(Some(root), Some(tmp.0.join("work")), &vnab_core::Task::silent()).unwrap();
        (tmp, g)
    }

    fn data(g: &Game, cmd: DataCmd) -> Result<()> {
        let mut fresh = Game::new(g.root.clone(), Some(g.work.clone()), &vnab_core::Task::silent())?;
        run_data(&mut fresh, cmd)
    }

    fn export_cmd(input: &[&str]) -> DataCmd {
        DataCmd::Export { input: input.iter().map(|s| (*s).to_owned()).collect(), encoding: "cp932".into() }
    }

    fn import_cmd(encoding: Option<&str>) -> DataCmd {
        DataCmd::Import { input: Vec::new(), encoding: encoding.map(str::to_owned) }
    }

    /// 没改不回封；有一个编不回就什么都不写；多出来的文件、写错的编码名、点名而不认识的种类都报错。
    /// 导出写 data\txt，回读 data\wk（没有的先从 txt 复制，已有的不覆盖）。
    #[test]
    fn import_writes_all_or_nothing() {
        let (tmp, g) = game("data");
        let work = tmp.0.join("work");
        assert!(data(&g, import_cmd(None)).is_err(), "txt、wk 都没有");
        data(&g, export_cmd(&[])).unwrap();
        let txt = Text::Data.txt().under(&work).join("config.int");
        let dir = Text::Data.wk().under(&work).join("config.int");
        let out = ARCHIVE_OUT.under(&work);
        assert!(txt.join("a.csv.txt").is_file() && !txt.join("x.dat.txt").exists());
        // 翻译改的是 wk。
        crate::fsx::write(&dir.join("a.csv.txt"), std::fs::read_to_string(txt.join("a.csv.txt")).unwrap().replace('あ', "い").as_bytes()).unwrap();
        // 有解不出的字节（bad.csv 从 txt 复制过来）：写回报错，别的也不写。
        assert!(data(&g, import_cmd(None)).is_err());
        assert!(!out.exists());
        assert!(dir.join("bad.csv.txt").is_file(), "wk 里没有的从 txt 复制过来");
        // 不导入那一个，其余的能写回；重新导出不动 wk。
        std::fs::remove_file(txt.join("bad.csv.txt")).unwrap();
        std::fs::remove_file(dir.join("bad.csv.txt")).unwrap();
        data(&g, export_cmd(&["config.int/a.csv"])).unwrap();
        assert!(std::fs::read_to_string(dir.join("a.csv.txt")).unwrap().contains('い'));
        data(&g, import_cmd(None)).unwrap();
        let a = crate::game::OpenInt::load(&out.join("config.int"), None).unwrap();
        assert_eq!(a.read(0).unwrap(), b"1,\x82\xa2\r\n");
        // 多出来的文件。
        std::fs::write(dir.join("zz.csv.txt"), "x").unwrap();
        let e = format!("{:#}", data(&g, import_cmd(None)).unwrap_err());
        assert!(e.contains("zz.csv.txt"), "{e}");
        std::fs::remove_file(dir.join("zz.csv.txt")).unwrap();
        assert!(data(&g, import_cmd(Some("nope"))).is_err());
        assert!(data(&g, export_cmd(&["config.int/x.dat"])).is_err(), "指定的种类无法识别");
        // 按封包名导入/导出时自动跳过 Kind::Other 的 .dat，不报错。
        let clean = Archive::build(&[("a.csv".into(), b"1,\x82\xa0\r\n".to_vec()), ("x.dat".into(), b"????".to_vec())], Layout::Plain, None).unwrap();
        std::fs::write(g.root.as_ref().unwrap().join("clean.int"), clean).unwrap();
        data(&g, export_cmd(&["clean.int"])).unwrap();
        data(&g, DataCmd::Import { input: vec!["clean.int".into()], encoding: None }).unwrap();
    }

    /// 存档：目录、文件都行；不是存档的点名报错；指定的写法不匹配报错；导出到 save\txt，改 save\wk，写到 save\out。
    #[test]
    fn saves_by_path() {
        let (tmp, g) = game("saves");
        let dir = tmp.0.join("s");
        std::fs::create_dir_all(&dir).unwrap();
        let body: Vec<u8> = [&1024u32.to_le_bytes()[..], &8u32.to_le_bytes(), &5i32.to_le_bytes(), &0i32.to_le_bytes()].concat();
        let packed = crate::fes::deflate(&body);
        let mut save = b"CSS\0".to_vec();
        for v in [packed.len() as u32, body.len() as u32, 7] {
            save.extend(v.to_le_bytes());
        }
        save.extend(packed);
        std::fs::write(dir.join("save0000.dat"), &save).unwrap();
        std::fs::write(dir.join("note.txt"), "x").unwrap();
        let run = |c: SaveCmd| run_save(&mut Game::new(g.root.clone(), Some(g.work.clone()), &vnab_core::Task::silent()).unwrap(), c);
        let exp = |files: Vec<PathBuf>, vars: &[&str]| SaveCmd::Export {
            files,
            text: Vec::new(),
            vars: vars.iter().map(|s| (*s).to_owned()).collect(),
            nested: Vec::new(),
            encoding: "cp932".into(),
        };
        assert!(run(exp(Vec::new(), &[])).is_err(), "startup.xml 没写存档目录");
        assert!(run(exp(vec![dir.join("note.txt")], &[])).is_err());
        assert!(run(exp(vec![dir.clone()], &["1024=global0"])).is_err());
        run(exp(vec![dir.clone()], &["1024=local0"])).unwrap();
        let work = tmp.0.join("work");
        let toml = Text::Save.txt().under(&work).join("loose").join("save0000.dat.toml");
        let t = std::fs::read_to_string(&toml).unwrap();
        assert!(t.contains("vars = { 0 = 5 }"), "{t}");
        crate::fsx::write(&Text::Save.wk().under(&work).join("loose").join("save0000.dat.toml"), t.replace("0 = 5", "0 = 6").as_bytes()).unwrap();
        run(SaveCmd::Import { files: vec![dir.clone()], encoding: None }).unwrap();
        let out = std::fs::read(SAVE_OUT.under(&work).join("save0000.dat")).unwrap();
        assert_eq!(crate::save::Save::parse(&out).unwrap().record(1024).unwrap().body[0], 6);
        assert_eq!(std::fs::read(dir.join("save0000.dat")).unwrap(), save, "原存档不动");
    }
}
