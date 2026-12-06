//! 游戏工具菜单与右键菜单：在进程里运行命令行功能，参数与 `vnab params` 命令行相同（不带 `-g`，宿主补；路径一律绝对路径）。
//! 编码按设置（读取空 = auto，即逐个试出来；写回空 = 各命令的默认）。
//!
//! 右键菜单按右键的那一项给，目标就是这一项（封包里的文件夹、虚拟文件夹只处理它里面的成员；一个存档只处理这一个），
//! 每个工具只出现一次，标题用 [`vnab_core::browse::words`] 的词、不带对象的名字，写回类标成危险（[`Tool::write`]）。
//! “导出原文件…”、按内容的“导出为 PNG / WAV / 文本…”、复制、显示由宿主给：这里给了同类产出（[`Produces`]）的，宿主就不再给。
//! 回编、回注、压回读工作稿（各类的 `wk`）：给命令的文件路径一律是工作稿里的（没有时命令先从 txt 复制）。

use std::path::{Path, PathBuf};

use vnab_core::browse::{Item, ItemKind, Loc, Produces, Tool, words};
use vnab_core::workplace::{ANALYSIS_EXE, ARCHIVE_OUT, ARCHIVE_UNPACK, Dir, GALLERY, PIC_FIX_FINISH, PIC_NEW, PIC_PNG, SAVE_OUT, SCR_OUT, Text, png_name};

use super::vfs::ArcLoc;
use super::{Opts, ParamsGame};
use crate::cmd::msg::MESSAGE_TXT;
use crate::cmd::params::PARAMS_TOML;
use crate::cmd::scr::SCR_ARC;

/// 列表里算“图片”的扩展名（有图的封包按图库分虚拟文件夹；右键给图片的工具）。
pub fn is_image_name(name: &str) -> bool {
    let n = name.to_lowercase();
    matches!(n.rsplit_once('.').map_or("", |(_, e)| e), "bmp" | "png" | "alp" | "anm" | "plt" | "ap" | "ap0" | "ap2" | "ap3" | "jpg")
}

fn is_script_name(name: &str) -> bool {
    name.to_lowercase().ends_with(".scr")
}

/// 读取编码的命令行写法：空 = auto（试出来）。
fn read_arg(s: &str) -> &str {
    if s.is_empty() { "auto" } else { s }
}

fn a(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

/// 有值时追加 `<flag> <值>`。
fn with_enc(mut args: Vec<String>, flag: &str, value: &str) -> Vec<String> {
    if !value.is_empty() {
        args.extend(a(&[flag, value]));
    }
    args
}

fn p(path: &Path) -> String {
    path.display().to_string()
}

/// 工作目录里的位置写法（note 用）：`workplace\<目录>\<rest>`。
fn wp(d: Dir, rest: &str) -> String {
    if rest.is_empty() { d.note() } else { format!("{}\\{rest}", d.note()) }
}

fn console() -> String {
    tr!("→ 控制台", "→ console").to_owned()
}

/// 一类文本的某个文件：工作稿或原稿在不在（在就可以回编；路径给工作稿里的）。
fn wk_path(g: &ParamsGame, t: Text, rel: &Path) -> Option<PathBuf> {
    let wk = t.wk().under(&g.work).join(rel);
    (wk.exists() || t.txt().under(&g.work).join(rel).exists()).then_some(wk)
}

/// 拆分文本的写法：`<脚本>.txt`。
fn script_txt() -> &'static str {
    tr!("<脚本>.txt", "<script>.txt")
}

/// 一个封包的工具（游戏目录、`archive\out` 或外部封包；右键它、工具菜单里每个封包一组）。空封包、打不开的没有。
fn archive_tools(o: &Opts, g: &ParamsGame, path: &Path) -> Vec<Tool> {
    let Ok(arc) = g.archive(path) else { return Vec::new() };
    if arc.archive.entries.is_empty() {
        return Vec::new();
    }
    let stem = arc.stem();
    let in_root = path.parent() == Some(g.root.as_path());
    let has_game_arc = in_root || g.root.join(format!("{stem}.arc")).is_file();
    let images = arc.archive.entries.iter().any(|e| is_image_name(&e.name));
    let scripts = arc.archive.entries.iter().any(|e| is_script_name(&e.name));
    // 声音包没有图：只在存在图片候选时直接用已打开的封包检查，避免重复映射与遍历非图片包。
    let audio = images && arc.is_audio();
    let mut out =
        vec![Tool::new(words::unpack_all(), format!("→ {}", wp(ARCHIVE_UNPACK, stem)), a(&["pak", "extract", &p(path)])).produces(Produces::Original)];
    if images && !audio {
        let target = if in_root { stem.to_owned() } else { p(path) };
        out.push(Tool::new(words::export_all_png(), format!("→ {}", wp(PIC_PNG, stem)), a(&["pic", "export", &target])).produces(Produces::Png));
    }
    if scripts {
        let args = a(&["scr", "export", &p(path), "--encoding", read_arg(o.read_name())]);
        out.push(Tool::new(words::export_all_disasm(), format!("→ {}", wp(Text::Scr.txt(), SCR_ARC)), args).produces(Produces::Text));
    }
    out.push(Tool::new(tr!("列出成员", "List the members"), console(), a(&["pak", "list", &p(path)])).info());
    let unpacked = ARCHIVE_UNPACK.under(&g.work).join(stem);
    if unpacked.is_dir() {
        let note = words::into_archive_out(&wp(ARCHIVE_UNPACK, stem));
        out.push(Tool::new(words::repack(), note, a(&["pak", "pack", &p(&unpacked)])).write());
    }
    if has_game_arc && images && !audio && PIC_FIX_FINISH.under(&g.work).join(stem).is_dir() {
        let note = format!("{} → {}", wp(PIC_FIX_FINISH, stem), wp(PIC_NEW, stem));
        out.push(Tool::new(words::convert_png(), note, a(&["pic", "convert", stem])).write());
    }
    if has_game_arc && images && !audio && PIC_NEW.under(&g.work).join(stem).is_dir() {
        let note = words::into_archive_out(&wp(PIC_NEW, stem));
        out.push(Tool::new(words::import_png(), note, a(&["pic", "import", stem])).write());
    }
    if has_game_arc && scripts && wk_path(g, Text::Scr, Path::new(SCR_ARC)).is_some() {
        let note = format!("{} → {}\\{stem}.arc", wp(Text::Scr.wk(), SCR_ARC), ARCHIVE_OUT.note());
        out.push(Tool::new(words::build_scripts(), note, with_enc(a(&["scr", "import", "--pack"]), "--encoding", o.write_name())).write());
    }
    out
}

/// 顶栏“工具 ▾”：整个游戏的，和每个封包一组（同右键封包）。
pub fn tools(o: &Opts, g: &ParamsGame) -> Vec<Tool> {
    let mr = read_arg(o.read_name());
    let whole = tr!("整个游戏", "Whole game");
    let t = |title: &str, note: String, args: Vec<String>| Tool::new(title, note, args).group(whole);
    let scr_export = a(&["scr", "export", "--encoding", mr]);
    let params_export = a(&["params", "export", "--encoding", mr]);
    let params_import = with_enc(a(&["params", "import"]), "--encoding", o.write_name());
    let mut out = vec![
        t(
            tr!("导出全部原文件（跳过音频包）", "Export all originals (skip audio archives)"),
            format!("→ {}", ARCHIVE_UNPACK.note()),
            a(&["pak", "extract", "--no-audio"]),
        )
        .produces(Produces::Original),
        t(words::unpack_all(), format!("→ {}", ARCHIVE_UNPACK.note()), a(&["pak", "extract"])).produces(Produces::Original),
        t(words::export_all_png(), words::into(PIC_PNG), a(&["pic", "export"])).produces(Produces::Png),
        t(words::export_all_disasm(), format!("→ {}", wp(Text::Scr.txt(), SCR_ARC)), scr_export).produces(Produces::Text),
        t(words::export_data(), format!("→ {}", wp(Text::Data.txt(), PARAMS_TOML)), params_export).produces(Produces::Text),
        t(words::export_all_pairs(), format!("→ {}", wp(Text::Msg.txt(), MESSAGE_TXT)), a(&["msg", "export", "--encoding", mr])).produces(Produces::Pairs),
        t(
            tr!("按脚本拆分双行文本", "Split the two-line text by script"),
            format!("→ {}", wp(Text::Msg.txt(), script_txt())),
            a(&["msg", "split", "--encoding", mr]),
        ),
        t(tr!("导出主程序写死的数据", "Export the data built into the main program"), words::into(ANALYSIS_EXE), a(&["exe", "export"]))
            .produces(Produces::Text),
        t(
            words::save_export_all(),
            trf!("Save、Save_chs → {}", "Save, Save_chs → {}", Text::Save.txt().note()),
            with_enc(a(&["save", "export"]), "--encoding", o.read_name()),
        )
        .produces(Produces::Text),
        t(tr!("合成全部 CG / 立绘", "Compose all CGs / sprites"), words::into(GALLERY), a(&["pic", "compose"])),
        t(words::repack(), words::into_archive_out(&ARCHIVE_UNPACK.note()), a(&["pak", "pack"])).write(),
        t(
            words::build_scripts(),
            format!("{} → {}\\scr.arc", wp(Text::Scr.wk(), SCR_ARC), ARCHIVE_OUT.note()),
            with_enc(a(&["scr", "import", "--pack"]), "--encoding", o.write_name()),
        )
        .write(),
        t(
            words::import_pairs(),
            format!("{} → {}\\message.dat", wp(Text::Msg.wk(), MESSAGE_TXT), ARCHIVE_OUT.note()),
            with_enc(a(&["msg", "import", "--read-encoding", mr]), "--encoding", o.write_name()),
        )
        .write(),
        t(
            tr!("合并拆分的双行文本", "Merge the split two-line text"),
            format!("{} → {}", wp(Text::Msg.wk(), script_txt()), wp(Text::Msg.wk(), MESSAGE_TXT)),
            a(&["msg", "merge"]),
        )
        .write(),
        t(words::build_data(), format!("{} → {}\\params.dat", wp(Text::Data.wk(), PARAMS_TOML), ARCHIVE_OUT.note()), params_import).write(),
        t(words::convert_png(), format!("{} → {}", PIC_FIX_FINISH.note(), PIC_NEW.note()), a(&["pic", "convert"])).write(),
        t(words::import_png(), words::into_archive_out(&PIC_NEW.note()), a(&["pic", "import"])).write(),
        t(
            words::save_import_all(),
            format!("{} → {}", Text::Save.wk().note(), SAVE_OUT.note()),
            with_enc(a(&["save", "import"]), "--encoding", o.write_name()),
        )
        .write(),
        t(tr!("CG / 回想全部解锁（含已读）", "Unlock all CGs / scenes (and read flags)"), words::into(SAVE_OUT), a(&["save", "unlock", "--read"])).write(),
        t(words::game_info(), console(), a(&["info"])).info(),
    ];
    for path in crate::cmd::archives(&g.root).unwrap_or_default() {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        out.extend(archive_tools(o, g, &path).into_iter().map(|t| t.group(name.clone())));
    }
    out
}

/// 存档目录（游戏目录里的 Save、Save_chs，或任意不含于工作目录内、里面有引擎存档文件的外部目录）。
fn is_save_dir(g: &ParamsGame, path: &Path) -> bool {
    if path.starts_with(&g.work) || !path.is_dir() {
        return false;
    }
    if path.parent() == Some(g.root.as_path()) && path.file_name().is_some_and(|n| ["save", "save_chs"].iter().any(|s| n.eq_ignore_ascii_case(s))) {
        return true;
    }
    std::fs::read_dir(path).ok().is_some_and(|rd| {
        rd.flatten().any(|e| e.file_type().is_ok_and(|t| t.is_file()) && crate::cmd::save::save_kind(&e.file_name().to_string_lossy().to_lowercase()).is_some())
    })
}

fn has_finished_member(work: &Path, stem: &str, rel: &str) -> bool {
    let Ok(f) = vnab_core::workplace::join_member(&PIC_FIX_FINISH.under(work).join(stem), rel) else { return false };
    let fname = f.file_name().unwrap_or_default().to_string_lossy();
    f.is_dir() || f.with_file_name(png_name(&fname)).is_file() || f.with_file_name(format!("{fname}.psd")).is_file()
}

fn merge_split_tool() -> Tool {
    Tool::new(
        tr!("合并拆分的双行文本", "Merge the split two-line text"),
        format!("{} → {}", wp(Text::Msg.wk(), script_txt()), wp(Text::Msg.wk(), MESSAGE_TXT)),
        a(&["msg", "merge"]),
    )
    .write()
}

fn import_pairs(o: &Opts, txt: &Path) -> Tool {
    let args = with_enc(a(&["msg", "import", &p(txt), "--read-encoding", read_arg(o.read_name())]), "--encoding", o.write_name());
    let out = format!("{}\\message.dat", ARCHIVE_OUT.note());
    Tool::new(words::import_pairs(), trf!("带检查 → {out}", "with checks → {out}"), args).write()
}

fn unlock(target: &str, folder: &str) -> Tool {
    let note = format!("→ {}", wp(SAVE_OUT, folder));
    Tool::new(tr!("CG / 回想全部解锁（含已读）", "Unlock all CGs / scenes (and read flags)"), note, a(&["save", "unlock", target, "--read"])).write()
}

fn export_exe() -> Tool {
    Tool::new(tr!("导出主程序写死的数据", "Export the data built into the main program"), words::into(ANALYSIS_EXE), a(&["exe", "export"]))
        .produces(Produces::Text)
}

/// 文件夹（封包里的目录、虚拟文件夹）里的成员：有图给导出这些图，有修好的图给转换/回封，有脚本给反汇编/回编。
fn folder_tools(o: &Opts, g: &ParamsGame, arc: &super::vfs::OpenArchive, members: Vec<usize>) -> Vec<Tool> {
    let names: Vec<String> = members.into_iter().map(|i| arc.entry_name(i).to_owned()).collect();
    let images: Vec<&String> = names.iter().filter(|n| is_image_name(n)).collect();
    let scripts: Vec<&String> = names.iter().filter(|n| is_script_name(n)).collect();
    let stem = arc.stem();
    let in_root = arc.path.parent() == Some(g.root.as_path());
    let mut out = Vec::new();
    if !images.is_empty() {
        let target = if in_root { stem.to_owned() } else { p(&arc.path) };
        let mut args = a(&["pic", "export", &target, "--only"]);
        args.extend(images.iter().map(|s| (*s).clone()));
        let note = format!("{} → {}", vnab_core::log::items(images.len(), "张图", "images"), wp(PIC_PNG, stem));
        out.push(Tool::new(words::export_all_png(), note, args).produces(Produces::Png));
        let ready: Vec<String> =
            images.iter().map(|n| n.replace('\\', "/")).filter(|rel| has_finished_member(&g.work, stem, rel)).map(|rel| format!("{stem}/{rel}")).collect();
        if !ready.is_empty() {
            let mut args = a(&["pic", "convert", "--only"]);
            args.extend(ready);
            let note = format!("{} → {}", wp(PIC_FIX_FINISH, stem), wp(PIC_NEW, stem));
            out.push(Tool::new(words::convert_png(), note, args).write());
        }
        let has_new =
            images.iter().any(|n| vnab_core::workplace::join_member(&PIC_NEW.under(&g.work).join(stem), &n.replace('\\', "/")).is_ok_and(|p| p.is_file()));
        if has_new {
            let note = words::into_archive_out(&wp(PIC_NEW, stem));
            out.push(Tool::new(words::import_png(), note, a(&["pic", "import", stem])).write());
        }
    }
    if !scripts.is_empty() {
        let mut args = a(&["scr", "export", &p(&arc.path), "--encoding", read_arg(o.read_name())]);
        args.push("--only".to_owned());
        args.extend(scripts.iter().map(|s| (*s).clone()));
        let note = format!("{} → {}", vnab_core::log::items(scripts.len(), "个脚本", "scripts"), wp(Text::Scr.txt(), SCR_ARC));
        out.push(Tool::new(words::export_all_disasm(), note, args).produces(Produces::Text));
        if scripts.iter().any(|n| wk_path(g, Text::Scr, &Path::new(SCR_ARC).join(crate::cmd::scr::txt_name(n))).is_some()) {
            let note = format!("{} → {}\\{stem}.arc", wp(Text::Scr.wk(), SCR_ARC), ARCHIVE_OUT.note());
            out.push(Tool::new(words::build_scripts(), note, with_enc(a(&["scr", "import", "--pack"]), "--encoding", o.write_name())).write());
        }
    }
    out
}

/// 回编一个反汇编工作稿：只回编，或回编并打包 scr.arc。
fn asm(o: &Opts, txt: &Path) -> Vec<Tool> {
    let packed = format!("{}\\scr.arc", ARCHIVE_OUT.note());
    vec![
        Tool::new(words::build_scripts(), format!("→ {}", wp(SCR_OUT, SCR_ARC)), with_enc(a(&["scr", "import", &p(txt)]), "--encoding", o.write_name()))
            .write(),
        Tool::new(
            tr!("回编脚本并打包", "Rebuild the script and pack"),
            trf!("其余脚本沿用原版 → {packed}", "other scripts kept from the original → {packed}"),
            with_enc(a(&["scr", "import", &p(txt), "--pack"]), "--encoding", o.write_name()),
        )
        .write(),
    ]
}

/// 封包成员：脚本给反汇编（有反汇编文本时回编），单张图片的交互导出由 `export_actions` 提供（fix_finish 里有修好的图给转换，pic\new 里有时给回封）。
fn member_tools(o: &Opts, g: &ParamsGame, arc: &super::vfs::OpenArchive, index: usize) -> Vec<Tool> {
    let stem = arc.stem();
    let member = arc.entry_name(index).to_owned();
    let mut out = Vec::new();
    if is_script_name(&member) {
        let mut args = a(&["scr", "export", &p(&arc.path), "--encoding", read_arg(o.read_name())]);
        args.extend(a(&["--only", &member]));
        out.push(Tool::new(words::export_disasm(), format!("→ {}", wp(Text::Scr.txt(), SCR_ARC)), args).produces(Produces::Text));
        if let Some(txt) = wk_path(g, Text::Scr, &Path::new(SCR_ARC).join(crate::cmd::scr::txt_name(&member))) {
            out.extend(asm(o, &txt));
        }
    } else if is_image_name(&member) {
        let rel = member.replace('\\', "/");
        if has_finished_member(&g.work, stem, &rel) {
            let key = format!("{stem}/{rel}");
            let note = format!("{} → {}", wp(PIC_FIX_FINISH, stem), wp(PIC_NEW, stem));
            out.push(Tool::new(words::convert_png(), note, a(&["pic", "convert", "--only", &key])).write());
        }
        if vnab_core::workplace::join_member(&PIC_NEW.under(&g.work).join(stem), &rel).is_ok_and(|p| p.is_file()) {
            let note = words::into_archive_out(&wp(PIC_NEW, stem));
            out.push(Tool::new(words::import_png(), note, a(&["pic", "import", stem])).write());
        }
    }
    out
}

/// 磁盘上的文件、文件夹。
fn path_tools(o: &Opts, g: &ParamsGame, item: &Item, path: &Path) -> Vec<Tool> {
    let work = &g.work;
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let lower = name.to_lowercase();
    let ext = lower.rsplit_once('.').map_or("", |(_, e)| e);
    let in_root = path.parent() == Some(g.root.as_path());
    let in_work = path.starts_with(work);
    let in_out = path.parent() == Some(ARCHIVE_OUT.under(work).as_path());
    let mr = read_arg(o.read_name());
    let mut out = Vec::new();
    if item.kind == ItemKind::Archive {
        return archive_tools(o, g, path);
    }
    let unpack_root = ARCHIVE_UNPACK.under(work);
    if item.kind == ItemKind::Dir && path.parent() == Some(unpack_root.as_path()) && path.join(crate::archive::MANIFEST).is_file() {
        let note = words::into_archive_out(&wp(ARCHIVE_UNPACK, &name));
        out.push(Tool::new(words::repack(), note, a(&["pak", "pack", &p(path)])).write());
        return out;
    }
    let fix_root = PIC_FIX_FINISH.under(work);
    if let Ok(rel) = path.strip_prefix(&fix_root)
        && let Some(stem) = rel.components().next().map(|c| c.as_os_str().to_string_lossy().into_owned())
    {
        let note = format!("{} → {}", wp(PIC_FIX_FINISH, &stem), wp(PIC_NEW, &stem));
        out.push(Tool::new(words::convert_png(), note, a(&["pic", "convert", &stem])).write());
        return out;
    }
    let new_root = PIC_NEW.under(work);
    if let Ok(rel) = path.strip_prefix(&new_root)
        && let Some(stem) = rel.components().next().map(|c| c.as_os_str().to_string_lossy().into_owned())
    {
        let note = words::into_archive_out(&wp(PIC_NEW, &stem));
        out.push(Tool::new(words::import_png(), note, a(&["pic", "import", &stem])).write());
        return out;
    }
    if item.kind == ItemKind::Dir && is_save_dir(g, path) {
        let note = format!("→ {}", wp(Text::Save.txt(), &name));
        out.push(Tool::new(words::save_export_all(), note, with_enc(a(&["save", "export", &p(path)]), "--encoding", o.read_name())).produces(Produces::Text));
        if let Some(toml) = wk_path(g, Text::Save, Path::new(&name)) {
            let note = format!("{} → {}", wp(Text::Save.wk(), &name), wp(SAVE_OUT, &name));
            out.push(Tool::new(words::save_import_all(), note, with_enc(a(&["save", "import", &p(&toml)]), "--encoding", o.write_name())).write());
        }
        if path.join("secret.ini").is_file() {
            out.push(unlock(&p(path), &name));
        }
    } else if !in_work && item.kind == ItemKind::File && crate::cmd::save::save_kind(&lower).is_some() {
        let folder = path.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let note = format!("→ {}", wp(Text::Save.txt(), &folder));
        out.push(Tool::new(words::save_export(), note, with_enc(a(&["save", "export", &p(path)]), "--encoding", o.read_name())).produces(Produces::Text));
        let stem = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s);
        if let Some(toml) = wk_path(g, Text::Save, &Path::new(&folder).join(format!("{stem}.toml"))) {
            let note = format!("{} → {}", wp(Text::Save.wk(), &format!("{folder}\\{stem}.toml")), wp(SAVE_OUT, &folder));
            out.push(Tool::new(words::save_import(), note, with_enc(a(&["save", "import", &p(&toml)]), "--encoding", o.write_name())).write());
        }
        if crate::cmd::save::is_secret(&lower) {
            out.push(unlock(&p(path), &folder));
        }
    } else if let Ok(rel) = path.strip_prefix(Text::Save.wk().under(work)).or_else(|_| path.strip_prefix(Text::Save.txt().under(work)))
        && !rel.as_os_str().is_empty()
        && (item.kind == ItemKind::Dir || ext == "toml")
    {
        let target = Text::Save.wk().under(work).join(rel);
        let title = if item.kind == ItemKind::Dir { words::save_import_all() } else { words::save_import() };
        let note = format!("→ {}", SAVE_OUT.note());
        out.push(Tool::new(title, note, with_enc(a(&["save", "import", &p(&target)]), "--encoding", o.write_name())).write());
    } else if (in_root || in_out) && lower == "params.dat" {
        let note = format!("→ {}", wp(Text::Data.txt(), PARAMS_TOML));
        let mut args = a(&["params", "export"]);
        if !in_root {
            args.push(p(path));
        }
        args.extend(a(&["--encoding", mr]));
        out.push(Tool::new(words::export_data(), note, args).produces(Produces::Text));
        if in_root && let Some(toml) = wk_path(g, Text::Data, Path::new(PARAMS_TOML)) {
            let note = format!("{} → {}\\params.dat", wp(Text::Data.wk(), PARAMS_TOML), ARCHIVE_OUT.note());
            let args = with_enc(a(&["params", "import", &p(&toml)]), "--encoding", o.write_name());
            out.push(Tool::new(words::build_data(), note, args).write());
        }
    } else if (in_root || in_out) && lower == "message.dat" {
        let mut args = a(&["msg", "export"]);
        if !in_root {
            args.push(p(path));
        }
        args.extend(a(&["--encoding", mr]));
        out.push(Tool::new(words::export_pairs(), format!("→ {}", wp(Text::Msg.txt(), MESSAGE_TXT)), args).produces(Produces::Pairs));
        if in_root {
            let note = format!("→ {}", wp(Text::Msg.txt(), script_txt()));
            out.push(Tool::new(tr!("按脚本拆分双行文本", "Split the two-line text by script"), note, a(&["msg", "split", "--encoding", mr])));
            if let Some(txt) = wk_path(g, Text::Msg, Path::new(MESSAGE_TXT)) {
                out.push(import_pairs(o, &txt));
            }
        }
    } else if in_root && ext == "exe" && crate::vars::is_program(path).unwrap_or(false) {
        out.push(export_exe());
    } else if ext == "scr" && path.is_file() {
        let note = format!("→ {}", wp(Text::Scr.txt(), SCR_ARC));
        let args = a(&["scr", "export", &p(path), "--encoding", mr]);
        out.push(Tool::new(words::export_disasm(), note, args).produces(Produces::Text));
    } else if ext == "txt"
        && (path.parent() == Some(crate::cmd::scr::wk_dir(work).as_path()) || path.parent() == Some(crate::cmd::scr::txt_dir(work).as_path()))
    {
        // 原稿也回编它的工作稿（工作稿里没有时命令先复制）。
        out = asm(o, &crate::cmd::scr::wk_dir(work).join(&name));
    } else if ext == "toml" && lower.starts_with("params") && !in_root {
        let target = if path.parent() == Some(Text::Data.txt().under(work).as_path()) { Text::Data.wk().under(work).join(&name) } else { path.to_path_buf() };
        let note = format!("→ {}\\params.dat", ARCHIVE_OUT.note());
        let args = with_enc(a(&["params", "import", &p(&target)]), "--encoding", o.write_name());
        out.push(Tool::new(words::build_data(), note, args).write());
    } else if lower == MESSAGE_TXT && !in_root {
        let target = if path.parent() == Some(Text::Msg.txt().under(work).as_path()) { Text::Msg.wk().under(work).join(&name) } else { path.to_path_buf() };
        out.push(import_pairs(o, &target));
    } else if ext == "txt"
        && lower != MESSAGE_TXT
        && (path.parent() == Some(Text::Msg.wk().under(work).as_path()) || path.parent() == Some(Text::Msg.txt().under(work).as_path()))
    {
        out.push(merge_split_tool());
    } else if item.kind == ItemKind::Dir && (path == Text::Msg.wk().under(work) || path == Text::Msg.txt().under(work)) {
        if wk_path(g, Text::Msg, Path::new("_base_message.txt")).is_some() {
            out.push(merge_split_tool());
        }
        if let Some(txt) = wk_path(g, Text::Msg, Path::new(MESSAGE_TXT)) {
            out.push(import_pairs(o, &txt));
        }
    }
    out
}

/// 右键一项的工具（`Game::item_tools`）。
pub fn item_tools(o: &Opts, g: &ParamsGame, item: &Item) -> Vec<Tool> {
    if super::is_missing(item) {
        return Vec::new();
    }
    match &item.loc {
        Loc::Engine(l) => match l.as_any().downcast_ref::<ArcLoc>() {
            Some(ArcLoc::Entry { arc, index }) => member_tools(o, g, arc, *index),
            // 封包里的文件夹、虚拟文件夹：只处理它里面的成员。
            Some(ArcLoc::Dir { arc, prefix }) => {
                let members = arc.archive.entries.iter().enumerate().filter(|(_, e)| e.name.starts_with(prefix.as_str())).map(|(i, _)| i).collect();
                folder_tools(o, g, arc, members)
            }
            Some(ArcLoc::Group { arc, node, .. }) => folder_tools(o, g, arc, node.all()),
            None => Vec::new(),
        },
        Loc::Path(path) => path_tools(o, g, item, path),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use vnab_core::browse::{EngineSettings, Item, ItemKind, Loc, Section, Tag, check_tools};
    use vnab_core::engine::Game;

    use super::super::ParamsGame;
    use super::{Opts, item_tools};

    fn item(p: &Path, kind: ItemKind) -> Item {
        Item {
            name: p.file_name().unwrap().to_string_lossy().into_owned(),
            kind,
            size: 0,
            count: None,
            time: 0,
            loc: Loc::Path(p.to_path_buf()),
            tag: Tag::default(),
        }
    }

    fn link(dir: &Path, name: &str, members: &[(&str, &[u8])]) -> PathBuf {
        let mut arc = crate::link::Archive { version: 6, flags: 0, name_raw: Vec::new(), entries: Vec::new(), trailing: Vec::new(), truncated: None };
        for (m, _) in members {
            let name_raw = arc.encode_name(m).unwrap();
            arc.entries.push(crate::link::Entry { name: (*m).into(), name_raw, reserved: [0; 2], flags: 0, time: Default::default(), offset: 0, len: 0 });
        }
        let path = dir.join(name);
        let data: Vec<&[u8]> = members.iter().map(|(_, b)| *b).collect();
        std::fs::write(&path, arc.build(&data).unwrap()).unwrap();
        path
    }

    /// 每类对象的右键菜单：守规矩（不重复、不带名字、写回的都标危险）；按位置和内容给，参数是绝对路径、不带 -g。
    #[test]
    fn menus_per_object() {
        let _ui = crate::test_lock();
        let dir = std::env::temp_dir().join(format!("vnab-params-item-tools-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("game");
        let work = root.join("workplace");
        let file = |rel: &str| -> PathBuf {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"x").unwrap();
            p
        };
        std::fs::create_dir_all(&root).unwrap();
        let bgd = link(&root, "bgd.arc", &[("bg01.bmp", b"BM\x36\x00"), ("bg02.bmp", b"BM\x36\x00")]);
        let scr = link(&root, "scr.arc", &[("A0000.scr", b"[SCR-Ver5]")]);
        let voice = link(&root, "voice.arc", &[("v01.ogg", b"OggS")]);
        let empty = link(&root, "empty.arc", &[]);
        let params = file("params.dat");
        let message = file("message.dat");
        let secret = file("Save/secret.ini");
        let save = file("Save/save0001_01.dat");
        let txt = file("workplace/scr/wk/scr/A0000.txt");
        let toml = file("workplace/data/wk/params.toml");
        let msg = file("workplace/msg/txt/message.txt");
        let loose = file("workplace/x/a01.scr");
        let other = file("readme.txt");
        let g = ParamsGame::open(&crate::ENGINE, &root).unwrap();
        let o = Opts::from(&EngineSettings::new());
        let tools = |it: &Item| {
            let t = item_tools(&o, &g, it);
            check_tools(&it.name, &t).unwrap_or_else(|e| panic!("{e:#}"));
            assert!(t.iter().all(|x| !x.args.contains(&"-g".to_owned())));
            t
        };
        let heads = |it: &Item| tools(it).iter().map(|t| t.args[..2].join(" ")).collect::<Vec<_>>();
        let s = |p: &Path| p.display().to_string();
        assert_eq!(heads(&item(&bgd, ItemKind::Archive)), ["pak extract", "pic export", "pak list"]);
        assert_eq!(heads(&item(&scr, ItemKind::Archive)), ["pak extract", "scr export", "pak list", "scr import"], "有反汇编工作稿：回编脚本");
        assert_eq!(heads(&item(&voice, ItemKind::Archive)), ["pak extract", "pak list"], "声音包没有图片工具");
        assert!(tools(&item(&empty, ItemKind::Archive)).is_empty(), "空封包没有工具");
        // 有解包目录、pic\new 时多出写回。
        let unpack = vnab_core::workplace::ARCHIVE_UNPACK.under(&work).join("bgd");
        std::fs::create_dir_all(&unpack).unwrap();
        std::fs::create_dir_all(vnab_core::workplace::PIC_NEW.under(&work).join("bgd")).unwrap();
        let t = tools(&item(&bgd, ItemKind::Archive));
        assert!(t.iter().any(|x| x.args == [String::from("pak"), "pack".into(), s(&unpack)] && x.danger));
        assert!(t.iter().any(|x| x.args == ["pic", "import", "bgd"] && x.section == Section::Write));
        // 成员：单张图片的交互导出由 ExportAction 提供，fix_finish 里有修好的图时给转回引擎格式。
        let members = g.children(&Loc::Path(bgd.clone()), &EngineSettings::new()).unwrap();
        let t = tools(&members[0]);
        assert!(t.is_empty(), "未有 fix_finish/pic\\new 时单张图片不发重复的导出工具");
        assert!(g.export_actions(&members[0], &EngineSettings::new()).iter().any(|a| a.produces == vnab_core::browse::Produces::Png));
        file("workplace/pic/fix_finish/bgd/bg01.bmp.png");
        let t = tools(&members[0]);
        assert!(t.iter().any(|x| x.args == ["pic", "convert", "--only", "bgd/bg01.bmp"] && x.danger));
        let script = g.children(&Loc::Path(scr.clone()), &EngineSettings::new()).unwrap().remove(0);
        let t = tools(&script);
        assert_eq!(t[0].args[..3], ["scr", "export", &s(&scr)]);
        assert_eq!(t.len(), 3, "有反汇编文本：回编、回编并打包");
        assert_eq!(heads(&item(&params, ItemKind::File)), ["params export", "params import"]);
        assert_eq!(heads(&item(&message, ItemKind::File)), ["msg export", "msg split", "msg import"]);
        assert_eq!(heads(&item(&secret, ItemKind::File)), ["save export", "save unlock"]);
        assert_eq!(heads(&item(&save, ItemKind::File)), ["save export"]);
        assert_eq!(heads(&item(&root.join("Save"), ItemKind::Dir)), ["save export", "save unlock"]);
        let a = tools(&item(&txt, ItemKind::File));
        assert_eq!(a.len(), 2);
        assert!(a.iter().all(|t| t.danger) && a[1].args.contains(&"--pack".to_owned()));
        assert_eq!(heads(&item(&toml, ItemKind::File)), ["params import"]);
        let m = tools(&item(&msg, ItemKind::File));
        assert_eq!(m[0].args[..2], ["msg", "import"]);
        assert_eq!(m[0].args[2], s(&vnab_core::workplace::Text::Msg.wk().under(&work).join(crate::cmd::msg::MESSAGE_TXT)), "msg\\txt 右键应映射到 msg\\wk");
        let bgd_tools = tools(&item(&bgd, ItemKind::Archive));
        assert!(bgd_tools.iter().any(|x| x.args == ["pic", "convert", "bgd"] && x.section == Section::Write));
        assert_eq!(heads(&item(&loose, ItemKind::File)), ["scr export"]);
        assert!(tools(&item(&other, ItemKind::File)).is_empty());
        // 工具菜单：整个游戏一组，每个有成员的封包一组；同一组里守同样的规矩。
        let all = super::tools(&o, &g);
        for group in [tr!("整个游戏", "Whole game"), "bgd.arc", "scr.arc", "voice.arc"] {
            let list: Vec<_> = all.iter().filter(|t| t.group == group).cloned().collect();
            assert!(!list.is_empty(), "{group}");
            check_tools(group, &list).unwrap();
        }
        assert!(!all.iter().any(|t| t.group == "empty.arc"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 两个全局编码设置：空 = 读取 auto、写入不带参数；设了就用规范名（任何编码、代码页号都认）。
    #[test]
    fn global_encodings() {
        let _ui = crate::test_lock();
        let dir = std::env::temp_dir().join(format!("vnab-params-tools-enc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("params.dat"), b"").unwrap();
        let g = ParamsGame::open(&crate::ENGINE, &dir).unwrap();
        let find = |o: &Opts, head: &[&str]| -> Vec<String> {
            super::tools(o, &g).into_iter().map(|t| t.args).find(|a| a.len() >= head.len() && a[..head.len()] == *head).unwrap()
        };
        let o = Opts::from(&EngineSettings::new());
        assert_eq!(find(&o, &["msg", "export"]), ["msg", "export", "--encoding", "auto"]);
        assert_eq!(find(&o, &["msg", "import"]), ["msg", "import", "--read-encoding", "auto"]);
        assert_eq!(find(&o, &["save", "import"]), ["save", "import"]);
        let mut s = EngineSettings::new();
        s.insert("read_encoding".into(), "1251".into());
        s.insert("write_encoding".into(), "Shift_JIS".into());
        let o = Opts::from(&s);
        assert_eq!(find(&o, &["msg", "export"]), ["msg", "export", "--encoding", "windows-1251"]);
        assert_eq!(find(&o, &["msg", "import"]), ["msg", "import", "--read-encoding", "windows-1251", "--encoding", "cp932"]);
        assert_eq!(find(&o, &["scr", "import"]), ["scr", "import", "--pack", "--encoding", "cp932"]);
        assert_eq!(find(&o, &["save", "export"]), ["save", "export", "--encoding", "windows-1251"]);
        assert_eq!(find(&o, &["params", "import"]), ["params", "import", "--encoding", "cp932"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `--only` 的匹配：不分大小写、`\` 同 `/`、可不带扩展名；空表 = 全要。
    #[test]
    fn only_filter() {
        use crate::pic::work::wanted;
        let only = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(wanted(&[], "anything"));
        assert!(wanted(&only(&["A01.SCR"]), "a01.scr"));
        assert!(wanted(&only(&["a01"]), "a01.scr"));
        assert!(wanted(&only(&["bgd\\Sub\\bg01a"]), "bgd/sub/bg01a.bmp"));
        assert!(!wanted(&only(&["a01"]), "a011.scr"));
        assert!(!wanted(&only(&["a01.bmp"]), "a01.scr"));
    }
}
