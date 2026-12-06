//! 资源浏览后端：目录 → XP3 封包 → 封包里的目录和成员；另有“虚拟路径”视图（全部封包合并、算上 update 之后的样子）。
//! 预览、工具菜单、修改后保存并回封。实现 [`vnab_core::engine::Game`]。

mod actions;
pub mod content;
pub mod tree;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use vnab_core::Task;
use vnab_core::browse::{
    Content, Edit, EngineSettings, ExportAction, ImportAction, Item, ItemKind, Loc, Produces, Tag, Tool, setting_str, virtual_paths, words,
};
use vnab_core::encoding::Codepage;
use vnab_core::engine::{Engine, Gallery, Game};
use vnab_core::workplace::{self, ANALYSIS_NAMES, ARCHIVE_UNPACK, Dir, PIC_NEW, PIC_PNG, SAVE_OUT, SCR_SRC, Text};

use crate::compose::Cache;
use crate::game;
use crate::ops::{self, Kind};
use crate::xp3;
use tree::{ArcRef, KrkrLoc};

/// 全局读取编码（GUI 设置给每个引擎的同一项；空 = 自动）。
pub const SET_READ_ENCODING: &str = "read_encoding";
/// 全局写入编码（空 = 默认：和原来相同）。
pub const SET_WRITE_ENCODING: &str = "write_encoding";

/// 设置里的编码（空、auto = 读取时用引擎自己的读取编码，写入时和原来相同）。认不出的名字报错。
fn codepage(s: &EngineSettings, key: &str) -> Result<Option<Codepage>> {
    let v = setting_str(s, key, "");
    if v.is_empty() || v.eq_ignore_ascii_case("auto") {
        return Ok(None);
    }
    Codepage::parse(v).map(Some).with_context(|| trf!("设置中的编码 {v} 无法识别", "the encoding {v} in the settings is not known"))
}

/// 设置里写的编码原样（交给命令行，认不出由命令行报错）。
fn encoding_arg(s: &EngineSettings, key: &str) -> Option<String> {
    let v = setting_str(s, key, "");
    (!v.is_empty() && !v.eq_ignore_ascii_case("auto")).then(|| Codepage::parse(v).map_or_else(|_| v.to_owned(), |c| c.name().to_owned()))
}

pub(super) fn mtime(meta: &std::fs::Metadata) -> i64 {
    meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// 一个打开的 KiriKiri 游戏（Hxv4 文件名在打开阶段同步恢复完毕）。
pub struct KrkrGame {
    root: PathBuf,
    game: Arc<game::Game>,
    cache: Cache,
    /// 编译/内嵌在引擎 exe 与插件 dll/tpm 本体的真实文件（按候选 PE 轻量指纹实时增量重解析）。
    embedded: std::sync::Mutex<crate::embedded::ScanCache>,
}

impl KrkrGame {
    pub fn open(root: &Path) -> Result<Self> {
        Ok(Self::from_game(game::Game::open(Some(root.to_path_buf()), None)?))
    }

    fn from_game(game: game::Game) -> Self {
        Self { root: game.root.clone(), game: Arc::new(game), cache: Cache::default(), embedded: std::sync::Mutex::new(crate::embedded::ScanCache::default()) }
    }

    /// 打开的游戏实例。
    pub fn game(&self) -> Arc<game::Game> {
        self.game.clone()
    }

    /// 带任务打开（界面）：各阶段（含 Hxv4 首次文件名恢复）报进度、能取消，恢复完毕再返回，最后写一行结果（封包数、成员数、哈希名认出多少、用时）。
    pub fn open_task(root: &Path, task: &Task) -> Result<Self> {
        let started = std::time::Instant::now();
        let game = game::Game::open_task(root.to_path_buf(), task)?;
        task.put(opened_line(&game).value(vnab_core::log::secs(started.elapsed().as_secs_f64())));
        Ok(Self::from_game(game))
    }

    /// 编译/内嵌在引擎 exe 与插件 dll/tpm 本体的真实文件（PE 资源 `bres://`、内嵌配置、内置模块）。
    /// 自动比对根目录及 `plugin`/`plugins` 下候选 PE 的轻量指纹，移入新 PE、脱壳生成 `.crack.exe` 或另存为新/改写 PE 时实时增量重解析。
    fn embedded(&self, task: &Task) -> Result<Arc<Vec<crate::embedded::EmbeddedGroup>>> {
        let mut cache = self.embedded.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if cache.is_empty() {
            task.check()?;
            task.stage(tr!("读取内嵌资源", "Reading embedded resources"), 0);
        }
        let (groups, _) = crate::embedded::scan_incremental(&self.root, &mut cache)?;
        Ok(groups)
    }

    fn list(&self, loc: &Loc, settings: &EngineSettings, task: &Task) -> Result<Vec<Item>> {
        // 位置里带着的是列出它的时候的游戏；认出新名字以后用当前的。
        let game = self.game();
        match loc {
            // 虚拟路径开着：游戏目录就是全部封包合并、算上 update 之后引擎看到的资源（含 exe / 插件内嵌的真实文件与正常散文件）。
            Loc::Path(p) if *p == self.root && virtual_paths(settings) => {
                let groups = self.embedded(task)?;
                Ok(tree::vfs_items(&game, "", &groups))
            }
            Loc::Path(p) if p.is_dir() => self.list_dir(p),
            Loc::Path(p) if xp3::is_xp3(p) => tree::archive_items(&ArcRef::new(&game, p), ""),
            Loc::Path(_) => Ok(Vec::new()),
            Loc::Engine(_) => match loc.engine::<KrkrLoc>() {
                Some(KrkrLoc::Dir { arc, dir }) if arc.kept.is_some() => tree::archive_items(&ArcRef::new(&game, &arc.path), dir),
                Some(KrkrLoc::Dir { arc, dir }) => tree::archive_items(arc, dir),
                Some(KrkrLoc::Vfs { dir, .. }) => {
                    let groups = self.embedded(task)?;
                    Ok(tree::vfs_items(&game, dir, &groups))
                }
                Some(KrkrLoc::EmbeddedDir { exe, .. }) => {
                    let groups = self.embedded(task)?;
                    Ok(groups.iter().find(|grp| grp.exe == *exe).map_or_else(Vec::new, |grp| tree::embedded_items(&game, grp)))
                }
                Some(KrkrLoc::Package { arc, index, member, shown, dir }) => tree::package_items(arc, *index, member, shown, dir),
                Some(KrkrLoc::Dpak { arc, index, member, shown }) => tree::dpak_items(arc, *index, member, shown, &self.cache),
                _ => Ok(Vec::new()),
            },
        }
    }

    fn list_dir(&self, p: &Path) -> Result<Vec<Item>> {
        let embedded =
            if p == self.root || p == self.root.join("plugin") || p == self.root.join("plugins") { self.embedded(&Task::silent()).ok() } else { None };
        let game = self.game();
        let mut items = Vec::new();
        for e in std::fs::read_dir(p).with_context(|| trf!("无法读取 {}", "Cannot read {}", p.display()))?.flatten() {
            let Ok(meta) = e.metadata() else { continue };
            let (path, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
            let time = mtime(&meta);
            if !meta.is_dir()
                && let Some(grp) = embedded.as_deref().and_then(|gs| gs.iter().find(|g| g.exe == path))
            {
                items.push(tree::embedded_dir_item(&game, grp, name, time));
                continue;
            }
            let kind = if meta.is_dir() {
                ItemKind::Dir
            } else if xp3::is_xp3(&path) {
                ItemKind::Archive
            } else {
                ItemKind::File
            };
            let tag = if kind == ItemKind::File { Tag::media(tree::media_of(&name)) } else { Tag::default() };
            items.push(Item { name, kind, size: if meta.is_dir() { 0 } else { meta.len() }, count: None, time, loc: Loc::Path(path), tag });
        }
        items.sort_by(|a, b| (a.kind != ItemKind::Dir).cmp(&(b.kind != ItemKind::Dir)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        Ok(items)
    }
}

impl Game for KrkrGame {
    fn engine(&self) -> &'static dyn Engine {
        &crate::engine::KrkrEngine
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn work(&self) -> PathBuf {
        self.game().work.clone()
    }

    fn children(&self, loc: &Loc, settings: &EngineSettings) -> Result<Vec<Item>> {
        self.list(loc, settings, &Task::silent())
    }

    fn children_task(&self, loc: &Loc, settings: &EngineSettings, task: &Task) -> Result<Vec<Item>> {
        self.list(loc, settings, task)
    }

    fn is_archive(&self, path: &Path) -> bool {
        xp3::is_xp3(path)
    }

    fn load(&self, loc: &Loc, settings: &EngineSettings, task: &Task) -> Result<Content> {
        let read = codepage(settings, SET_READ_ENCODING)?.or(self.game().encoding);
        // 若宿主 PE 或同级 `.crack.exe` 刚刚在磁盘上被修改/脱壳，重新加载内嵌文件时同步切到最新重解析的载荷。
        if let Some(KrkrLoc::EmbeddedFile { game, file }) = loc.engine::<KrkrLoc>()
            && let Ok(groups) = self.embedded(task)
            && let Some(fresh) = groups.iter().find(|gr| gr.exe == file.exe).and_then(|gr| gr.files.iter().find(|f| f.name.eq_ignore_ascii_case(&file.name)))
        {
            let fresh_loc = Loc::Engine(Arc::new(KrkrLoc::EmbeddedFile { game: game.clone(), file: Arc::new(fresh.clone()) }));
            return content::load(&self.game(), &self.cache, &fresh_loc, read, task);
        }
        content::load(&self.game(), &self.cache, loc, read, task)
    }

    fn tools(&self, settings: &EngineSettings) -> Vec<Tool> {
        tools(&self.game(), settings)
    }

    fn item_tools(&self, item: &Item, settings: &EngineSettings) -> Vec<Tool> {
        item_tools(&self.game(), item, settings)
    }

    fn menu_choices(&self, source: &str, _work: &Path) -> Result<Vec<(String, String)>> {
        crate::cmd::menu_choices(&self.game(), source)
    }

    fn analyze(&self) -> Vec<(String, String)> {
        crate::cmd::analysis(&self.game())
    }

    fn rebuild(&self, edit: &Edit, text: &str, settings: &EngineSettings, task: &Task) -> Result<String> {
        if let Some(p) = content::edit_save(&edit.kind) {
            let save = crate::save::open(&p)?.with_context(|| trf!("{} 不是存档", "{} is not a save", p.display()))?;
            crate::fsx::write(&edit.saved, restore_newlines(text, &save.to_text()?)?.as_bytes())?;
            let game = self.game();
            let bases = game.bases();
            return Ok(match crate::save::import(&self.game(), &p, true, task)? {
                Some(out) => trf!("{} → {}", "{} → {}", vnab_core::log::path(&p, &bases), vnab_core::log::path(&out, &bases)),
                None => trf!("{} 无变更", "{} unchanged", vnab_core::log::path(&p, &bases)),
            });
        }
        if content::is_edit_file(&edit.kind) {
            let old = String::from_utf8(crate::fsx::read(&edit.saved)?).with_context(|| trf!("{} 不是 UTF-8", "{} is not UTF-8", edit.saved.display()))?;
            crate::fsx::write(&edit.saved, restore_newlines(text, &old)?.as_bytes())?;
            return Ok(format!("→ {}", vnab_core::log::path(&edit.saved, &self.game().bases())));
        }
        if let Some((exe_name, file_name)) = content::edit_embedded(&edit.kind) {
            let game = self.game();
            let groups = self.embedded(task)?;
            let file = groups
                .iter()
                .find(|gr| gr.exe_name.eq_ignore_ascii_case(exe_name))
                .and_then(|gr| gr.files.iter().find(|f| f.name.eq_ignore_ascii_case(file_name)))
                .with_context(|| trf!("未找到内嵌文件 {exe_name}\\{file_name}", "embedded file {exe_name}\\{file_name} not found"))?;
            let read = file.read_encoding.or(codepage(settings, SET_READ_ENCODING)?).or(game.encoding);
            let write = codepage(settings, SET_WRITE_ENCODING)?;
            let (old, _) = ops::to_text_opts(&file.name, &file.bytes, read, game.psb_key, &game.datapack_iv)?;
            let saved_text = if ops::detect_member(&file.name, &file.bytes) == Kind::Tjs2 && old.is_empty() {
                text.replace("\r\n", "\n")
            } else {
                restore_newlines(text, &old)?
            };
            // PE 内嵌文件直接回写到 `edit.saved`（默认 `workplace/archive/out/<rel_exe>` 或用户指定 `.crack.exe`），
            // 回写过程自动执行 PE/载荷全项审查并向控制台输出规范化报告。
            return Ok(match crate::embedded::patch_embedded_file_to(&game.work, &game.root, file, &edit.saved, &saved_text, read, write, task)? {
                Some(_) => String::new(),
                None => trf!("{exe_name}\\{file_name} 无变更", "{exe_name}\\{file_name} unchanged"),
            });
        }
        let path = content::edit_archive(&edit.kind).with_context(|| trf!("未知的修改记录：{}", "unknown edit record: {}", edit.kind))?;
        let game = self.game();
        let arc =
            game.index_of(&path).with_context(|| trf!("游戏里没有封包 {}，没有回封", "the game has no archive {}; nothing was repacked", path.display()))?;
        let arc = game.archive(arc)?;
        let read = codepage(settings, SET_READ_ENCODING)?.or(game.encoding);
        let write = codepage(settings, SET_WRITE_ENCODING)?;
        let dir = crate::cmd::out_dir(&game, Text::Scr.wk(), arc);
        let rel = edit.saved.strip_prefix(&dir).with_context(|| trf!("{} 不在 {} 里", "{} is not inside {}", edit.saved.display(), dir.display()))?;
        // 成员名里含转义字符（`%XX`）或设备名时，直接按 `text_path` 逆查最末一条真实成员，避免截后缀后再 `find` 失配。
        let saved_low = edit.saved.to_string_lossy().to_lowercase();
        let member = arc
            .entries
            .iter()
            .enumerate()
            .rev()
            .find(|(_, e)| !e.notice && crate::cmd::text_path(&dir, &e.name).is_ok_and(|p| p == edit.saved || p.to_string_lossy().to_lowercase() == saved_low))
            .map(|(i, _)| i)
            .with_context(|| trf!("{} 不匹配 {} 里的成员", "{} matches no member of {}", rel.display(), arc.name()))?;
        let name = arc.entry(member)?.name.clone();
        let old_bytes = arc.read(member)?;
        let (old, _) = ops::to_text_opts(&name, &old_bytes, read, game.psb_key, &game.datapack_iv)?;
        let saved_text =
            if ops::detect_member(&name, &old_bytes) == Kind::Tjs2 && old.is_empty() { text.replace("\r\n", "\n") } else { restore_newlines(text, &old)? };
        crate::fsx::write(&edit.saved, saved_text.as_bytes())?;
        let n = crate::cmd::import_scripts_quiet(&game, &[arc.path.display().to_string()], read, write, task)?.members;
        task.summary()?;
        Ok(match n {
            0 => trf!("{name} 无变更", "{name} unchanged"),
            _ => {
                let out = vnab_core::log::path(&crate::cmd::out_archive(&game, arc), &game.bases());
                trf!("{name} → {out}（更新 {}）", "{name} → {out} ({} updated)", crate::cmd::qty(n, "成员", "members"))
            }
        })
    }

    fn gallery(&self, _settings: &EngineSettings, task: &Task) -> Result<Option<Arc<dyn Gallery>>> {
        let v = crate::viewer::Viewer::new_task(&self.game(), task)?;
        Ok(Some(Arc::new(v)))
    }

    fn export_port(&self, out: &Path, options: &vnab_core::port::PortOptions, _settings: &EngineSettings, task: &Task) -> Result<String> {
        crate::port::export(&self.game(), out, options, task)
    }

    fn export_actions(&self, item: &Item, settings: &EngineSettings) -> Vec<ExportAction> {
        actions::export_actions(&self.game(), item, settings)
    }

    fn export_item(&self, loc: &Loc, action_id: &str, dest: &Path, settings: &EngineSettings, task: &Task) -> Result<String> {
        actions::export_item(&self.game(), loc, action_id, dest, settings, task)
    }

    fn import_actions(&self, item: &Item, settings: &EngineSettings) -> Vec<ImportAction> {
        actions::import_actions(&self.game(), item, settings)
    }

    fn import_item(&self, loc: &Loc, action_id: &str, source: Option<&Path>, settings: &EngineSettings, task: &Task) -> Result<String> {
        actions::import_item(&self.game(), loc, action_id, source, settings, task)
    }

    fn write_item(&self, loc: &Loc, action_id: &str, payload: &[u8], settings: &EngineSettings, task: &Task) -> Result<String> {
        actions::write_item(&self.game(), loc, action_id, payload, settings, task)
    }
}

/// 编辑器里的文本是一行一行的（`\n` 分行，最后一行后面的换行没有了），换回原文的换行：
/// 原文只用一种换行的全换成它；混用的，行数没变就逐行照原来，变了报错（不知道新行用哪种）。最后一行后面有没有换行照原文。
fn restore_newlines(text: &str, old: &str) -> Result<String> {
    let new = text.replace("\r\n", "\n");
    let new = new.strip_suffix('\n').unwrap_or(&new);
    let lines: Vec<&str> = new.split('\n').collect();
    let ending = |l: &str| {
        if l.ends_with("\r\n") {
            "\r\n"
        } else if l.ends_with('\n') {
            "\n"
        } else {
            ""
        }
    };
    let old_endings: Vec<&str> = old.split_inclusive('\n').map(ending).collect();
    let used: Vec<&str> = old_endings.iter().copied().filter(|e| !e.is_empty()).collect();
    let final_newline = old.ends_with('\n');
    let endings: Vec<&str> = match used.first() {
        Some(first) if used.iter().all(|e| e == first) => vec![first; lines.len()],
        Some(_) if old_endings.len() == lines.len() => old_endings.clone(),
        Some(_) => anyhow::bail!(
            "{}",
            tr!(
                "原文混用 CRLF 和 LF 两种换行，行数又变了：不知道新行用哪种换行；请直接改 scr\\wk 里的文件",
                "the original mixes CRLF and LF newlines and the line count changed: the newline of the new lines is unknown; edit the file in scr\\wk directly"
            )
        ),
        None if lines.len() == 1 => vec![""],
        None => anyhow::bail!(
            "{}",
            tr!(
                "原文只有一行、没有换行：不知道新行用哪种换行；请直接改 scr\\wk 里的文件",
                "the original is a single line without a newline: the newline of the new lines is unknown; edit the file in scr\\wk directly"
            )
        ),
    };
    let mut out = String::with_capacity(text.len() + lines.len());
    let last = lines.len().saturating_sub(1);
    for (i, (l, e)) in lines.iter().zip(&endings).enumerate() {
        out.push_str(l);
        if i < last {
            out.push_str(if e.is_empty() { used.first().copied().unwrap_or("\n") } else { e });
        } else if final_newline {
            out.push_str(old_endings.last().copied().filter(|e| !e.is_empty()).unwrap_or("\n"));
        }
    }
    Ok(out)
}

/// 一组命令的工具参数。编码按全局设置加上。
fn with(head: &[&str], arcs: &[String], only: Option<&str>, s: &EngineSettings) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    v.extend(head.iter().map(|s| (*s).to_owned()));
    v.extend(arcs.iter().cloned());
    if let Some(o) = only {
        v.extend(["--only".to_owned(), o.to_owned()]);
    }
    let (read, write) = (encoding_arg(s, SET_READ_ENCODING), encoding_arg(s, SET_WRITE_ENCODING));
    let mut add = |flag: &str, cp: Option<String>| {
        if let Some(x) = cp {
            v.extend([flag.to_owned(), x]);
        }
    };
    match head {
        ["scr", "export"] | ["msg", "export"] => add("--encoding", read.clone()),
        ["scr", "import"] | ["msg", "import"] => {
            add("--read", read);
            add("--encoding", write);
        }
        _ => {}
    }
    v
}

/// 输出位置的说明：`→ workplace\scr\txt\<封包>`。
fn at(dir: Dir, dest: &str) -> String {
    format!("→ {}\\{dest}", dir.note())
}

/// 压回存档的说明：`workplace\save\wk → workplace\save\out`。
fn save_note() -> String {
    format!("{} → {}", Text::Save.wk().note(), SAVE_OUT.note())
}

/// 封包在工作目录里的子目录，给说明用。
fn sub(g: &game::Game, arc: &xp3::Archive) -> String {
    g.sub(arc).display().to_string()
}

/// 一组成员里有哪些种类（按扩展名；名字没认出来的不知道是什么，都算有）。
#[derive(Debug, Default, Clone, Copy)]
struct Has {
    any: bool,
    scripts: bool,
    tjs: bool,
    stories: bool,
    pictures: bool,
    /// Live2D 的包。
    models: bool,
}

fn has<'a>(names: impl Iterator<Item = &'a str>) -> Has {
    let mut h = Has::default();
    for n in names {
        let ext = game::ext_of(n);
        let unknown = ext.is_empty();
        h.any = true;
        h.scripts |= unknown
            || matches!(
                ext.as_str(),
                "ks" | "tjs"
                    | "scn"
                    | "psb"
                    | "dpak"
                    | "mtn"
                    | "pimg"
                    | "pbd"
                    | "dref"
                    | "txt"
                    | "csv"
                    | "ini"
                    | "stand"
                    | "sinfo"
                    | "func"
                    | "asd"
                    | "pos"
                    | "sli"
                    | "json"
            );
        h.tjs |= unknown || ext == "tjs";
        h.stories |= unknown || matches!(ext.as_str(), "ks" | "scn" | "psb");
        h.pictures |= unknown
            || matches!(
                ext.as_str(),
                "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" | "ico" | "cur" | "ktx" | "tlg" | "pimg" | "pbd" | "dpak" | "mtn" | "dref" | "l2d"
            );
        h.models |= unknown || crate::cmd::l2d::is_model(n);
    }
    h
}

/// 导出类工具：目标是 `arcs` 里的封包（空 = 全部），`only` 限定成员或文件夹（`dir/`）。`dest` 是说明里的子目录。
fn export_tools(h: Has, arcs: &[String], only: Option<&str>, dest: &str, s: &EngineSettings) -> Vec<Tool> {
    let mut out = Vec::new();
    if !h.any {
        return out;
    }
    let tool = |title: &str, note: String, head: &[&str], p: Produces| Tool::new(title, note, with(head, arcs, only, s)).produces(p);
    out.push(tool(words::unpack_all(), at(ARCHIVE_UNPACK, dest), &["pak", "extract"], Produces::Original));
    if h.scripts {
        let note = trf!(
            "TJS2 反汇编、PSB 和数据包的文本、KAG 原文，能逐字节编回 {}",
            "TJS2 disassembly, PSB and data pack text, KAG as is; builds back byte for byte {}",
            at(Text::Scr.txt(), dest)
        );
        out.push(tool(words::export_all_disasm(), note, &["scr", "export"], Produces::Text));
    }
    if h.tjs {
        let note = trf!("引擎直接读的 TJS 源码 {}", "TJS source the engine reads as is {}", at(SCR_SRC, dest));
        out.push(tool(tr!("全部反编译成 TJS 源码", "Decompile all to TJS source"), note, &["scr", "source"], Produces::Other));
    }
    if h.stories {
        out.push(tool(words::export_all_pairs(), at(Text::Msg.txt(), dest), &["msg", "export"], Produces::Pairs));
    }
    if h.pictures {
        out.push(tool(words::export_all_png(), at(PIC_PNG, dest), &["pic", "export"], Produces::Png));
    }
    if h.models {
        out.push(tool(words::export_all_models(), at(Text::Model.txt(), dest), &["l2d", "export"], Produces::Text));
    }
    out
}

/// 写回类工具（整个封包、整个游戏；只换改过的成员）。
fn write_tools(h: Has, arcs: &[String], dest: &str, s: &EngineSettings) -> Vec<Tool> {
    let mut out = Vec::new();
    if !h.any {
        return out;
    }
    let tool = |title: &str, from: Dir, head: &[&str]| {
        let note = words::into_archive_out(&trf!("{}\\{dest} 里改过的", "changed files in {}\\{dest}", from.note()));
        Tool::new(title, note, with(head, arcs, None, s)).write()
    };
    if h.scripts {
        out.push(tool(words::build_scripts(), Text::Scr.wk(), &["scr", "import"]));
    }
    if h.stories {
        out.push(tool(words::import_pairs(), Text::Msg.wk(), &["msg", "import"]));
    }
    if h.pictures {
        let conv_note = format!("{} → {}", workplace::PIC_FIX_FINISH.note(), PIC_NEW.note());
        out.push(Tool::new(words::convert_png(), conv_note, with(&["pic", "convert"], &[], None, s)).write());
        out.push(tool(words::import_png(), PIC_NEW, &["pic", "import"]));
    }
    if h.models {
        out.push(tool(words::build_models(), Text::Model.wk(), &["l2d", "import"]));
    }
    out.push(tool(words::repack(), ARCHIVE_UNPACK, &["pak", "pack"]));
    out
}

/// 一个成员的工具（按内容认种类）：文字形式、反编译、双行文本、合图类 PNG、模型工具。
/// 单张图片 / `.pimg` / `.dpak` / `.mtn` / `.l2d` 的 PNG/PSD/工程导出已由 `export_actions` 承担，此处不重复给出 `export_png`。
fn member_tools(g: &game::Game, arc: &ArcRef, index: usize, name: &str, settings: &EngineSettings) -> Vec<Tool> {
    let Ok(a) = arc.open() else { return Vec::new() };
    let kind = a.head(index, 64).map_or(Kind::Other, |h| ops::detect_member(name, &h));
    let arcs = [arc.path.display().to_string()];
    let dest = format!("{}\\…", sub(g, &a));
    let tool = |title: &str, note: String, head: &[&str], p: Produces| Tool::new(title, note, with(head, &arcs, Some(name), settings)).produces(p);
    let mut out = Vec::new();
    match kind {
        Kind::Tjs2 => {
            let note = trf!("TJS2 反汇编，能逐字节编回 {}", "TJS2 disassembly, builds back byte for byte {}", at(Text::Scr.txt(), &dest));
            out.push(tool(words::export_disasm(), note, &["scr", "export"], Produces::Text));
            let note = trf!("引擎直接读的 TJS 源码 {}", "TJS source the engine reads as is {}", at(SCR_SRC, &dest));
            out.push(tool(tr!("反编译成 TJS 源码", "Decompile to TJS source"), note, &["scr", "source"], Produces::Other));
        }
        Kind::Psb | Kind::DataPack => {
            let note =
                trf!("PSB / 数据包的文本形式，能逐字节编回 {}", "text form of the PSB / data pack, builds back byte for byte {}", at(Text::Scr.txt(), &dest));
            out.push(tool(words::export_data(), note, &["scr", "export"], Produces::Text));
        }
        Kind::Text => {
            let note = trf!("按原来的编码解出，回编时照原样编回 {}", "decoded with its own encoding, built back the same way {}", at(Text::Scr.txt(), &dest));
            out.push(tool(tr!("导出文本", "Export text"), note, &["scr", "export"], Produces::Text));
        }
        _ => {}
    }
    let ext = game::ext_of(name);
    let is_scn_psb = kind == Kind::Psb
        && (ext == "scn"
            || (!matches!(ext.as_str(), "pimg" | "dpak" | "mtn")
                && a.read(index).ok().and_then(|b| g.parse_psb(&b).ok()).is_some_and(|p| crate::scn::is_scn(&p))));
    if is_scn_psb || kind == Kind::Text && ext == "ks" {
        out.push(tool(words::export_pairs(), at(Text::Msg.txt(), &dest), &["msg", "export"], Produces::Pairs));
    }
    let is_txt_table = kind == Kind::Text && ext == "txt" && g.index_of(&arc.path).is_some_and(|ai| crate::sheet::is_table(g, ai, index).unwrap_or(false));
    if matches!(ext.as_str(), "dref" | "pbd") || is_txt_table {
        out.push(tool(words::export_png(), at(PIC_PNG, &dest), &["pic", "export"], Produces::Png));
    }
    if crate::cmd::l2d::is_package(name) {
        out.push(tool(words::export_model(), at(Text::Model.txt(), &dest), &["l2d", "export"], Produces::Text));
        let ask = |head: &str| vec!["l2d".to_owned(), head.to_owned(), name.to_owned(), "--arc".to_owned(), arcs[0].clone()];
        out.push(Tool::new(words::model_info(), "", ask("info")).info());
        out.push(Tool::new(words::model_flow(), at(workplace::MODEL_FLOW, &dest), ask("flow")));
    } else if crate::cmd::l2d::is_moc3(name) {
        out.push(tool(words::export_model(), at(Text::Model.txt(), &dest), &["l2d", "export"], Produces::Text));
    }
    out
}

/// 右键一项时的工具，目标就是这一项：封包是这个封包的；封包里的文件夹、虚拟路径的文件夹只导出它里面的成员
/// （`--only <文件夹>/`；写回只能按整个封包做，放在封包上）；成员按内容给；存档只处理这一个；别的文件没有。
pub fn item_tools(g: &game::Game, item: &Item, settings: &EngineSettings) -> Vec<Tool> {
    if item.tag.origin.as_ref().is_some_and(|o| o.missing) {
        return Vec::new();
    }
    match &item.loc {
        Loc::Path(p) if xp3::is_xp3(p) => {
            let Some(a) = g.index_of(p).and_then(|i| g.archives.get(i)) else { return Vec::new() };
            let h = has(a.entries.iter().filter(|e| !e.notice).map(|e| e.name.as_str()));
            let (arcs, dest) = ([p.display().to_string()], sub(g, a));
            let mut out = export_tools(h, &arcs, None, &dest, settings);
            out.extend(write_tools(h, &arcs, &dest, settings));
            out
        }
        Loc::Path(p) if is_loose_save(g, p) => {
            let tool = |title: &str, note: &str, cmd: &str| Tool::new(title, note, vec!["save".to_owned(), cmd.to_owned(), p.display().to_string()]);
            vec![
                tool(words::save_export(), &words::into(Text::Save.txt()), "export").produces(Produces::Text),
                tool(words::save_import(), &save_note(), "import").write(),
            ]
        }
        Loc::Path(_) => Vec::new(),
        Loc::Engine(_) => match item.loc.engine::<KrkrLoc>() {
            Some(KrkrLoc::Dir { arc, dir }) => {
                let Some(a) = g.index_of(&arc.path).and_then(|i| g.archives.get(i)) else { return Vec::new() };
                let prefix = format!("{}/", xp3::normal(dir));
                let h = has(a.entries.iter().filter(|e| !e.notice && xp3::normal(&e.name).starts_with(&prefix)).map(|e| e.name.as_str()));
                let dest = format!("{}\\{}", sub(g, a), dir.replace('/', "\\"));
                export_tools(h, &[arc.path.display().to_string()], Some(&prefix), &dest, settings)
            }
            // 虚拟路径中的封包节点（如 `data.xp3`）与封包内子目录（如 `data.xp3/scenario`）。
            Some(KrkrLoc::Vfs { dir, .. }) => {
                let Some((a, rest)) = g.vfs_archive_of(dir) else { return Vec::new() };
                let arc = &g.archives[a];
                if rest.is_empty() {
                    let h = has(arc.entries.iter().filter(|e| !e.notice).map(|e| e.name.as_str()));
                    let (arcs, dest) = ([arc.path.display().to_string()], sub(g, arc));
                    let mut out = export_tools(h, &arcs, None, &dest, settings);
                    out.extend(write_tools(h, &arcs, &dest, settings));
                    out
                } else {
                    let prefix = format!("{}/", xp3::normal(rest));
                    let dir_prefix = format!("{}/", dir.to_lowercase());
                    let mut hit_names: Vec<String> = Vec::new();
                    let mut cross_arc = false;
                    for (ma, mi) in g.member_locs() {
                        if let Some(vp) = g.vfs_display_path(ma, mi)
                            && vp.to_lowercase().starts_with(&dir_prefix)
                            && let Ok(e) = g.archive(ma).and_then(|x| x.entry(mi))
                        {
                            hit_names.push(e.name.clone());
                            if ma != a {
                                cross_arc = true;
                            }
                        }
                    }
                    let h = has(hit_names.iter().map(String::as_str));
                    if cross_arc {
                        let dest = trf!("<封包>\\{}", "<archive>\\{}", rest.replace('/', "\\"));
                        export_tools(h, &[], Some(&dir_prefix), &dest, settings)
                    } else {
                        let dest = format!("{}\\{}", sub(g, arc), rest.replace('/', "\\"));
                        export_tools(h, &[arc.path.display().to_string()], Some(&prefix), &dest, settings)
                    }
                }
            }
            Some(KrkrLoc::Entry { arc, index, member, .. } | KrkrLoc::Dpak { arc, index, member, .. }) if g.index_of(&arc.path).is_some() => {
                member_tools(g, arc, *index, member, settings)
            }
            Some(KrkrLoc::Package { arc, index, member, dir, .. }) if dir.is_empty() && g.index_of(&arc.path).is_some() => {
                member_tools(g, arc, *index, member, settings)
            }
            _ => Vec::new(),
        },
    }
}

/// 散文件是不是游戏存档：先排除工作目录并只读开头 64 字节预筛，避免整文件读入多 GB 的影片或资源包。
fn is_loose_save(g: &game::Game, p: &Path) -> bool {
    use std::io::Read as _;
    if p.starts_with(&g.work) || !p.is_file() {
        return false;
    }
    let Ok(f) = std::fs::File::open(p) else { return false };
    let mut head = Vec::with_capacity(64);
    if f.take(64).read_to_end(&mut head).is_err() || head.is_empty() {
        return false;
    }
    let shell_like = head.starts_with(b"BM") || head.starts_with(b"\x89PNG\r\n\x1A\n") || head.starts_with(&[0xFF, 0xD8, 0xFF]);
    if shell_like {
        return crate::fsx::read(p).is_ok_and(|b| content::save_file(g, p, &b).is_some());
    }
    let in_save_dir = p.parent().is_some_and(|d| crate::save::dirs(g).iter().any(|x| x == d));
    in_save_dir && crate::save::is_body(&head)
}

/// 打开游戏的结果行（值是用时，由调用处填入）：
/// - Hxv4：`13 封包 · 20 199 成员（Hxv4，Hash还原 19 521 / 19 733）`
/// - 其他加密：`6 封包 · 18 215 成员（Cxdec）`
/// - 无加密：`4 封包 · 9 420 成员`
/// - 含未知加密：`3 封包 · 4 512 成员（1 封包加密未知）`（警告级别）
pub fn opened_line(g: &game::Game) -> vnab_core::log::Line {
    use vnab_core::log::{Cat, Line, ratio};
    let members: usize = g.archives.iter().map(|a| a.entries.iter().filter(|e| !e.notice).count()).sum();
    let base = format!("{} · {}", crate::cmd::qty(g.archives.len(), "封包", "archives"), crate::cmd::qty(members, "成员", "members"));
    let unknown = g.unknown_archives();
    if unknown > 0 {
        let text = trf!("{base}（{}加密未知）", "{base} ({} unknown encryption)", crate::cmd::qty(unknown, "封包", "archives"));
        return Line::warn(Cat::Read, text);
    }
    let ((kf, tf), _) = g.names.tally(&g.archives);
    if tf > 0 {
        let text = trf!("{base}（Hxv4，Hash还原 {}）", "{base} (Hxv4, hash recovered {})", ratio(kf, tf));
        return Line::ok(Cat::Read, text);
    }
    let (enc_tag, _, _) = g.encryption_summary();
    let text = match enc_tag {
        Some(enc) => trf!("{base}（{enc}）", "{base} ({enc})"),
        None => base,
    };
    Line::ok(Cat::Read, text)
}

/// 工具菜单（顶栏的“工具 ▾”）：整个游戏的，和每个封包的（输出都在工作目录里）。
pub fn tools(g: &game::Game, settings: &EngineSettings) -> Vec<Tool> {
    let whole = tr!("整个游戏", "Whole game");
    let all = has(g.archives.iter().flat_map(|a| a.entries.iter().filter(|e| !e.notice).map(|e| e.name.as_str())));
    let dest = tr!("<封包>", "<archive>");
    let mut out: Vec<Tool> = export_tools(all, &[], None, dest, settings);
    let hxv4 = g.archives.iter().any(|a| a.is_hxv4());
    let saves = !crate::save::dirs(g).is_empty();
    let arg = |head: &[&str]| with(head, &[], None, settings);
    if saves {
        out.push(Tool::new(words::save_export_all(), words::into(Text::Save.txt()), arg(&["save", "export"])).produces(Produces::Text));
    }
    if hxv4 {
        out.push(Tool::new(tr!("导出 Hxv4 文件名名单", "Export the Hxv4 name list"), words::into(ANALYSIS_NAMES), arg(&["names", "export"])));
        out.push(Tool::new(
            tr!("导入 Hxv4 文件名名单", "Import the Hxv4 name list"),
            tr!("读 workplace\\analysis\\names.txt 合并并更新名字缓存", "merges workplace\\analysis\\names.txt into the name cache"),
            arg(&["names", "import"]),
        ));
        out.push(Tool::new(
            tr!("重新从封包恢复 Hxv4 文件名", "Recover the Hxv4 file names again"),
            tr!("重算 workplace 里的名字缓存", "rebuilds the name cache in workplace"),
            arg(&["names", "recover"]),
        ));
    }
    out.extend(write_tools(all, &[], dest, settings));
    if saves {
        out.push(Tool::new(words::save_import_all(), save_note(), arg(&["save", "import"])).write());
    }
    out.push(Tool::new(words::game_info(), "", arg(&["info"])).info());
    out.push(Tool::new(words::gallery_list(), "", arg(&["pic", "gallery"])).info());
    let mut out: Vec<Tool> = out.into_iter().map(|t| t.group(whole)).collect();
    for a in &g.archives {
        let rel = a.path.strip_prefix(&g.root).unwrap_or(&a.path).display().to_string();
        let h = has(a.entries.iter().filter(|e| !e.notice).map(|e| e.name.as_str()));
        let (arcs, dest) = ([a.path.display().to_string()], sub(g, a));
        let list = export_tools(h, &arcs, None, &dest, settings).into_iter().chain(write_tools(h, &arcs, &dest, settings));
        out.extend(list.map(|t| t.group(rel.clone())));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::tests::make;
    use vnab_core::browse::{Body, Tag};

    fn names(items: &[Item]) -> Vec<(&str, ItemKind)> {
        items.iter().map(|i| (i.name.as_str(), i.kind)).collect()
    }

    fn run(dir: &Path, args: Vec<String>) {
        let mut v = vec!["-g".to_owned(), dir.display().to_string()];
        v.extend(args);
        crate::cmd::run(&v, &Task::silent()).unwrap_or_else(|e| panic!("{v:?}: {e:#}"));
    }

    #[test]
    fn newlines_come_back() {
        let r = |t: &str, old: &str| restore_newlines(t, old).unwrap();
        assert_eq!(r("a\nb", "x\r\ny\r\n"), "a\r\nb\r\n");
        assert_eq!(r("a\nb\n", "x\ny"), "a\nb");
        assert_eq!(r("a", "x"), "a");
        // 混用的：行数不变就逐行照原来。
        assert_eq!(r("a\nb\nc", "x\r\ny\nz\r\n"), "a\r\nb\nc\r\n");
        // 混用而行数变了、原文一行没有换行而新文有几行：不知道用哪种，报错。
        assert!(restore_newlines("a\nb", "x\r\ny\nz\r\n").is_err() && restore_newlines("a\nb", "x").is_err());
    }

    #[test]
    fn browse_edit_and_tools() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = make("browse");
        let dir = &t.0;
        std::fs::write(dir.join("raw.bin"), [0u8, 1, 2, 3, 0xFF, 0xFE, 0, 0]).unwrap();
        let g = KrkrGame::open(dir).unwrap();
        let s = EngineSettings::new();
        let task = Task::silent();
        let top = g.children(&Loc::Path(dir.clone()), &s).unwrap();
        assert_eq!(names(&top), [("data.xp3", ItemKind::Archive), ("patch.xp3", ItemKind::Archive), ("raw.bin", ItemKind::File)]);
        // 虚拟路径开着：所有含生效成员的封包保持封包图标（不拆平 data.xp3，不加 > 与独立存储标签）。
        let mut on = EngineSettings::new();
        on.insert(vnab_core::browse::VIRTUAL_PATHS.into(), true.into());
        let vfs = g.children(&Loc::Path(dir.clone()), &on).unwrap();
        assert_eq!(names(&vfs), [("data.xp3", ItemKind::Archive), ("patch.xp3", ItemKind::Archive), ("raw.bin", ItemKind::File)]);
        let vfs_data = vfs.iter().find(|i| i.name == "data.xp3").unwrap().clone();
        let data_inside = g.children(&vfs_data.loc, &on).unwrap();
        assert!(data_inside.iter().all(|i| i.name != "ev02.png") && data_inside.iter().filter(|i| i.name == "old.txt").count() == 1);
        let patch = vfs.iter().find(|i| i.name == "patch.xp3").unwrap().clone();
        assert_eq!(patch.kind, ItemKind::Archive);
        let inside = g.children(&patch.loc, &on).unwrap();
        assert_eq!(inside.iter().find(|i| i.name == "ev02.png").unwrap().tag.media, vnab_core::browse::Media::Image);
        let patch_tools = g.item_tools(&patch, &s);
        assert!(!patch_tools.is_empty() && patch_tools.len() == g.item_tools(&top[1], &s).len());
        assert!(
            patch_tools
                .iter()
                .filter(|t| !t.args.starts_with(&["pic".to_owned(), "convert".to_owned()]))
                .all(|t| t.args.iter().any(|x| x.ends_with("patch.xp3")))
        );
        let data = g.children(&top[0].loc, &s).unwrap();
        let sub = |n: &str| g.children(&data.iter().find(|i| i.name == n).unwrap().loc, &s).unwrap();
        let find = |list: &[Item], n: &str| list.iter().find(|i| i.name == n).map(|i| i.loc.clone()).unwrap();
        let load = |loc: &Loc| g.load(loc, &s, &task).unwrap();
        // 图、声音、拼起来的图。
        assert!(matches!(&load(&find(&sub("bgimage"), "room.png")).body, Body::Image(f) if f[0].width == 2));
        assert!(matches!(load(&find(&sub("bgm"), "m01.wav")).body, Body::Audio(_)));
        assert!(matches!(&load(&find(&sub("fgimage"), "ch_a.pimg")).body, Body::Layered(l) if l.layers.len() == 5));
        let c = load(&find(&sub("evimage"), "ev01.dref"));
        // .dref 主体为可阅读/可编辑的文本定义文件，合成预览挂在 Content::merged；属性明确区分底图与差分。
        assert!(matches!(&c.body, Body::Text { .. }), "{:?}", c.body);
        assert!(matches!(c.merged.as_ref().map(|m| &m.body), Some(Body::Image(_))));
        assert!(c.notes.iter().any(|n| n.starts_with(vnab_core::tr!("偏移", "Offset"))), "{:?}", c.notes);
        assert!(c.notes.iter().any(|n| n.starts_with(vnab_core::tr!("底图", "Base image"))), "{:?}", c.notes);
        assert!(c.notes.iter().any(|n| n.starts_with(vnab_core::tr!("差分", "Diff layer"))), "{:?}", c.notes);
        // .dpak 展开：底图 a.png 不拼合，差分图 b.png 带 Content::merged 拼成完整 2×2（受“预览时拼合差分”控制）。
        let dpak_entries = g.children(&find(&sub("evimage"), "ev01.dpak"), &s).unwrap();
        let base_c = load(&find(&dpak_entries, "a.png"));
        assert!(base_c.merged.is_none());
        let diff_c = load(&find(&dpak_entries, "b.png"));
        assert!(matches!(&diff_c.body, Body::Image(f) if (f[0].width, f[0].height) == (1, 2)));
        let merged = diff_c.merged.as_ref().expect("dpak 差分图应生成拼合预览 Content::merged");
        match &merged.body {
            Body::Image(f) => {
                assert_eq!((f[0].width, f[0].height), (2, 2));
                assert_eq!((&f[0].pixels[..4], &f[0].pixels[4..8]), (&[10, 20, 30, 255][..], &[200, 0, 0, 255][..]));
            }
            other => panic!("expected merged Body::Image, got {other:?}"),
        }
        // 带 .pos 的图同样生成 Content::merged。
        let pos_c = load(&find(&sub("fgimage"), "st01b.png"));
        assert!(matches!(&pos_c.body, Body::Image(f) if (f[0].width, f[0].height) == (1, 1)));
        assert!(matches!(pos_c.merged.as_ref().map(|m| &m.body), Some(Body::Image(f)) if (f[0].width, f[0].height) == (3, 3)));
        assert!(load(&Loc::Path(dir.join("raw.bin"))).info.contains('8'));
        // 不同存储里完整路径相同的不互相替换（patch.xp3>old.txt 不是 old.txt 的 update）。
        let old = load(&find(&data, "old.txt"));
        assert!(!old.notes.iter().any(|n| n.contains("update")), "{:?}", old.notes);
        // 剧本：文本、要翻译的文字、可以改。
        let script = sub("scenario").remove(0);
        let c = load(&script.loc);
        let Body::Text { lines, table, tree, .. } = &c.body else { panic!() };
        let tbl = table.as_ref().unwrap();
        assert_eq!(tbl.kind, vnab_core::browse::TableKind::Grid);
        assert_eq!(tbl.columns.len(), 4);
        assert!(tbl.rows.iter().any(|r| r.cells.get(1).map(String::as_str) == Some("name") && r.cells.get(2).map(String::as_str) == Some("綾")));
        assert!(tree.is_none(), "平铺 .ks 台词表不再生成重复伪结构树");
        let edit = c.edit.as_ref().unwrap();
        let text = lines.join("\n");
        g.rebuild(edit, &text, &s, &task).unwrap();
        let out = vnab_core::workplace::ARCHIVE_OUT.under(&dir.join("workplace")).join("data.xp3");
        // 界面里改的存进工作稿 scr\wk。
        assert!(edit.saved.starts_with(Text::Scr.wk().under(&dir.join("workplace"))));
        assert!(!out.exists(), "没改");
        g.rebuild(edit, &text.replace("地の文", "旁白"), &s, &task).unwrap();
        // 回封出来的封包能看，也不占着文件。
        let items = g.children(&Loc::Path(out.clone()), &s).unwrap();
        let sc = g.children(&find(&items, "scenario"), &s).unwrap().remove(0);
        assert!(matches!(&g.load(&sc.loc, &s, &task).unwrap().body, Body::Text { lines, .. } if lines.iter().any(|l| l.contains("旁白"))));
        g.rebuild(edit, &text.replace("地の文", "旁白二"), &s, &task).unwrap();
        // 工具：都是真命令。
        let mut e = EngineSettings::new();
        e.insert(SET_READ_ENCODING.into(), "932".into());
        e.insert(SET_WRITE_ENCODING.into(), "gbk".into());
        assert!(g.tools(&e).iter().any(|t| t.args == ["msg", "import", "--read", "cp932", "--encoding", "gbk"]));
        let heads: Vec<String> = g.item_tools(&script, &s).iter().map(|t| t.args[..2].join(" ")).collect();
        assert_eq!(heads, ["scr export", "msg export"]);
        for tool in g.item_tools(&script, &s) {
            run(dir, tool.args);
        }
        // 每类对象的右键三通道菜单：中英双语契约全量校验（无跨通道撞名、二进制/缺失占位合规、目标就是这一项）。
        std::fs::create_dir_all(dir.join("savedata")).unwrap();
        let save_path = dir.join("savedata").join("data0.kdt");
        std::fs::write(&save_path, crate::save::tests::sample("(const) [\r\n]")).unwrap();
        std::fs::write(dir.join("game.exe"), b"MZ\0\0").unwrap();
        let save =
            Item { name: "data0.kdt".into(), kind: ItemKind::File, size: 0, count: None, time: 0, loc: Loc::Path(save_path.clone()), tag: Tag::default() };
        let binary_exe = Item {
            name: "game.exe".into(),
            kind: ItemKind::File,
            size: 4,
            count: None,
            time: 0,
            loc: Loc::Path(dir.join("game.exe")),
            tag: Tag::media(vnab_core::browse::Media::Binary),
        };
        let mut missing_item =
            Item { name: "missing.ks".into(), kind: ItemKind::File, size: 0, count: None, time: 0, loc: script.loc.clone(), tag: Tag::default() };
        missing_item.tag.origin = Some(vnab_core::browse::Origin { label: "missing".into(), detail: "test".into(), missing: true });
        let save_dir =
            Item { name: "savedata".into(), kind: ItemKind::Dir, size: 0, count: None, time: 0, loc: Loc::Path(dir.join("savedata")), tag: Tag::default() };
        let vfs_dir = data_inside.iter().find(|i| i.name == "bgimage").unwrap().clone();
        let image = sub("bgimage").remove(0);
        let pimg_item = sub("fgimage").into_iter().find(|i| i.name == "ch_a.pimg").unwrap();
        let dpak_group = sub("evimage").into_iter().find(|i| i.name == "ev01.dpak").unwrap();
        let dpak_self = g.children(&dpak_group.loc, &s).unwrap().remove(0);
        let dref_item = sub("evimage").into_iter().find(|i| i.name == "ev01.dref").unwrap();
        let audio_item = sub("bgm").remove(0);
        let objects = [
            top[0].clone(),
            top[1].clone(),
            data.iter().find(|i| i.name == "bgimage").unwrap().clone(),
            vfs_dir.clone(),
            patch.clone(),
            script.clone(),
            image.clone(),
            pimg_item.clone(),
            dpak_group.clone(),
            dpak_self.clone(),
            dref_item.clone(),
            audio_item.clone(),
            save.clone(),
            save_dir.clone(),
            top[2].clone(),
            binary_exe.clone(),
            missing_item.clone(),
        ];
        for o in &objects {
            vnab_core::browse::check_item_menu_bilingual(o, || (g.item_tools(o, &s), g.export_actions(o, &s), g.import_actions(o, &s)))
                .unwrap_or_else(|e| panic!("{}: {e:#}", o.name));
        }
        let titles = |i: &Item| g.item_tools(i, &s).into_iter().map(|t| t.args).collect::<Vec<_>>();
        assert_eq!(titles(&top[0]).len(), 9, "{:?}", titles(&top[0]));
        assert!(g.item_tools(&top[0], &s).iter().any(|t| t.title == words::convert_png() && t.args == ["pic", "convert"]));
        assert!(titles(&objects[2]).iter().all(|a| a.contains(&"bgimage/".to_owned()) && a.iter().any(|x| x.ends_with("data.xp3"))));
        assert!(titles(&vfs_dir).iter().all(|a| a.contains(&"bgimage/".to_owned()) && a.iter().any(|x| x.ends_with("data.xp3"))));
        // 静态图由 ExportAction 负责 PNG 导出，不再在 item_tools 中重复 export_png。
        assert!(titles(&image).is_empty(), "{:?}", titles(&image));
        let img_ex = g.export_actions(&image, &s);
        assert_eq!(
            img_ex.iter().map(|a| (a.id.as_str(), a.produces)).collect::<Vec<_>>(),
            [(vnab_core::browse::action_id::EXPORT_EDITABLE, Produces::Png), (vnab_core::browse::action_id::EXPORT_RAW, Produces::Original),]
        );
        // 二进制 .exe 不暴露原始导出或通用替换；缺失占位三通道皆空。
        assert!(g.item_tools(&binary_exe, &s).is_empty() && g.export_actions(&binary_exe, &s).is_empty() && g.import_actions(&binary_exe, &s).is_empty());
        assert!(g.item_tools(&missing_item, &s).is_empty() && g.export_actions(&missing_item, &s).is_empty() && g.import_actions(&missing_item, &s).is_empty());
        // 散落存档替换写往 workplace\save\out。
        assert_eq!(titles(&save).len(), 2);
        let save_im = g.import_actions(&save, &s);
        assert_eq!(save_im.len(), 1);
        assert_eq!(save_im[0].label, words::replace_original());
        assert_eq!(save_im[0].note, words::into_save_out());
        g.write_item(&save.loc, vnab_core::browse::action_id::REPLACE_RAW, b"save-patched", &s, &task).unwrap();
        assert_eq!(std::fs::read(SAVE_OUT.under(&g.work()).join("savedata").join("data0.kdt")).unwrap(), b"save-patched");
        assert!(titles(&top[2]).is_empty());
        // 文件夹的工具只处理它里面的成员。
        for tool in g.item_tools(&vfs_dir, &s) {
            run(dir, tool.args);
        }
        let pic = PIC_PNG.under(&dir.join("workplace"));
        assert!(pic.join("data").join("bgimage").join("room.png.png").is_file() && !pic.join("data").join("fgimage").exists());
        assert!(g.analyze().len() > 2);
        assert!(!g.gallery(&s, &task).unwrap().unwrap().index().is_empty());
    }

    /// 菜单提问带上回答后都是能跑的命令。
    #[test]
    fn menu_asks_make_real_commands() {
        use vnab_core::engine::Ask;
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = make("menu");
        let g = KrkrGame::open(&t.0).unwrap();
        for e in crate::engine::KrkrEngine.menu().iter().filter(|e| !e.asks.is_empty()) {
            let mut args = e.args.clone();
            for a in &e.asks {
                match a {
                    Ask::Pick { source, multi, .. } => {
                        let c = g.menu_choices(source, &g.work()).unwrap();
                        args.extend(c.iter().take(if *multi { 2 } else { 1 }).map(|x| x.0.clone()));
                    }
                    Ask::YesNo { if_no, when_any, .. } => {
                        assert_eq!(g.menu_choices(when_any.as_deref().unwrap(), &g.work()).unwrap().len(), 1);
                        args.extend(if_no.iter().cloned());
                    }
                }
            }
            run(&t.0, args);
        }
        assert!(g.menu_choices("nothing", &g.work()).is_err());
    }

    /// 带任务打开：读封包索引一格一格地报（细节是封包名），最后写一行结果；取消了打开失败、认得出是取消。
    #[test]
    fn opening_reports_progress_and_can_be_cancelled() {
        use std::sync::{Arc, Mutex};
        use vnab_core::log::Record;
        use vnab_core::task::Sink;
        #[derive(Clone, Default)]
        struct Keep(Arc<Mutex<Vec<String>>>);
        impl Sink for Keep {
            fn stage(&self, title: &str, total: u64) {
                self.0.lock().unwrap().push(format!("stage {title} {total}"));
            }
            fn detail(&self, text: &str) {
                self.0.lock().unwrap().push(format!("detail {text}"));
            }
            fn record(&self, r: &Record) {
                if let Record::Line(l) = r {
                    self.0.lock().unwrap().push(format!("line {}", l.text));
                }
            }
        }
        let t = make("open-task");
        let keep = Keep::default();
        let task = Task::new(keep.clone());
        let g = KrkrGame::open_task(&t.0, &task).unwrap();
        let got = keep.0.lock().unwrap().clone();
        let n = g.game().archives.len();
        assert!(got.contains(&format!("stage {} {n}", tr!("读封包索引", "Reading archive indexes"))), "{got:?}");
        assert!(got.iter().any(|s| s.starts_with("detail ") && s.ends_with(".xp3")), "{got:?}");
        let last = got.last().unwrap();
        assert!(last.starts_with("line ") && last.contains(&vnab_core::log::count(n)), "{got:?}");
        assert!(g.background_title().is_none());
        // 取消：在第一个检查点停下，什么都不打开。
        let task = Task::silent();
        task.cancel();
        let e = KrkrGame::open_task(&t.0, &task).err().unwrap();
        assert!(vnab_core::task::is_cancelled(&e), "{e:#}");
    }

    fn minimal_moc3(size: f32) -> Vec<u8> {
        use vnab_model::live2d::raw::{Canvas, Column, Elem, Raw, TABLE, present, slot};
        let mut columns = vec![None; TABLE];
        for (n, col) in columns.iter_mut().enumerate().skip(2) {
            if present(1, n)
                && let Some(s) = slot(n)
            {
                *col = Some(match s.elem {
                    Elem::I32 | Elem::Bool | Elem::Enum(_) => Column::Int(Vec::new()),
                    Elem::F32 => Column::Float(Vec::new()),
                    Elem::Flags => Column::Byte(Vec::new()),
                    Elem::U16 => Column::Short(Vec::new()),
                    Elem::Id => Column::Ids(Vec::new()),
                    Elem::Runtime => Column::Runtime(0),
                });
            }
        }
        Raw { version: 1, big_endian: false, canvas: Canvas { pixels_per_unit: 100.0, origin: [0.0, 0.0], size: [size, size], flags: 0 }, columns }
            .write()
            .unwrap()
    }

    fn store_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut dir = Vec::new();
        for &(name, data) in files {
            let at = out.len() as u32;
            let mut crc = flate2::Crc::new();
            crc.update(data);
            let mut common = Vec::new();
            for v in [20u16, 0x0800, 0, 0, 0] {
                common.extend(v.to_le_bytes());
            }
            for v in [crc.sum(), data.len() as u32, data.len() as u32] {
                common.extend(v.to_le_bytes());
            }
            common.extend((name.len() as u16).to_le_bytes());
            common.extend(0u16.to_le_bytes());
            out.extend(b"PK\x03\x04");
            out.extend(&common);
            out.extend(name.as_bytes());
            out.extend(data);
            dir.extend(b"PK\x01\x02\x14\0");
            dir.extend(&common);
            dir.extend([0u8; 10]);
            dir.extend(at.to_le_bytes());
            dir.extend(name.as_bytes());
        }
        let cd_at = out.len() as u32;
        out.extend(&dir);
        out.extend(b"PK\x05\x06\0\0\0\0");
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((files.len() as u16).to_le_bytes());
        out.extend((dir.len() as u32).to_le_bytes());
        out.extend(cd_at.to_le_bytes());
        out.extend([0, 0]);
        out
    }

    /// `.l2d` 预览：合法模型包返回 `Body::Live2d`（含 `krkrlive2d.dll` 约定与导出目录），支持 `pic\new` 优先，纯贴图集回退 `Body::Info`。
    #[test]
    fn live2d_preview_body_localized_and_fallback() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = crate::samples::TempDir::new("browse-l2d");
        let model_json = br#"{"Version":3,"FileReferences":{"Moc":"m.moc3","Textures":[]}}"#;
        let orig_l2d = store_zip(&[("m.model3.json", model_json), ("m.moc3", &minimal_moc3(4.0))]);
        let loc_l2d = store_zip(&[("m.model3.json", model_json), ("m.moc3", &minimal_moc3(8.0))]);
        let tex_only = store_zip(&[("tex.png", b"dummy")]);
        let files: [(&str, &[u8], bool); 2] = [("l2d/ch.l2d", &orig_l2d, false), ("l2d/plain.l2d", &tex_only, false)];
        xp3::tests::create(&files, &crate::keys::Scheme::Plain, &t.0.join("data.xp3"));
        std::fs::write(t.0.join("loose.l2d"), &orig_l2d).unwrap();

        let g = KrkrGame::open(&t.0).unwrap();
        let s = EngineSettings::new();
        let task = Task::silent();
        let top = g.children(&Loc::Path(t.0.clone()), &s).unwrap();
        let data = g.children(&top[0].loc, &s).unwrap();
        let l2d_dir = g.children(&data.iter().find(|i| i.name == "l2d").unwrap().loc, &s).unwrap();
        // 包当文件夹列，展开后首项为包自身（KrkrLoc::Entry）。
        let ch_pkg = l2d_dir.iter().find(|i| i.name == "ch.l2d").unwrap();
        assert_eq!(ch_pkg.kind, ItemKind::Group);
        let ch_self = g.children(&ch_pkg.loc, &s).unwrap().remove(0);
        let c = g.load(&ch_self.loc, &s, &task).unwrap();
        match &c.body {
            Body::Live2d(l) => {
                assert_eq!(l.bytes.as_slice(), orig_l2d.as_slice());
                assert_eq!(l.mosaic_tag.as_deref(), Some("mosaic"));
                assert_eq!(l.mosaic_cell, crate::live2d::MOSAIC);
                assert!(!l.premultiplied);
                assert!(l.export_dir.as_ref().is_some_and(|p| p.ends_with(Path::new("l2d").join("ch.l2d"))));
            }
            other => panic!("expected Body::Live2d, got {other:?}"),
        }
        assert!(!c.notes.contains(&workplace::localized_note()));

        // pic\new 放入汉化后的 .l2d：预览优先读取并标出汉化说明。
        let pic_new = PIC_NEW.under(&g.work());
        let new_l2d = pic_new.join("data").join("l2d").join("ch.l2d");
        crate::fsx::write(&new_l2d, &loc_l2d).unwrap();
        let c_loc = g.load(&ch_self.loc, &s, &task).unwrap();
        assert!(c_loc.notes.contains(&workplace::localized_note()));
        match &c_loc.body {
            Body::Live2d(l) => assert_eq!(l.bytes.as_slice(), loc_l2d.as_slice()),
            other => panic!("expected localized Body::Live2d, got {other:?}"),
        }

        // 散文件 .l2d：同样返回 Body::Live2d，export_dir 为 None。
        let c_loose = g.load(&Loc::Path(t.0.join("loose.l2d")), &s, &task).unwrap();
        assert!(matches!(&c_loose.body, Body::Live2d(l) if l.export_dir.is_none() && l.mosaic_tag.as_deref() == Some("mosaic")));

        // 纯贴图集（无 model3.json）：回退 Body::Info 列清单。
        let plain_pkg = l2d_dir.iter().find(|i| i.name == "plain.l2d").unwrap();
        let plain_self = g.children(&plain_pkg.loc, &s).unwrap().remove(0);
        let c_plain = g.load(&plain_self.loc, &s, &task).unwrap();
        assert!(matches!(&c_plain.body, Body::Info(list) if list.iter().any(|x| x.contains("tex.png"))));
    }

    /// VFS update 成员的 member/shown 分离、VFS 目录导出包含 update 成员、%XX 成员编辑写回、`opened_line` 后台态与 `is_loose_save` 排除工作目录。
    #[test]
    fn vfs_update_escaped_edit_and_status_helpers() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = crate::samples::TempDir::new("browse-vfs-upd");
        let startup = b"Storages.addAutoPath(\"scenario/\");\nStorages.addAutoPath(\"patch.xp3>\");\n";
        let ks_old = "\u{FEFF}旧台词[p]\r\n".as_bytes();
        let ks_new = "\u{FEFF}新台词[p]\r\n".as_bytes();
        let ks_esc = "\u{FEFF}问号文件[p]\r\n".as_bytes();
        let d_files: [(&str, &[u8], bool); 3] = [("startup.tjs", startup, false), ("scenario/ep1.ks", ks_old, false), ("scenario/b?.ks", ks_esc, false)];
        let p_files: [(&str, &[u8], bool); 1] = [("ep1.ks", ks_new, false)];
        xp3::tests::create(&d_files, &crate::keys::Scheme::Plain, &t.0.join("data.xp3"));
        xp3::tests::create(&p_files, &crate::keys::Scheme::Plain, &t.0.join("patch.xp3"));

        let g = KrkrGame::open(&t.0).unwrap();
        let mut on = EngineSettings::new();
        on.insert(vnab_core::browse::VIRTUAL_PATHS.into(), true.into());
        let s = EngineSettings::new();
        let task = Task::silent();

        // VFS 下 `data.xp3/scenario/ep1.ks` 来自 `patch.xp3` 的 `ep1.ks`（update），member != shown；
        // patch.xp3 成员已完全吸收为 update，不再单独列在根下。
        let vfs = g.children(&Loc::Path(t.0.clone()), &on).unwrap();
        assert_eq!(names(&vfs), [("data.xp3", ItemKind::Archive)]);
        let data_items = g.children(&vfs[0].loc, &on).unwrap();
        let sc_dir = data_items.iter().find(|i| i.name == "scenario").unwrap().clone();
        let sc_items = g.children(&sc_dir.loc, &on).unwrap();
        let ep1 = sc_items.iter().find(|i| i.name == "ep1.ks").unwrap();
        assert_eq!(ep1.tag.origin.as_ref().map(|o| o.label.as_str()), Some("update"));
        // update 文本 / 脚本加载自带行级差异（相对被替换原版 data.xp3）。
        let ep1_c = g.load(&ep1.loc, &s, &task).unwrap();
        let diff = ep1_c.diff.as_ref().expect("update 文本应带行级差异 Content::diff");
        assert_eq!(diff.base, "data.xp3");
        assert_eq!(diff.hunks.len(), 1);
        assert_eq!(diff.hunks[0].old_lines, vec!["旧台词[p]"]);
        assert_eq!(diff.hunks[0].new_len, 1);
        match ep1.loc.engine::<tree::KrkrLoc>() {
            Some(tree::KrkrLoc::Entry { member, shown, .. }) => {
                assert_eq!(member, "ep1.ks");
                assert_eq!(shown, "scenario/ep1.ks");
            }
            _ => panic!("expected Entry"),
        }
        // 单项右键工具的 --only 使用真实 member 名 `ep1.ks`，而非虚拟路径。
        let ep1_tools = g.item_tools(ep1, &s);
        assert!(ep1_tools.iter().all(|t| t.args.windows(2).any(|w| w == ["--only", "ep1.ks"])), "{ep1_tools:?}");
        // VFS 目录右键工具导出时，live=true 按虚拟路径前缀匹配，必须导出 patch.xp3 里的 update 成员 `ep1.ks`！
        let scr_export_tool = g.item_tools(&sc_dir, &s).into_iter().find(|t| t.args.starts_with(&["scr".into(), "export".into()])).unwrap();
        run(&t.0, scr_export_tool.args);
        let patch_txt = Text::Scr.txt().under(&t.0.join("workplace")).join("patch").join("ep1.ks.txt");
        assert!(patch_txt.is_file(), "VFS 目录导出必须包含 patch.xp3 的 update 成员");
        assert!(std::fs::read_to_string(&patch_txt).unwrap().contains("新台词"));

        // 含 `?` 转义（%3F）的成员在 GUI 中编辑并回封不报错。
        let esc = sc_items.iter().find(|i| i.name == "b?.ks").unwrap();
        let c = g.load(&esc.loc, &s, &task).unwrap();
        let edit = c.edit.as_ref().unwrap();
        assert!(edit.saved.to_string_lossy().contains("b%3F.ks.txt"), "{:?}", edit.saved);
        g.rebuild(edit, "已修改[p]", &s, &task).unwrap();
        let found = [crate::keys::Found { scheme: crate::keys::Scheme::Plain, from: String::new() }];
        let out_arc = xp3::Archive::open(&vnab_core::workplace::ARCHIVE_OUT.under(&t.0.join("workplace")).join("data.xp3"), &found).unwrap();
        assert!(String::from_utf8(out_arc.read(out_arc.find("scenario/b?.ks").unwrap()).unwrap()).unwrap().contains("已修改"));

        // is_loose_save 排除工作目录内的同名存档。
        let work_save = t.0.join("workplace").join("data0.kdt");
        crate::fsx::write(&work_save, &crate::save::tests::sample("(const) [\r\n]")).unwrap();
        assert!(!is_loose_save(&g.game(), &work_save));

        // opened_line：Hxv4 始终采用精简紧凑版（带 Hash 还原计数，不含多余缓存后缀）。
        let mut fake = game::Game::open(Some(t.0.clone()), None).unwrap();
        let mut arc = (*fake.archives[0]).clone();
        arc.mark_hxv4_for_test();
        arc.entries[0].bindings.push(crate::hxv4::Binding { directory: [1; 8], file: [2; 32], key: 0, open: false });
        fake.archives[0] = Arc::new(arc);
        fake.names_recovered = true;
        let rec_line = opened_line(&fake);
        assert!(rec_line.text.contains("Hxv4") && rec_line.text.contains("0 / 1"), "{}", rec_line.text);
        assert!(!rec_line.text.contains("名字缓存") && !rec_line.text.contains("name cache"), "{}", rec_line.text);
        fake.names_recovered = false;
        let cached_line = opened_line(&fake);
        assert_eq!(rec_line.text, cached_line.text);

        // analysis() 输出结构化顶栏/概览元数据，不含“依据：”与冗余叠词。
        let raw = crate::cmd::analysis(&fake);
        assert!(raw.iter().all(|(_, v)| !v.contains("依据：") && !v.contains("based on:")), "{raw:?}");
        let (meta, grp) = vnab_core::log::overview::parse("KiriKiri", raw);
        assert!(meta.badge.as_deref().is_some_and(|b| b.starts_with("KiriKiri Z")), "{meta:?}");
        assert!(meta.tip.as_deref().is_some_and(|t| t.contains("KiriKiri Z")), "{meta:?}");
        assert_eq!(grp.head.text, "KiriKiri Z");
    }

    /// 构造带 1 个参数（`ParamAngleX`）和 1 个部件（`PartBody`）的最小合法 `.moc3`，用于 `save_live2d` 与独立 `.moc3` 往返测试。
    fn moc3_with_param_and_part() -> Vec<u8> {
        use vnab_model::live2d::raw::{Canvas, Column, Elem, Raw, TABLE, present, slot};
        let mut columns = vec![None; TABLE];
        for (n, col) in columns.iter_mut().enumerate().skip(2) {
            if present(1, n)
                && let Some(s) = slot(n)
            {
                *col = Some(match s.elem {
                    Elem::I32 | Elem::Bool | Elem::Enum(_) => Column::Int(Vec::new()),
                    Elem::F32 => Column::Float(Vec::new()),
                    Elem::Flags => Column::Byte(Vec::new()),
                    Elem::U16 => Column::Short(Vec::new()),
                    Elem::Id => Column::Ids(Vec::new()),
                    Elem::Runtime => Column::Runtime(0),
                });
            }
        }
        // 1 个 keyform_binding (group 12: begin=0, count=0 -> 1 keyform)
        columns[73] = Some(Column::Int(vec![0]));
        columns[74] = Some(Column::Int(vec![0]));
        // 1 个 part (group 0: slots 2..=9) + 1 个 part_keyform (group 6: slot 58)
        columns[2] = Some(Column::Runtime(1));
        columns[3] = Some(Column::Ids(vec!["PartBody".into()]));
        columns[4] = Some(Column::Int(vec![0])); // keyform_binding = 0
        columns[5] = Some(Column::Int(vec![0])); // keyform_begin = 0
        columns[6] = Some(Column::Int(vec![1])); // keyform_count = 1
        columns[7] = Some(Column::Int(vec![1])); // visible = 1
        columns[8] = Some(Column::Int(vec![1])); // enabled = 1
        columns[9] = Some(Column::Int(vec![-1])); // parent_part = -1
        columns[58] = Some(Column::Float(vec![0.0])); // part_keyform draw_order
        // 1 个 parameter (group 5: slots 49..=57)
        columns[49] = Some(Column::Runtime(1));
        columns[50] = Some(Column::Ids(vec!["ParamAngleX".into()]));
        columns[51] = Some(Column::Float(vec![30.0])); // max
        columns[52] = Some(Column::Float(vec![-30.0])); // min
        columns[53] = Some(Column::Float(vec![0.0])); // default
        columns[54] = Some(Column::Int(vec![0])); // repeat
        columns[55] = Some(Column::Int(vec![2])); // decimal_places
        columns[56] = Some(Column::Int(vec![0])); // binding_begin
        columns[57] = Some(Column::Int(vec![0])); // binding_count
        let raw = Raw { version: 1, big_endian: false, canvas: Canvas { pixels_per_unit: 100.0, origin: [0.0, 0.0], size: [4.0, 4.0], flags: 0 }, columns };
        vnab_model::live2d::moc3::Moc3::from_raw(&raw).unwrap();
        raw.write().unwrap()
    }

    /// ABI 9 完整闭环：`.pimg`（`editable` / `psd` / `save_layers`）、`.dpak`（`editable` / `diff_merged` / `import_diff`）、
    /// `.l2d` 与独立 `.moc3`（`project` / `import_project` / `save_live2d` / `import_moc3`）、静态图（`replace_image`）、
    /// 封包 `add_member` / `delete_member`、散文件 `replace_raw` 写至 `archive\out`、以及 `has()` / `member_tools()` 修复。
    #[test]
    fn abi9_export_import_write_and_member_tools_complete() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = make("abi9");
        let model_json = br#"{"Version":3,"FileReferences":{"Moc":"m.moc3","Textures":[]}}"#;
        let moc_bytes = moc3_with_param_and_part();
        let tiny_png = crate::images::to_png(&crate::images::Image { width: 1, height: 1, rgba: vec![255, 0, 0, 255] }).unwrap();
        let l2d_bytes = store_zip(&[("m.model3.json", model_json), ("m.moc3", &moc_bytes), ("tex/t0.png", &tiny_png)]);
        // 往 patch.xp3 塞入 .l2d、独立 .moc3、以及非 .scn 扩展名的剧本 PSB（data.psb）
        let scn_psb = crate::psb::Psb::new(2, crate::psb::Value::Dict(vec![("scenes".into(), crate::psb::Value::List(vec![]))])).build().unwrap();
        let extra_files: [(&str, &[u8], bool); 3] =
            [("l2d/hero.l2d", &l2d_bytes, false), ("l2d/solo.moc3", &moc_bytes, false), ("scn/non_scn.psb", &scn_psb, false)];
        xp3::tests::create(&extra_files, &crate::keys::Scheme::Plain, &t.0.join("extra.xp3"));
        std::fs::write(t.0.join("loose.txt"), b"loose-orig").unwrap();

        let g = KrkrGame::open(&t.0).unwrap();
        let s = EngineSettings::new();
        let task = Task::silent();
        let export_root = t.0.join("workplace").join("abi9_tmp");

        // 1) has() 覆盖新增扩展名
        let h = has(["a.dpak", "b.mtn", "c.asd", "d.pos", "e.sli", "f.json", "g.jpeg", "h.ico", "i.cur", "j.ktx", "k.moc3"].into_iter());
        assert!(h.scripts && h.pictures && h.models);

        // 2) 非 .scn 剧本 PSB 暴露 msg export（双行文本）
        let top = g.children(&Loc::Path(t.0.clone()), &s).unwrap();
        let extra_item = top.iter().find(|i| i.name == "extra.xp3").unwrap().clone();
        let extra_kids = g.children(&extra_item.loc, &s).unwrap();
        let scn_dir = extra_kids.iter().find(|i| i.name == "scn").unwrap();
        let non_scn = g.children(&scn_dir.loc, &s).unwrap().remove(0);
        let non_scn_tools = g.item_tools(&non_scn, &s);
        assert!(non_scn_tools.iter().any(|t| t.args.starts_with(&["msg".into(), "export".into()])), "{non_scn_tools:?}");

        // 3) .pimg：export_actions 包含 editable / psd / raw；write_item("save_layers") 实时写回并增量回封
        let data_item = top.iter().find(|i| i.name == "data.xp3").unwrap().clone();
        let data_kids = g.children(&data_item.loc, &s).unwrap();
        let fg_dir = data_kids.iter().find(|i| i.name == "fgimage").unwrap();
        let ch_a = g.children(&fg_dir.loc, &s).unwrap().into_iter().find(|i| i.name == "ch_a.pimg").unwrap();
        let ex_ids: Vec<String> = g.export_actions(&ch_a, &s).into_iter().map(|a| a.id).collect();
        assert_eq!(ex_ids, ["editable", "psd", "raw"]);
        let im_ids: Vec<String> = g.import_actions(&ch_a, &s).into_iter().map(|a| a.id).collect();
        assert_eq!(im_ids, ["import_layers", "import_psd", "replace_raw", "delete_member"]);
        let pimg_dir = export_root.join("pimg_layers");
        g.export_item(&ch_a.loc, "editable", &pimg_dir, &s, &task).unwrap();
        assert!(pimg_dir.join(crate::pimg_io::LAYERS_TOML).is_file());
        let pimg_psd = export_root.join("ch_a.psd");
        g.export_item(&ch_a.loc, "psd", &pimg_psd, &s, &task).unwrap();
        assert!(pimg_psd.is_file());
        g.write_item(&ch_a.loc, "save_layers", b"[[layer]]\nindex = 1\nopacity = 123\nleft = 7\n", &s, &task).unwrap();
        let found_data = [crate::keys::Found { scheme: crate::keys::Scheme::Byte { shift: 3 }, from: String::new() }];
        let out_data = vnab_core::workplace::ARCHIVE_OUT.under(&g.work()).join("data.xp3");
        {
            let a = xp3::Archive::open(&out_data, &found_data).unwrap();
            let psb = crate::psb::Psb::parse(&a.read(a.find("fgimage/ch_a.pimg").unwrap()).unwrap()).unwrap();
            let p = crate::pimg::Pimg::parse(&psb).unwrap();
            assert_eq!((p.layers[1].opacity, p.layers[1].left), (123, 7));
        }

        // 4) .dpak：Group 节点不含 raw（防止容器违规），展开后的自身 File 节点含 editable / diff_merged / raw
        let ev_dir = data_kids.iter().find(|i| i.name == "evimage").unwrap();
        let ev_dpak = g.children(&ev_dir.loc, &s).unwrap().into_iter().find(|i| i.name == "ev01.dpak").unwrap();
        let dpak_ex: Vec<String> = g.export_actions(&ev_dpak, &s).into_iter().map(|a| a.id).collect();
        assert_eq!(dpak_ex, ["editable", "diff_merged"]);
        let ev_dpak_self = g.children(&ev_dpak.loc, &s).unwrap().remove(0);
        assert_eq!(g.export_actions(&ev_dpak_self, &s).into_iter().map(|a| a.id).collect::<Vec<_>>(), ["editable", "diff_merged", "raw"]);
        let dpak_dir = export_root.join("dpak_cut");
        g.export_item(&ev_dpak.loc, "editable", &dpak_dir, &s, &task).unwrap();
        assert!(dpak_dir.join(crate::pimg_io::DIFF_TOML).is_file());

        // 5) .l2d：Group 节点不含 raw、展开后自身 File 节点含 project + raw、包内子目录不继承整包工具；model_flow 归入 Export 组；独立 .moc3 含 editable / raw
        let l2d_dir = extra_kids.iter().find(|i| i.name == "l2d").unwrap();
        let l2d_kids = g.children(&l2d_dir.loc, &s).unwrap();
        let hero_pkg = l2d_kids.iter().find(|i| i.name == "hero.l2d").unwrap();
        let solo_moc = l2d_kids.iter().find(|i| i.name == "solo.moc3").unwrap();
        assert_eq!(g.export_actions(hero_pkg, &s).into_iter().map(|a| a.id).collect::<Vec<_>>(), ["project"]);
        let hero_children = g.children(&hero_pkg.loc, &s).unwrap();
        let hero_self = &hero_children[0];
        let hero_tex_dir = hero_children.iter().find(|i| i.name == "tex").unwrap();
        assert_eq!(g.export_actions(hero_self, &s).into_iter().map(|a| a.id).collect::<Vec<_>>(), ["project", "raw"]);
        assert!(g.item_tools(hero_tex_dir, &s).is_empty() && g.export_actions(hero_tex_dir, &s).is_empty() && g.import_actions(hero_tex_dir, &s).is_empty());
        let hero_tools = g.item_tools(hero_pkg, &s);
        assert!(hero_tools.iter().all(|t| t.title != words::export_png()));
        let flow_tool = hero_tools.iter().find(|t| t.title == words::model_flow()).unwrap();
        assert_eq!(flow_tool.section, vnab_core::browse::Section::Export);
        let info_tool = hero_tools.iter().find(|t| t.title == words::model_info()).unwrap();
        assert_eq!((info_tool.section, info_tool.produces), (vnab_core::browse::Section::Info, Produces::Other));
        assert_eq!(g.export_actions(solo_moc, &s).into_iter().map(|a| a.id).collect::<Vec<_>>(), ["editable", "raw"]);
        for it in [&ch_a, &ev_dpak, &ev_dpak_self, hero_pkg, hero_self, hero_tex_dir, solo_moc, &non_scn, &extra_item] {
            vnab_core::browse::check_item_menu_bilingual(it, || (g.item_tools(it, &s), g.export_actions(it, &s), g.import_actions(it, &s)))
                .unwrap_or_else(|e| panic!("{}: {e:#}", it.name));
        }
        let proj_dir = export_root.join("hero_proj");
        g.export_item(&hero_pkg.loc, "project", &proj_dir, &s, &task).unwrap();
        assert!(proj_dir.join("m.moc3.toml").is_file());
        g.write_item(&hero_pkg.loc, "save_live2d", b"[params]\n\"ParamAngleX\" = 12.5\n\n[parts]\n\"PartBody\" = 0.0\n", &s, &task).unwrap();
        let out_extra = vnab_core::workplace::ARCHIVE_OUT.under(&g.work()).join("extra.xp3");
        let found_plain = [crate::keys::Found { scheme: crate::keys::Scheme::Plain, from: String::new() }];
        {
            let a = xp3::Archive::open(&out_extra, &found_plain).unwrap();
            let pkg = vnab_model::live2d::package::Package::open(a.read(a.find("l2d/hero.l2d").unwrap()).unwrap()).unwrap();
            let moc = vnab_model::live2d::moc3::Moc3::parse(&pkg.read("m.moc3").unwrap()).unwrap();
            assert_eq!(moc.parameters.default[0], 12.5);
            assert_eq!(moc.parts.visible[0], 0);
        }
        // 独立 .moc3 TOML 导出、改值、导入回封（增量保留 hero.l2d 的修改！）
        let moc_toml = export_root.join("solo.moc3.toml");
        g.export_item(&solo_moc.loc, "editable", &moc_toml, &s, &task).unwrap();
        let edited_toml = std::fs::read_to_string(&moc_toml).unwrap().replacen("max = 30.0", "max = 45.0", 1);
        std::fs::write(&moc_toml, edited_toml).unwrap();
        g.import_item(&solo_moc.loc, "import_moc3", Some(&moc_toml), &s, &task).unwrap();
        {
            let a = xp3::Archive::open(&out_extra, &found_plain).unwrap();
            let solo = vnab_model::live2d::moc3::Moc3::parse(&a.read(a.find("l2d/solo.moc3").unwrap()).unwrap()).unwrap();
            assert_eq!(solo.parameters.max[0], 45.0);
            let pkg = vnab_model::live2d::package::Package::open(a.read(a.find("l2d/hero.l2d").unwrap()).unwrap()).unwrap();
            let moc = vnab_model::live2d::moc3::Moc3::parse(&pkg.read("m.moc3").unwrap()).unwrap();
            assert_eq!(moc.parameters.default[0], 12.5);
        }

        // 6) 封包 add_member + 成员 delete_member（增量叠加）
        assert_eq!(g.import_actions(&extra_item, &s).into_iter().map(|a| a.id).collect::<Vec<_>>(), ["add_member"]);
        let add_file = export_root.join("readme.txt");
        crate::fsx::write(&add_file, b"brand-new").unwrap();
        g.import_item(&extra_item.loc, "add_member", Some(&add_file), &s, &task).unwrap();
        g.import_item(&non_scn.loc, "delete_member", None, &s, &task).unwrap();
        {
            let a = xp3::Archive::open(&out_extra, &found_plain).unwrap();
            assert_eq!(a.read(a.find("readme.txt").unwrap()).unwrap(), b"brand-new");
            assert!(a.find("scn/non_scn.psb").is_none());
        }

        // 7) 游戏根目录散文件 write_item("replace_raw") 写至 workplace\archive\out\<rel>，游戏根目录原文件保持只读不变。
        let loose_loc = Loc::Path(t.0.join("loose.txt"));
        g.write_item(&loose_loc, "replace_raw", b"loose-patched", &s, &task).unwrap();
        assert_eq!(std::fs::read(t.0.join("loose.txt")).unwrap(), b"loose-orig");
        assert_eq!(std::fs::read(vnab_core::workplace::ARCHIVE_OUT.under(&g.work()).join("loose.txt")).unwrap(), b"loose-patched");
    }

    /// GUI 预览与回编 TJS2 字节码：主文本为 TJS 源码、次级表为 TJS2 反汇编，编辑源码后“保存并回编”编译回 `TJS2100\0`。
    #[test]
    fn tjs2_browse_source_first_and_gui_rebuild() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = crate::samples::TempDir::new("browse-tjs2-src");
        let bc = crate::tjs::compile::compile_source("var label = \"orig_val\";\n", "system/cfg.tjs").unwrap();
        xp3::tests::create(&[("system/cfg.tjs", &bc, false)], &crate::keys::Scheme::Plain, &t.0.join("data.xp3"));

        let g = KrkrGame::open(&t.0).unwrap();
        let s = EngineSettings::new();
        let task = Task::silent();
        let top = g.children(&Loc::Path(t.0.clone()), &s).unwrap();
        let data = g.children(&top[0].loc, &s).unwrap();
        let sys = g.children(&data.iter().find(|i| i.name == "system").unwrap().loc, &s).unwrap();
        let cfg = sys.iter().find(|i| i.name == "cfg.tjs").unwrap();

        let content = g.load(&cfg.loc, &s, &task).unwrap();
        let Body::Text { lines, table, .. } = &content.body else { panic!("expected Body::Text") };
        let joined = lines.join("\n");
        assert!(joined.contains("\"orig_val\"") && !joined.starts_with(".tjs2 "), "{joined}");
        let disasm_table = table.as_ref().expect("TJS2 bytecode should include secondary disassembly table");
        assert_eq!(disasm_table.columns, vec![tr!("TJS2 反汇编", "TJS2 disassembly").to_owned()]);
        assert!(disasm_table.rows.iter().any(|r| r.cells.iter().any(|c| c.contains(".tjs2 "))));

        let edit = content.edit.as_ref().unwrap();
        // 未改动不回封。
        g.rebuild(edit, &joined, &s, &task).unwrap();
        let out = vnab_core::workplace::ARCHIVE_OUT.under(&g.work()).join("data.xp3");
        assert!(!out.exists());

        // 编辑源码后回编为合法 TJS2 字节码并写入 archive\out。
        g.rebuild(edit, &joined.replace("\"orig_val\"", "\"patched_val\""), &s, &task).unwrap();
        assert!(out.is_file());
        let found = [crate::keys::Found { scheme: crate::keys::Scheme::Plain, from: String::new() }];
        let out_arc = xp3::Archive::open(&out, &found).unwrap();
        let rebuilt_bc = out_arc.read(out_arc.find("system/cfg.tjs").unwrap()).unwrap();
        assert!(crate::tjs2::is_tjs2(&rebuilt_bc));
        assert!(crate::tjs::decompile::source(&rebuilt_bc).unwrap().contains("\"patched_val\""));
    }
}
