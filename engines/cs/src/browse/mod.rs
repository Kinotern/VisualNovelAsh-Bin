//! 资源浏览后端：虚拟文件树、预览解码、工具菜单、修改后的保存与回编。
//! 实现 [`vnab_core::engine::Game`]。
//!
//! 全局的“虚拟路径”开着时，游戏目录列出的就是引擎看到的资源（[`crate::merged`]：补丁包、散文件、类别的封包合并、
//! 算上 update 之后）；关着时照磁盘上的样子列。

pub mod content;
mod evb;
mod items;
pub mod tree;
pub mod vfs;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, bail, ensure};
use vnab_core::Task;
use vnab_core::browse::{
    Content, Edit, EngineSettings, ExportAction, ImportAction, Item, ItemKind, Loc, Media, Produces, SettingField, Tag, Tool, action_id, setting_str,
    virtual_paths, words,
};
use vnab_core::engine::{Engine, Game};
use vnab_core::workplace::ARCHIVE_OUT;

use crate::merged::MergedLoc;
use crate::refs::Index;
use crate::text::Codepage;
use content::Encodings;
use items::item_tools;
use vfs::{CsLoc, Vfs};

// ---------------------------------------------------------------- 设置

/// 引擎专有设置卡片（不提供按引擎的可选设置；全局设置由宿主统一管理，存档形态等特殊参数走命令行）。
pub fn settings() -> Vec<SettingField> {
    Vec::new()
}

fn chosen(s: &str) -> Result<Option<Codepage>> {
    if s.is_empty() { Ok(None) } else { Codepage::parse(s).map(Some) }
}

/// 宿主的两项全局编码设置：`read_encoding`（空 = `auto`，靠试）、`write_encoding`（空 = 按文本里写的编码）。
/// 名字不认得就报错。
fn encodings(s: &EngineSettings) -> Result<Encodings> {
    Ok(Encodings { read: chosen(setting_str(s, "read_encoding", ""))?, write: chosen(setting_str(s, "write_encoding", ""))? })
}

/// 虚拟路径中缺失或无法读取的占位项（无真实文件可导出、导入或运行工具）。
pub(super) fn is_missing(item: &Item) -> bool {
    item.tag.origin.as_ref().is_some_and(|o| o.missing)
}

fn is_binary(item: &Item, ext: &str) -> bool {
    item.tag.media == Media::Binary || matches!(ext, "exe" | "dll")
}

fn safe_leaf_name(item: &Item) -> String {
    let from_loc = item.loc.file_name();
    let candidate = from_loc.rsplit(['\\', '/']).next().unwrap_or("");
    if !candidate.is_empty() {
        return candidate.to_owned();
    }
    item.name.rsplit(['\\', '/']).next().unwrap_or(&item.name).to_owned()
}

fn safe_raw_name(item: &Item) -> String {
    let from_loc = item.loc.raw_name();
    let candidate = from_loc.rsplit(['\\', '/']).next().unwrap_or("");
    if !candidate.is_empty() {
        return candidate.to_owned();
    }
    safe_leaf_name(item)
}

// ---------------------------------------------------------------- 游戏

/// 一个打开的 CatSystem2 游戏。
pub struct CsGame {
    engine: &'static dyn Engine,
    root: PathBuf,
    work: PathBuf,
    vfs: Vfs,
    /// 合并视图（补丁包、散文件、封包）和引用表，第一次用时算。
    index: Mutex<Option<Arc<Index>>>,
    /// 回编用的游戏上下文（打开过的封包、密钥）。
    ctx: Mutex<Option<crate::game::Game>>,
}

/// 紧凑计数表达：中文用 `12 封包` / `1 806 成员`，英文自动处理单复数 `1 archive` / `12 archives`。
use vnab_kit::cli::qty;

/// 仅读文件头前 72 字节，判断 `.int` 封包是否标记了 `__key__.dat` 加密。
fn file_is_encrypted_int(path: &Path) -> bool {
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let mut buf = [0u8; 72];
    let mut n = 0;
    while n < buf.len() {
        match std::io::Read::read(&mut f, &mut buf[n..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => n += k,
        }
    }
    crate::int::is_encrypted(&buf[..n])
}

impl CsGame {
    /// `work` 为空时是 `<游戏>workplace`。
    pub fn new(engine: &'static dyn Engine, root: &Path, work: Option<PathBuf>) -> Self {
        crate::fsx::protect(root);
        let work = work.unwrap_or_else(|| root.join("workplace"));
        Self { engine, root: root.to_path_buf(), work, vfs: Vfs::new(root), index: Mutex::default(), ctx: Mutex::new(None) }
    }

    /// 带任务打开游戏（界面）：预读全部 `.int` 封包索引写入缓存，报进度并响应取消，最后输出一行 `Cat::Read` 汇总。
    pub fn open_task(engine: &'static dyn Engine, root: &Path, work: Option<PathBuf>, task: &Task) -> Result<Self> {
        use vnab_core::log::{Cat, Line, secs};

        let started = std::time::Instant::now();
        task.check()?;
        let game = Self::new(engine, root, work);
        let archives = crate::game::archives(root)?;
        task.stage(tr!("读取封包索引", "Reading archive indexes"), archives.len() as u64);
        let key_res = crate::int::game_key(root);
        let key = key_res.as_ref().ok().copied().flatten();
        let mut missing_key = key_res.is_err();
        let mut members = 0usize;
        let mut encrypted = 0usize;
        let mut unreadable = 0usize;
        for p in &archives {
            task.check()?;
            task.detail(crate::game::file_name(p));
            match game.vfs.open_archive_with_key(p, key) {
                Ok(arc) => {
                    members += arc.archive.entries.len();
                    if arc.archive.encrypted() {
                        encrypted += 1;
                    }
                }
                Err(_) => {
                    unreadable += 1;
                    if key.is_none() && file_is_encrypted_int(p) {
                        missing_key = true;
                    }
                }
            }
            task.advance(1);
        }
        task.end_quiet();
        let base = format!("{} · {}", crate::many(archives.len(), "封包", "archives"), crate::many(members, "成员", "members"));
        let line = if missing_key {
            Line::warn(Cat::Read, trf!("{base}（缺密钥）", "{base} (missing key)"))
        } else if unreadable > 0 {
            Line::warn(Cat::Read, trf!("{base}（{}无法读取）", "{base} ({} unreadable)", crate::many(unreadable, "封包", "archives")))
        } else if encrypted > 0 {
            Line::ok(Cat::Read, trf!("{base}（Blowfish-LE）", "{base} (Blowfish-LE)"))
        } else {
            Line::ok(Cat::Read, base)
        };
        task.put(line.value(secs(started.elapsed().as_secs_f64())));
        Ok(game)
    }

    /// 合并视图和引用表（与 `self.vfs` 共享已打开的 `.int` 封包并并行打开未缓存封包）。
    fn index(&self, task: &Task) -> Result<Arc<Index>> {
        let mut slot = self.index.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(m) = &*slot {
            return Ok(m.clone());
        }
        let table = vfs::vpath_table(&self.root)?;
        let started = std::time::Instant::now();
        let merged = Arc::new(crate::merged::Merged::build_with(&self.root, &table, task, |p, k| self.vfs.open_archive_with_key(p, k))?);
        let updated: usize = merged.files.iter().map(|f| f.over.len()).sum();
        let count_text = if updated > 0 {
            trf!("{}（{}）", "{} ({})", crate::many(merged.files.len(), "文件", "files"), crate::many(updated, "update", "updates"))
        } else {
            crate::many(merged.files.len(), "文件", "files")
        };
        let text = trf!("合并视图  {count_text}", "Merged view  {count_text}");
        task.put(vnab_core::log::Line::ok(vnab_core::log::Cat::Read, text).value(vnab_core::log::secs(started.elapsed().as_secs_f64())));
        task.check()?;
        task.stage(tr!("算引用关系", "Working out references"), 0);
        let i = Arc::new(Index::build(merged));
        task.end_quiet();
        *slot = Some(i.clone());
        Ok(i)
    }

    /// 若合并视图已就绪则返回共享的 `Arc<Merged>`（不主动触发构建）。
    fn cached_merged(&self) -> Option<Arc<crate::merged::Merged>> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|i| i.merged.clone())
    }

    /// 获取或构建 `Detector`：共享当前会话的 `Arc<Merged>`，避免重复 `Merged::build`。
    pub(super) fn detector(&self) -> Result<Arc<crate::tables::Detector>> {
        if let Ok(idx) = self.index(&Task::silent()) {
            return crate::tables::Detector::of_game_with_merged(&self.root, &idx.merged);
        }
        crate::tables::Detector::of_game(&self.root)
    }

    /// 列表里的各项带上内容种类与引用。引用表算不出来（没有 startup.xml……）时只按名字给种类，不标引用；
    /// 取消了是错。
    fn tagged(&self, mut items: Vec<Item>, task: &Task) -> Result<Vec<Item>> {
        let index = match self.index(task) {
            Ok(i) => Some(i),
            Err(e) if vnab_core::task::is_cancelled(&e) => return Err(e),
            Err(e) => {
                task.put(vnab_core::log::Line::warn(vnab_core::log::Cat::Read, format!("{e:#}")));
                None
            }
        };
        if let Some(x) = &index {
            let locs: Vec<&Loc> = items.iter().filter(|i| i.kind == ItemKind::File).map(|i| &i.loc).collect();
            x.merged.prefetch_update_same_as_base(&locs);
        }
        for i in items.iter_mut().filter(|i| i.kind == ItemKind::File) {
            i.tag = match &index {
                Some(x) => x.tag(&i.loc, &i.name),
                None => Tag::media(crate::refs::media_of(&i.name)),
            };
        }
        Ok(items)
    }

    /// 虚拟路径视图的根：各合并命名空间 + 游戏根目录里其余正常磁盘文件/目录（不屏蔽 exe/dll/配置/存档等）。
    fn virtual_root(&self, task: &Task) -> Result<Vec<Item>> {
        let index = self.index(task)?;
        let mut items = self.tagged(index.merged.items(""), task)?;
        let seen: std::collections::HashSet<String> = items.iter().map(|i| i.name.to_lowercase()).collect();
        let norm_path = |p: &Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
        let work_key = norm_path(&self.work);
        for e in std::fs::read_dir(&self.root).with_context(|| trf!("无法读取 {}", "Cannot read {}", self.root.display()))? {
            let e = e.with_context(|| trf!("无法读取 {}", "Cannot read {}", self.root.display()))?;
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if norm_path(&p) == work_key || name.eq_ignore_ascii_case(".bk") || seen.contains(&name.to_lowercase()) {
                continue;
            }
            let meta = e.metadata().with_context(|| trf!("无法读取 {}", "Cannot read {}", p.display()))?;
            let time = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
            if meta.is_dir() {
                items.push(Item { name, kind: ItemKind::Dir, size: 0, count: None, time, loc: Loc::Path(p), tag: Tag::default() });
            } else {
                if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("int")) && vfs::is_archive(&p) {
                    continue;
                }
                let tag = Tag::media(crate::refs::media_of(&name));
                let kind = if evb::probe(&p) { ItemKind::Archive } else { ItemKind::File };
                items.push(Item { name, kind, size: meta.len(), count: None, time, loc: Loc::Path(p), tag });
            }
        }
        items.sort_by(|a, b| {
            let a_is_file = !matches!(a.kind, ItemKind::Group | ItemKind::Dir);
            let b_is_file = !matches!(b.kind, ItemKind::Group | ItemKind::Dir);
            a_is_file.cmp(&b_is_file).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(items)
    }

    /// 回编用的游戏上下文（第一次用时建，之后复用打开过的封包）。
    fn with_ctx<T>(&self, task: &Task, f: impl FnOnce(&mut crate::game::Game) -> Result<T>) -> Result<T> {
        let mut slot = self.ctx.lock().unwrap_or_else(PoisonError::into_inner);
        let ctx = match &mut *slot {
            Some(c) => c,
            None => slot.insert(crate::game::Game::new(Some(self.root.clone()), Some(self.work()), task)?),
        };
        ctx.task = task.clone();
        let r = f(ctx);
        // 回封以后 archive\out 里的封包变了：下次重开。
        *slot = None;
        r
    }

    /// 工具菜单里的命令带上设置里的编码：导出类带读取编码，导入类带写回编码（msg import 两个都带）；没设的不带。
    /// 存档导出同时带上设置里的记录形态参数（`--text` / `--vars` / `--nested`）。编码名照设置写的原样带上，不认得的由命令报错。
    fn with_encoding(args: &[&str], inputs: &[String], s: &EngineSettings) -> Vec<String> {
        let set = |key: &str| Some(setting_str(s, key, "").to_owned()).filter(|v| !v.is_empty());
        let (read, write) = (set("read_encoding"), set("write_encoding"));
        let (read, write) = match (args.first().copied(), args.get(1).copied()) {
            (Some("scr" | "data" | "msg" | "save"), Some("export")) => (read, None),
            (Some("scr" | "data" | "save"), Some("import")) => (None, write),
            (Some("msg"), Some("import")) => (read, write),
            _ => (None, None),
        };
        let mut v: Vec<String> = args.iter().map(|s| (*s).to_owned()).chain(inputs.iter().cloned()).collect();
        // msg import 的 --encoding 是写回编码，读取编码是 --read-encoding；其余命令只有一个 --encoding。
        let read_flag = if args.first() == Some(&"msg") && args.get(1) == Some(&"import") { "--read-encoding" } else { "--encoding" };
        if let Some(cp) = read {
            v.extend([read_flag.to_owned(), cp]);
        }
        if let Some(cp) = write {
            v.extend(["--encoding".to_owned(), cp]);
        }
        v
    }

    /// 解析封包的原始路径与输出路径，用于 `add_member` / `delete_member` 增量回封。
    fn archive_edit_paths(&self, arc_path: &Path) -> Result<(PathBuf, PathBuf, PathBuf)> {
        let arc_name = crate::game::file_name(arc_path);
        let out_dir = ARCHIVE_OUT.under(&self.work);
        let out_path = out_dir.join(&arc_name);
        let orig_path = if arc_path.starts_with(&out_dir) {
            let candidate = self.root.join(&arc_name);
            if candidate.is_file() { candidate } else { arc_path.to_path_buf() }
        } else {
            arc_path.to_path_buf()
        };
        let base_path = if out_path.is_file() && out_path != orig_path {
            vnab_kit::incremental::base_archive(&orig_path, &out_path, |_| Ok(true))?
        } else if out_path.is_file() && out_path == orig_path {
            out_path.clone()
        } else {
            orig_path.clone()
        };
        Ok((orig_path, base_path, out_path))
    }

    /// 流式增量修改封包成员（增删）并原子写到 `archive\out\<封包>`，写入底包指纹。
    /// 直接 mmap 原底包并将未改动成员原样流式拷贝到 1 MiB `BufWriter`，不将整包读入内存或重新加解密未改动成员；
    /// 释放 mmap 后再由 `atomic_write` 原子替换目标文件。
    fn mutate_archive(&self, arc_path: &Path, f: impl FnOnce(&crate::game::OpenInt, &mut std::io::BufWriter<std::fs::File>) -> Result<()>) -> Result<PathBuf> {
        let (orig_path, base_path, out_path) = self.archive_edit_paths(arc_path)?;
        let key = crate::int::game_key(&self.root)?;
        vnab_kit::incremental::atomic_write(&out_path, |tmp| {
            let base = crate::game::OpenInt::open(&base_path, key)?;
            let mut out = std::io::BufWriter::with_capacity(1 << 20, crate::fsx::create(tmp)?);
            f(&base, &mut out)?;
            let file = out.into_inner().map_err(|e| e.into_error())?;
            file.sync_all()?;
            drop(base);
            Ok(())
        })?;
        if orig_path != out_path {
            let _ = vnab_kit::incremental::record_base_stamp(&orig_path, &out_path);
        }
        self.vfs.forget();
        Ok(out_path)
    }

    /// 识别单项在游戏中的类型（含 FES 登记的无签名表）。
    fn detect_kind(&self, loc: &Loc, bytes: &[u8]) -> crate::kinds::Kind {
        let name = loc.file_name();
        let kind = crate::kinds::detect(&name, bytes);
        if kind != crate::kinds::Kind::Other {
            return kind;
        }
        let Ok(d) = self.detector() else { return kind };
        let table = vfs::vpath_table(&self.root).ok();
        let int = match loc {
            Loc::Engine(_) => loc.engine::<CsLoc>().map(|c| c.arc().name()),
            Loc::Path(_) => table.as_ref().and_then(|t| vfs::vpath_of(loc, &self.root, t).and_then(|v| t.find(v.split(':').next()?).map(|c| c.int.clone()))),
        };
        let member = loc.engine::<CsLoc>().and_then(|c| c.member().map(str::to_owned)).unwrap_or(name);
        d.kind(int.as_deref(), &member, bytes)
    }
}

impl Game for CsGame {
    fn engine(&self) -> &'static dyn Engine {
        self.engine
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn work(&self) -> PathBuf {
        self.work.clone()
    }

    fn children(&self, loc: &Loc, settings: &EngineSettings) -> Result<Vec<Item>> {
        self.children_task(loc, settings, &Task::silent())
    }

    /// 第一次列出时要打开全部 INT、建合并视图和引用表：报进度（每个类别、每个 INT 一格），能取消。
    fn children_task(&self, loc: &Loc, settings: &EngineSettings, task: &Task) -> Result<Vec<Item>> {
        if evb::handles(loc) || matches!(loc,Loc::Path(p) if evb::probe(p)) {
            return evb::children(loc, &self.root, task);
        }
        match loc {
            Loc::Path(p) if *p == self.root && virtual_paths(settings) => self.virtual_root(task),
            Loc::Path(p) if p.is_dir() => {
                let mut items = self.vfs.dir_children(p)?;
                if virtual_paths(settings) && *p != self.root && !p.starts_with(&self.work) {
                    match self.index(task) {
                        Ok(index) => items.retain(|it| !matches!(&it.loc, Loc::Path(fp) if index.merged.is_merged_archive(fp))),
                        Err(e) if vnab_core::task::is_cancelled(&e) => return Err(e),
                        Err(e) => task.put(vnab_core::log::Line::warn(vnab_core::log::Cat::Read, format!("{e:#}"))),
                    }
                }
                self.tagged(items, task)
            }
            Loc::Path(p) if vfs::is_archive(p) => {
                let arc = self.vfs.open_archive(p)?;
                self.tagged(vfs::arc_children(&arc, ""), task)
            }
            Loc::Path(_) => Ok(Vec::new()),
            Loc::Engine(_) if loc.engine::<MergedLoc>().is_some() => {
                self.tagged(loc.engine::<MergedLoc>().map(|m| m.merged.items(&m.dir)).unwrap_or_default(), task)
            }
            Loc::Engine(_) => match loc.engine::<CsLoc>() {
                Some(CsLoc::ArcDir { arc, prefix }) => self.tagged(vfs::arc_children(arc, prefix), task),
                Some(CsLoc::Entry { .. }) | None => Ok(Vec::new()),
            },
        }
    }

    fn is_archive(&self, path: &Path) -> bool {
        vfs::is_archive(path) || evb::probe(path)
    }

    fn load(&self, loc: &Loc, settings: &EngineSettings, task: &Task) -> Result<Content> {
        if evb::handles(loc) {
            task.check()?;
            return evb::load(loc);
        }
        // 游戏自己的文件：有没有 update、是不是别人的 update。
        let own = match loc {
            Loc::Path(p) => p.starts_with(&self.root) && !p.starts_with(&self.work),
            Loc::Engine(_) => loc.engine::<CsLoc>().is_some_and(|l| l.arc().path.parent() == Some(self.root.as_path())),
        };
        let index_res = if own { Some(self.index(&Task::silent())) } else { None };
        let merged_opt = index_res.as_ref().and_then(|r| r.as_ref().ok()).map(|i| i.merged.clone()).or_else(|| self.cached_merged());
        let mut c = content::load(loc, &self.root, &self.work(), encodings(settings)?, settings, merged_opt.as_ref(), task)?;
        if let Some(res) = index_res {
            match res {
                Ok(i) => {
                    c.notes.extend(i.merged.notes(loc));
                    if let vnab_core::browse::Body::Text { lines: new_lines, .. } = &c.body
                        && !c.info.starts_with(tr!("二进制", "Binary"))
                        && let Some((base_loc, base_name)) = i.merged.overridden_base(loc)
                        && let Ok(enc) = encodings(settings)
                        && let Ok(base_c) = content::load(&base_loc, &self.root, &self.work(), enc, settings, Some(&i.merged), task)
                        && let vnab_core::browse::Body::Text { lines: old_lines, .. } = &base_c.body
                        && !base_c.info.starts_with(tr!("二进制", "Binary"))
                    {
                        c.diff = Some(Box::new(vnab_core::diff::diff_lines(old_lines, new_lines, base_name)));
                    }
                }
                Err(e) => c.notes.push(trf!("无法确定引擎读取哪一份：{e:#}", "Cannot determine which copy the engine reads: {e:#}")),
            }
        }
        Ok(c)
    }

    /// 顶栏“工具 ▾”：整个游戏的，和每个封包的（和右键那个封包给的一样；只读索引）。
    fn tools(&self, settings: &EngineSettings) -> Vec<Tool> {
        let whole = tr!("整个游戏", "Whole game");
        let a = |args: &[&str]| Self::with_encoding(args, &[], settings);
        use vnab_core::workplace::{ANALYSIS_NATIVES, ARCHIVE_UNPACK, PIC_NEW, PIC_PNG, Text};
        let (out_to, back) = (items::out_to, items::back);
        let mut out = vec![
            Tool::new(words::game_info(), tr!("文件名密钥、宿主函数表、各封包", "name key, host tables, archives"), a(&["info"])).info(),
            Tool::new(words::unpack_all(), out_to(ARCHIVE_UNPACK), a(&["pak", "extract"])).produces(vnab_core::browse::Produces::Original),
            Tool::new(words::export_all_disasm(), out_to(Text::Scr.txt()), a(&["scr", "export"])),
            Tool::new(words::export_all_pairs(), out_to(Text::Msg.txt()), a(&["msg", "export"])),
            Tool::new(words::export_all_png(), out_to(PIC_PNG), a(&["pic", "export"])),
            Tool::new(words::export_all_data(), out_to(Text::Data.txt()), a(&["data", "export"])),
            Tool::new(tr!("导出宿主函数表", "Export host function tables"), out_to(ANALYSIS_NATIVES), a(&["scr", "natives"])),
            Tool::new(words::save_export_all(), out_to(Text::Save.txt()), a(&["save", "export"])),
            Tool::new(words::build_scripts(), back(Text::Scr.wk()), a(&["scr", "import"])).write(),
            Tool::new(words::import_pairs(), back(Text::Msg.wk()), a(&["msg", "import"])).write(),
            Tool::new(words::convert_png(), items::convert_note(), a(&["pic", "convert"])).write(),
            Tool::new(words::import_png(), back(PIC_NEW), a(&["pic", "import"])).write(),
            Tool::new(words::build_data(), back(Text::Data.wk()), a(&["data", "import"])).write(),
            Tool::new(words::repack(), back(ARCHIVE_UNPACK), a(&["pak", "pack"])).write(),
            Tool::new(words::save_import_all(), items::save_back(), a(&["save", "import"])).write(),
        ]
        .into_iter()
        .map(|t| t.group(whole))
        .collect::<Vec<_>>();
        match crate::game::archives(&self.root) {
            Ok(list) => {
                for p in list {
                    let name = crate::game::file_name(&p);
                    match self.vfs.open_archive(&p) {
                        Ok(arc) => out.extend(items::archive_tools(self, &arc, &name, settings).into_iter().map(|t| t.group(name.clone()))),
                        Err(e) => out.push(Tool::new(tr!("无法打开", "Cannot be opened"), format!("{e:#}"), a(&["info"])).info().group(name)),
                    }
                }
            }
            Err(e) => out.push(Tool::new(tr!("封包列不出来", "Archives cannot be listed"), format!("{e:#}"), a(&["info"])).info().group(whole)),
        }
        out
    }

    /// 一项的右键工具：封包、封包里的文件夹、虚拟路径里的文件夹、成员、游戏目录里的散文件、别处的文件（如存档）、exe。
    /// 参数不带 `-g`（宿主补上）。
    fn item_tools(&self, item: &Item, settings: &EngineSettings) -> Vec<Tool> {
        item_tools(self, item, settings)
    }

    /// 交互菜单提问的列表：`archives` = 游戏目录里的 KIF 封包（文件名就是命令行参数；显示名带成员数与大小）。
    fn menu_choices(&self, source: &str, _work: &Path) -> Result<Vec<(String, String)>> {
        if source != crate::cmd::menu::ARCHIVES {
            anyhow::bail!("{}", trf!("未知的菜单列表 {source}", "unknown menu list {source}"));
        }
        Ok(crate::game::archives(&self.root)?
            .into_iter()
            .map(|p| {
                let name = crate::game::file_name(&p);
                let size = std::fs::metadata(&p).map_or(0, |m| m.len());
                let label = match self.vfs.open_archive(&p) {
                    Ok(a) => format!(
                        "{name} — {}{}{}",
                        vnab_core::log::items(a.archive.entries.len(), "个成员", "members"),
                        tr!("，", ", "),
                        vnab_core::log::size(size)
                    ),
                    Err(e) => trf!("{name} — 无法打开：{e:#}", "{name} — cannot be opened: {e:#}"),
                };
                (name, label)
            })
            .collect())
    }

    /// 引擎概览（资源浏览器顶栏徽章、悬停卡片、精简键值对与对齐封包表），复用已打开封包缓存。
    fn analyze(&self) -> Vec<(String, String)> {
        use std::collections::{HashMap, HashSet};
        use vnab_core::log::{Table, count, overview, size};

        let mut out = Vec::new();
        let mut warnings: Vec<String> = Vec::new();

        // 1. 解析文件名密钥与来源（已带内存与磁盘缓存）。
        let (key_info, key_missing_err) = match crate::int::game_key_source(&self.root) {
            Ok(info) => (info, false),
            Err(e) => {
                warnings.push(trf!("文件名密钥：{e:#}", "Name key: {e:#}"));
                (None, true)
            }
        };
        let key = key_info.as_ref().map(|(k, _)| *k);

        // 2. 枚举主程序与封包，复用 `self.vfs` 缓存收集成员数、大小与加密状态。
        let exe_names = match crate::int::game_exes(&self.root) {
            Ok(list) => list.iter().map(|p| crate::game::file_name(p)).collect::<Vec<_>>(),
            Err(e) => {
                warnings.push(trf!("主程序：{e:#}", "Executables: {e:#}"));
                Vec::new()
            }
        };
        let archive_paths = match crate::game::archives(&self.root) {
            Ok(list) => list,
            Err(e) => {
                warnings.push(trf!("封包：{e:#}", "Archives: {e:#}"));
                Vec::new()
            }
        };
        if let Err(e) = crate::merged::patch_files_for(&self.root, &archive_paths) {
            warnings.push(format!("{e:#}"));
        }

        struct ArcRow {
            path: PathBuf,
            name: String,
            is_patch: bool,
            patch_num: Option<u32>,
            opened: Option<Arc<crate::game::OpenInt>>,
            bytes: u64,
        }

        let mut rows = Vec::with_capacity(archive_paths.len());
        let mut total_members = 0usize;
        let mut encrypted_count = 0usize;
        let mut unreadable_count = 0usize;
        let mut missing_key = key_missing_err;

        for p in archive_paths {
            let name = crate::game::file_name(&p);
            let patch_num = crate::merged::patch_number(&name);
            let is_patch = patch_num.is_some();
            let bytes = std::fs::metadata(&p).map_or(0, |m| m.len());
            let opened = match self.vfs.open_archive_with_key(&p, key) {
                Ok(arc) => {
                    total_members += arc.archive.entries.len();
                    if arc.archive.encrypted() {
                        encrypted_count += 1;
                    }
                    Some(arc)
                }
                Err(e) => {
                    unreadable_count += 1;
                    if key.is_none() && file_is_encrypted_int(&p) {
                        missing_key = true;
                    }
                    warnings.push(trf!("{name}：{e:#}", "{name}: {e:#}"));
                    None
                }
            };
            rows.push(ArcRow { path: p, name, is_patch, patch_num, opened, bytes });
        }

        // 3. 统计各封包的 update 覆盖数：优先复用已就绪合并视图，否则直接按补丁包优先序在内存快速统计。
        let mut updated_by_path: HashMap<PathBuf, usize> = HashMap::new();
        if let Some(merged) = self.cached_merged() {
            for f in &merged.files {
                for over in &f.over {
                    if let crate::merged::Src::Member(arc, _) = over {
                        *updated_by_path.entry(arc.path.clone()).or_default() += 1;
                    }
                }
            }
        } else {
            let mut patch_idxs: Vec<usize> = rows.iter().enumerate().filter_map(|(i, r)| r.patch_num.map(|_| i)).collect();
            patch_idxs.sort_by(|&a, &b| rows[b].patch_num.cmp(&rows[a].patch_num).then_with(|| rows[a].name.cmp(&rows[b].name)));
            let mut shadowed: HashSet<String> = HashSet::new();
            for i in patch_idxs {
                if let Some(arc) = &rows[i].opened {
                    let mut up = 0usize;
                    let mut own = Vec::with_capacity(arc.archive.entries.len());
                    for e in &arc.archive.entries {
                        let norm = crate::merged::normal(&e.name);
                        if shadowed.contains(&norm) {
                            up += 1;
                        }
                        own.push(norm);
                    }
                    if up > 0 {
                        *updated_by_path.entry(rows[i].path.clone()).or_default() += up;
                    }
                    shadowed.extend(own);
                }
            }
            if !shadowed.is_empty() {
                for r in &rows {
                    if r.is_patch {
                        continue;
                    }
                    if let Some(arc) = &r.opened {
                        let up = arc.archive.entries.iter().filter(|e| shadowed.contains(&crate::merged::normal(&e.name))).count();
                        if up > 0 {
                            *updated_by_path.entry(r.path.clone()).or_default() += up;
                        }
                    }
                }
            }
        }
        let total_updates: usize = updated_by_path.values().sum();
        let any_update = total_updates > 0;

        // 4. 虚拟路径（startup.xml，已按目录缓存）。
        let vpath_info = match vfs::vpath_table(&self.root) {
            Ok(t) => {
                let total = t.categories.len();
                let active = t.used(|p| !p.is_empty() && self.root.join(p).exists()).count();
                Some((total, active))
            }
            Err(e) => {
                warnings.push(trf!("startup.xml：{e:#}", "startup.xml: {e:#}"));
                None
            }
        };

        let mut patch_names: Vec<(u32, String)> = rows.iter().filter_map(|r| r.patch_num.map(|n| (n, r.name.clone()))).collect();
        patch_names.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let patch_chain: Vec<String> = patch_names.into_iter().map(|(_, n)| n).collect();

        // 5. 顶栏徽章、标题、右侧摘要、告警级别与悬停卡片。
        let (badge, enc_short) = if missing_key {
            (tr!("CatSystem2 · 缺密钥", "CatSystem2 · Missing key"), tr!("缺密钥", "Missing key"))
        } else if encrypted_count > 0 {
            ("CatSystem2 · Blowfish-LE", "Blowfish-LE")
        } else {
            (tr!("CatSystem2 · 明文", "CatSystem2 · Plain"), tr!("无加密", "Plain"))
        };
        let n_arc = rows.len();
        let base_summary = format!("{enc_short} · {}", qty(n_arc, "封包", "archives"));
        let summary = if total_updates > 0 { format!("{base_summary} · {}", qty(total_updates, "update", "updates")) } else { base_summary };
        let has_warn = missing_key || unreadable_count > 0 || !warnings.is_empty();

        let source_text = key_info.as_ref().map(|(_, src)| match src {
            crate::int::KeySource::Given => tr!("--name-key 指定", "given by --name-key").to_owned(),
            crate::int::KeySource::Exe(p) => format!("{} V_CODE2", crate::game::file_name(p)),
            crate::int::KeySource::Found => tr!("内容签名反推", "recovered from signatures").to_owned(),
        });
        let encoding_text = crate::text::ENGINE.name().to_owned();
        let host_summary = crate::game::host_tables_summary(&self.root);

        let mut tip_lines = vec![badge.to_owned()];
        if missing_key {
            tip_lines.push(tr!("加密：缺失密钥（需要 --name-key）", "Encryption: Missing key (requires --name-key)").to_owned());
        } else if let Some((k, _)) = &key_info {
            let src = source_text.as_deref().unwrap_or_default();
            if encrypted_count > 0 {
                tip_lines.push(trf!("加密：Blowfish-LE · 0x{:08X}（{src}）", "Encryption: Blowfish-LE · 0x{:08X} ({src})", k.0));
            } else {
                tip_lines.push(trf!("加密：无（密钥 0x{:08X}）", "Encryption: None (key 0x{:08X})", k.0));
            }
        } else {
            tip_lines.push(tr!("加密：无（明文）", "Encryption: None (plain)").to_owned());
        }
        tip_lines.push(trf!("编码：{encoding_text}", "Encoding: {encoding_text}"));
        tip_lines.push(trf!("封包：{} · {}", "Archives: {} · {}", qty(n_arc, "封包", "archives"), qty(total_members, "成员", "members")));
        if let Some(first_warn) = warnings.first() {
            tip_lines.push(trf!("警告：{first_warn}", "Warning: {first_warn}"));
        }

        overview::push_badge(&mut out, badge);
        overview::push_title(&mut out, "CatSystem2");
        overview::push_summary(&mut out, summary);
        if has_warn {
            overview::push_warn_level(&mut out);
        }
        overview::push_tip(&mut out, tip_lines.join("\n"));

        // 6. 精简语义键值对。
        if !exe_names.is_empty() {
            let exe_val = if exe_names.len() > 2 { trf!("{} 等 {} 个", "{} ({} exes)", exe_names[0], exe_names.len()) } else { exe_names.join(" · ") };
            overview::push_pair(&mut out, tr!("主程序", "Executable"), exe_val);
        }
        if missing_key {
            overview::push_warn_pair(&mut out, tr!("加密", "Encryption"), tr!("缺失密钥（需要 --name-key）", "Missing key (requires --name-key)"));
        } else if let Some((k, _)) = &key_info {
            let src = source_text.as_deref().unwrap_or_default();
            let val = if encrypted_count > 0 {
                trf!("Blowfish-LE + MT19937 52字母轮换 · 密钥 0x{:08X}（{src}）", "Blowfish-LE + MT19937 52-letter rot · key 0x{:08X} ({src})", k.0)
            } else {
                trf!("无（检测到密钥 0x{:08X}）", "None (key 0x{:08X} found)", k.0)
            };
            overview::push_pair(&mut out, tr!("加密", "Encryption"), val);
        } else {
            overview::push_pair(&mut out, tr!("加密", "Encryption"), tr!("无", "None"));
        }
        overview::push_pair(&mut out, tr!("编码", "Encoding"), encoding_text);
        if let Some(hs) = host_summary {
            overview::push_pair(&mut out, tr!("宿主表", "Host tables"), hs);
        }
        if let Some((total, active)) = vpath_info {
            let mut vp = if active > 0 && active != total {
                trf!("{}（{} 生效）", "{} ({} active)", qty(total, "类别", "categories"), count(active))
            } else {
                qty(total, "类别", "categories")
            };
            if !patch_chain.is_empty() {
                vp = trf!("{vp}（{}）", "{vp} ({})", patch_chain.join(" → "));
            }
            overview::push_pair(&mut out, tr!("虚拟路径", "Virtual paths"), vp);
        } else if !patch_chain.is_empty() {
            overview::push_pair(&mut out, tr!("补丁顺序", "Patch order"), patch_chain.join(" → "));
        }
        for w in warnings {
            overview::push_warn_pair(&mut out, tr!("警告", "Warning"), w);
        }

        // 7. 对齐封包汇总表：封包 | 成员> | [update>] | 大小> | 压缩 | 加密（无 update 时隐藏 update 列）。
        let mut cols: Vec<&str> = vec![tr!("封包", "Archive"), tr!("成员>", "Members>")];
        if any_update {
            cols.push("update>");
        }
        cols.push(tr!("大小>", "Size>"));
        cols.push(tr!("压缩", "Compression"));
        cols.push(tr!("加密", "Encryption"));
        let mut table = Table::new(&cols);
        for r in rows {
            let (mem_cell, comp_cell, enc_cell) = match &r.opened {
                Some(arc) => {
                    let comp = crate::game::archive_compression_summary(&arc.archive);
                    let enc = match (r.is_patch, arc.archive.encrypted()) {
                        (true, true) => tr!("补丁 · Blowfish-LE", "Patch · Blowfish-LE"),
                        (true, false) => tr!("补丁", "Patch"),
                        (false, true) => "Blowfish-LE",
                        (false, false) => tr!("无", "None"),
                    };
                    (count(arc.archive.entries.len()), comp, enc)
                }
                None => ("-".to_owned(), "-", tr!("无法读取", "Unreadable")),
            };
            let mut row = vec![r.name, mem_cell];
            if any_update {
                let up = updated_by_path.get(&r.path).copied().unwrap_or(0);
                row.push(if r.opened.is_some() { count(up) } else { "-".to_owned() });
            }
            row.push(size(r.bytes));
            row.push(comp_cell.to_owned());
            row.push(enc_cell.to_owned());
            table.row(row);
        }
        overview::push_table(&mut out, &table);
        out
    }

    fn rebuild(&self, edit: &Edit, text: &str, settings: &EngineSettings, task: &Task) -> Result<String> {
        let work = self.work();
        let shown = |p: &Path| vnab_core::log::path(p, &[&work, &self.root]);
        let saved = shown(&edit.saved);
        if edit.kind == content::EDIT_FILE {
            crate::fsx::write(&edit.saved, text.as_bytes())?;
            return Ok(format!("→ {saved}"));
        }
        let input =
            edit.kind.strip_prefix(content::EDIT_RESOURCE).with_context(|| trf!("未知的回编方式 {}", "unknown rebuild recipe {}", edit.kind))?.to_owned();
        let enc = encodings(settings)?;
        self.with_ctx(task, |g| {
            let t = g.targets(std::slice::from_ref(&input), &[])?.into_iter().next().context(tr!("找不到原文件", "Original file not found"))?;
            let orig = t.read()?;
            let kind = g.kind_of(&t, &orig)?;
            // 先校验并回编成功，再原子落盘更新工作稿，避免坏文本覆盖已有 wk。
            let new = crate::kinds::from_text_with(kind, &orig, text, enc.write_for(kind))?;
            crate::fsx::write(&edit.saved, text.as_bytes())?;
            if new == orig {
                return Ok(trf!("→ {saved} — 和原文件相同，不回封", "→ {saved} — identical to the original; not packed"));
            }
            let out = g.write_out(vec![(t, new)])?;
            self.vfs.forget();
            let packed: Vec<String> = out.iter().map(|p| shown(p)).collect();
            Ok(trf!("→ {saved}，回封到 {}", "→ {saved}, packed into {}", packed.join(tr!("，", ", "))))
        })
    }

    fn export_port(&self, out: &Path, options: &vnab_core::port::PortOptions, settings: &EngineSettings, task: &Task) -> Result<String> {
        crate::port::export(&self.root, out, options, encodings(settings)?.read, task)
    }

    fn gallery(&self, settings: &EngineSettings, task: &Task) -> Result<Option<Arc<dyn vnab_core::engine::Gallery>>> {
        let idx = self.index(task)?;
        let loaded = crate::viewer::load_with_merged(&self.root, &idx.merged, encodings(settings)?.read, task)?;
        Ok(Some(Arc::new(crate::viewer::CsGallery::new(loaded, self.work()))))
    }

    fn export_actions(&self, item: &Item, _settings: &EngineSettings) -> Vec<ExportAction> {
        if is_missing(item) || item.kind != ItemKind::File {
            return Vec::new();
        }
        let ext = crate::game::ext_of(&item.name);
        if is_binary(item, &ext) {
            return Vec::new();
        }
        let leaf = safe_leaf_name(item);
        let mut actions = Vec::new();
        if matches!(ext.as_str(), "hg3" | "hg2") {
            actions.push(
                ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_frames_dir(), &leaf).note("PNG + frames.toml").dir().produces(Produces::Png),
            );
        } else if ext == "png" {
            actions.push(ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_png_as(), &leaf).produces(Produces::Png));
        } else if matches!(ext.as_str(), "ogg" | "wav") {
            let stem = leaf.rsplit_once('.').map_or(leaf.as_str(), |(s, _)| s);
            actions.push(
                ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_wav_as(), format!("{stem}.wav")).note("OGG / WAV").produces(Produces::Wav),
            );
        } else {
            let is_save = matches!(&item.loc, Loc::Path(p) if ext == "dat" && crate::save::is_save_file(p).unwrap_or(false));
            let (int_name, member_name) = match &item.loc {
                Loc::Engine(_) => {
                    let c = item.loc.engine::<CsLoc>();
                    (c.map(|x| x.arc().name()), c.and_then(|x| x.member().map(str::to_owned)).unwrap_or_else(|| leaf.clone()))
                }
                Loc::Path(_) => {
                    let int = vfs::vpath_table(&self.root)
                        .ok()
                        .and_then(|t| vfs::vpath_of(&item.loc, &self.root, &t).and_then(|v| t.find(v.split(':').next()?).map(|c| c.int.clone())));
                    (int, leaf.clone())
                }
            };
            if is_save {
                actions.push(
                    ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_save_as(), format!("{leaf}.toml")).note(".toml").produces(Produces::Text),
                );
            } else if crate::cmd::SCR_EXTS.contains(&ext.as_str()) {
                actions.push(
                    ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_disasm_as(), format!("{leaf}.txt")).note(".txt").produces(Produces::Text),
                );
            } else if items::is_data_member(self, int_name.as_deref(), &member_name) {
                let text_ext = if matches!(ext.as_str(), "set" | "dat" | "kx2") { "toml" } else { "txt" };
                actions.push(
                    ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_editable_text(), format!("{leaf}.{text_ext}"))
                        .note(format!(".{text_ext}"))
                        .produces(Produces::Text),
                );
            }
        }
        actions.push(ExportAction::raw(safe_raw_name(item)));
        actions
    }

    fn export_item(&self, loc: &Loc, id: &str, dest: &Path, settings: &EngineSettings, task: &Task) -> Result<String> {
        task.check()?;
        let shown = |p: &Path| vnab_core::log::path(p, &[&self.work, &self.root]);
        let bytes = loc.read()?;
        match id {
            action_id::EXPORT_RAW => {
                crate::fsx::write(dest, &bytes)?;
                Ok(format!("→ {}", shown(dest)))
            }
            action_id::EXPORT_EDITABLE => {
                let kind = self.detect_kind(loc, &bytes);
                match kind {
                    crate::kinds::Kind::Hg => {
                        let image = crate::hg::Image::parse(&bytes)?;
                        // 始终导出原始裁剪帧 + frames.toml（绝不导出按画布拼合的预览帧，避免偏移翻倍）。
                        crate::hg::export_frames(&image, &loc.file_name(), dest)?;
                        Ok(format!("→ {}", shown(dest)))
                    }
                    crate::kinds::Kind::Png => {
                        crate::hg::png_decode(&bytes)?;
                        crate::fsx::write(dest, &bytes)?;
                        Ok(format!("→ {}", shown(dest)))
                    }
                    crate::kinds::Kind::Ogg | crate::kinds::Kind::Wav => {
                        let (audio, _) = vnab_core::media::decode_audio(&bytes)?;
                        let wav = vnab_core::media::encode_wav_pcm16(&audio)?;
                        crate::fsx::write(dest, &wav)?;
                        Ok(format!("→ {}", shown(dest)))
                    }
                    k if crate::kinds::has_text(k) => {
                        let enc = encodings(settings)?;
                        let table = vfs::vpath_table(&self.root)?;
                        let vpath = vfs::vpath_of(loc, &self.root, &table);
                        let arc_name = loc.engine::<CsLoc>().map(|c| c.arc().name());
                        let name = loc.file_name();
                        let qualified = match (&vpath, &arc_name) {
                            (Some(v), _) => v.clone(),
                            (None, Some(a)) => format!("{a}/{name}"),
                            _ => name,
                        };
                        let read = crate::text::Read::of(enc.read_for(k), Some(&self.root));
                        let (text, _) = if k == crate::kinds::Kind::Save {
                            let save = crate::save::Save::parse(&bytes)?;
                            content::render_save_toml(&save, &qualified, read, &table.flags, settings)?
                        } else {
                            crate::kinds::to_text_with(k, &qualified, &bytes, read, &table)?
                                .context(tr!("此文件没有可编辑的文本形式", "This file has no editable text form"))?
                        };
                        crate::fsx::write(dest, text.as_bytes())?;
                        Ok(format!("→ {}", shown(dest)))
                    }
                    _ => bail!("{}", tr!("此项不支持导出可编辑格式", "This item cannot be exported in an editable format")),
                }
            }
            other => bail!("{}", trf!("不支持的导出操作：{other}", "Unsupported export action: {other}")),
        }
    }

    fn import_actions(&self, item: &Item, _settings: &EngineSettings) -> Vec<ImportAction> {
        if is_missing(item) {
            return Vec::new();
        }
        let out_note = words::into_archive_out_dir();
        let out_dir = ARCHIVE_OUT.under(&self.work);
        let arc_writable = |p: &Path| p.parent() == Some(self.root.as_path()) || p.starts_with(&out_dir);
        if let Loc::Path(p) = &item.loc
            && vfs::is_archive(p)
            && arc_writable(p)
        {
            return vec![ImportAction::add(words::add_member(), out_note)];
        }
        if let Some(CsLoc::ArcDir { arc, .. }) = item.loc.engine::<CsLoc>()
            && arc_writable(&arc.path)
        {
            return vec![ImportAction::add(words::add_member_dir(), out_note)];
        }
        if item.kind != ItemKind::File {
            return Vec::new();
        }
        let is_entry = item.loc.engine::<CsLoc>().is_some_and(|c| matches!(c, CsLoc::Entry { arc, .. } if arc_writable(&arc.path)));
        let is_loose = matches!(&item.loc, Loc::Path(p) if p.is_file() && p.starts_with(&self.root) && !p.starts_with(&self.work));
        if !is_entry && !is_loose {
            return Vec::new();
        }
        let ext = crate::game::ext_of(&item.name);
        let binary = is_binary(item, &ext);
        let is_save = !is_entry && matches!(&item.loc, Loc::Path(p) if ext == "dat" && crate::save::is_save_file(p).unwrap_or(false));
        let mut actions = Vec::new();
        if matches!(ext.as_str(), "hg3" | "hg2") {
            actions.push(ImportAction::replace(action_id::REPLACE_IMAGE, words::replace_image(), words::into_archive_out("PNG")).extensions(["png"]));
            actions.push(ImportAction::replace(action_id::IMPORT_FRAMES, words::import_frames_dir(), words::into_archive_out("frames.toml + PNG")).dir());
        } else if ext == "png" {
            actions.push(ImportAction::replace(action_id::REPLACE_IMAGE, words::replace_image(), words::into_archive_out("PNG")).extensions(["png"]));
        } else if matches!(ext.as_str(), "ogg" | "wav") {
            actions
                .push(ImportAction::replace(action_id::IMPORT_AUDIO, words::replace_audio(), words::into_archive_out("OGG / WAV")).extensions(["ogg", "wav"]));
        }
        if !binary {
            let raw_note = if is_save { words::into_save_out() } else { out_note.clone() };
            actions.push(ImportAction::replace_raw(raw_note));
        }
        if is_entry {
            actions.push(ImportAction::delete(out_note));
        }
        actions
    }

    fn import_item(&self, loc: &Loc, id: &str, source: Option<&Path>, settings: &EngineSettings, task: &Task) -> Result<String> {
        task.check()?;
        let shown = |p: &Path| vnab_core::log::path(p, &[&self.work, &self.root]);
        match id {
            action_id::REPLACE_RAW => {
                let src = source.context(tr!("缺少待导入文件路径", "Missing source file path"))?;
                let data = crate::fsx::read(src)?;
                self.write_item(loc, action_id::REPLACE_RAW, &data, settings, task)
            }
            action_id::REPLACE_IMAGE => {
                let src = source.context(tr!("缺少待导入 PNG 文件路径", "Missing source PNG path"))?;
                let orig = loc.read()?;
                let new = if crate::hg::is_hg(&orig) {
                    crate::hg::import_single_png(&orig, src)?
                } else if orig.starts_with(b"\x89PNG\r\n\x1A\n") {
                    let bytes = crate::fsx::read(src)?;
                    crate::hg::png_decode(&bytes)?;
                    bytes
                } else {
                    bail!("{}", tr!("目标不是 HG 或 PNG 图片", "Target is not an HG or PNG image"));
                };
                self.write_item(loc, action_id::REPLACE_RAW, &new, settings, task)
            }
            action_id::IMPORT_FRAMES => {
                let src = source.context(tr!("缺少帧目录路径", "Missing frames folder path"))?;
                ensure!(src.is_dir(), "{}", trf!("{} 不是目录", "{} is not a directory", src.display()));
                let orig = loc.read()?;
                ensure!(crate::hg::is_hg(&orig), "{}", tr!("目标不是 HG 图片", "Target is not an HG image"));
                let name = loc.file_name();
                let new = if src.join("frames.toml").is_file() { crate::hg::import_frames(&orig, src)? } else { crate::hg::import_dir(&orig, &name, src)? };
                self.write_item(loc, action_id::REPLACE_RAW, &new, settings, task)
            }
            action_id::IMPORT_AUDIO => {
                let src = source.context(tr!("缺少音频文件路径", "Missing audio file path"))?;
                let data = crate::fsx::read(src)?;
                let _ = vnab_core::media::decode_audio(&data)?;
                let orig = loc.read()?;
                if orig.starts_with(b"OggS") {
                    ensure!(data.starts_with(b"OggS"), "{}", tr!("目标成员是 OGG，导入文件必须是 OGG", "Target member is OGG; imported file must be OGG"));
                } else if orig.starts_with(b"RIFF") && orig.get(8..12) == Some(b"WAVE") {
                    ensure!(
                        data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WAVE"),
                        "{}",
                        tr!("目标成员是 WAV，导入文件必须是 WAV", "Target member is WAV; imported file must be WAV")
                    );
                } else {
                    bail!("{}", tr!("目标不是 OGG 或 WAV 音频", "Target is not OGG or WAV audio"));
                }
                self.write_item(loc, action_id::REPLACE_RAW, &data, settings, task)
            }
            action_id::ADD_MEMBER => {
                let src = source.context(tr!("缺少待添加文件路径", "Missing file path to add"))?;
                ensure!(src.is_file(), "{}", trf!("{} 不是普通文件", "{} is not a regular file", src.display()));
                let data = crate::fsx::read(src)?;
                let leaf = crate::game::file_name(src);
                let (arc_path, member_name) = match loc {
                    Loc::Path(p) if vfs::is_archive(p) => (p.clone(), leaf),
                    Loc::Engine(_) => match loc.engine::<CsLoc>() {
                        Some(CsLoc::ArcDir { arc, prefix }) => (arc.path.clone(), format!("{prefix}{leaf}")),
                        _ => bail!("{}", tr!("只能向封包或封包内目录添加成员", "Members can only be added to an archive or archive folder")),
                    },
                    _ => bail!("{}", tr!("只能向封包或封包内目录添加成员", "Members can only be added to an archive or archive folder")),
                };
                let out = self.mutate_archive(&arc_path, |base, out| base.archive.add_member_to(base.bytes(), &member_name, &data, out))?;
                Ok(trf!("已添加 {member_name} → {}", "Added {member_name} → {}", shown(&out)))
            }
            action_id::DELETE_MEMBER => {
                let Some(CsLoc::Entry { arc, index }) = loc.engine::<CsLoc>() else {
                    bail!("{}", tr!("只能删除封包内的成员", "Only archive members can be deleted"));
                };
                let member_name = arc.archive.entries.get(*index).context(tr!("找不到目标成员", "Target member not found"))?.name.clone();
                let out = self.mutate_archive(&arc.path, |base, out| {
                    let idx = base.find(&member_name).with_context(|| trf!("封包里没有成员 {member_name}", "Archive has no member {member_name}"))?;
                    base.archive.delete_member_to(base.bytes(), idx, out)
                })?;
                Ok(trf!("已删除 {member_name} → {}", "Deleted {member_name} → {}", shown(&out)))
            }
            other => bail!("{}", trf!("不支持的导入操作：{other}", "Unsupported import action: {other}")),
        }
    }

    fn write_item(&self, loc: &Loc, id: &str, payload: &[u8], _settings: &EngineSettings, task: &Task) -> Result<String> {
        task.check()?;
        ensure!(id == action_id::REPLACE_RAW, "{}", trf!("不支持的直接写回操作：{id}", "Unsupported direct write action: {id}"));
        let work = self.work();
        let shown = |p: &Path| vnab_core::log::path(p, &[&work, &self.root]);
        let input = match loc {
            Loc::Path(p) if p.is_file() && !p.starts_with(&work) && (p.starts_with(&self.root) || crate::save::is_save(payload)) => p.display().to_string(),
            Loc::Engine(_) => content::cli_input(loc, &self.root, &work).context(tr!("此项不支持写回", "This item cannot be written back"))?,
            _ => bail!("{}", tr!("此项不支持写回", "This item cannot be written back")),
        };
        self.with_ctx(task, |g| {
            let t = g.targets(std::slice::from_ref(&input), &[])?.into_iter().next().context(tr!("找不到原文件", "Original file not found"))?;
            let out = g.write_out(vec![(t, payload.to_vec())])?;
            self.vfs.forget();
            let packed: Vec<String> = out.iter().map(|p| shown(p)).collect();
            Ok(trf!("已写回 → {}", "Written → {}", packed.join(tr!("，", ", "))))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(root: &Path) -> CsGame {
        CsGame::new(&crate::engine::ENGINE, root, None)
    }

    /// 样本游戏：游戏目录 → 每个封包 → 成员都能列出；每个封包挑各种扩展名的第一个成员预览（不报错）。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_browse() {
        for root in crate::samples::games() {
            let g = game(&root);
            let s = EngineSettings::new();
            let task = Task::silent();
            let items = g.children(&Loc::Path(root.clone()), &s).unwrap();
            let arcs: Vec<&Item> = items.iter().filter(|i| i.kind == vnab_core::browse::ItemKind::Archive).collect();
            assert!(!arcs.is_empty(), "{}", root.display());
            let mut kinds = std::collections::HashMap::new();
            for a in arcs {
                let mut stack = vec![a.loc.clone()];
                while let Some(loc) = stack.pop() {
                    for it in g.children(&loc, &s).unwrap() {
                        if it.kind == vnab_core::browse::ItemKind::File {
                            let ext = crate::game::ext_of(&it.name);
                            kinds.entry(ext).or_insert(it.loc);
                        } else {
                            stack.push(it.loc);
                        }
                    }
                }
            }
            for (ext, loc) in &kinds {
                let c = g.load(loc, &s, &task).unwrap_or_else(|e| panic!("{ext} {}: {e:#}", loc.name()));
                eprintln!("{ext:>5}  {}  {}", loc.name(), c.info);
            }
            // 每个封包的成员都列出一次；虚拟路径开着时游戏目录就是合并视图。
            let mut vp = EngineSettings::new();
            vp.insert(vnab_core::browse::VIRTUAL_PATHS.into(), toml::Value::Boolean(true));
            let top = g.children(&Loc::Path(root.clone()), &vp).unwrap();
            assert!(top.iter().all(|i| i.kind != vnab_core::browse::ItemKind::Archive), "{}", root.display());
            for p in crate::game::archives(&root).unwrap() {
                let arc = g.vfs.open_archive(&p).unwrap();
                let mut seen = 0usize;
                let mut stack = vec![Loc::Path(p.clone())];
                while let Some(loc) = stack.pop() {
                    for it in g.children(&loc, &s).unwrap() {
                        match it.kind {
                            vnab_core::browse::ItemKind::File => seen += 1,
                            _ => stack.push(it.loc),
                        }
                    }
                }
                assert_eq!(seen, arc.archive.entries.len(), "{}", p.display());
            }
            assert!(!g.tools(&s).is_empty());
        }
    }

    /// 样本游戏：预览一个剧本，原样回编（不用回封），改一个字回编 → 回封到临时工作目录的 archive\out（游戏目录不动）。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_rebuild_into_temp_work() {
        for root in crate::samples::games() {
            let tmp = crate::samples::temp_dir("rebuild");
            let g = CsGame::new(&crate::engine::ENGINE, &root, Some(tmp.0.clone()));
            let s = EngineSettings::new();
            let task = Task::silent();
            let Some((p, index)) = crate::game::archives(&root).unwrap().into_iter().find_map(|p| {
                let o = crate::game::OpenInt::open(&p, crate::int::game_key(&root).unwrap()).unwrap();
                let i = o.archive.entries.iter().position(|e| crate::game::ext_of(&e.name) == "cst")?;
                Some((p, i))
            }) else {
                continue;
            };
            let arc = g.vfs.open_archive(&p).unwrap();
            let name = arc.archive.entries[index].name.clone();
            let loc = CsLoc::Entry { arc, index }.loc();
            let c = g.load(&loc, &s, &task).unwrap();
            let edit = c.edit.clone().unwrap();
            assert!(edit.saved.starts_with(&tmp.0));
            let vnab_core::browse::Body::Text { lines, .. } = &c.body else { panic!("not text") };
            let text = lines.join(
                "
",
            ) + "
";
            let msg = g.rebuild(&edit, &text, &s, &task).unwrap();
            assert!(!vnab_core::workplace::ARCHIVE_OUT.under(&tmp.0).exists(), "{msg}");
            // 第一条不带引号的正文开头加一个字。
            let mut edited: Vec<String> = lines.clone();
            let Some(l) = edited.iter_mut().find(|l| l.trim_start().starts_with("msg ") && !l.contains('"')) else { continue };
            let at = l.find("msg ").unwrap() + 4;
            l.insert(at, 'A');
            let msg = g
                .rebuild(
                    &edit,
                    &(edited.join(
                        "
",
                    ) + "
"),
                    &s,
                    &task,
                )
                .unwrap();
            let out = vnab_core::workplace::ARCHIVE_OUT.under(&tmp.0).join(crate::game::file_name(&p));
            assert!(out.is_file(), "{msg}");
            let rebuilt = crate::game::OpenInt::open(&out, crate::int::game_key(&root).unwrap()).unwrap();
            let i = rebuilt.find(&name).unwrap();
            assert_ne!(rebuilt.read(i).unwrap(), loc.read().unwrap());
        }
    }

    /// 样本游戏：QDB、CSV 的预览给出 Grid 表格，列名来自数据，每行对应文本里的一行。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_grid_tables() {
        use vnab_core::browse::{Body, TableKind};
        let mut n = 0;
        for root in crate::samples::games() {
            let g = game(&root);
            let s = EngineSettings::new();
            for p in crate::game::archives(&root).unwrap() {
                let arc = g.vfs.open_archive(&p).unwrap();
                for (index, e) in arc.archive.entries.iter().enumerate() {
                    if !matches!(crate::game::ext_of(&e.name).as_str(), "qdb" | "csv") {
                        continue;
                    }
                    let loc = CsLoc::Entry { arc: arc.clone(), index }.loc();
                    let c = g.load(&loc, &s, &Task::silent()).unwrap();
                    let Body::Text { lines, table: Some(t), .. } = &c.body else { panic!("{}: no table", e.name) };
                    assert_eq!(t.kind, TableKind::Grid, "{}", e.name);
                    assert!(!t.columns.is_empty() && !t.rows.is_empty(), "{}", e.name);
                    assert_eq!(t.headers(), t.columns);
                    for r in &t.rows {
                        assert!(r.line < lines.len());
                        assert!(
                            t.cells(r).len() <= t.columns.len().max(1) || crate::game::ext_of(&e.name) == "csv",
                            "{}: {:?} {:?}",
                            e.name,
                            t.columns,
                            t.cells(r)
                        );
                    }
                    eprintln!("{}: {} 列 × {} 行，{:?}", e.name, t.columns.len(), t.rows.len(), t.columns.iter().take(6).collect::<Vec<_>>());
                    n += 1;
                }
            }
        }
        assert!(n > 0, "样本里没有 QDB / CSV");
    }

    /// 样本游戏：各种成员的右键工具都能按命令行解析并跑通（写到临时工作目录）；封包与工具菜单一致；分析不空。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_item_tools() {
        use vnab_core::browse::ItemKind;
        for root in crate::samples::games() {
            let g = game(&root);
            let s = EngineSettings::new();
            assert!(!g.analyze().is_empty());
            let tmp = crate::samples::temp_dir("item-tools");
            let run = |args: &[String]| {
                assert!(!args.iter().any(|a| a == "-g"), "{args:?}");
                let mut a = vec!["-g".to_owned(), root.display().to_string(), "-w".to_owned(), tmp.0.display().to_string()];
                a.extend(args.iter().cloned());
                let task = Task::silent();
                crate::cmd::run(&a, &task).unwrap_or_else(|e| panic!("{args:?}: {e:#}"));
            };
            // 游戏目录的项：封包、exe。
            let items = g.children(&Loc::Path(root.clone()), &s).unwrap();
            let arc_item = items.iter().find(|i| i.kind == ItemKind::Archive).unwrap();
            let tools = g.item_tools(arc_item, &s);
            assert!(
                !tools.is_empty() && tools.iter().all(|t| t.args.iter().any(|a| a == &arc_item.name)),
                "{:?}",
                tools.iter().map(|t| &t.args).collect::<Vec<_>>()
            );
            if let Some(exe) = items.iter().find(|i| crate::game::ext_of(&i.name) == "exe") {
                assert!(g.item_tools(exe, &s).iter().any(|t| t.args.starts_with(&["scr".to_owned(), "natives".to_owned()])));
            }
            // 每种扩展名挑一个成员，跑它的每个导出 / 反汇编工具（导入类在没有改动时什么也不回封）。
            let mut seen = std::collections::BTreeSet::new();
            for a in items.iter().filter(|i| i.kind == ItemKind::Archive) {
                for it in g.children(&a.loc, &s).unwrap() {
                    let ext = crate::game::ext_of(&it.name);
                    if it.kind != ItemKind::File || !seen.insert(ext.clone()) {
                        continue;
                    }
                    let tools = g.item_tools(&it, &s);
                    eprintln!("{ext}: {:?}", tools.iter().map(|t| t.title.as_str()).collect::<Vec<_>>());
                    if matches!(ext.as_str(), "cst" | "kcs" | "hg3" | "qdb") {
                        assert!(!tools.is_empty(), "{}", it.name);
                    }
                    for t in tools {
                        run(&t.args);
                    }
                }
            }
            assert!(!vnab_core::workplace::ARCHIVE_OUT.under(&tmp.0).exists(), "未改动时不应回封");
            assert!(vnab_core::workplace::Text::Scr.txt().under(&tmp.0).is_dir());
        }
    }

    /// 设置里的编码名写错：报错，不当成没设；命令原样带上设置里的名字。
    #[test]
    fn bad_encoding_settings_are_errors() {
        let set = |k: &str, v: &str| {
            let mut s = EngineSettings::new();
            s.insert(k.to_owned(), toml::Value::String(v.to_owned()));
            s
        };
        assert!(encodings(&set("read_encoding", "nope")).is_err() && encodings(&set("write_encoding", "nope")).is_err());
        assert_eq!(encodings(&set("read_encoding", "gbk")).unwrap().read, Some(Codepage::Gbk));
        assert_eq!(encodings(&EngineSettings::new()).unwrap().read, None);
        assert_eq!(CsGame::with_encoding(&["scr", "export"], &[], &set("read_encoding", "nope")), ["scr", "export", "--encoding", "nope"]);
        assert_eq!(CsGame::with_encoding(&["msg", "import"], &[], &set("read_encoding", "gbk")), ["msg", "import", "--read-encoding", "gbk"]);
        assert_eq!(CsGame::with_encoding(&["pak", "list"], &[], &set("read_encoding", "gbk")), ["pak", "list"]);
    }

    /// 菜单的封包列表：目录里文件头是 KIF 的 .int（按名字排序），参数是文件名；别的列表名报错。
    #[test]
    fn menu_choices_lists_archives() {
        let tmp = crate::samples::temp_dir("menu");
        let members = vec![("a.txt".to_owned(), b"hello".to_vec())];
        let kif = crate::int::Archive::build(&members, crate::int::Layout::Plain, None).unwrap();
        std::fs::write(tmp.0.join("b.int"), &kif).unwrap();
        std::fs::write(tmp.0.join("a.int"), &kif).unwrap();
        std::fs::write(tmp.0.join("fake.int"), b"not an archive").unwrap();
        let g = CsGame::new(&crate::engine::ENGINE, &tmp.0, Some(tmp.0.join("workplace")));
        let list = g.menu_choices(crate::cmd::menu::ARCHIVES, &g.work()).unwrap();
        assert_eq!(list.iter().map(|(v, _)| v.as_str()).collect::<Vec<_>>(), ["a.int", "b.int"]);
        assert!(list[0].1.starts_with("a.int") && list[0].1.contains('1'));
        assert!(g.menu_choices("nope", &g.work()).is_err());
    }

    /// 右键菜单（每类对象）照规矩：不重复、不带名字、写回的标了危险；列表的标记（种类、未引用）；
    /// 虚拟路径开着时游戏目录是合并视图。
    #[test]
    fn menus_tags_and_virtual_paths() {
        use vnab_core::browse::{ExportRole, ImportKind, Media, Origin, Produces, Refs, Section, VIRTUAL_PATHS, check_item_menu_bilingual, check_tools, words};
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let tmp = crate::samples::temp_dir("menus");
        let root = tmp.0.join("game");
        let kif = |m: &[(&str, &[u8])]| {
            let m: Vec<(String, Vec<u8>)> = m.iter().map(|(n, b)| ((*n).to_owned(), b.to_vec())).collect();
            crate::int::Archive::build(&m, crate::int::Layout::Plain, None).unwrap()
        };
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::create_dir_all(root.join("save")).unwrap();
        std::fs::write(root.join("cs2.exe"), b"CatScene").unwrap();
        std::fs::write(root.join("helper.dll"), b"MZ").unwrap();
        std::fs::write(
            root.join("config").join("startup.xml"),
            "<document><INT><int00><name>image</name><int>image.int</int><ext>hg3</ext><dir>image</dir></int00>\
             <int01><name>scene</name><int>scene.int</int><ext>cst</ext><dir>scene</dir></int01></INT></document>",
        )
        .unwrap();
        std::fs::write(
            root.join("image.int"),
            kif(&[("a.hg3", b"1"), ("b.hg3", b"2"), ("ui.png", b"p"), ("sub\\nested.hg3", b"n"), ("bgm.ogg", b"OggS"), ("op.mpg", b"mpg")]),
        )
        .unwrap();
        std::fs::write(root.join("scene.int"), kif(&[("s01.cst", b"c"), ("t.qdb", b"q"), ("sub\\m.kcs", b"k")])).unwrap();
        std::fs::write(root.join("other.int"), kif(&[("x.hg3", b"x")])).unwrap();
        std::fs::write(root.join("update01.int"), kif(&[("b.hg3", b"new")])).unwrap();
        std::fs::write(root.join("save").join("save0000.dat"), b"CSS\0\0\0\0\0\0\0\0\0\0\0\0\0").unwrap();
        let g = CsGame::new(&crate::engine::ENGINE, &root, Some(tmp.0.join("work")));
        let s = EngineSettings::new();
        let check_all = |i: &Item| {
            check_item_menu_bilingual(i, || (g.item_tools(i, &s), g.export_actions(i, &s), g.import_actions(i, &s))).unwrap_or_else(|e| panic!("{e:#}"));
        };
        let tools = |i: &Item| {
            check_all(i);
            let t = g.item_tools(i, &s);
            check_tools(&i.name, &t).unwrap_or_else(|e| panic!("{e:#}"));
            assert!(t.iter().all(|x| (x.section == Section::Write) == x.danger));
            t
        };
        let titles = |t: &[Tool]| t.iter().map(|x| x.title.clone()).collect::<Vec<_>>();
        let top = g.children(&Loc::Path(root.clone()), &s).unwrap();
        let find = |list: &[Item], n: &str| list.iter().find(|i| i.name == n).cloned().unwrap_or_else(|| panic!("{n}"));
        for i in &top {
            tools(i);
        }
        let image_arc = find(&top, "image.int");
        let image = titles(&tools(&image_arc));
        assert_eq!(image, [words::unpack_all(), words::export_all_png(), words::convert_png(), words::import_png(), words::repack()]);
        assert_eq!(g.import_actions(&image_arc, &s)[0].kind, ImportKind::Add);

        // exe 与 dll：二进制项绝不给通用 raw 导出与 replace_raw 导入；exe 保留宿主函数表工具。
        let exe_item = find(&top, "cs2.exe");
        assert!(titles(&tools(&exe_item)) == [tr!("导出宿主函数表", "Export host function tables")]);
        assert!(g.export_actions(&exe_item, &s).is_empty());
        assert!(g.import_actions(&exe_item, &s).is_empty());
        let dll_item = find(&top, "helper.dll");
        assert!(tools(&dll_item).is_empty());
        assert!(g.export_actions(&dll_item, &s).is_empty());
        assert!(g.import_actions(&dll_item, &s).is_empty());

        let scene = titles(&tools(&find(&top, "scene.int")));
        assert!(scene.contains(&words::export_all_pairs().to_owned()) && scene.contains(&words::build_data().to_owned()), "{scene:?}");
        // 成员：种类、update 盖住的、不在类别里的封包的都是未引用。
        let members = g.children(&image_arc.loc, &s).unwrap();
        for m in &members {
            check_all(m);
        }
        let (a, b, ui_png, bgm, op, sub_dir) = (
            find(&members, "a.hg3"),
            find(&members, "b.hg3"),
            find(&members, "ui.png"),
            find(&members, "bgm.ogg"),
            find(&members, "op.mpg"),
            find(&members, "sub"),
        );
        assert_eq!((a.tag.media, a.tag.refs, b.tag.refs), (Media::Image, Refs::Unknown, Refs::Unused));
        // 单张图片不重复发 Tool(export_png)，由 ExportAction 提供交互导出（Produces::Png），保留修图工作流工具。
        assert_eq!(titles(&tools(&a)), [words::convert_png(), words::import_png()]);
        let a_exp = g.export_actions(&a, &s);
        assert_eq!(a_exp.len(), 2);
        assert_eq!(
            (a_exp[0].id.as_str(), a_exp[0].role, a_exp[0].produces, a_exp[0].is_dir),
            (action_id::EXPORT_EDITABLE, ExportRole::Canonical, Produces::Png, true)
        );
        assert_eq!(a_exp[0].note, "PNG + frames.toml");
        assert_eq!((a_exp[1].id.as_str(), a_exp[1].role), (action_id::EXPORT_RAW, ExportRole::Raw));
        assert_eq!(titles(&tools(&ui_png)), [words::convert_png(), words::import_png()]);
        assert_eq!(g.export_actions(&ui_png, &s)[0].produces, Produces::Png);
        assert_eq!(g.export_actions(&bgm, &s)[0].produces, Produces::Wav);
        assert_eq!(g.export_actions(&bgm, &s)[0].note, "OGG / WAV");
        assert_eq!(g.export_actions(&op, &s).len(), 1);
        assert_eq!(g.export_actions(&op, &s)[0].role, ExportRole::Raw);
        assert_eq!(titles(&tools(&sub_dir)), [words::export_all_png()]);
        assert_eq!(g.import_actions(&sub_dir, &s)[0].kind, ImportKind::Add);

        let x = find(&g.children(&find(&top, "other.int").loc, &s).unwrap(), "x.hg3");
        assert_eq!(x.tag.refs, Refs::Unused);
        check_all(&x);
        let sc = g.children(&find(&top, "scene.int").loc, &s).unwrap();
        for m in &sc {
            check_all(m);
        }
        let s01 = find(&sc, "s01.cst");
        assert_eq!(titles(&tools(&s01)), [words::export_disasm(), words::export_pairs(), words::build_scripts(), words::import_pairs()]);
        assert_eq!(g.export_actions(&s01, &s)[0].note, ".txt");
        let qdb = find(&sc, "t.qdb");
        assert_eq!(titles(&tools(&qdb)), [words::export_data(), words::build_data()]);
        assert_eq!(g.export_actions(&qdb, &s)[0].note, ".txt");
        let saves = g.children(&find(&top, "save").loc, &s).unwrap();
        let save0 = find(&saves, "save0000.dat");
        assert_eq!(titles(&tools(&save0)), [words::save_export(), words::save_import()]);
        assert_eq!(g.export_actions(&save0, &s)[0].note, ".toml");
        let save_imp = g.import_actions(&save0, &s);
        assert_eq!(save_imp.len(), 1);
        assert_eq!(save_imp[0].id, action_id::REPLACE_RAW);
        assert_eq!(save_imp[0].note, words::into_save_out());

        // 虚拟路径：合并后的命名空间 + 根目录里其余正常文件/目录（不屏蔽 exe/dll/config/save）。
        let mut vp = EngineSettings::new();
        vp.insert(VIRTUAL_PATHS.into(), toml::Value::Boolean(true));
        let v = g.children(&Loc::Path(root.clone()), &vp).unwrap();
        assert!(v.iter().all(|i| i.kind != ItemKind::Archive));
        assert_eq!(find(&v, "cs2.exe").tag.media, Media::Binary);
        assert_eq!(find(&v, "helper.dll").tag.media, Media::Binary);
        assert_eq!(find(&v, "config").kind, ItemKind::Dir);
        assert_eq!(find(&v, "save").kind, ItemKind::Dir);
        // 缺失来源占位项三通道全空且通过双语契约校验。
        let missing_item = Item {
            name: "main.kcs".into(),
            kind: ItemKind::File,
            size: 0,
            count: None,
            time: 0,
            loc: Loc::Path(root.join("main.kcs")),
            tag: Tag { origin: Some(Origin { label: "missing".into(), detail: "test".into(), missing: true }), ..Tag::media(Media::Script) },
        };
        check_all(&missing_item);
        assert!(g.item_tools(&missing_item, &s).is_empty() && g.export_actions(&missing_item, &s).is_empty() && g.import_actions(&missing_item, &s).is_empty());
        let image_dir = find(&v, "image");
        tools(&image_dir);
        let in_image = g.children(&image_dir.loc, &vp).unwrap();
        assert!(in_image.iter().any(|i| i.name == "a.hg3") && in_image.iter().any(|i| i.name == "b.hg3"));
        assert!(titles(&tools(&image_dir)) == [words::export_all_png()]);
        assert!(g.tools(&s).iter().any(|t| t.group == "image.int"));
        assert!(settings().is_empty());
    }

    /// 虚拟路径开启时进入磁盘子目录（非 `workplace`）：跳过已合并进虚拟树的 `.int` 封包，保留散文件；关闭虚拟路径或在 `workplace` 下仍正常列出。
    #[test]
    fn virtual_subdir_skips_merged_archives() {
        use vnab_core::browse::VIRTUAL_PATHS;
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let tmp = crate::samples::temp_dir("virtual-subdir-dedup");
        let root = tmp.0.join("game");
        let work = root.join("workplace");
        let data = root.join("data");
        let work_out = vnab_core::workplace::ARCHIVE_OUT.under(&work);
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&work_out).unwrap();
        std::fs::write(root.join("cs2.exe"), b"CatScene").unwrap();
        std::fs::write(
            root.join("config").join("startup.xml"),
            "<document><INT><int00><name>extra</name><int>data\\extra.int</int><ext>hg3</ext><dir>extra</dir></int00></INT></document>",
        )
        .unwrap();
        let kif = crate::int::Archive::build(&[("a.hg3".to_owned(), b"HG-3".to_vec())], crate::int::Layout::Plain, None).unwrap();
        std::fs::write(data.join("extra.int"), &kif).unwrap();
        std::fs::write(data.join("readme.txt"), b"hello").unwrap();
        std::fs::write(work_out.join("extra.int"), &kif).unwrap();

        let g = CsGame::new(&crate::engine::ENGINE, &root, Some(work.clone()));
        let mut vp = EngineSettings::new();
        vp.insert(VIRTUAL_PATHS.into(), toml::Value::Boolean(true));

        let sub_vp = g.children(&Loc::Path(data.clone()), &vp).unwrap();
        let names_vp: Vec<&str> = sub_vp.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names_vp, ["readme.txt"], "merged .int should be deduplicated in subdir when virtual_paths is on");

        let sub_off = g.children(&Loc::Path(data), &EngineSettings::new()).unwrap();
        let names_off: Vec<&str> = sub_off.iter().map(|i| i.name.as_str()).collect();
        assert!(names_off.contains(&"extra.int") && names_off.contains(&"readme.txt"), "{names_off:?}");

        let work_items = g.children(&Loc::Path(work_out), &vp).unwrap();
        assert!(work_items.iter().any(|i| i.name == "extra.int"), "workplace dir must not be filtered");
    }

    /// 预览已存在的工作稿时不覆盖；保存先校验再写工作稿；散文件 HG 右键有换图和回封；工作目录文件不进输入。
    #[test]
    fn preview_wk_validate_before_save_and_loose_hg() {
        use vnab_core::browse::{Body, Produces, check_item_menu_bilingual, words};
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let tmp = crate::samples::temp_dir("wk-loose-hg");
        let root = tmp.0.join("game");
        let work = root.join("workplace");
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::create_dir_all(root.join("image")).unwrap();
        std::fs::write(root.join("cs2.exe"), b"CatScene").unwrap();
        std::fs::write(
            root.join("config").join("startup.xml"),
            "<document><INT><int00><name>config</name><int>config.int</int><ext>csv</ext><dir>config</dir></int00>\
             <int01><name>image</name><int>image.int</int><ext>hg3</ext><dir>image</dir></int01></INT></document>",
        )
        .unwrap();
        let m = vec![("a.csv".to_owned(), b"1,\x82\xa0\r\n".to_vec())];
        std::fs::write(root.join("config.int"), crate::int::Archive::build(&m, crate::int::Layout::Plain, None).unwrap()).unwrap();
        std::fs::write(root.join("image").join("loose.hg3"), b"HG-3").unwrap();
        let g = CsGame::new(&crate::engine::ENGINE, &root, Some(work.clone()));
        let s = EngineSettings::new();
        // 散文件 HG 右键提供 pic convert / pic import，单图导出走 ExportAction。
        let img_items = g.children(&Loc::Path(root.join("image")), &s).unwrap();
        let loose_hg = img_items.iter().find(|i| i.name == "loose.hg3").unwrap();
        check_item_menu_bilingual(loose_hg, || (g.item_tools(loose_hg, &s), g.export_actions(loose_hg, &s), g.import_actions(loose_hg, &s))).unwrap();
        let hg_titles: Vec<String> = g.item_tools(loose_hg, &s).into_iter().map(|t| t.title).collect();
        assert_eq!(hg_titles, [words::convert_png(), words::import_png()]);
        assert_eq!(g.export_actions(loose_hg, &s)[0].produces, Produces::Png);
        // 工作目录下的散文件不当作游戏写回资源（无写回工具，仍保留交互导出）。
        let pic_new = vnab_core::workplace::PIC_NEW.under(&work);
        let work_hg = pic_new.join("loose.hg3");
        crate::fsx::write(&work_hg, b"HG-3").unwrap();
        let work_items = g.children(&Loc::Path(pic_new), &s).unwrap();
        let work_hg_item = work_items.iter().find(|i| i.name == "loose.hg3").unwrap();
        check_item_menu_bilingual(work_hg_item, || (g.item_tools(work_hg_item, &s), g.export_actions(work_hg_item, &s), g.import_actions(work_hg_item, &s)))
            .unwrap();
        assert!(g.item_tools(work_hg_item, &s).is_empty());
        assert_eq!(g.export_actions(work_hg_item, &s).len(), 2);
        // 预览优先展示已有 wk 稿且不覆盖；保存校验失败时不写 wk。
        let mem = g.children(&Loc::Path(root.join("config.int")), &s).unwrap().into_iter().next().unwrap();
        let c0 = g.load(&mem.loc, &s, &Task::silent()).unwrap();
        let edit = c0.edit.clone().unwrap();
        let wk_text = ".csv encoding=cp932 newline=crlf\n1,い\n";
        crate::fsx::write(&edit.saved, wk_text.as_bytes()).unwrap();
        let c1 = g.load(&mem.loc, &s, &Task::silent()).unwrap();
        let Body::Text { lines, .. } = c1.body else { panic!("expected text") };
        assert_eq!(lines.join("\n") + "\n", wk_text);
        assert!(c1.notes.iter().any(|n| n.contains("a.csv.txt")));
        assert!(g.rebuild(&edit, "not a valid csv header\n", &s, &Task::silent()).is_err());
        assert_eq!(std::fs::read_to_string(&edit.saved).unwrap(), wk_text, "校验失败不能覆盖已有 wk");
        let updated = ".csv encoding=cp932 newline=crlf\n1,う\n";
        g.rebuild(&edit, updated, &s, &Task::silent()).unwrap();
        assert_eq!(std::fs::read_to_string(&edit.saved).unwrap(), updated);
    }

    /// 存档编码与形态设置、外部存档 Save & Rebuild、FES 注册数据表过滤、pak build 与 ABI 11 全套自由编辑。
    #[test]
    fn save_encoding_external_edit_data_filter_and_item_ops() {
        use vnab_core::browse::{Body, check_item_menu_bilingual, words};
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let tmp = crate::samples::temp_dir("cs-wave2c");
        let root = tmp.0.join("game");
        let work = tmp.0.join("work");
        let ext_dir = tmp.0.join("appdata_saves");
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(root.join("cs2.exe"), b"CatScene").unwrap();
        std::fs::write(
            root.join("config").join("startup.xml"),
            "<document><INT>\
             <int00><name>config</name><int>config.int</int><ext>fes</ext><dir>config</dir></int00>\
             <int01><name>image</name><int>image.int</int><ext>hg3</ext><dir>image</dir></int01>\
             </INT><GAME><flag><local0><start>0</start><count>2</count></local0></flag></GAME></document>",
        )
        .unwrap();
        // FES 注册了 config.int/CharList.set，未注册 random.dat / extra.set。
        let fes_src = b"#DEFINE\r\nCHTABLE2 cht\r\n#OBJECT TABLE\r\ncht config.int/CharList.set\r\n";
        let mut fes_bin = b"FES\0".to_vec();
        fes_bin.extend(0u32.to_le_bytes());
        fes_bin.extend((fes_src.len() as u32).to_le_bytes());
        fes_bin.extend(0u32.to_le_bytes());
        fes_bin.extend(fes_src);
        let cfg_arc = crate::int::Archive::build(
            &[("ui.fes".into(), fes_bin), ("CharList.set".into(), vec![0; 8]), ("extra.set".into(), vec![0; 8]), ("random.dat".into(), vec![1, 2, 3, 4])],
            crate::int::Layout::Plain,
            None,
        )
        .unwrap();
        std::fs::write(root.join("config.int"), cfg_arc).unwrap();
        // 一张带偏移 (2, 1) 的 4×4 HG（画布 9×8），以及一个 WAV 成员。
        let (hg_bytes, hg_px) = crate::hg::tests::synth(crate::hg::Version::Hg3(0x300), &[(4, 4)]);
        let wav = vnab_media::audio::encode_wav_pcm16(&vnab_core::browse::Audio { rate: 8000, channels: vec![vec![0.0, 0.25, -0.25, 0.0]], loop_range: None })
            .unwrap();
        let img_arc =
            crate::int::Archive::build(&[("spr.hg3".into(), hg_bytes.clone()), ("se.wav".into(), wav.clone())], crate::int::Layout::Plain, None).unwrap();
        std::fs::write(root.join("image.int"), img_arc).unwrap();

        // 外部存档（不在 game.root 下）。
        let body: Vec<u8> = [
            &512u32.to_le_bytes()[..],
            &8u32.to_le_bytes(),
            b"hi\0\0\0\0\0\0",
            &1024u32.to_le_bytes()[..],
            &8u32.to_le_bytes(),
            &5i32.to_le_bytes(),
            &0i32.to_le_bytes(),
        ]
        .concat();
        let packed = crate::fes::deflate(&body);
        let mut save_bytes = b"CSS\0".to_vec();
        for v in [packed.len() as u32, body.len() as u32, 7] {
            save_bytes.extend(v.to_le_bytes());
        }
        save_bytes.extend(packed);
        let ext_save = ext_dir.join("save0000.dat");
        std::fs::write(&ext_save, &save_bytes).unwrap();

        let g = CsGame::new(&crate::engine::ENGINE, &root, Some(work.clone()));
        let mut s = EngineSettings::new();
        s.insert("read_encoding".into(), toml::Value::String("gbk".into()));
        s.insert("write_encoding".into(), toml::Value::String("cp932".into()));

        // with_encoding 为 save export / import 带上全局编码参数。
        assert_eq!(CsGame::with_encoding(&["save", "export"], &[], &s), ["save", "export", "--encoding", "gbk"]);
        assert_eq!(CsGame::with_encoding(&["save", "import"], &[], &s), ["save", "import", "--encoding", "cp932"]);

        // 外部存档按默认纯十六进制形态预览，且具备 Edit → Save & Rebuild。
        let sc = g.load(&Loc::Path(ext_save.clone()), &s, &Task::silent()).unwrap();
        let Body::Text { lines, .. } = &sc.body else { panic!("save should preview as text") };
        let toml_text = lines.join("\n") + "\n";
        assert!(toml_text.contains("id = 1024") && toml_text.contains("05000000"), "{toml_text}");
        let edit = sc.edit.clone().expect("external save must be editable");
        g.rebuild(&edit, &toml_text.replace("05000000", "09000000"), &s, &Task::silent()).unwrap();
        let out_save = std::fs::read(vnab_core::workplace::SAVE_OUT.under(&work).join("save0000.dat")).unwrap();
        assert_eq!(crate::save::Save::parse(&out_save).unwrap().record(1024).unwrap().body[0], 9);

        // data export / import 只挂在 FES 注册的 CharList.set，不挂在 extra.set / random.dat。
        let cfg_items = g.children(&Loc::Path(root.join("config.int")), &s).unwrap();
        let find_item = |list: &[Item], name: &str| list.iter().find(|i| i.name == name).unwrap().clone();
        let charlist = find_item(&cfg_items, "CharList.set");
        check_item_menu_bilingual(&charlist, || (g.item_tools(&charlist, &s), g.export_actions(&charlist, &s), g.import_actions(&charlist, &s))).unwrap();
        let charlist_titles: Vec<String> = g.item_tools(&charlist, &s).into_iter().map(|t| t.title).collect();
        assert!(charlist_titles.contains(&words::export_data().to_owned()));
        assert_eq!(g.export_actions(&charlist, &s)[0].note, ".toml");
        assert!(g.item_tools(&find_item(&cfg_items, "extra.set"), &s).is_empty());
        assert!(g.item_tools(&find_item(&cfg_items, "random.dat"), &s).is_empty());

        // ABI 11：export_item(EXPORT_EDITABLE) 导出原始裁剪帧 4×4（而非 9×8 画布）+ frames.toml。
        let img_items = g.children(&Loc::Path(root.join("image.int")), &s).unwrap();
        let spr = find_item(&img_items, "spr.hg3");
        check_item_menu_bilingual(&spr, || (g.item_tools(&spr, &s), g.export_actions(&spr, &s), g.import_actions(&spr, &s))).unwrap();
        let exp_acts = g.export_actions(&spr, &s);
        assert!(exp_acts.iter().any(|a| a.id == action_id::EXPORT_EDITABLE && a.is_dir));
        assert!(exp_acts.iter().any(|a| a.id == action_id::EXPORT_RAW && !a.is_dir));
        let exp_dir = tmp.0.join("exported_spr");
        g.export_item(&spr.loc, action_id::EXPORT_EDITABLE, &exp_dir, &s, &Task::silent()).unwrap();
        let (dec_px, w, h) = crate::hg::png_decode(&std::fs::read(exp_dir.join("000_id0.png")).unwrap()).unwrap();
        assert_eq!((w, h, dec_px), (4, 4, hg_px[0].clone()));
        assert!(exp_dir.join("frames.toml").is_file());

        // ABI 11：import_frames、replace_raw、write_item、import_audio、add_member、delete_member。
        let imp_acts = g.import_actions(&spr, &s);
        for id in [action_id::REPLACE_IMAGE, action_id::IMPORT_FRAMES, action_id::REPLACE_RAW, action_id::DELETE_MEMBER] {
            assert!(imp_acts.iter().any(|a| a.id == id), "missing {id}");
        }
        g.import_item(&spr.loc, action_id::IMPORT_FRAMES, Some(&exp_dir), &s, &Task::silent()).unwrap();
        let se = find_item(&img_items, "se.wav");
        let wav_out = tmp.0.join("se_out.wav");
        g.export_item(&se.loc, action_id::EXPORT_EDITABLE, &wav_out, &s, &Task::silent()).unwrap();
        g.import_item(&se.loc, action_id::IMPORT_AUDIO, Some(&wav_out), &s, &Task::silent()).unwrap();

        // add_member & delete_member 增量写入 archive\out。
        let new_file = tmp.0.join("added.txt");
        std::fs::write(&new_file, b"hello").unwrap();
        let arc_loc = Loc::Path(root.join("image.int"));
        g.import_item(&arc_loc, action_id::ADD_MEMBER, Some(&new_file), &s, &Task::silent()).unwrap();
        let out_arc_path = ARCHIVE_OUT.under(&work).join("image.int");
        let after_add = crate::game::OpenInt::load(&out_arc_path, None).unwrap();
        assert!(after_add.find("added.txt").is_some());
        g.import_item(&se.loc, action_id::DELETE_MEMBER, None, &s, &Task::silent()).unwrap();
        let after_del = crate::game::OpenInt::load(&out_arc_path, None).unwrap();
        assert!(after_del.find("added.txt").is_some() && after_del.find("se.wav").is_none());
        // 删除/新增后继续 write_item 替换仍存在的成员。
        g.write_item(&spr.loc, action_id::REPLACE_RAW, b"RAWDATA", &s, &Task::silent()).unwrap();
        let after_write = crate::game::OpenInt::load(&out_arc_path, None).unwrap();
        assert_eq!(after_write.read(after_write.find("spr.hg3").unwrap()).unwrap(), b"RAWDATA");
        assert!(after_write.find("added.txt").is_some());
    }

    #[test]
    fn analyze_and_open_task_produce_structured_overview() {
        use vnab_core::i18n::with_zh;
        use vnab_core::log::{Cat, Record, overview};
        use vnab_core::task::{Level, Sink};

        struct Cap(Arc<Mutex<Vec<Record>>>);
        impl Sink for Cap {
            fn record(&self, r: &Record) {
                self.0.lock().unwrap().push(r.clone());
            }
        }

        let _ui = crate::UI_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let tmp = crate::samples::temp_dir("overview-cs");

        // 1. 明文封包 + update01.int 补丁覆盖。
        let root = tmp.0.join("plain");
        let work = tmp.0.join("plain-work");
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("cs2.exe"), b"CatScene").unwrap();
        std::fs::write(
            root.join("config").join("startup.xml"),
            "<document><INT><int00><name>image</name><int>image.int</int><ext>hg3</ext><dir>image</dir></int00></INT></document>",
        )
        .unwrap();
        let kif = |m: &[(&str, &[u8])]| {
            let m: Vec<(String, Vec<u8>)> = m.iter().map(|(n, b)| ((*n).to_owned(), b.to_vec())).collect();
            crate::int::Archive::build(&m, crate::int::Layout::Plain, None).unwrap()
        };
        std::fs::write(root.join("image.int"), kif(&[("a.hg3", b"1111"), ("b.hg3", b"2222")])).unwrap();
        std::fs::write(root.join("update01.int"), kif(&[("b.hg3", b"3333")])).unwrap();

        let captured = Arc::new(Mutex::new(Vec::new()));
        let task = Task::new(Cap(captured.clone()));
        let g = with_zh(true, || CsGame::open_task(&crate::engine::ENGINE, &root, Some(work.clone()), &task).unwrap());
        let recs = captured.lock().unwrap();
        assert_eq!(recs.len(), 1, "{recs:?}");
        match &recs[0] {
            Record::Line(l) => {
                assert_eq!(l.level, Level::Ok);
                assert_eq!(l.cat, with_zh(true, || Cat::Read.name()));
                assert!(l.text.contains("2 封包") && l.text.contains("3 成员"), "{l:?}");
                assert!(!l.value.is_empty());
            }
            other => panic!("expected Cat::Read Line, got {other:?}"),
        }
        drop(recs);

        with_zh(true, || {
            let (meta, group) = overview::parse("CatSystem2", g.analyze());
            assert_eq!(meta.badge.as_deref(), Some("CatSystem2 · 明文"));
            assert_eq!(meta.title.as_deref(), Some("CatSystem2"));
            let summary = meta.summary.as_deref().unwrap_or_default();
            assert!(summary.contains("无加密") && summary.contains("2 封包") && summary.contains("1 update"), "{summary}");
            assert!(!meta.warn);
            let tip = meta.tip.as_deref().unwrap_or_default();
            assert!(tip.contains("CatSystem2 · 明文") && tip.contains("2 封包") && tip.contains("3 成员"), "{tip}");
            assert_eq!(group.body.len(), 2);
            match &group.body[0] {
                Record::Pairs(p) => {
                    assert!(p.rows.iter().all(|r| r.key != "概览"), "{p:?}");
                    assert!(p.rows.iter().any(|r| r.key == "主程序" && r.value == "cs2.exe"), "{p:?}");
                    assert!(p.rows.iter().any(|r| r.key == "加密" && r.value == "无"), "{p:?}");
                    assert!(p.rows.iter().any(|r| r.key == "编码" && r.value == "cp932"), "{p:?}");
                    assert!(p.rows.iter().any(|r| r.key == "虚拟路径" && r.value.contains("1 类别")), "{p:?}");
                }
                other => panic!("expected Pairs, got {other:?}"),
            }
            match &group.body[1] {
                Record::Table(t) => {
                    assert_eq!(t.rows.len(), 2, "{t:?}");
                    assert_eq!(t.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["封包", "成员", "update", "大小", "压缩", "加密"]);
                    assert!(t.rows.iter().any(|r| r[0] == "image.int" && r[1] == "2" && r[2] == "1" && r[4] == "zlib" && r[5] == "无"), "{t:?}");
                    assert!(t.rows.iter().any(|r| r[0] == "update01.int" && r[1] == "1" && r[2] == "0" && r[4] == "zlib" && r[5] == "补丁"), "{t:?}");
                }
                other => panic!("expected Table, got {other:?}"),
            }
        });

        with_zh(false, || {
            let (meta, group) = overview::parse("CatSystem2", g.analyze());
            assert_eq!(meta.badge.as_deref(), Some("CatSystem2 · Plain"));
            assert_eq!(meta.title.as_deref(), Some("CatSystem2"));
            let summary = meta.summary.as_deref().unwrap_or_default();
            assert!(summary.contains("Plain") && summary.contains("2 archives") && summary.contains("1 update"), "{summary}");
            assert!(meta.tip.as_deref().is_some_and(|t| t.contains("2 archives") && t.contains("3 members")));
            assert!(matches!(&group.body[0], Record::Pairs(p) if p.rows.iter().all(|r| r.key != "Overview")));
            assert!(matches!(&group.body[1], Record::Table(t) if t.rows.len() == 2));
        });

        // 2. 加密封包 + 指定密钥 + 损坏封包告警。
        let root2 = tmp.0.join("enc");
        std::fs::create_dir_all(root2.join("config")).unwrap();
        std::fs::write(
            root2.join("config").join("startup.xml"),
            "<document><INT><int00><name>image</name><int>enc.int</int><ext>hg3</ext><dir>image</dir></int00></INT></document>",
        )
        .unwrap();
        let enc_key = crate::int::NameKey(0xCAFE_BABE);
        let enc_bytes =
            crate::int::Archive::build(&[("a.hg3".to_owned(), b"HG-30000".to_vec())], crate::int::Layout::Encrypted { seed: 0x1234_5678 }, Some(enc_key))
                .unwrap();
        std::fs::write(root2.join("enc.int"), &enc_bytes).unwrap();
        std::fs::write(root2.join("bad.int"), b"KIF\0\xff\xff\0\0").unwrap();
        crate::int::set_game_key(&root2, enc_key);

        let g2 = CsGame::new(&crate::engine::ENGINE, &root2, Some(tmp.0.join("enc-work")));
        with_zh(true, || {
            let (meta, group) = overview::parse("CatSystem2", g2.analyze());
            assert_eq!(meta.badge.as_deref(), Some("CatSystem2 · Blowfish-LE"));
            assert!(meta.warn);
            assert_eq!(group.head.level, Level::Warn);
            match &group.body[0] {
                Record::Pairs(p) => {
                    assert!(p.rows.iter().any(|r| r.key == "加密" && r.value.contains("0xCAFEBABE") && r.value.contains("--name-key") && !r.warn), "{p:?}");
                    assert!(p.rows.iter().any(|r| r.key == "警告" && r.warn && r.value.contains("bad.int")), "{p:?}");
                }
                other => panic!("expected Pairs, got {other:?}"),
            }
            match &group.body[1] {
                Record::Table(t) => {
                    assert!(t.columns.iter().all(|c| c.name != "update"), "{t:?}");
                    assert!(t.rows.iter().any(|r| r[0] == "enc.int" && r[3] == "zlib" && r[4] == "Blowfish-LE"), "{t:?}");
                    assert!(t.rows.iter().any(|r| r[0] == "bad.int" && r[3] == "-" && r[4] == "无法读取"), "{t:?}");
                }
                other => panic!("expected Table, got {other:?}"),
            }
        });

        // 3. 加密封包缺少密钥时降级为缺密钥告警（不阻断打开）。
        let root3 = tmp.0.join("nokey");
        std::fs::create_dir_all(root3.join("config")).unwrap();
        std::fs::write(
            root3.join("config").join("startup.xml"),
            "<document><INT><int00><name>data</name><int>enc.int</int><ext>bin</ext><dir>data</dir></int00></INT></document>",
        )
        .unwrap();
        let nokey_bytes = crate::int::Archive::build(
            &[("a.bin".to_owned(), b"01234567".to_vec())],
            crate::int::Layout::Encrypted { seed: 0x0102_0304 },
            Some(crate::int::NameKey(0x1122_3344)),
        )
        .unwrap();
        std::fs::write(root3.join("enc.int"), nokey_bytes).unwrap();
        let cap3 = Arc::new(Mutex::new(Vec::new()));
        let task3 = Task::new(Cap(cap3.clone()));
        let g3 = with_zh(true, || CsGame::open_task(&crate::engine::ENGINE, &root3, Some(tmp.0.join("nokey-work")), &task3).unwrap());
        assert!(matches!(&cap3.lock().unwrap()[0], Record::Line(l) if l.level == Level::Warn && l.text.contains("缺密钥")));
        with_zh(true, || {
            let (meta, group) = overview::parse("CatSystem2", g3.analyze());
            assert_eq!(meta.badge.as_deref(), Some("CatSystem2 · 缺密钥"));
            assert!(meta.warn);
            assert!(matches!(&group.body[0], Record::Pairs(p) if p.rows.iter().any(|r| r.key == "加密" && r.warn)));
        });
    }
}
