//! 右键工具：按右键的那一项给命令行（参数不带 `-g`，宿主补上），目标就是这一项——
//! 封包是这个封包；封包里的文件夹、虚拟路径里的文件夹是它里面的成员；成员、散文件是它自己；存档是这一个存档。
//! 用词照 [`vnab_core::browse::words`]，标题不带名字；“导出原文件…”、按内容的“导出为 PNG / WAV / 文本…”和复制、显示由宿主给。

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use vnab_core::browse::{EngineSettings, Item, ItemKind, Loc, Produces, Tool, words};
use vnab_core::workplace::{ANALYSIS_NATIVES, ARCHIVE_OUT, ARCHIVE_UNPACK, Dir, PIC_FIX_FINISH, PIC_NEW, PIC_PNG, SAVE_OUT, Text};

use super::CsGame;
use super::content::cli_input;
use super::vfs::{self, CsLoc, OpenArchive};
use crate::merged::MergedLoc;

/// 导出类的 note：`→ workplace\…`。
pub(super) fn out_to(dir: Dir) -> String {
    words::into(dir)
}

/// 写回类的 note：`workplace\… → workplace\archive\out`。
pub(super) fn back(dir: Dir) -> String {
    words::into_archive_out(&dir.note())
}

/// 存档压回的 note：`workplace\save\wk → workplace\save\out`。
pub(super) fn save_back() -> String {
    format!("{} → {}", Text::Save.wk().note(), SAVE_OUT.note())
}

/// PNG 转回引擎格式的 note：`workplace\pic\fix_finish → workplace\pic\new`。
pub(super) fn convert_note() -> String {
    format!("{} → {}", PIC_FIX_FINISH.note(), PIC_NEW.note())
}

/// 命令行输入 → `pic convert` / `pic import` 的 `封包` 或 `封包/成员`（游戏目录内非工作目录的散文件映射为 `loose/<相对路径>`）。
fn pic_target(input: &str, root: &Path, work: &Path) -> Option<String> {
    let p = Path::new(input);
    if !p.is_absolute() {
        return Some(input.to_owned());
    }
    if p.starts_with(root) && !p.starts_with(work) {
        let rel = p.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
        return Some(format!("{}/{rel}", crate::picwork::LOOSE));
    }
    None
}

/// 该成员是否属于可导出/回编的数据表：QDB / KX2 / CSV 直接支持；无签名的 `.set` / `.dat` 仅限 FES `TablePaths` 中登记的表。
/// 优先复用 `game` 共享的 `Detector`（免重复 `Merged::build`）。
pub(super) fn is_data_member(game: &CsGame, int: Option<&str>, member: &str) -> bool {
    match crate::game::ext_of(member).as_str() {
        "qdb" | "kx2" | "csv" => true,
        "set" | "dat" => game.detector().ok().is_some_and(|d| d.is_registered_table(int, member)),
        _ => false,
    }
}

/// 批量检测一批成员中是否有数据表（仅在存在 `.set`/`.dat` 且尚无 `qdb`/`kx2`/`csv` 时才取一次 `Detector`）。
fn any_data_member<'a>(game: &CsGame, items: impl IntoIterator<Item = (Option<String>, &'a str)>) -> bool {
    let mut candidates: Vec<(Option<String>, &'a str)> = Vec::new();
    for (int, member) in items {
        match crate::game::ext_of(member).as_str() {
            "qdb" | "kx2" | "csv" => return true,
            "set" | "dat" => candidates.push((int, member)),
            _ => {}
        }
    }
    if candidates.is_empty() {
        return false;
    }
    let Ok(det) = game.detector() else { return false };
    candidates.into_iter().any(|(int, member)| det.is_registered_table(int.as_deref(), member))
}

/// 一组成员（扩展名）对应的导出、写回：反汇编、双行文本、数据表、PNG。`inputs` 是命令行的输入写法；`all` = 不止一个。
fn by_exts(exts: &BTreeSet<String>, has_data: bool, inputs: &[String], root: &Path, work: &Path, s: &EngineSettings, all: bool) -> Vec<Tool> {
    let has = |list: &[&str]| list.iter().any(|e| exts.contains(*e));
    let a = |args: &[&str]| CsGame::with_encoding(args, inputs, s);
    let pick = |one: &'static str, many: &'static str| if all { many } else { one };
    let mut out = Vec::new();
    let mut write = Vec::new();
    if has(crate::cmd::SCR_EXTS) {
        out.push(Tool::new(pick(words::export_disasm(), words::export_all_disasm()), out_to(Text::Scr.txt()), a(&["scr", "export"])).produces(Produces::Text));
        write.push(Tool::new(words::build_scripts(), back(Text::Scr.wk()), a(&["scr", "import"])).write());
    }
    if exts.contains("cst") {
        out.push(Tool::new(pick(words::export_pairs(), words::export_all_pairs()), out_to(Text::Msg.txt()), a(&["msg", "export"])).produces(Produces::Pairs));
        write.push(Tool::new(words::import_pairs(), back(Text::Msg.wk()), a(&["msg", "import"])).write());
    }
    if has_data {
        out.push(Tool::new(pick(words::export_data(), words::export_all_data()), out_to(Text::Data.txt()), a(&["data", "export"])).produces(Produces::Text));
        write.push(Tool::new(words::build_data(), back(Text::Data.wk()), a(&["data", "import"])).write());
    }
    if has(crate::cmd::PIC_EXTS) {
        if all {
            out.push(Tool::new(words::export_all_png(), out_to(PIC_PNG), a(&["pic", "export"])).produces(Produces::Png));
        }
        let pic_inputs: Vec<String> = inputs.iter().filter_map(|i| pic_target(i, root, work)).collect();
        if pic_inputs.len() == inputs.len() {
            let p = |args: &[&str]| CsGame::with_encoding(args, &pic_inputs, s);
            write.push(Tool::new(words::convert_png(), convert_note(), p(&["pic", "convert"])).write());
            write.push(Tool::new(words::import_png(), back(PIC_NEW), p(&["pic", "import"])).write());
        }
    }
    out.extend(write);
    out
}

/// 一个封包的工具（右键封包、顶栏“工具 ▾”里这个封包的一组都用它）：`input` 是命令行里的封包写法
/// （游戏目录里的写文件名，别处的写完整路径）。空封包什么都不给。
pub fn archive_tools(game: &CsGame, arc: &Arc<OpenArchive>, input: &str, s: &EngineSettings) -> Vec<Tool> {
    if arc.archive.entries.is_empty() {
        return Vec::new();
    }
    let inputs = [input.to_owned()];
    let a = |args: &[&str]| CsGame::with_encoding(args, &inputs, s);
    let arc_name = arc.name();
    let exts: BTreeSet<String> = arc.archive.entries.iter().map(|e| crate::game::ext_of(&e.name)).collect();
    let has_data = if exts.contains("qdb") || exts.contains("kx2") || exts.contains("csv") {
        true
    } else if exts.contains("set") || exts.contains("dat") {
        game.detector().ok().is_some_and(|det| {
            arc.archive
                .entries
                .iter()
                .any(|e| matches!(crate::game::ext_of(&e.name).as_str(), "set" | "dat") && det.is_registered_table(Some(&arc_name), &e.name))
        })
    } else {
        false
    };
    let mut out = vec![Tool::new(words::unpack_all(), out_to(ARCHIVE_UNPACK), a(&["pak", "extract"])).produces(Produces::Original)];
    out.extend(by_exts(&exts, has_data, &inputs, &game.root, &game.work, s, true));
    out.push(Tool::new(words::repack(), back(ARCHIVE_UNPACK), a(&["pak", "pack"])).write());
    out
}

pub(super) fn item_tools(game: &CsGame, item: &Item, settings: &EngineSettings) -> Vec<Tool> {
    if super::is_missing(item) {
        return Vec::new();
    }
    // 解包目录下的封包目录：提供 pak build 新建封包。
    if let Loc::Path(p) = &item.loc
        && item.kind == ItemKind::Dir
        && p.parent() == Some(ARCHIVE_UNPACK.under(&game.work).as_path())
    {
        let out_name = if crate::game::ext_of(&item.name) == "int" { item.name.clone() } else { format!("{}.int", item.name) };
        let out_path = ARCHIVE_OUT.under(&game.work).join(out_name);
        let args = vec!["pak".into(), "build".into(), p.display().to_string(), out_path.display().to_string()];
        return vec![Tool::new(tr!("新建封包", "Build archive"), out_to(ARCHIVE_OUT), args).write()];
    }
    // 封包本身。
    if let Loc::Path(p) = &item.loc
        && vfs::is_archive(p)
    {
        let Ok(arc) = game.vfs.open_archive(p) else { return Vec::new() };
        // 游戏目录里的写文件名；别处的（如 archive\out 里回封出来的）只能按完整路径解包。
        if p.parent() == Some(game.root.as_path()) {
            return archive_tools(game, &arc, &crate::game::file_name(p), settings);
        }
        if arc.archive.entries.is_empty() {
            return Vec::new();
        }
        let args = CsGame::with_encoding(&["pak", "extract"], &[p.display().to_string()], settings);
        return vec![Tool::new(words::unpack_all(), out_to(ARCHIVE_UNPACK), args).produces(Produces::Original)];
    }
    // 封包里的文件夹：里面的成员。
    if let Some(CsLoc::ArcDir { arc, prefix }) = item.loc.engine::<CsLoc>() {
        let int = if arc.path.parent() == Some(game.root.as_path()) { arc.name() } else { arc.path.display().to_string() };
        let arc_name = arc.name();
        let entries: Vec<&str> = arc.archive.entries.iter().filter(|e| e.name.starts_with(prefix.as_str())).map(|e| e.name.as_str()).collect();
        let has_data = any_data_member(game, entries.iter().map(|&m| (Some(arc_name.clone()), m)));
        let members: Vec<String> = entries.into_iter().map(|m| format!("{int}/{m}")).collect();
        return folder(&members, has_data, &game.root, &game.work, settings);
    }
    // 虚拟路径里的文件夹：里面的成员（游戏目录里的成员写 `封包/成员`，散文件写路径）。
    if let Some(m) = item.loc.engine::<MergedLoc>() {
        let head = format!("{}\\", m.dir.to_ascii_lowercase());
        let matched: Vec<&crate::merged::File> =
            m.merged.files.iter().filter(|f| format!("{}\\{}", f.ns, f.name.replace('/', "\\")).to_ascii_lowercase().starts_with(&head)).collect();
        let table = vfs::vpath_table(&game.root).ok();
        let has_data = any_data_member(
            game,
            matched.iter().map(|f| {
                let int = match &f.src {
                    crate::merged::Src::Member(a, _) => Some(a.name()),
                    crate::merged::Src::Loose(_) => table.as_ref().and_then(|t| t.find(&f.ns)).map(|c| c.int.clone()),
                };
                (int, f.name.as_str())
            }),
        );
        let members: Vec<String> = matched.into_iter().filter_map(|f| cli_input(&f.src.loc(), &game.root, &game.work)).collect();
        return folder(&members, has_data, &game.root, &game.work, settings);
    }
    if item.kind != ItemKind::File {
        return Vec::new();
    }
    // 命令行的输入写法：成员 `封包/成员`（游戏目录以外的封包写完整路径），文件写完整路径。
    let input = match &item.loc {
        Loc::Path(p) if p.is_file() => p.display().to_string(),
        Loc::Path(_) => return Vec::new(),
        Loc::Engine(_) => match cli_input(&item.loc, &game.root, &game.work) {
            Some(i) => i,
            None => return Vec::new(),
        },
    };
    let ext = crate::game::ext_of(&item.name);
    if ext == "exe" {
        let args = vec!["scr".into(), "natives".into(), "--exe".into(), input];
        return vec![Tool::new(tr!("导出宿主函数表", "Export host function tables"), out_to(ANALYSIS_NATIVES), args)];
    }
    let in_work = matches!(&item.loc, Loc::Path(p) if p.starts_with(&game.work));
    // 存档（只读前 4 字节判断 `"CSS\0"`，不整文件读盘）：只解开 / 压回这一个。
    if let Loc::Path(p) = &item.loc
        && ext == "dat"
        && crate::save::is_save_file(p).unwrap_or(false)
    {
        let a = |cmd: &str| CsGame::with_encoding(&["save", cmd], std::slice::from_ref(&input), settings);
        let mut out = vec![Tool::new(words::save_export(), out_to(Text::Save.txt()), a("export")).produces(Produces::Text)];
        if !in_work {
            out.push(Tool::new(words::save_import(), save_back(), a("import")).write());
        }
        return out;
    }
    let (int_name, member_name) = match &item.loc {
        Loc::Engine(_) => {
            let c = item.loc.engine::<CsLoc>();
            (c.map(|x| x.arc().name()), c.and_then(|x| x.member().map(str::to_owned)).unwrap_or_else(|| item.name.clone()))
        }
        Loc::Path(_) => {
            let int = vfs::vpath_table(&game.root)
                .ok()
                .and_then(|t| vfs::vpath_of(&item.loc, &game.root, &t).and_then(|v| t.find(v.split(':').next()?).map(|c| c.int.clone())));
            (int, item.name.clone())
        }
    };
    let has_data = is_data_member(game, int_name.as_deref(), &member_name);
    let exts = BTreeSet::from([ext]);
    let mut out = by_exts(&exts, has_data, std::slice::from_ref(&input), &game.root, &game.work, settings, false);
    if in_work {
        out.retain(|t| !t.danger);
    }
    out
}

/// 一个文件夹里的成员：按里面有的扩展名给导出（不给写回：写回右键封包或成员做）。
fn folder(members: &[String], has_data: bool, root: &Path, work: &Path, s: &EngineSettings) -> Vec<Tool> {
    if members.is_empty() {
        return Vec::new();
    }
    let exts: BTreeSet<String> = members.iter().map(|m| crate::game::ext_of(m)).collect();
    by_exts(&exts, has_data, members, root, work, s, true).into_iter().filter(|t| !t.danger).collect()
}
