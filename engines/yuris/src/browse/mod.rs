//! 资源浏览后端：目录 → YPF 封包 → 封包里的目录和成员；顶栏的“虚拟路径”开着时，游戏目录就是全部封包合并、
//! 换上 `update*` 里的 update 之后引擎看到的那棵树（连同 exe 硬编码的文件）。
//! 预览、工具菜单、修改后保存并回封。实现 [`vnab_core::engine::Game`]。

pub mod content;
pub(crate) mod loose;
mod rar;
pub mod tree;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use vnab_core::Task;
use vnab_core::browse::{
    Content, Edit, EngineSettings, ExportAction, ImportAction, Item, ItemKind, Loc, Media, Produces, SettingField, Tag, Tool, action_id, setting_str,
    virtual_paths, words,
};
use vnab_core::encoding::Codepage;
use vnab_core::engine::{Engine, Gallery, Game};
use vnab_core::workplace::{ARCHIVE_OUT, ARCHIVE_UNPACK, CFG_OUT, Dir, PIC_FIX_FINISH, PIC_NEW, PIC_PNG, SAVE_OUT, Text};

use crate::game::{self, KeyOverride, ext_of, stem};
use crate::ops::{self, Kind};
use crate::ypf::Archive;
use tree::{ArcRef, YurisLoc, media_of};

/// 全局读取编码（GUI 设置给每个引擎的同一项；空 = 自动）。
pub const SET_READ_ENCODING: &str = "read_encoding";
/// 全局写入编码（空 = 默认：按文本里 `.encoding` 写的）。
pub const SET_WRITE_ENCODING: &str = "write_encoding";

/// 引擎专有设置卡片（不提供按引擎的可选设置；全局设置由宿主统一管理，特殊参数走命令行）。
pub fn settings() -> Vec<SettingField> {
    Vec::new()
}

fn load_options(s: &EngineSettings) -> Result<content::Options> {
    Ok(content::Options { read: codepage(s, SET_READ_ENCODING)? })
}

/// 设置里的编码（空 = 默认；认不出的名字报错）。
fn codepage(s: &EngineSettings, key: &str) -> Result<Option<Codepage>> {
    let v = setting_str(s, key, "");
    if v.is_empty() || v.eq_ignore_ascii_case("auto") { Ok(None) } else { Codepage::parse(v).map(Some) }
}

/// 传给命令行的编码：认得的写规范名，认不出的照写（命令会报错）。
fn codepage_arg(s: &EngineSettings, key: &str) -> Option<String> {
    match codepage(s, key) {
        Ok(cp) => cp.map(|c| c.name().to_owned()),
        Err(_) => Some(setting_str(s, key, "").to_owned()),
    }
}

fn mtime(meta: &std::fs::Metadata) -> i64 {
    meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// 一个打开的 YU-RIS 游戏。
pub struct YurisGame {
    pub game: Arc<game::Game>,
}

impl YurisGame {
    pub fn open(root: &Path) -> Result<Self> {
        Ok(Self { game: Arc::new(game::Game::open(Some(root.to_path_buf()), None)?) })
    }

    /// 带任务打开（界面）：读封包索引、读 exe 报进度，能取消；最后写一行结果（封包数、成员数、update 项数、用时）。
    pub fn open_task(root: &Path, task: &Task) -> Result<Self> {
        let started = std::time::Instant::now();
        let game = game::Game::open_task(Some(root.to_path_buf()), None, None, task)?;
        for warn in &game.engines().warnings {
            task.put(vnab_core::log::Line::warn(vnab_core::log::Cat::Read, warn.clone()));
        }
        if let Ok(src) = game.sources(None)
            && let Some(warn) = &src.fallback_warning
        {
            task.put(vnab_core::log::Line::warn(vnab_core::log::Cat::Read, warn.clone()));
        }
        let (members, updated) = crate::cmd::archive_counts(&game);
        let base = format!("{} · {}", crate::cmd::qty(game.assets.archives.len(), "封包", "archives"), crate::cmd::qty(members, "成员", "members"));
        let text = if updated > 0 { trf!("{base}（{}）", "{base} ({})", crate::cmd::qty(updated, "update", "updates")) } else { base };
        task.put(vnab_core::log::Line::ok(vnab_core::log::Cat::Read, text).value(vnab_core::log::secs(started.elapsed().as_secs_f64())));
        Ok(Self { game: Arc::new(game) })
    }

    /// 封包：游戏自己的用已经打开的那份，别处的（如 archive\out）用到时才打开。
    fn arc(&self, path: &Path) -> ArcRef {
        let kept = self.game.index_of(path).and_then(|i| self.game.assets.archives.get(i).cloned());
        ArcRef { path: path.to_path_buf(), root: self.game.root.clone(), kept }
    }

    fn list_dir(&self, p: &Path, hide_merged: bool) -> Result<Vec<Item>> {
        let mut items = Vec::new();
        for e in std::fs::read_dir(p).with_context(|| trf!("无法读取 {}", "Cannot read {}", p.display()))? {
            let e = e.with_context(|| p.display().to_string())?;
            let meta = e.metadata().with_context(|| e.path().display().to_string())?;
            let (path, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
            if hide_merged && meta.is_file() && self.game.index_of(&path).is_some() {
                continue;
            }
            let (kind, media) = if meta.is_dir() { (ItemKind::Dir, Media::Unknown) } else { tree::disk_file_type(&path, &name)? };
            let tag = if kind == ItemKind::File { Tag::media(media) } else { Tag::default() };
            items.push(Item { name, kind, size: if meta.is_dir() { 0 } else { meta.len() }, count: None, time: mtime(&meta), loc: Loc::Path(path), tag });
        }
        items.sort_by_cached_key(|a| (a.kind != ItemKind::Dir, a.name.to_lowercase()));
        Ok(items)
    }
}

impl Game for YurisGame {
    fn engine(&self) -> &'static dyn Engine {
        &crate::engine::YurisEngine
    }

    fn root(&self) -> &Path {
        &self.game.root
    }

    fn work(&self) -> PathBuf {
        self.game.work.clone()
    }

    fn children(&self, loc: &Loc, settings: &EngineSettings) -> Result<Vec<Item>> {
        match loc {
            // 虚拟路径开着：游戏目录就是合并后的树；进入其下磁盘子目录（如 pac/ 含非封包散文件时）隐藏已合并封包避免重复。
            Loc::Path(p) if *p == self.game.root && virtual_paths(settings) => tree::vfs_items(&self.game, ""),
            Loc::Path(p) if p.is_dir() => self.list_dir(p, virtual_paths(settings) && !p.starts_with(&self.game.work)),
            Loc::Path(p) if game::is_archive(p)? => tree::archive_items(&self.game, &self.arc(p), ""),
            Loc::Path(_) => Ok(Vec::new()),
            Loc::Engine(_) => match loc.engine::<YurisLoc>() {
                Some(YurisLoc::Dir { arc, dir }) => tree::archive_items(&self.game, arc, dir),
                Some(YurisLoc::Vfs { game, dir }) => tree::vfs_items(game, dir),
                _ => Ok(Vec::new()),
            },
        }
    }

    fn is_archive(&self, path: &Path) -> bool {
        // 只决定界面上怎么显示；打开时再报错。
        game::is_archive(path).unwrap_or(false)
    }

    fn load(&self, loc: &Loc, settings: &EngineSettings, task: &Task) -> Result<Content> {
        task.check()?;
        let standalone = self.game.assets.archive_only();
        if (standalone || self.game.assets.config_version == crate::version::Version::MEDIA_ONLY || matches!(loc, Loc::Path(p) if game::update_rank(p) != 0))
            && let Some(info) = loose::archive_info(&self.game.root, loc, standalone)?
        {
            return Ok(info);
        }
        content::load(&self.game, loc, load_options(settings)?, task)
    }

    /// 搜得到的文字：反汇编（连同资源出处）、数据表文本、存档和设置文件的文本、文本文件；十六进制的预览不算（宿主自己搜字节）。
    fn search_text(&self, item: &Item, settings: &EngineSettings, task: &Task) -> Result<Option<Vec<String>>> {
        if matches!(item.tag.media, Media::Image | Media::Audio | Media::Video | Media::Binary) {
            return Ok(None);
        }
        content::searchable(&self.game, &item.loc, load_options(settings)?, task)
    }

    fn tools(&self, settings: &EngineSettings) -> Vec<Tool> {
        tools(&self.game, settings)
    }

    fn item_tools(&self, item: &Item, settings: &EngineSettings) -> Vec<Tool> {
        item_tools(&self.game, item, settings)
    }

    fn menu_choices(&self, source: &str, _work: &Path) -> Result<Vec<(String, String)>> {
        crate::cmd::menu_choices(&self.game, source)
    }

    fn analyze(&self) -> Vec<(String, String)> {
        crate::cmd::overview(&self.game)
    }

    /// 先完成解析、校验与汇编，再原子写入工作稿（`wk`）并按写回命令落盘，避免无效编辑污染工作稿。
    fn rebuild(&self, edit: &Edit, text: &str, settings: &EngineSettings, task: &Task) -> Result<String> {
        let g = &self.game;
        let shown = |p: &Path| vnab_core::log::path(p, &crate::cmd::bases(g));
        if let Some(p) = content::edit_save(&edit.kind) {
            let (n, out, bytes) = crate::cmd::sav::plan_one(g, &p, Some(text), task)?;
            crate::fsx::write(&edit.saved, text.as_bytes())?;
            if let Some(bytes) = bytes {
                crate::fsx::write(&out, &bytes)?;
            }
            let what = if vnab_core::i18n::zh() { format!("修改 {} 处", vnab_core::log::count(n)) } else { vnab_core::log::items(n, "处", "changes") };
            return Ok(match n {
                0 => tr!("和原存档相同，不用压回", "Identical to the original save; nothing to encode").to_owned(),
                _ => format!("{what} → {}", shown(&out)),
            });
        }
        if let Some(p) = content::edit_config(&edit.kind) {
            let (changed, out, bytes) = crate::cmd::cfg::plan_one(g, &p, Some(text), task)?;
            crate::fsx::write(&edit.saved, text.as_bytes())?;
            if let Some(bytes) = bytes {
                crate::fsx::write(&out, &bytes)?;
            }
            return Ok(match changed {
                false => tr!("和原设置文件相同，不用写", "Identical to the original configuration file; nothing to write").to_owned(),
                true => format!("→ {}", shown(&out)),
            });
        }
        if let Some(p) = content::edit_loose_script(&edit.kind) {
            let write = codepage(settings, SET_WRITE_ENCODING)?;
            let orig = crate::fsx::read(&p)?;
            let fname = game::file_name(&p);
            let vpath = format!("ysbin\\{fname}");
            let rebuilt = if crate::script::is_ystb(&orig) {
                let read = crate::asm::encoding_of(text)?;
                let scripts = g.scripts_with_task(Some(read), &KeyOverride::Default, task)?;
                let mut r = ops::Rebuilt::default();
                r.text(&vpath, &orig, text, &scripts, write)?;
                r.convert(&scripts, write)?;
                r.done.remove(&vpath).context(tr!("散落脚本回编失败", "failed to rebuild loose script"))?
            } else {
                crate::tables::Table::compile(text, write)?
            };
            crate::fsx::write(&edit.saved, text.as_bytes())?;
            if rebuilt == orig {
                return Ok(tr!("和原文件相同，不用写出", "Identical to the original file; nothing to write").to_owned());
            }
            let out = g.at(ARCHIVE_OUT).join("_loose").join(&fname);
            crate::fsx::write(&out, &rebuilt)?;
            return Ok(format!("→ {}", shown(&out)));
        }
        let Some(p) = content::edit_archive(&edit.kind) else {
            crate::fsx::write(&edit.saved, text.as_bytes())?;
            return Ok(format!("→ {}", shown(&edit.saved)));
        };
        let write = codepage(settings, SET_WRITE_ENCODING)?;
        let arc = g.index_of(&p).with_context(|| trf!("游戏里没有封包 {}", "no archive {} in the game", p.display()))?;
        let Some((plan, failed)) = crate::cmd::plan_scripts_with(g, arc, write, &KeyOverride::Default, Some((&edit.saved, text)), task)? else {
            anyhow::bail!("{}", tr!("没有可回编的脚本或数据表", "no scripts or tables to rebuild"));
        };
        crate::cmd::out::stop_on_failures(failed, vnab_core::log::Cat::Import, task)?;
        crate::fsx::write(&edit.saved, text.as_bytes())?;
        crate::cmd::prepare(g, &[Text::Scr, Text::Data], Some(arc), task)?;
        let n = plan.map(|p| crate::cmd::out::commit(g, p, task)).transpose()?;
        let name = g.archive(arc)?.name();
        Ok(match n {
            Some(p) if p.written => {
                let out = g.at(ARCHIVE_OUT).join(name);
                trf!("改了 {} → {}", "{} changed → {}", crate::cmd::scripts_tables(p.changed), shown(&out))
            }
            _ => tr!("和上次回封的相同，不用回封", "Identical to the last repack; nothing to repack").to_owned(),
        })
    }

    fn gallery(&self, settings: &EngineSettings, task: &Task) -> Result<Option<Arc<dyn Gallery>>> {
        let v = crate::viewer::Viewer::load_with_task(&self.game, codepage(settings, SET_READ_ENCODING)?, &KeyOverride::Default, task)?;
        Ok(Some(Arc::new(v)))
    }

    fn export_port(&self, out: &Path, options: &vnab_core::port::PortOptions, settings: &EngineSettings, task: &Task) -> Result<String> {
        crate::port::export(&self.game, out, options, codepage(settings, SET_READ_ENCODING)?, task)
    }

    fn export_actions(&self, item: &Item, _settings: &EngineSettings) -> Vec<ExportAction> {
        if is_missing(item) {
            return Vec::new();
        }
        let g = &self.game;
        match &item.loc {
            Loc::Engine(_) => {
                let Some(YurisLoc::Entry { arc, index, name, shown }) = item.loc.engine::<YurisLoc>() else { return Vec::new() };
                let Ok(a) = arc.open() else { return Vec::new() };
                let kind = a.head(*index, 64).map_or(Kind::Other, |h| ops::detect(&h));
                let raw_name = name.rsplit('\\').next().unwrap_or(name).to_owned();
                let shown_file = shown.rsplit('\\').next().unwrap_or(shown);
                let mut out = Vec::new();
                match kind {
                    Kind::Image(_) => {
                        let png_name = if ext_of(&raw_name) == "png" { raw_name.clone() } else { format!("{raw_name}.png") };
                        out.push(ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_png_as(), png_name).produces(Produces::Png));
                    }
                    Kind::Ymv => {
                        out.push(
                            ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_frames_dir(), stem(Path::new(&raw_name)))
                                .note("PNG + frames.toml")
                                .dir()
                                .produces(Produces::Png),
                        );
                    }
                    Kind::Script | Kind::Table => {
                        let txt_name = if ext_of(shown_file) == "txt" { shown_file.to_owned() } else { format!("{shown_file}.txt") };
                        out.push(
                            ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_editable_text(), txt_name).note(".txt").produces(Produces::Text),
                        );
                    }
                    Kind::Ogg | Kind::Wav => {
                        out.push(
                            ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_wav_as(), format!("{}.wav", stem(Path::new(&raw_name))))
                                .produces(Produces::Wav),
                        );
                    }
                    Kind::Save => {
                        out.push(
                            ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_save_dir(), stem(Path::new(&raw_name)))
                                .note(tr!("save.toml + 缩略图", "save.toml + thumbnails"))
                                .dir()
                                .produces(Produces::Text),
                        );
                    }
                    _ => {}
                }
                if !is_container(item) && item.tag.media != Media::Binary {
                    out.push(ExportAction::raw(raw_name));
                }
                out
            }
            Loc::Path(p)
                if p.is_file()
                    && item.kind == ItemKind::File
                    && !self.is_archive(p)
                    && item.tag.media != Media::Binary
                    && media_of(&game::file_name(p)) != Media::Binary =>
            {
                let fname = game::file_name(p);
                let mut out = Vec::new();
                if ext_of(&fname) == "sd" {
                    out.push(
                        ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_save_dir(), stem(p))
                            .note(tr!("save.toml + 缩略图", "save.toml + thumbnails"))
                            .dir()
                            .produces(Produces::Text),
                    );
                    if let Some(pics) = crate::save::Save::quick_picture_count(p)
                        && pics > 0
                    {
                        let multi = pics > 1;
                        let name = if multi { format!("{}_thumbs", stem(p)) } else { format!("{}.png", stem(p)) };
                        let act = ExportAction::secondary(action_id::EXPORT_THUMBNAIL, words::export_save_thumb(), name).note("PNG").produces(Produces::Png);
                        out.push(if multi { act.dir() } else { act });
                    }
                } else if crate::config::is_config(p) {
                    out.push(
                        ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_config_as(), format!("{fname}.toml"))
                            .note(".toml")
                            .produces(Produces::Text),
                    );
                } else if let Ok(head) = read_head(p, 64) {
                    match ops::detect(&head) {
                        Kind::Image(_) => {
                            let png_name = if ext_of(&fname) == "png" { fname.clone() } else { format!("{fname}.png") };
                            out.push(ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_png_as(), png_name).produces(Produces::Png));
                        }
                        Kind::Ymv => out.push(
                            ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_frames_dir(), stem(p))
                                .note("PNG + frames.toml")
                                .dir()
                                .produces(Produces::Png),
                        ),
                        Kind::Ogg | Kind::Wav => out.push(
                            ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_wav_as(), format!("{}.wav", stem(p))).produces(Produces::Wav),
                        ),
                        Kind::Script | Kind::Table if g.index_of(p).is_none() => out.push(
                            ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_editable_text(), format!("{fname}.txt"))
                                .note(".txt")
                                .produces(Produces::Text),
                        ),
                        _ => {}
                    }
                }
                out.push(ExportAction::raw(fname));
                out
            }
            _ => Vec::new(),
        }
    }

    fn export_item(&self, loc: &Loc, action: &str, dest: &Path, settings: &EngineSettings, task: &Task) -> Result<String> {
        task.check()?;
        let g = &self.game;
        let opts = load_options(settings)?;
        let (bytes, raw_name, arc_idx) = match loc {
            Loc::Engine(_) => match loc.engine::<YurisLoc>() {
                Some(YurisLoc::Entry { arc, index, name, .. }) => (arc.open()?.read(*index)?, name.clone(), g.index_of(&arc.path)),
                _ => bail!("{}", tr!("此条目不支持单项导出", "this item does not support export")),
            },
            Loc::Path(p) if p.is_file() && !self.is_archive(p) && media_of(&game::file_name(p)) != Media::Binary => {
                (crate::fsx::read(p)?, game::file_name(p), None)
            }
            _ => bail!("{}", tr!("此条目不支持单项导出", "this item does not support export")),
        };
        let shown_dest = vnab_core::log::path(dest, &crate::cmd::bases(g));
        if action == action_id::EXPORT_RAW {
            crate::fsx::write(dest, &bytes)?;
            return Ok(format!("→ {shown_dest}"));
        }
        if action == action_id::EXPORT_THUMBNAIL {
            let sv = crate::save::Save::parse(&bytes)?;
            let pics = sv.pictures();
            ensure!(!pics.is_empty(), "{}", tr!("该存档没有内嵌缩略图", "this save has no embedded thumbnails"));
            if pics.len() == 1 {
                let png = crate::images::to_png(&sv.picture(pics[0].0)?)?;
                crate::fsx::write(dest, &png)?;
            } else {
                for (n, name) in pics {
                    let png = crate::images::to_png(&sv.picture(n)?)?;
                    crate::fsx::write(&dest.join(format!("{name}.png")), &png)?;
                }
            }
            return Ok(format!("→ {shown_dest}"));
        }
        ensure!(action == action_id::EXPORT_EDITABLE, "{}", trf!("不支持的导出动作：{action}", "unsupported export action: {action}"));
        if let Loc::Path(p) = loc
            && crate::config::is_config(p)
        {
            let text = crate::config::to_text(&raw_name, &bytes)?;
            crate::fsx::write(dest, text.as_bytes())?;
            return Ok(format!("→ {shown_dest}"));
        }
        match ops::detect(&bytes) {
            Kind::Image(_) => {
                let png = if crate::images::detect(&bytes) == Some(crate::images::Format::Png) {
                    bytes
                } else {
                    crate::images::to_png(&crate::images::decode(&bytes)?)?
                };
                crate::fsx::write(dest, &png)?;
            }
            Kind::Ymv => {
                let st = stem(Path::new(&raw_name));
                crate::movies::export_dir(&bytes, dest, &st)?;
            }
            Kind::Script | Kind::Table => {
                let vpath = if raw_name.contains('\\') { raw_name } else { format!("ysbin\\{raw_name}") };
                let scripts = match arc_idx {
                    Some(a) => g.scripts_of_with_task(a, opts.read, &KeyOverride::Default, task)?,
                    None => g.scripts_with_task(opts.read, &KeyOverride::Default, task)?,
                };
                let text = ops::to_text(&vpath, &bytes, &scripts, &g.assets, true)?;
                crate::fsx::write(dest, text.as_bytes())?;
            }
            Kind::Ogg | Kind::Wav => {
                let wav = if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
                    bytes
                } else {
                    let (audio, _) = vnab_core::media::decode_audio(&bytes)?;
                    vnab_core::media::encode_wav_pcm16(&audio)?
                };
                crate::fsx::write(dest, &wav)?;
            }
            Kind::Save => {
                let cp = g.encoding_with_task(opts.read, &KeyOverride::Default, task)?;
                crate::save::Save::parse(&bytes)?.export(dest, cp)?;
            }
            _ => crate::fsx::write(dest, &bytes)?,
        }
        Ok(format!("→ {shown_dest}"))
    }

    fn import_actions(&self, item: &Item, _settings: &EngineSettings) -> Vec<ImportAction> {
        if is_missing(item) {
            return Vec::new();
        }
        let g = &self.game;
        let out_note = words::into_archive_out_dir();
        match &item.loc {
            Loc::Path(p) if g.index_of(p).is_some() => vec![ImportAction::add(words::add_member(), out_note)],
            Loc::Path(p) if p.is_file() && ext_of(&game::file_name(p)) == "sd" && !p.starts_with(&g.work) => {
                let save_note = words::into_save_out();
                let mut actions = vec![ImportAction::replace(action_id::IMPORT_SAVE_DIR, words::import_save_dir(), save_note.clone()).dir()];
                if crate::save::Save::quick_picture_count(p).is_some_and(|pics| pics > 0) {
                    actions.push(
                        ImportAction::replace(action_id::REPLACE_THUMBNAIL, words::replace_save_thumb(), save_note).extensions(["png", "bmp", "jpg", "webp"]),
                    );
                }
                actions
            }
            Loc::Engine(_) => match item.loc.engine::<YurisLoc>() {
                Some(YurisLoc::Dir { arc, .. }) if g.index_of(&arc.path).is_some() => vec![ImportAction::add(words::add_member_dir(), out_note)],
                Some(YurisLoc::Entry { arc, index, .. }) if g.index_of(&arc.path).is_some() => {
                    let Ok(a) = arc.open() else { return Vec::new() };
                    let kind = a.head(*index, 512).map_or(Kind::Other, |h| ops::detect(&h));
                    let mut actions = Vec::new();
                    match kind {
                        Kind::Image(_) => actions.push(
                            ImportAction::replace(action_id::REPLACE_IMAGE, words::replace_image(), out_note.clone())
                                .extensions(["png", "jpg", "jpeg", "bmp", "webp", "ycg"]),
                        ),
                        Kind::Ymv => actions.push(ImportAction::replace(action_id::IMPORT_FRAMES, words::import_frames_dir(), out_note.clone()).dir()),
                        Kind::Ogg | Kind::Wav => {
                            actions.push(ImportAction::replace(action_id::IMPORT_AUDIO, words::replace_audio(), out_note.clone()).extensions(["wav", "ogg"]))
                        }
                        _ => {}
                    }
                    if item.tag.media != Media::Binary {
                        actions.push(ImportAction::replace_raw(out_note.clone()));
                    }
                    actions.push(ImportAction::delete(out_note));
                    actions
                }
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    fn import_item(&self, loc: &Loc, action: &str, source: Option<&Path>, _settings: &EngineSettings, task: &Task) -> Result<String> {
        let g = &self.game;
        let shown = |p: &Path| vnab_core::log::path(p, &crate::cmd::bases(g));
        let need_src = || source.context(tr!("需要选择导入路径", "a source path is required"));
        if action == action_id::ADD_MEMBER {
            let src = need_src()?;
            let (arc_idx, prefix) = match loc {
                Loc::Path(p) => (g.index_of(p).context(tr!("不是游戏里的封包", "not an archive of this game"))?, String::new()),
                Loc::Engine(_) => match loc.engine::<YurisLoc>() {
                    Some(YurisLoc::Dir { arc, dir }) => (g.index_of(&arc.path).context(tr!("不是游戏里的封包", "not an archive of this game"))?, dir.clone()),
                    _ => bail!("{}", tr!("无法向此项添加成员", "cannot add a member here")),
                },
            };
            let arc = g.archive(arc_idx)?;
            let fname = game::file_name(src);
            ensure!(!fname.is_empty(), "{}", tr!("文件名不能为空", "file name cannot be empty"));
            let member = if prefix.is_empty() { fname } else { format!("{prefix}\\{fname}") };
            let raw = crate::fsx::read(src)?;
            crate::cmd::out::mutate_archive(g, arc, "edit", BTreeMap::new(), vec![(member, raw, None)], HashSet::new(), task)?;
            return Ok(format!("→ {}", shown(&g.at(ARCHIVE_OUT).join(arc.name()))));
        }
        if matches!(action, action_id::IMPORT_SAVE_DIR | action_id::REPLACE_THUMBNAIL) {
            let src = need_src()?;
            let Loc::Path(p) = loc else { bail!("{}", tr!("目标不是存档文件", "target is not a save file")) };
            let mut sv = crate::save::Save::parse(&crate::fsx::read(p)?)?;
            let changed = if action == action_id::IMPORT_SAVE_DIR {
                sv.import(src)?
            } else {
                let pics = sv.pictures();
                let (block_idx, _) = pics.first().context(tr!("该存档没有内嵌缩略图", "this save has no embedded thumbnails"))?;
                let img = crate::images::decode(&crate::fsx::read(src)?)?;
                usize::from(sv.set_picture(*block_idx, &img)?)
            };
            let out = g.at(SAVE_OUT).join(game::file_name(p));
            if changed == 0 {
                return Ok(tr!("和原存档相同，不用压回", "Identical to the original save; nothing to encode").to_owned());
            }
            crate::fsx::write(&out, &sv.build()?)?;
            return Ok(format!("→ {}", shown(&out)));
        }
        let Some(YurisLoc::Entry { arc, index, .. }) = loc.engine::<YurisLoc>() else {
            bail!("{}", tr!("此条目不支持导入替换", "this item does not support import"));
        };
        let arc_idx = g.index_of(&arc.path).context(tr!("不是游戏里的封包", "not an archive of this game"))?;
        let game_arc = g.archive(arc_idx)?;
        if action == action_id::DELETE_MEMBER {
            crate::cmd::out::mutate_archive(g, game_arc, "edit", BTreeMap::new(), Vec::new(), HashSet::from([*index]), task)?;
            return Ok(format!("→ {}", shown(&g.at(ARCHIVE_OUT).join(game_arc.name()))));
        }
        let src = need_src()?;
        let old = game_arc.read(*index)?;
        let new_bytes = match action {
            action_id::REPLACE_RAW => crate::fsx::read(src)?,
            action_id::REPLACE_IMAGE => {
                let src_bytes = crate::fsx::read(src)?;
                if crate::images::detect(&old) == Some(crate::images::Format::Png) && crate::images::detect(&src_bytes) == Some(crate::images::Format::Png) {
                    src_bytes
                } else {
                    let img = crate::images::decode(&src_bytes)?;
                    crate::images::encode_like(&img, &old)?
                }
            }
            action_id::IMPORT_FRAMES => crate::movies::rebuild_from_dir(Some(&old), src)?.0,
            action_id::IMPORT_AUDIO => {
                let src_bytes = crate::fsx::read(src)?;
                match ops::detect(&old) {
                    Kind::Wav => {
                        if src_bytes.starts_with(b"RIFF") && src_bytes.get(8..12) == Some(b"WAVE") {
                            src_bytes
                        } else {
                            let (audio, _) = vnab_core::media::decode_audio(&src_bytes)?;
                            vnab_core::media::encode_wav_pcm16(&audio)?
                        }
                    }
                    Kind::Ogg => {
                        ensure!(
                            src_bytes.starts_with(b"OggS") && !vnab_core::media::is_ogg_video(&src_bytes),
                            "{}",
                            tr!("原音频为 OGG 音频，请提供 .ogg 音频文件", "original audio is OGG audio; provide an .ogg audio file")
                        );
                        let _ = vnab_core::media::decode_audio(&src_bytes)?;
                        src_bytes
                    }
                    _ => src_bytes,
                }
            }
            _ => bail!("{}", trf!("不支持的导入动作：{action}", "unsupported import action: {action}")),
        };
        crate::cmd::out::mutate_archive(g, game_arc, "edit", BTreeMap::from([(*index, new_bytes)]), Vec::new(), HashSet::new(), task)?;
        Ok(format!("→ {}", shown(&g.at(ARCHIVE_OUT).join(game_arc.name()))))
    }

    fn write_item(&self, loc: &Loc, action: &str, bytes: &[u8], _settings: &EngineSettings, task: &Task) -> Result<String> {
        ensure!(action == action_id::REPLACE_RAW, "{}", trf!("不支持的写回动作：{action}", "unsupported write action: {action}"));
        let g = &self.game;
        let shown = |p: &Path| vnab_core::log::path(p, &crate::cmd::bases(g));
        match loc {
            Loc::Path(p) if p.starts_with(&g.work) || !p.starts_with(&g.root) => {
                crate::fsx::write(p, bytes)?;
                Ok(format!("→ {}", shown(p)))
            }
            Loc::Engine(_) => {
                let Some(YurisLoc::Entry { arc, index, .. }) = loc.engine::<YurisLoc>() else {
                    bail!("{}", tr!("此位置不支持直接写入", "this location cannot be written directly"));
                };
                let arc_idx = g.index_of(&arc.path).context(tr!("不是游戏里的封包", "not an archive of this game"))?;
                let game_arc = g.archive(arc_idx)?;
                crate::cmd::out::mutate_archive(g, game_arc, "edit", BTreeMap::from([(*index, bytes.to_vec())]), Vec::new(), HashSet::new(), task)?;
                Ok(format!("→ {}", shown(&g.at(ARCHIVE_OUT).join(game_arc.name()))))
            }
            _ => bail!("{}", tr!("游戏目录只读，不能直接覆盖原文件", "game directory is read-only; cannot overwrite original files")),
        }
    }
}

fn is_missing(item: &Item) -> bool {
    item.tag.origin.as_ref().is_some_and(|o| o.missing)
}

fn is_container(item: &Item) -> bool {
    matches!(item.kind, ItemKind::Dir | ItemKind::Archive | ItemKind::Group)
}

fn export_cfg_title() -> &'static str {
    tr!("导出设置文件文本", "Export configuration files as text")
}

fn write_cfg_title() -> &'static str {
    tr!("写回设置文件", "Write configuration files back")
}

fn read_head(p: &Path, n: usize) -> Result<Vec<u8>> {
    use std::io::Read as _;
    let mut buf = Vec::new();
    std::fs::File::open(p)?.take(n as u64).read_to_end(&mut buf)?;
    Ok(buf)
}

fn dir_has_saves(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    rd.flatten().any(|e| e.file_type().is_ok_and(|ft| ft.is_file()) && ext_of(&e.file_name().to_string_lossy()) == "sd")
}

fn pic_finish_exists(work: &Path, sub: &str, member: &str, is_ymv: bool) -> bool {
    let base = PIC_FIX_FINISH.under(work).join(sub);
    let target = if is_ymv { crate::cmd::member_path(&base, member) } else { crate::cmd::member_path(&base, &vnab_core::workplace::png_name(member)) };
    match target {
        Ok(p) if is_ymv => p.is_dir(),
        Ok(p) => p.is_file(),
        Err(_) => false,
    }
}

/// 一个命令的参数：封包、选哪些成员（`--only 成员`、`--under 目录`），编码按全局设置加上。
fn with(head: &[&str], arcs: &[String], pick: &[(&str, &str)], s: &EngineSettings) -> Vec<String> {
    let mut v: Vec<String> = head.iter().map(|s| (*s).to_owned()).collect();
    v.extend(arcs.iter().cloned());
    for (flag, x) in pick {
        v.extend([(*flag).to_owned(), (*x).to_owned()]);
    }
    let (read, write) = (codepage_arg(s, SET_READ_ENCODING), codepage_arg(s, SET_WRITE_ENCODING));
    let mut add = |flag: &str, v2: Option<String>| {
        if let Some(x) = v2 {
            v.extend([flag.to_owned(), x]);
        }
    };
    match head {
        ["scr", "export"] | ["msg", "export"] | ["save", "export"] | ["pic", "gallery"] => add("--encoding", read),
        ["scr", "import"] => add("--encoding", write),
        ["msg", "import"] => {
            add("--read", read);
            add("--encoding", write);
        }
        _ => {}
    }
    v
}

/// 一批成员里有什么（按名字：引擎按扩展名编的类型、脚本名的格式，见 [`media_of`]）。
#[derive(Debug, Default, Clone, Copy)]
struct Has {
    scripts: bool,
    tables: bool,
    pictures: bool,
    movies: bool,
    audio: bool,
    any: bool,
}

impl Has {
    fn of<'a>(names: impl Iterator<Item = &'a str>) -> Self {
        let mut h = Self::default();
        for n in names {
            h.any = true;
            match media_of(n) {
                Media::Script => h.scripts = true,
                Media::Data if ext_of(n) == "ybn" => h.tables = true,
                Media::Image => h.pictures = true,
                Media::Audio => h.audio = true,
                Media::Video if ext_of(n) == "ymv" => h.movies = true,
                _ => {}
            }
        }
        h
    }
}

/// 输出位置的写法：`workplace\<目录>[\<封包>]`。
fn at(dir: Dir, sub: &str) -> String {
    if sub.is_empty() { dir.note() } else { format!("{}\\{sub}", dir.note()) }
}

/// 导出类的工具：一批成员（`arcs` 封包、`pick` 选哪些）；`sub` 是封包名（输出在 `<目录>\<封包>` 里），`all` 是整个封包 / 游戏。
fn exports(has: Has, arcs: &[String], pick: &[(&str, &str)], sub: &str, s: &EngineSettings, all: bool) -> Vec<Tool> {
    let mut out = Vec::new();
    let note = |dir: Dir| format!("→ {}", at(dir, sub));
    if has.any {
        out.push(Tool::new(words::unpack_all(), note(ARCHIVE_UNPACK), with(&["pak", "extract"], arcs, pick, s)).produces(Produces::Original));
        if has.audio && all {
            let mut args = with(&["pak", "extract"], arcs, pick, s);
            args.push("--skip-audio".to_owned());
            out.push(Tool::new(tr!("导出全部原文件（跳过声音）", "Export all originals (skip audio)"), note(ARCHIVE_UNPACK), args));
        }
    }
    if has.scripts || has.tables {
        let title = if has.scripts { words::export_all_disasm() } else { words::export_all_data() };
        let dir = if has.scripts { Text::Scr.txt() } else { Text::Data.txt() };
        out.push(Tool::new(title, note(dir), with(&["scr", "export"], arcs, pick, s)).produces(Produces::Text));
    }
    if has.scripts {
        out.push(Tool::new(words::export_all_pairs(), note(Text::Msg.txt()), with(&["msg", "export"], arcs, pick, s)).produces(Produces::Pairs));
    }
    if has.pictures || has.movies {
        out.push(Tool::new(words::export_all_png(), note(PIC_PNG), with(&["pic", "export"], arcs, pick, s)).produces(Produces::Png));
    }
    out
}

/// 写回类的工具（整个封包或整个游戏：写回命令按封包做）。
fn writes(has: Has, arcs: &[String], sub: &str, s: &EngineSettings) -> Vec<Tool> {
    let mut out = Vec::new();
    let from = |dir: Dir| words::into_archive_out(&at(dir, sub));
    if has.scripts || has.tables {
        let title = if has.scripts { words::build_scripts() } else { words::build_data() };
        let dir = if has.scripts { Text::Scr.wk() } else { Text::Data.wk() };
        out.push(Tool::new(title, from(dir), with(&["scr", "import"], arcs, &[], s)).write());
    }
    if has.scripts {
        out.push(Tool::new(words::import_pairs(), from(Text::Msg.wk()), with(&["msg", "import"], arcs, &[], s)).write());
    }
    if has.pictures || has.movies {
        out.push(Tool::new(words::convert_png(), format!("{} → {}", PIC_FIX_FINISH.note(), PIC_NEW.note()), with(&["pic", "convert"], &[], &[], s)).write());
        out.push(Tool::new(words::import_png(), from(PIC_NEW), with(&["pic", "import"], arcs, &[], s)).write());
    }
    if has.any {
        out.push(Tool::new(words::repack(), from(ARCHIVE_UNPACK), with(&["pak", "pack"], arcs, &[], s)).write());
    }
    out
}
/// 一个封包的工具：导出全部、写回。空封包没有。
fn archive_tools(a: &Archive, s: &EngineSettings) -> Vec<Tool> {
    let has = Has::of(a.index.entries.iter().map(crate::ypf::Entry::path));
    let arcs = [a.path.display().to_string()];
    let sub = stem(&a.path);
    let mut out = exports(has, &arcs, &[], &sub, s, true);
    out.extend(writes(has, &arcs, &sub, s));
    out
}

/// 显示路径在目录 `dir` 里的成员名。
fn inside<'a>(names: impl Iterator<Item = &'a str>, shown: impl Fn(&str) -> std::borrow::Cow<'_, str>, dir: &str) -> Vec<&'a str> {
    let clean = dir.replace('/', "\\");
    let clean = clean.trim_end_matches('\\');
    let matcher = tree::DirMatcher::new(clean);
    names.filter(|n| matcher.strip(&shown(n)).is_some()).collect()
}

/// 右键一项时的工具，目标就是这一项：游戏自己的封包是整个封包的导出和写回；封包里的目录、虚拟路径里的目录只导出它里面的成员
/// （`--under`；虚拟路径里的是合并后生效的那些）；成员按内容导出反汇编 / 数据表文本、双行文本（单张图片与 YSMV 帧导出已由 `export_actions` 承担，仅在存在 `pic\fix_finish` 时附加条件写回 `convert_png`）；
/// 存档与外置存档目录支持解开 / 压回；游戏根目录散落的设置文件（`yscfg.dat`、`yssfs.dat`）提供 `cfg export` / `cfg import`。
pub fn item_tools(g: &game::Game, item: &Item, settings: &EngineSettings) -> Vec<Tool> {
    if is_missing(item) {
        return Vec::new();
    }
    match &item.loc {
        Loc::Path(p) if g.index_of(p).is_some() => match g.index_of(p).and_then(|i| g.assets.archives.get(i)) {
            Some(a) => archive_tools(a, settings),
            None => Vec::new(),
        },
        Loc::Path(p) if p.is_file() && ext_of(&game::file_name(p)) == "sd" && !p.starts_with(&g.work) => {
            let file = p.display().to_string();
            vec![
                Tool::new(words::save_export(), words::into(Text::Save.txt()), with(&["save", "export"], std::slice::from_ref(&file), &[], settings))
                    .produces(Produces::Text),
                Tool::new(words::save_import(), format!("{} → {}", Text::Save.wk().note(), SAVE_OUT.note()), with(&["save", "import"], &[file], &[], settings))
                    .write(),
            ]
        }
        Loc::Path(p) if p.is_dir() && !p.starts_with(&g.work) && dir_has_saves(p) => {
            let dir = p.display().to_string();
            vec![
                Tool::new(words::save_export_all(), words::into(Text::Save.txt()), with(&["save", "export"], std::slice::from_ref(&dir), &[], settings))
                    .produces(Produces::Text),
                Tool::new(
                    words::save_import_all(),
                    format!("{} → {}", Text::Save.wk().note(), SAVE_OUT.note()),
                    with(&["save", "import"], &[dir], &[], settings),
                )
                .write(),
            ]
        }
        Loc::Path(p) if crate::config::is_config(p) && !p.starts_with(&g.work) && p.parent() == Some(g.root.as_path()) => {
            vec![
                Tool::new(export_cfg_title(), words::into(Text::Cfg.txt()), with(&["cfg", "export"], &[], &[], settings)).produces(Produces::Text),
                Tool::new(write_cfg_title(), format!("{} → {}", Text::Cfg.wk().note(), CFG_OUT.note()), with(&["cfg", "import"], &[], &[], settings)).write(),
            ]
        }
        Loc::Path(_) => Vec::new(),
        Loc::Engine(_) => match item.loc.engine::<YurisLoc>() {
            Some(YurisLoc::Dir { arc, dir }) if g.index_of(&arc.path).is_some() => {
                let Ok(a) = arc.open() else { return Vec::new() };
                let Ok(sources) = g.sources_in(&a) else { return Vec::new() };
                let picked = inside(a.index.entries.iter().map(crate::ypf::Entry::path), |n| sources.shown_cow(n), dir);
                let arcs = [arc.path.display().to_string()];
                exports(Has::of(picked.into_iter()), &arcs, &[("--under", dir)], &stem(&arc.path), settings, false)
            }
            Some(YurisLoc::Vfs { game, dir }) => {
                let Ok(sources) = game.sources(None) else { return Vec::new() };
                let members = game.assets.members();
                let picked = inside(members.keys().copied(), |n| sources.shown_cow(n), dir);
                exports(Has::of(picked.into_iter()), &[], &[("--under", dir)], "", settings, false)
            }
            Some(YurisLoc::Entry { arc, index, name, .. }) if g.index_of(&arc.path).is_some() => {
                let Ok(a) = arc.open() else { return Vec::new() };
                let kind = a.head(*index, 64).map_or(Kind::Other, |h| ops::detect(&h));
                let arcs = [arc.path.display().to_string()];
                let sub = stem(&arc.path);
                let tool = |title: &str, dir: Dir, head: &[&str], p: Produces| {
                    Tool::new(title, format!("→ {}", at(dir, &sub)), with(head, &arcs, &[("--only", name)], settings)).produces(p)
                };
                match kind {
                    Kind::Script => vec![
                        tool(words::export_disasm(), Text::Scr.txt(), &["scr", "export"], Produces::Text),
                        tool(words::export_pairs(), Text::Msg.txt(), &["msg", "export"], Produces::Pairs),
                    ],
                    Kind::Table => vec![tool(words::export_data(), Text::Data.txt(), &["scr", "export"], Produces::Text)],
                    Kind::Image(_) | Kind::Ymv => {
                        let is_ymv = kind == Kind::Ymv;
                        if pic_finish_exists(&g.work, &sub, name, is_ymv) {
                            let label = format!("{sub}/{name}");
                            vec![
                                Tool::new(
                                    words::convert_png(),
                                    format!("{} → {}", PIC_FIX_FINISH.note(), PIC_NEW.note()),
                                    with(&["pic", "convert"], &[], &[("--only", &label)], settings),
                                )
                                .write(),
                            ]
                        } else {
                            Vec::new()
                        }
                    }
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        },
    }
}

/// 工具菜单（顶栏）：整个游戏的，和每个封包的（输出都在工作目录里）。
pub fn tools(g: &game::Game, settings: &EngineSettings) -> Vec<Tool> {
    let whole = tr!("整个游戏", "Whole game");
    let all = Has { scripts: true, tables: true, pictures: true, movies: true, audio: true, any: true };
    let a = |head: &[&str]| with(head, &[], &[], settings);
    let mut out = exports(all, &[], &[], "", settings, true);
    out.extend(writes(all, &[], "", settings));
    out.extend([
        Tool::new(words::save_export_all(), words::into(Text::Save.txt()), a(&["save", "export"])).produces(Produces::Text),
        Tool::new(words::save_import_all(), format!("{} → {}", Text::Save.wk().note(), SAVE_OUT.note()), a(&["save", "import"])).write(),
        Tool::new(export_cfg_title(), words::into(Text::Cfg.txt()), a(&["cfg", "export"])).produces(Produces::Text),
        Tool::new(write_cfg_title(), format!("{} → {}", Text::Cfg.wk().note(), CFG_OUT.note()), a(&["cfg", "import"])).write(),
        Tool::new(words::gallery_list(), "", a(&["pic", "gallery"])).info(),
        Tool::new(words::game_info(), "", a(&["info"])).info(),
    ]);
    let mut out: Vec<Tool> = out.into_iter().map(|t| t.group(whole)).collect();
    for arc in &g.assets.archives {
        let rel = arc.path.strip_prefix(&g.root).unwrap_or(&arc.path).display().to_string();
        out.extend(archive_tools(arc, settings).into_iter().map(|t| t.group(rel.clone())));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::tests::make;
    use crate::ypf::Archive;
    use vnab_core::browse::Body;

    fn names(items: &[Item]) -> Vec<(String, ItemKind)> {
        items.iter().map(|i| (i.name.clone(), i.kind)).collect()
    }

    #[test]
    fn browse_edit_and_tools() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = make("browse");
        let dir = &t.0;
        std::fs::write(dir.join("raw.bin"), [0u8, 1, 2, 3, 0xFF, 0xFE, 0, 0]).unwrap();
        // 纯 ASCII 但不是文本扩展名、也没有 BOM：不按启发式猜文本，按二进制显示且不可搜。
        std::fs::write(dir.join("ascii.bin"), b"HELLO WORLD 12345").unwrap();
        // 带显式 UTF-8 BOM 的非文本扩展名文件：严格按 BOM 解成文本。
        std::fs::write(dir.join("bom.bin"), [0xEF, 0xBB, 0xBF, b'o', b'k']).unwrap();
        // 普通 PE 文件（dll）：虚拟路径下正常保留，且不生成 exe 硬编码占位项。
        std::fs::write(dir.join("engine.dll"), crate::exe::tests::with_table(Codepage::Cp932)).unwrap();
        let g = YurisGame::open(dir).unwrap();
        let s = EngineSettings::new();
        let mut v = EngineSettings::new();
        v.insert(vnab_core::browse::VIRTUAL_PATHS.into(), true.into());
        let task = Task::silent();
        let top = g.children(&Loc::Path(dir.clone()), &s).unwrap();
        assert!(!top.iter().any(|i| i.kind == ItemKind::Group) && top.iter().any(|i| i.name == "pac"));
        assert!(top.iter().all(|i| i.tag.origin.is_none()));
        // 虚拟路径开着：合并封包资源，同时完整保留游戏根目录的正常文件（含 engine.dll 等 PE 文件），不插入 exe 硬编码占位项。
        let vfs = g.children(&Loc::Path(dir.clone()), &v).unwrap();
        assert_eq!(
            names(&vfs).iter().map(|n| n.0.as_str()).collect::<Vec<_>>(),
            ["bgm", "cg", "cgsys", "voice", "ysbin", "ascii.bin", "bom.bin", "engine.dll", "note.txt", "raw.bin"]
        );
        let note_vfs = vfs.iter().find(|i| i.name == "note.txt").unwrap();
        assert_eq!(note_vfs.tag.media, vnab_core::browse::Media::Text);
        let bg = g.children(&vfs[1].loc, &s).unwrap().into_iter().find(|i| i.name == "bg").unwrap();
        let room = g.children(&bg.loc, &s).unwrap().remove(0);
        let c = g.load(&room.loc, &s, &task).unwrap();
        assert!(c.notes.iter().any(|n| n.contains("update1.ypf")), "{:?}", c.notes);
        // 封包：目录和成员；有 update 的成员有说明。
        let pac = g.children(&Loc::Path(dir.join("pac")), &s).unwrap();
        assert!(pac.iter().all(|i| i.kind == ItemKind::Archive));
        let cg = g.children(&pac[0].loc, &s).unwrap();
        assert_eq!(names(&cg)[0], ("bgm".to_owned(), ItemKind::Group));
        let inner = g.children(&cg[1].loc, &s).unwrap();
        let old = g.children(&inner[0].loc, &s).unwrap().remove(0);
        let c = g.load(&old.loc, &s, &task).unwrap();
        assert!(matches!(&c.body, Body::Image(f) if f[0].width == 3) && c.notes.len() >= 2, "{:?}", c.notes);
        // 声音、文本、十六进制。
        let wav = g.children(&cg[0].loc, &s).unwrap().remove(0);
        assert!(matches!(g.load(&wav.loc, &s, &task).unwrap().body, Body::Audio(_)));
        let note = cg.iter().find(|i| i.name == "note.txt").unwrap();
        assert!(matches!(&g.load(&note.loc, &s, &task).unwrap().body, Body::Text { lines, .. } if lines[0] == "メモ"));
        assert!(g.load(&Loc::Path(dir.join("raw.bin")), &s, &task).unwrap().info.contains("8"));
        // 脚本：ysbin.ypf 顶层仅有同名 ysbin 目录时自动解包该冗余层，直接列出脚本目录与表。
        let ys = pac.iter().find(|i| i.name == "ysbin.ypf").unwrap();
        let files = g.children(&ys.loc, &s).unwrap();
        // `ysbin` 里的脚本按脚本清单里的源文件路径排，只有一条路的目录并成一项；表还在原处。
        assert_eq!(names(&files)[0], ("data\\scr".to_owned(), ItemKind::Group));
        assert!(files.iter().any(|i| i.name == "more.txt") && !files.iter().any(|i| i.name.starts_with("yst0")));
        let sub = g.children(&files[0].loc, &s).unwrap();
        assert_eq!(names(&sub).iter().map(|n| n.0.as_str()).collect::<Vec<_>>(), ["def.yst", "scene.txt"]);
        let merged = g.children(&vfs[4].loc, &s).unwrap();
        assert_eq!(names(&merged), names(&files));
        // 虚拟路径下进入 pac/ 时自动隐藏已合并的 .ypf 封包（不再与顶层虚拟目录重复）。
        assert!(g.children(&Loc::Path(dir.join("pac")), &v).unwrap().is_empty());
        let ysc = merged.iter().find(|i| i.name == "ysc.ybn").unwrap();
        assert!(ysc.tag.origin.is_none() && ysc.tag.media == vnab_core::browse::Media::Data);
        assert_eq!(names(&g.children(&merged[0].loc, &s).unwrap()), names(&sub));
        let script = &sub[1];
        // 全局搜索：反汇编搜得到正文，二进制（十六进制的预览）、图没有文字。
        let found = g.search_text(script, &s, &task).unwrap().unwrap();
        assert!(found.iter().any(|l| l.contains("ユリナ")));
        let raw = top.iter().find(|i| i.name == "raw.bin").unwrap();
        assert!(g.search_text(raw, &s, &task).unwrap().is_none());
        let ascii_bin = top.iter().find(|i| i.name == "ascii.bin").unwrap();
        assert!(g.search_text(ascii_bin, &s, &task).unwrap().is_none());
        let bom_bin = top.iter().find(|i| i.name == "bom.bin").unwrap();
        assert_eq!(g.search_text(bom_bin, &s, &task).unwrap().as_deref(), Some(&["ok".to_owned()][..]));
        assert!(g.search_text(&old, &s, &task).unwrap().is_none() && g.search_text(note, &s, &task).unwrap().is_some());
        assert!(script.loc.name().ends_with("ysbin.ypf\\ysbin\\data\\scr\\scene.txt"));
        assert_eq!((script.loc.file_name().as_str(), script.loc.raw_name().as_str()), ("scene.txt", "yst00002.ybn"));
        let c = g.load(&script.loc, &s, &task).unwrap();
        assert!(c.name == "scene.txt" && c.notes[0].contains("yst00002") && c.notes.iter().any(|n| n.contains("ysbin.ypf")), "{:?}", c.notes);
        let Body::Text { lines, table, .. } = &c.body else { panic!() };
        let table = table.as_ref().unwrap();
        assert!(table.rows.iter().any(|r| r.op == "WORD" && r.comment.contains("ユリナ")), "{:?}", table.rows);
        let edit = c.edit.as_ref().unwrap();
        let text = lines.join("\n");
        let (edit_script, text_script) = (edit, text.clone());
        assert!(!ARCHIVE_OUT.under(&dir.join("workplace")).exists());
        g.rebuild(edit, &text, &s, &task).unwrap();
        assert!(!ARCHIVE_OUT.under(&dir.join("workplace")).exists(), "没改");
        g.rebuild(edit, &text.replace("　地の文。", "　改めた。"), &s, &task).unwrap();
        let out = Archive::open(&ARCHIVE_OUT.under(&dir.join("workplace")).join("ysbin.ypf")).unwrap();
        let i = out.index.find("ysbin\\yst00002.ybn").unwrap();
        assert_ne!(out.read(i).unwrap(), script.loc.read().unwrap());
        drop(out);
        let cfg = files.iter().find(|i| i.name == "yscfg.ybn").unwrap();
        let c = g.load(&cfg.loc, &s, &task).unwrap();
        assert!(matches!(&c.body, Body::Text { tree: Some(_), .. }) && c.edit.is_some());
        // 回封出来的封包能看，也不占着文件，且外部封包不挂失效菜单。
        let out = g.children(&Loc::Path(ARCHIVE_OUT.under(&dir.join("workplace"))), &s).unwrap();
        assert_eq!(out[0].kind, ItemKind::Archive);
        assert!(g.item_tools(&out[0], &s).is_empty(), "外部封包不应挂工具菜单");
        assert_eq!(g.children(&out[0].loc, &s).unwrap().len(), files.len());
        // 无效脚本编辑：rebuild 先校验再写 wk，不会覆盖破坏已有的 wk 文件。
        let before_wk = std::fs::read_to_string(&edit.saved).unwrap();
        assert!(g.rebuild(edit, ".version 555\n.encoding cp932\n1  NO_SUCH_OP\n", &s, &task).is_err());
        assert_eq!(std::fs::read_to_string(&edit.saved).unwrap(), before_wk);
        g.rebuild(edit, &text.replace("　地の文。", "　又改めた。"), &s, &task).unwrap();
        // pic\new 本地替换图：预览使用实际 bytes.len() 并在信息栏注明本地替换。
        let mut loc_img = crate::images::tests::picture();
        loc_img.width = 4;
        loc_img.height = 4;
        loc_img.rgba = vec![128; 64];
        let loc_png = crate::images::to_png(&loc_img).unwrap();
        let loc_path = vnab_core::workplace::pic_new(&g.work(), "cg", "cg\\bg\\room.png").unwrap();
        crate::fsx::write(&loc_path, &loc_png).unwrap();
        let loc_c = g.load(&old.loc, &s, &task).unwrap();
        assert!(loc_c.info.contains("4×4") && loc_c.info.contains(&vnab_core::log::size(loc_png.len() as u64)), "{}", loc_c.info);
        assert!(loc_c.info.contains("pic\\new") && loc_c.notes.contains(&vnab_core::workplace::localized_note()), "{} {:?}", loc_c.info, loc_c.notes);
        std::fs::remove_file(&loc_path).unwrap();
        // 工具：都是真命令。
        let mut e = EngineSettings::new();
        e.insert(SET_READ_ENCODING.into(), "932".into());
        e.insert(SET_WRITE_ENCODING.into(), "gbk".into());
        let all = g.tools(&e);
        assert!(all.iter().any(|t| t.args == ["msg", "import", "--read", "cp932", "--encoding", "gbk"]));
        let heads: Vec<String> = g.item_tools(script, &e).iter().map(|t| t.args[..2].join(" ")).collect();
        assert_eq!(heads, ["scr export", "msg export"], "原样导出由宿主给");
        assert_eq!(g.item_tools(ys, &e).len(), 6);
        // 每类对象：三通道中英双语契约全量校验（封包/二进制/缺失占位不暴露 raw、单项图片不再重复 export_png）。
        let cg_dir = cg.iter().find(|i| i.name == "cg").unwrap();
        let dll_item = top.iter().find(|i| i.name == "engine.dll").unwrap();
        let pac_dir = top.iter().find(|i| i.name == "pac").unwrap();
        let mut missing_item = raw.clone();
        missing_item.tag.origin = Some(vnab_core::browse::Origin { label: "missing".into(), detail: "test".into(), missing: true });
        for it in [ys, &pac[0], &out[0], cg_dir, &vfs[1], &files[0], script, cfg, &old, &wav, note, raw, dll_item, pac_dir, &missing_item] {
            vnab_core::browse::check_item_menu_bilingual(it, || (g.item_tools(it, &e), g.export_actions(it, &e), g.import_actions(it, &e)))
                .unwrap_or_else(|err| panic!("{}: {err:#}", it.name));
        }
        assert!(g.export_actions(ys, &e).is_empty() && g.export_actions(&pac[0], &e).is_empty() && g.export_actions(&out[0], &e).is_empty());
        assert!(g.export_actions(dll_item, &e).is_empty() && g.import_actions(dll_item, &e).is_empty());
        assert!(g.item_tools(&missing_item, &e).is_empty() && g.export_actions(&missing_item, &e).is_empty() && g.import_actions(&missing_item, &e).is_empty());
        assert!(g.item_tools(&pac[0], &e).iter().any(|t| t.title == words::convert_png() && t.args == ["pic", "convert"]));
        assert!(g.item_tools(&old, &e).is_empty() && g.item_tools(&wav, &e).is_empty());
        assert_eq!(
            g.export_actions(&old, &e).iter().map(|a| (a.id.as_str(), a.produces)).collect::<Vec<_>>(),
            [(action_id::EXPORT_EDITABLE, Produces::Png), (action_id::EXPORT_RAW, Produces::Original)]
        );
        assert!(g.item_tools(cg_dir, &e).iter().all(|t| !t.danger && t.args.windows(2).any(|w| w == ["--under", "cg"])));
        assert!(g.item_tools(cg_dir, &e).iter().any(|t| t.title == words::export_all_png()));
        assert!(g.item_tools(ys, &e).iter().filter(|t| t.danger).count() == 3);
        let tools: Vec<Tool> = g.item_tools(script, &e).into_iter().chain(g.item_tools(&vfs[3], &e)).collect();
        for tool in tools {
            let mut args = vec!["-g".to_owned(), dir.display().to_string()];
            args.extend(tool.args);
            crate::cmd::run(&args, &task).unwrap();
        }
        // 虚拟路径里的 voice 目录：只解出它里面的。
        let unpacked = ARCHIVE_UNPACK.under(&dir.join("workplace")).join("cg");
        assert!(unpacked.join("voice").join("03_yur").join("yur_1.wav").is_file() && !unpacked.join("bgm").exists());
        assert!(g.analyze().len() > 6);
        // 存档：改一个变量（存进 save\wk），压回 save\out。
        let sd = dir.join("save").join("save00001.sd");
        std::fs::create_dir_all(dir.join("save")).unwrap();
        let save = crate::save::tests::sample(crate::ypf::Codec::Snappy, true);
        std::fs::write(&sd, save.build().unwrap()).unwrap();
        let item = g.children(&Loc::Path(dir.join("save")), &s).unwrap().remove(0);
        let c = g.load(&item.loc, &s, &task).unwrap();
        let (Body::Text { lines, .. }, Some(edit)) = (&c.body, &c.edit) else { panic!() };
        assert_eq!(c.notes.len(), 2);
        let text = lines.join("\n");
        let out = SAVE_OUT.under(&dir.join("workplace")).join("save00001.sd");
        g.rebuild(edit, &text, &s, &task).unwrap();
        assert!(!out.exists());
        g.rebuild(edit, &text.replace("= 1.5", "= 2.5"), &s, &task).unwrap();
        assert!(crate::save::Save::parse(&std::fs::read(&out).unwrap()).unwrap().to_text(Codepage::Cp932).unwrap().contains("= 2.5"));
        assert_eq!(g.item_tools(&item, &e)[0].produces, Produces::Text);
        vnab_core::browse::check_item_menu_bilingual(&item, || (g.item_tools(&item, &e), g.export_actions(&item, &e), g.import_actions(&item, &e))).unwrap();
        for tool in g.item_tools(&item, &e) {
            let mut args = vec!["-g".to_owned(), dir.display().to_string()];
            args.extend(tool.args);
            crate::cmd::run(&args, &task).unwrap();
        }
        assert!(Text::Save.txt().under(&dir.join("workplace")).join("save00001").join("mem").join("004").join("save.toml").is_file());
        assert!(Text::Save.wk().under(&dir.join("workplace")).join("save00001").join("save.toml").is_file());
        // 设置文件：看、改（存进 cfg\wk）、写到 cfg\out，根目录散文件带 cfg 右键菜单且中英标题与 tools() 一致。
        let dat = dir.join("YSCFG.DAT");
        std::fs::write(&dat, [1u8; 128]).unwrap();
        let dat_item = g.children(&Loc::Path(dir.clone()), &s).unwrap().into_iter().find(|i| i.name.eq_ignore_ascii_case("YSCFG.DAT")).unwrap();
        let cfg_tools = g.item_tools(&dat_item, &e);
        assert_eq!(cfg_tools.len(), 2);
        assert_eq!(cfg_tools[0].produces, Produces::Text);
        vnab_core::browse::check_item_menu_bilingual(&dat_item, || {
            (g.item_tools(&dat_item, &e), g.export_actions(&dat_item, &e), g.import_actions(&dat_item, &e))
        })
        .unwrap();
        for lang_zh in [true, false] {
            vnab_core::i18n::set_zh(lang_zh);
            let item_titles: Vec<String> = g.item_tools(&dat_item, &e).into_iter().map(|t| t.title).collect();
            let top_titles: Vec<String> = g.tools(&e).into_iter().map(|t| t.title).collect();
            assert!(item_titles.iter().all(|t| top_titles.contains(t)), "lang_zh={lang_zh}: {item_titles:?} not in {top_titles:?}");
        }
        vnab_core::i18n::set_zh(true);
        let c = g.load(&Loc::Path(dat), &s, &task).unwrap();
        let (Body::Text { lines, .. }, Some(edit)) = (&c.body, &c.edit) else { panic!() };
        let text = lines.join("\n");
        let out = CFG_OUT.under(&dir.join("workplace")).join("YSCFG.DAT");
        assert!(g.rebuild(edit, "bad = 1\n", &s, &task).is_err() && !edit.saved.exists());
        g.rebuild(edit, &text, &s, &task).unwrap();
        assert!(!out.exists());
        g.rebuild(edit, &text.replace("sse = 16843009", "sse = 0"), &s, &task).unwrap();
        assert_eq!(&std::fs::read(&out).unwrap()[4..16], [1, 1, 1, 1, 0, 0, 0, 0, 1, 1, 1, 1]);
        // 编码设置写错了：报错，不当没设。
        let mut wrong = EngineSettings::new();
        wrong.insert(SET_READ_ENCODING.into(), "nope".into());
        wrong.insert(SET_WRITE_ENCODING.into(), "nope".into());
        assert!(g.load(&script.loc, &wrong, &task).is_err() && g.rebuild(edit_script, &text_script, &wrong, &task).is_err());
        assert!(g.tools(&wrong).iter().any(|t| t.args == ["scr", "import", "--encoding", "nope"]));
        // 立绘查看器。
        assert!(!g.gallery(&s, &task).unwrap().unwrap().index().is_empty());
    }

    /// 菜单提问带上回答后都是能跑的命令。
    #[test]
    fn menu_asks_make_real_commands() {
        use vnab_core::engine::Ask;
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = make("menu");
        let g = YurisGame::open(&t.0).unwrap();
        for e in crate::engine::YurisEngine.menu().iter().filter(|e| !e.asks.is_empty()) {
            let mut args = vec!["-g".to_owned(), t.0.display().to_string()];
            args.extend(e.args.iter().cloned());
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
            crate::cmd::run(&args, &Task::silent()).unwrap_or_else(|err| panic!("{args:?}: {err:#}"));
        }
        assert!(g.menu_choices("nothing", &g.work()).is_err());
    }

    #[test]
    fn gui_parity_ymv_save_thumbs_and_abi9() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = make("yuris-abi9");
        let dir = &t.0;
        let task = Task::silent();
        // 加一个带 .ymv 的封包（模拟影片资源）。
        crate::assets::tests::pack(&dir.join("pac").join("movie.ypf"), &[("mv\\op.ymv", &crate::movies::tests::sample())]);
        let g = YurisGame::open(dir).unwrap();
        let fields = crate::engine::YurisEngine.settings();
        assert!(fields.is_empty());

        // 1) 全局编码设置生效，脚本与图库按游戏自身数据正常打开。
        let pac = g.children(&Loc::Path(dir.join("pac")), &EngineSettings::new()).unwrap();
        let ys = pac.iter().find(|i| i.name == "ysbin.ypf").unwrap();
        let ys_files = g.children(&ys.loc, &EngineSettings::new()).unwrap();
        let scr_dir = g.children(&ys_files[0].loc, &EngineSettings::new()).unwrap();
        let scene = &scr_dir[1];

        let mut enc_set = EngineSettings::new();
        enc_set.insert(SET_READ_ENCODING.into(), "gbk".into());
        vnab_core::browse::check_settings(&fields, &enc_set).unwrap();
        let c = g.load(&scene.loc, &enc_set, &task).unwrap();
        let Body::Text { lines, .. } = &c.body else { panic!() };
        assert!(!lines.is_empty());
        let tools_top = g.tools(&enc_set);
        assert!(tools_top.iter().any(|x| x.args.starts_with(&["save".into(), "export".into()]) && x.args.contains(&"--encoding".to_owned())));
        assert!(tools_top.iter().any(|x| x.args.starts_with(&["pak".into(), "extract".into()]) && x.args.contains(&"--skip-audio".to_owned())));
        assert!(g.gallery(&enc_set, &task).unwrap().is_some());

        // 2) 外置存档目录 + 存档编码 + 缩略图导出与替换。
        let ext_save_dir = crate::samples::TempDir::new("yuris-ext-save");
        let sd_path = ext_save_dir.0.join("s1.sd");
        let sv = crate::save::tests::sample(crate::ypf::Codec::Zlib, false);
        std::fs::write(&sd_path, sv.build().unwrap()).unwrap();
        let ext_dir_item = Item {
            name: game::file_name(&ext_save_dir.0),
            kind: ItemKind::Dir,
            size: 0,
            count: None,
            time: 0,
            loc: Loc::Path(ext_save_dir.0.clone()),
            tag: Tag::default(),
        };
        let dir_tools = g.item_tools(&ext_dir_item, &enc_set);
        assert_eq!(dir_tools.len(), 2);
        assert!(dir_tools[0].args.contains(&"--encoding".to_owned()) && dir_tools[0].args.contains(&"gbk".to_owned()));
        vnab_core::browse::check_item_menu_bilingual(&ext_dir_item, || {
            (g.item_tools(&ext_dir_item, &enc_set), g.export_actions(&ext_dir_item, &enc_set), g.import_actions(&ext_dir_item, &enc_set))
        })
        .unwrap();
        let sd_item = g.children(&Loc::Path(ext_save_dir.0.clone()), &enc_set).unwrap().remove(0);
        let sd_tools = g.item_tools(&sd_item, &enc_set);
        assert!(sd_tools[0].args.contains(&"--encoding".to_owned()) && sd_tools[0].args.contains(&"gbk".to_owned()));
        vnab_core::browse::check_item_menu_bilingual(&sd_item, || {
            (g.item_tools(&sd_item, &enc_set), g.export_actions(&sd_item, &enc_set), g.import_actions(&sd_item, &enc_set))
        })
        .unwrap();
        let empty = EngineSettings::new();
        // 导出缩略图并替换缩略图写到 save\out。
        let exp_thumb = ext_save_dir.0.join("thumb.png");
        g.export_item(&sd_item.loc, "export_thumbnail", &exp_thumb, &empty, &task).unwrap();
        let mut timg = crate::images::decode(&std::fs::read(&exp_thumb).unwrap()).unwrap();
        timg.rgba[0] ^= 0x77;
        let mod_thumb = ext_save_dir.0.join("thumb_new.png");
        std::fs::write(&mod_thumb, crate::images::to_png(&timg).unwrap()).unwrap();
        g.import_item(&sd_item.loc, "replace_thumbnail", Some(&mod_thumb), &empty, &task).unwrap();
        let out_sd = SAVE_OUT.under(&g.work()).join("s1.sd");
        assert_eq!(crate::save::Save::parse(&std::fs::read(&out_sd).unwrap()).unwrap().picture(2).unwrap(), timg);
        // 外部散落 UTF-8 文本可编辑。
        let ext_txt = ext_save_dir.0.join("notes.txt");
        std::fs::write(&ext_txt, "hello utf8\n").unwrap();
        assert!(g.load(&Loc::Path(ext_txt), &empty, &task).unwrap().edit.is_some());

        // 3) YSMV (.ymv) 通过 pic export -> pic convert --only -> ABI 11 export/import_frames 完整往返。
        let mv_arc = pac.iter().find(|i| i.name == "movie.ypf").unwrap();
        let mv_dir = g.children(&mv_arc.loc, &empty).unwrap().remove(0);
        let ymv_item = g.children(&mv_dir.loc, &empty).unwrap().remove(0);
        assert!(g.item_tools(&ymv_item, &empty).is_empty(), "单项 YMV 未准备 fix_finish 时不重复给出帧导出工具");
        vnab_core::browse::check_item_menu_bilingual(&ymv_item, || {
            (g.item_tools(&ymv_item, &empty), g.export_actions(&ymv_item, &empty), g.import_actions(&ymv_item, &empty))
        })
        .unwrap();
        let ymv_exp_dir = ext_save_dir.0.join("ymv_out");
        assert!(g.export_actions(&ymv_item, &empty).iter().any(|a| a.id == action_id::EXPORT_EDITABLE && a.is_dir));
        g.export_item(&ymv_item.loc, action_id::EXPORT_EDITABLE, &ymv_exp_dir, &empty, &task).unwrap();
        assert!(ymv_exp_dir.join(crate::movies::MANIFEST).is_file());
        // 修改 frames.toml 的帧率并经 import_frames 写回 archive\out\movie.ypf。
        let mf_path = ymv_exp_dir.join(crate::movies::MANIFEST);
        let mf_text = std::fs::read_to_string(&mf_path).unwrap().replace("rate = 30", "rate = 48");
        std::fs::write(&mf_path, mf_text).unwrap();
        g.import_item(&ymv_item.loc, action_id::IMPORT_FRAMES, Some(&ymv_exp_dir), &empty, &task).unwrap();
        let mv_out = Archive::open(&ARCHIVE_OUT.under(&g.work()).join("movie.ypf")).unwrap();
        assert_eq!(crate::movies::Movie::parse(&mv_out.read(0).unwrap()).unwrap().rate, 48);
        drop(mv_out);
        // pic\fix_finish 放入帧目录后右键菜单出现 pic convert --only。
        let fin_ymv = PIC_FIX_FINISH.under(&g.work()).join("movie").join("mv").join("op.ymv");
        std::fs::create_dir_all(&fin_ymv).unwrap();
        for e in std::fs::read_dir(&ymv_exp_dir).unwrap() {
            let e = e.unwrap();
            std::fs::copy(e.path(), fin_ymv.join(e.file_name())).unwrap();
        }
        let ymv_tools = g.item_tools(&ymv_item, &empty);
        assert!(ymv_tools.iter().any(|t| t.args.starts_with(&["pic".into(), "convert".into()]) && t.args.contains(&"--only".to_owned())));
        vnab_core::browse::check_item_menu_bilingual(&ymv_item, || {
            (g.item_tools(&ymv_item, &empty), g.export_actions(&ymv_item, &empty), g.import_actions(&ymv_item, &empty))
        })
        .unwrap();

        // 4) ABI 9 封包成员 replace_image / import_audio / add_member / delete_member / write_item。
        let cg_arc = pac.iter().find(|i| i.name == "cg.ypf").unwrap();
        let cg_children = g.children(&cg_arc.loc, &empty).unwrap();
        let cg_note = cg_children.iter().find(|i| i.name == "note.txt").unwrap();
        let cg_bgm = cg_children.iter().find(|i| i.name == "bgm").unwrap();
        let cg_wav = g.children(&cg_bgm.loc, &empty).unwrap().remove(0);
        let add_src = ext_save_dir.0.join("added.txt");
        std::fs::write(&add_src, b"ADDED_MEMBER").unwrap();
        g.import_item(&cg_arc.loc, "add_member", Some(&add_src), &empty, &task).unwrap();
        g.import_item(&cg_note.loc, "delete_member", None, &empty, &task).unwrap();
        let exp_wav = ext_save_dir.0.join("out.wav");
        g.export_item(&cg_wav.loc, "editable", &exp_wav, &empty, &task).unwrap();
        g.import_item(&cg_wav.loc, "import_audio", Some(&exp_wav), &empty, &task).unwrap();
        g.write_item(&cg_wav.loc, "replace_raw", b"RAW_BYTES", &empty, &task).unwrap();
        let cg_out = Archive::open(&ARCHIVE_OUT.under(&g.work()).join("cg.ypf")).unwrap();
        assert_eq!(cg_out.read(cg_out.index.find("added.txt").unwrap()).unwrap(), b"ADDED_MEMBER");
        assert_eq!(cg_out.read(cg_out.index.find("bgm\\m01.wav").unwrap()).unwrap(), b"RAW_BYTES");
        assert!(cg_out.index.find("note.txt").is_none());
        drop(cg_out);
    }

    /// `open_task` 写入含 update 项数的 `Cat::Read` 单行；`analyze()` 返回结构化概览（徽章、标题、摘要、悬停卡片、精简键值对、对齐封包表）。
    #[test]
    fn overview_and_open_task_are_structured() {
        use std::sync::Mutex;

        use vnab_core::log::{Cat, Record, overview};
        use vnab_core::task::{Level, Sink};

        struct Capture(Arc<Mutex<Vec<Record>>>);
        impl Sink for Capture {
            fn record(&self, r: &Record) {
                self.0.lock().unwrap().push(r.clone());
            }
        }

        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let t = make("overview");

        let recs = Arc::new(Mutex::new(Vec::new()));
        let g = vnab_core::i18n::with_zh(true, || {
            let task = Task::new(Capture(recs.clone()));
            YurisGame::open_task(&t.0, &task).unwrap()
        });
        let lines: Vec<_> = recs.lock().unwrap().iter().filter_map(|r| if let Record::Line(l) = r { Some(l.clone()) } else { None }).collect();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].level, Level::Ok);
        assert_eq!(lines[0].cat, vnab_core::i18n::with_zh(true, || Cat::Read.name()));
        assert!(lines[0].text.contains("3 封包") && lines[0].text.contains("1 update"), "{:?}", lines[0]);
        assert!(!lines[0].value.is_empty());

        for zh in [true, false] {
            vnab_core::i18n::with_zh(zh, || {
                let raw = g.analyze();
                assert!(raw.iter().all(|(_, v)| !v.contains("依据：") && !v.contains("based on:")), "{raw:?}");
                let (meta, grp) = overview::parse("YU-RIS", raw);
                assert!(meta.badge.as_deref().is_some_and(|b| b.starts_with("YU-RIS · 555")), "{meta:?}");
                assert_eq!(meta.title.as_deref(), Some("YU-RIS 555"));
                assert!(meta.summary.as_deref().is_some_and(|s| s.contains("update")), "{meta:?}");
                assert!(meta.tip.as_deref().is_some_and(|tip| tip.contains("YU-RIS · 555") && tip.contains("0x")), "{meta:?}");
                assert!(!meta.warn, "{meta:?}");
                assert_eq!(grp.head.text, "YU-RIS 555");
                assert!(matches!(
                    grp.body.first(),
                    Some(Record::Pairs(ps)) if ps.rows.iter().any(|r| r.value.contains("YSTB XOR 0x"))
                        && ps.rows.iter().any(|r| r.value.contains("cp932"))
                        && ps.rows.iter().any(|r| r.value.contains("YPF 0x"))
                ));
                assert!(matches!(
                    grp.body.get(1),
                    Some(Record::Table(tb)) if tb.columns.iter().any(|c| c.name == "update") && tb.rows.len() == 3
                ));
            });
        }

        // 不匹配的 exe 导致脚本读取失败时，概览降级为警告级别并保留警告键值对。
        std::fs::write(t.0.join("wrong.exe"), crate::exe::tests::image(b"mismatch\0")).unwrap();
        let g_warn = YurisGame::open(&t.0).unwrap();
        vnab_core::i18n::with_zh(true, || {
            let (meta, grp) = overview::parse("YU-RIS", g_warn.analyze());
            assert!(meta.warn, "{meta:?}");
            assert_eq!(grp.head.level, Level::Warn);
            assert!(matches!(grp.body.first(), Some(Record::Pairs(ps)) if ps.rows.iter().any(|r| r.warn)));
        });
    }
}
