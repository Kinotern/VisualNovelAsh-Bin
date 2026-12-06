//! 资源浏览后端（与界面无关的数据与索引层）：实现 [`vnab_core::engine::Game`]。
//!
//! * 列表：磁盘目录、LINK 封包、封包里的目录；成员多的封包分虚拟文件夹（图片按图库，其余按名字，见 [`groups`]）。
//!   只读索引，不预读内容。
//! * 每一项带上内容种类（[`vfs::media_of`]）和引用情况：params.dat 引用到的封包里的图标为已引用，
//!   其余留未判定（避免把主程序直接加载的界面图误判为未引用）。
//! * 虚拟路径（界面顶栏的全局开关）开着时，游戏目录保留全部正常磁盘文件与目录（仅隐藏工作目录与 `.bk`）；
//!   params 系没有 update 封包（各封包独立），所以不用合并。
//! * 预览、修改与回编见 [`content`]。

pub mod content;
pub mod groups;
pub mod tools;
pub mod vfs;

/// 启动时按名字打开的数据文件。
pub const DATA_FILES: [&str; 2] = ["params.dat", "message.dat"];

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use anyhow::{Context, Result, bail, ensure};
use vnab_core::Task;
use vnab_core::browse::{
    Content, Edit, EngineSettings, ExportAction, ImportAction, Item, ItemKind, Loc, Media, Produces, Refs, Tag, Tool, action_id, setting_str, words,
};
use vnab_core::engine::{Engine, Gallery, Game};
use vnab_core::workplace::{ARCHIVE_OUT, ARCHIVE_UNPACK, PIC_NEW, SAVE_OUT, Text};

use crate::cmd::GameCtx;
use crate::params::Params;
use crate::text::Codepage;
use groups::Node;
use vfs::{ArcLoc, OpenArchive, Vfs};

/// 全局设置项的键（界面统一提供；不提供按引擎的可选设置）。
pub mod keys {
    /// 全局读取编码（界面统一提供；空 = 引擎自己的编码）。
    pub const READ_ENCODING: &str = "read_encoding";
    /// 全局写入编码（界面统一提供；空 = 各类文件按自己的默认规则）。
    pub const WRITE_ENCODING: &str = "write_encoding";
}

/// 当前设置。
#[derive(Debug, Clone, Default)]
pub struct Opts {
    /// 读取编码（message.dat、脚本内文本、旧版 params.dat 显示文字、存档、文本预览）；
    /// None = 引擎自己的编码（cp932）。
    pub read: Option<Codepage>,
    /// 写入编码；None = 各自的默认：message.dat 按 message_config.ini（没写时和读取编码一样）、脚本按反汇编文本的
    /// .encoding 行、params.dat 按 TOML 里记的编码、存档按 TOML 里 [file] encoding。
    pub write: Option<Codepage>,
    /// 两项编码设置的原文（工具的命令行照抄，写错了由命令报错）。
    raw: [String; 2],
    /// 编码设置认不出时的原因；用到编码的操作先查（[`Opts::check`]）。
    error: Option<String>,
    /// 虚拟路径（全局设置）。
    pub virtual_paths: bool,
}

impl Opts {
    pub fn from(s: &EngineSettings) -> Self {
        let mut error = None;
        let mut cp = |k: &str| {
            let v = setting_str(s, k, "").trim().to_owned();
            let parsed = if v.is_empty() { Ok(None) } else { crate::text::codepage(&v) };
            let found = parsed.unwrap_or_else(|e| {
                error.get_or_insert_with(|| format!("{k}: {e:#}"));
                None
            });
            (found, v)
        };
        let ((read, read_raw), (write, write_raw)) = (cp(keys::READ_ENCODING), cp(keys::WRITE_ENCODING));
        Self { read, write, raw: [read_raw, write_raw], error, virtual_paths: vnab_core::browse::virtual_paths(s) }
    }

    /// 编码设置认得出才能用（写错的不当没设）。
    pub fn check(&self) -> Result<()> {
        match &self.error {
            Some(e) => anyhow::bail!("{}", trf!("编码设置有误：{e}", "bad encoding setting: {e}")),
            None => Ok(()),
        }
    }

    /// 读取编码的命令行写法（规范名；认不出的照抄原文；空 = 没设）。
    pub fn read_name(&self) -> &str {
        self.read.map_or(self.raw[0].as_str(), |c| c.name())
    }

    /// 写入编码的命令行写法（规范名；认不出的照抄原文；空 = 没设）。
    pub fn write_name(&self) -> &str {
        self.write.map_or(self.raw[1].as_str(), |c| c.name())
    }
}

/// 各封包的虚拟文件夹树：规范化封包路径键 → (对应的 OpenArchive, 树（None = 不分）)。
type Trees = HashMap<String, (Arc<OpenArchive>, Option<Arc<Node>>)>;

/// 虚拟路径中缺失的占位项（无真实文件可导出、导入或运行工具）。
pub(super) fn is_missing(item: &Item) -> bool {
    item.tag.origin.as_ref().is_some_and(|o| o.missing)
}

fn is_binary(item: &Item, ext: &str) -> bool {
    item.tag.media == Media::Binary || matches!(ext, "exe" | "dll")
}

/// 读取单项的文件头用于按内容魔数识别菜单动作（磁盘和未压缩成员只读前 4 KiB，压缩成员解码后取前缀）。
fn sniff_item_head(loc: &Loc) -> Option<Vec<u8>> {
    match loc {
        Loc::Path(p) => content::read_disk_head(p, 4096).ok(),
        Loc::Engine(_) => match loc.engine::<ArcLoc>()? {
            ArcLoc::Entry { arc, index } => {
                if let Some(h) = arc.payload_head(*index, 4096) {
                    Some(h.to_vec())
                } else {
                    arc.read(*index).ok()
                }
            }
            _ => None,
        },
    }
}

fn is_audio_head(head: &[u8]) -> bool {
    (head.starts_with(b"OggS") && !vnab_core::media::is_ogg_video(head)) || (head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WAVE"))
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

/// Pattern 中资源小写写法 → 同项里配对的 `.anm` 列表。
type PltAnmMap = HashMap<String, Vec<String>>;

/// 一个打开的游戏（同一游戏的封包、预览共用）。
pub struct ParamsGame {
    engine: &'static dyn Engine,
    pub root: PathBuf,
    pub work: PathBuf,
    vfs: Vfs,
    ctx: Mutex<GameCtx>,
    params: OnceLock<Result<Arc<Params>, String>>,
    key: OnceLock<Result<Option<Arc<[u8]>>, String>>,
    refs: OnceLock<Result<Arc<HashSet<String>>, String>>,
    /// Pattern.items 中 `资源小写写法 → 同项里的 .anm 列表`（供 PLT 借用动画程序 O(1) 查找）。
    plt_anms: OnceLock<Result<Arc<PltAnmMap>, String>>,
    speakers: OnceLock<Result<Arc<Vec<String>>, String>>,
    plan: OnceLock<Option<Arc<groups::Plan>>>,
    /// 各封包的虚拟文件夹树（None = 不分）。
    trees: Mutex<Trees>,
    /// 拼合差分用的素材表和合成方案（第一次要时建）。
    diff: OnceLock<Result<Arc<content::DiffIndex>, String>>,
}

impl ParamsGame {
    pub fn open(engine: &'static dyn Engine, root: &Path) -> Result<Self> {
        Self::open_with(engine, root, root.join("workplace"))
    }

    /// 带任务打开（界面）：预读封包索引并报进度，支持取消；最后写一行结果（封包数、成员数、LINK 版本、用时）。
    pub fn open_task(engine: &'static dyn Engine, root: &Path, task: &Task) -> Result<Self> {
        let started = std::time::Instant::now();
        task.check()?;
        let game = Self::open(engine, root)?;
        if let Err(e) = game.params() {
            task.put(vnab_core::log::Line::warn(vnab_core::log::Cat::Read, format!("params.dat: {e:#}")));
        }
        let arcs = crate::cmd::archives(&game.root)?;
        let mut members = 0usize;
        let mut versions: std::collections::BTreeMap<u8, usize> = std::collections::BTreeMap::new();
        let mut broken = 0usize;
        if !arcs.is_empty() {
            task.stage(tr!("读取封包索引", "Reading archive indexes"), arcs.len() as u64);
            for arc in &arcs {
                task.check()?;
                let name = arc.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                task.detail(name.clone());
                match game.archive(arc) {
                    Ok(a) => {
                        members += a.archive.entries.len();
                        *versions.entry(a.archive.version).or_default() += 1;
                        if a.archive.truncated.is_some() {
                            broken += 1;
                        }
                    }
                    Err(e) => {
                        broken += 1;
                        task.put(vnab_core::log::Line::warn(vnab_core::log::Cat::Read, format!("{name}: {e:#}")));
                    }
                }
                task.advance(1);
            }
            task.end_quiet();
        }
        let dominant = versions.into_iter().max_by_key(|&(v, c)| (c, v)).map(|(v, _)| v);
        let base = format!("{} · {}", crate::cmd::qty(arcs.len(), "封包", "archives"), crate::cmd::qty(members, "成员", "members"));
        let elapsed = vnab_core::log::secs(started.elapsed().as_secs_f64());
        let line = if broken > 0 {
            let text = match dominant {
                Some(v) => trf!("{base}（LINK{v} · {}异常）", "{base} (LINK{v} · {} with issues)", crate::cmd::qty(broken, "封包", "archives")),
                None => trf!("{base}（{}异常）", "{base} ({} with issues)", crate::cmd::qty(broken, "封包", "archives")),
            };
            vnab_core::log::Line::warn(vnab_core::log::Cat::Read, text)
        } else {
            let text = match dominant {
                Some(v) => trf!("{base}（LINK{v}）", "{base} (LINK{v})"),
                None => base,
            };
            vnab_core::log::Line::ok(vnab_core::log::Cat::Read, text)
        };
        task.put(line.value(elapsed));
        Ok(game)
    }

    /// 指定工作目录打开（样本测试写临时目录用）。
    pub fn open_with(engine: &'static dyn Engine, root: &Path, work: PathBuf) -> Result<Self> {
        let root = root.to_path_buf();
        let ctx = GameCtx::new(Some(root.clone()), Some(work.clone()))?;
        Ok(Self {
            engine,
            root,
            work,
            vfs: Vfs::default(),
            ctx: Mutex::new(ctx),
            params: OnceLock::new(),
            key: OnceLock::new(),
            refs: OnceLock::new(),
            plt_anms: OnceLock::new(),
            speakers: OnceLock::new(),
            plan: OnceLock::new(),
            trees: Mutex::new(HashMap::new()),
            diff: OnceLock::new(),
        })
    }

    /// 命令行用的游戏上下文（变量名表、message.dat、params.dat 等按需读取并缓存，共享 `Arc<Params>`）。
    pub fn ctx(&self) -> MutexGuard<'_, GameCtx> {
        let cached_params = self.params.get().and_then(|r| r.as_ref().ok()).cloned().or_else(|| self.params().ok());
        let mut g = self.ctx.lock().unwrap_or_else(PoisonError::into_inner);
        if !g.has_params()
            && let Some(p) = cached_params
        {
            g.set_params(p);
        }
        g
    }

    /// 拼合差分用的素材表和合成方案（第一次要时建，建不出来的原因也记住）。
    pub fn diff(&self) -> Result<Arc<content::DiffIndex>> {
        self.diff.get_or_init(|| content::DiffIndex::build(self).map(Arc::new).map_err(|e| format!("{e:#}"))).clone().map_err(anyhow::Error::msg)
    }

    /// 游戏的 params.dat（只读，读一次）。
    pub fn params(&self) -> Result<Arc<Params>> {
        self.params.get_or_init(|| Params::load(&self.root).map(Arc::new).map_err(|e| format!("{e:#}"))).clone().map_err(anyhow::Error::msg)
    }

    /// Pattern 中资源写法（小写）→ 同项里配对的 `.anm` 列表（读一次缓存）。
    pub(crate) fn plt_anms(&self) -> Result<Arc<HashMap<String, Vec<String>>>> {
        self.plt_anms
            .get_or_init(|| self.params().map(|p| Arc::new(content::plt_anm_map(&p))).map_err(|e| format!("{e:#}")))
            .clone()
            .map_err(anyhow::Error::msg)
    }

    /// message.dat 中的说话人名（复用缓存的 message.dat / config / text_cp，只算一次；仅用于浏览分组）。
    pub(crate) fn speakers(&self) -> Result<Arc<Vec<String>>> {
        self.speakers
            .get_or_init(|| {
                let load = || -> Result<Arc<Vec<String>>> {
                    let mut ctx = self.ctx();
                    let Some(m) = ctx.message()? else { return Ok(Arc::new(Vec::new())) };
                    let Some(cp) = ctx.text_cp(None)? else { return Ok(Arc::new(Vec::new())) };
                    Ok(Arc::new(crate::compose::speakers_from(&m, cp)))
                };
                load().map_err(|e| format!("{e:#}"))
            })
            .clone()
            .map_err(anyhow::Error::msg)
    }

    /// 封包密钥；params.dat 里没有密钥时为 None，读不了、解不开报错。
    fn key(&self) -> Result<Option<Arc<[u8]>>> {
        self.key
            .get_or_init(|| {
                let get = || -> Result<Option<Arc<[u8]>>> {
                    let p = self.params()?;
                    if p.system.key.is_empty() { Ok(None) } else { Ok(Some(Arc::from(p.link_key()?))) }
                };
                get().map_err(|e| format!("{e:#}"))
            })
            .clone()
            .map_err(anyhow::Error::msg)
    }

    /// params.dat 引用的资源。
    pub fn refs(&self) -> Result<Arc<HashSet<String>>> {
        self.refs.get_or_init(|| self.params().map(|p| Arc::new(content::referenced_set(&p))).map_err(|e| format!("{e:#}"))).clone().map_err(anyhow::Error::msg)
    }

    /// 图库分类（只供浏览：算不出来时 None）。
    fn plan(&self) -> Option<Arc<groups::Plan>> {
        self.plan
            .get_or_init(|| {
                let p = self.params().ok()?;
                let speakers = self.speakers().ok()?;
                Some(Arc::new(groups::plan(&crate::compose::plans_with_speakers(&p, &speakers))))
            })
            .clone()
    }

    /// 打开（并缓存）封包。游戏目录与 `archive\out` 里的封包都传游戏密钥；密钥解不开时保留报错原因，读加密成员时原样报出。
    pub fn archive(&self, path: &Path) -> Result<Arc<OpenArchive>> {
        let out_dir = ARCHIVE_OUT.under(&self.work);
        let inside = path.parent() == Some(self.root.as_path());
        let ours = inside || path.starts_with(&out_dir);
        let key = if ours { self.key().map_err(|e| format!("{e:#}")) } else { Ok(None) };
        self.vfs.open_archive(path, ours.then_some(self.root.as_path()), key)
    }

    /// 封包的虚拟文件夹树（None = 不分：成员不多、名字里有子目录，或分不出组）。一层超过 [`groups::LEVEL_MAX`] 个才分，
    /// 有图的封包按游戏的图库分，其余按名字。
    fn tree_for(&self, arc: &Arc<OpenArchive>) -> Option<Arc<Node>> {
        let max = groups::LEVEL_MAX;
        let key = arc.path_key();
        if let Some((cached, t)) = self.trees.lock().unwrap_or_else(PoisonError::into_inner).get(key)
            && Arc::ptr_eq(cached, arc)
        {
            return t.clone();
        }
        let names: Vec<String> = arc.archive.entries.iter().map(|e| e.name.clone()).collect();
        // 名字里有 `\` 的封包本来就分了目录（按目录看），不再分。
        let tree = if names.len() <= max || names.iter().any(|n| n.contains('\\')) {
            None
        } else {
            // 有图的封包按游戏的图库分（和立绘查看器同一份）；没有图、或图库算不出来时按名字分。
            let plan = if names.iter().any(|n| tools::is_image_name(n)) { self.plan() } else { None };
            groups::tree(&names, arc.stem(), plan.as_deref(), max).map(Arc::new)
        };
        self.trees.lock().unwrap_or_else(PoisonError::into_inner).insert(key.to_owned(), (arc.clone(), tree.clone()));
        tree
    }

    /// 给列出的项标上引用情况：params.dat 引用到的图标为 `Refs::Used`，其余保持 `Refs::Unknown`，
    /// 避免把主程序直接加载的界面图误判为未引用。
    fn tag(&self, items: &mut [Item]) {
        let Ok(refs) = self.refs() else { return };
        for it in items.iter_mut().filter(|i| i.kind == ItemKind::File) {
            if content::referenced(&refs, &it.loc) == Some(true) {
                it.tag.refs = Refs::Used;
            }
        }
    }

    /// 虚拟路径的游戏目录：保留全部正常磁盘文件与目录（仅隐藏工作目录与 `.bk`）。
    fn virtual_root(&self) -> Result<Vec<Item>> {
        Ok(vfs::dir_children(&self.root)?
            .into_iter()
            .filter(|i| {
                let is_work = matches!(&i.loc, Loc::Path(p) if *p == self.work);
                let is_bk = i.kind == ItemKind::Dir && i.name.eq_ignore_ascii_case(".bk");
                !is_work && !is_bk
            })
            .collect())
    }

    /// 封包根的子项（成员多的分虚拟文件夹）。
    fn archive_children(&self, arc: &Arc<OpenArchive>) -> Vec<Item> {
        match self.tree_for(arc) {
            Some(tree) => vfs::group_children(arc, &tree, ""),
            None => vfs::arc_children(arc, ""),
        }
    }

    /// 保存修改过的文本，并按 `edit.kind` 回编到工作目录。先完成校验与回编，成功后再原子写回工作稿，避免损坏已有 `wk`。
    fn rebuild_edit(&self, edit: &Edit, text: &str, opts: &Opts, task: &Task) -> Result<String> {
        use content::edit as kind;
        opts.check()?;
        if edit.kind == kind::FILE {
            crate::fsx::write(&edit.saved, text.as_bytes())?;
            return Ok(format!("→ {}", self.shown(&edit.saved)));
        }
        if let Some(name) = edit.kind.strip_prefix(kind::SCRIPT) {
            let bytes = crate::cmd::scr::assemble_text(&mut self.ctx(), text, opts.write)?;
            crate::fsx::write(&edit.saved, text.as_bytes())?;
            let out = crate::cmd::scr::out_dir(&self.work).join(name);
            crate::fsx::write(&out, &bytes)?;
            let scr_arc = self.root.join("scr.arc");
            let in_scr_arc = scr_arc.is_file() && self.archive(&scr_arc).is_ok_and(|a| a.archive.entries.iter().any(|e| e.name.eq_ignore_ascii_case(name)));
            if in_scr_arc {
                let target = ARCHIVE_OUT.under(&self.work).join("scr.arc");
                let (packed, _, _) = crate::cmd::scr::pack_scripts(&mut self.ctx(), &[(name.to_owned(), bytes.clone())], target)?;
                self.forget();
                return Ok(trf!(
                    "→ {}，已增量打包到 {}（{}）",
                    "→ {}, packed incrementally into {} ({})",
                    self.shown(&out),
                    self.shown(&packed),
                    vnab_core::log::size(bytes.len() as u64)
                ));
            }
            return Ok(trf!("→ {}，{}", "→ {}, {}", self.shown(&out), vnab_core::log::size(bytes.len() as u64)));
        }
        if edit.kind == kind::PARAMS {
            use crate::params::toml_io;
            let parsed = toml_io::parse_doc(text).context(tr!("TOML 有误", "Invalid TOML"))?;
            let dir = edit.saved.parent().unwrap_or(Path::new("."));
            let key_path = dir.join(&parsed.key_file);
            let rec = parsed.recorded;
            // 密钥按 TOML 的 key_file 读；还没导出过（预览里的文本）就先用内存里的密钥，校验回编成功后再写密钥文件。
            let write_key = key_path == toml_io::key_path(&edit.saved) && !key_path.try_exists()?;
            let mut p = if write_key {
                parsed.into_params_with_key(self.params()?.system.key.clone())
            } else {
                parsed.into_params(dir).context(tr!("TOML 有误", "Invalid TOML"))?
            };
            // 写回编码：设置里指定的 > TOML 里记的 > 用游戏里原来的 params.dat 试出来的（v05 起是 UTF-16，用不到）。
            let probed = || -> Result<Codepage> {
                if !p.version()?.legacy() {
                    return Ok(crate::text::ENGINE);
                }
                let orig = crate::fsx::read(&self.root.join("params.dat"))?;
                crate::params::probe_text(&orig)?.context("params.dat")
            };
            let text_cp = match opts.write.or(rec.text) {
                Some(c) => c,
                None => probed()?,
            };
            let names_cp = rec.names.unwrap_or(text_cp);
            let cp = crate::params::LegacyCp { text: text_cp, names: names_cp };
            crate::params::recode_legacy(&mut p, rec, cp)?;
            let bytes = crate::params::write(&p, cp)?;
            if write_key {
                crate::fsx::write(&key_path, &p.system.key)?;
            }
            crate::fsx::write(&edit.saved, text.as_bytes())?;
            let out = ARCHIVE_OUT.under(&self.work).join("params.dat");
            crate::fsx::write(&out, &bytes)?;
            return Ok(trf!("→ {}，{}", "→ {}, {}", self.shown(&out), vnab_core::log::size(bytes.len() as u64)));
        }
        if let Some(rest) = edit.kind.strip_prefix(kind::SAVE) {
            let (folder, name) = rest.split_once('|').context(tr!("存档去向写错了", "Bad save target"))?;
            let bytes = crate::cmd::save::rebuild(&mut self.ctx(), text, opts.write)?;
            crate::fsx::write(&edit.saved, text.as_bytes())?;
            let out = SAVE_OUT.under(&self.work).join(folder).join(name);
            crate::fsx::write(&out, &bytes)?;
            return Ok(trf!("→ {} — 不动游戏目录，确认后自己复制回去", "→ {} — the game folder is untouched, copy it back yourself", self.shown(&out)));
        }
        if edit.kind == kind::MESSAGE {
            // 先写临时文件供 `msg import` 完整校验并回封，成功后再原子更新 `edit.saved`，避免失败时覆盖已有工作稿。
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            struct TempFile(PathBuf);
            impl Drop for TempFile {
                fn drop(&mut self) {
                    let _ = std::fs::remove_file(&self.0);
                }
            }
            let tmp = TempFile(std::env::temp_dir().join(format!(
                "vnab-params-msg-{}-{}.txt",
                std::process::id(),
                SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            )));
            crate::fsx::write(&tmp.0, text.as_bytes())?;
            let mut args: Vec<String> = vec![
                "-g".into(),
                self.root.display().to_string(),
                "-w".into(),
                self.work.display().to_string(),
                "msg".into(),
                "import".into(),
                tmp.0.display().to_string(),
            ];
            for (flag, value) in [("--read-encoding", opts.read_name()), ("--encoding", opts.write_name())] {
                if !value.is_empty() {
                    args.extend([flag.to_owned(), value.to_owned()]);
                }
            }
            crate::cmd::run(&args, task)?;
            crate::fsx::write(&edit.saved, text.as_bytes())?;
            return Ok(format!("→ {}", self.shown(&ARCHIVE_OUT.under(&self.work).join("message.dat"))));
        }
        anyhow::bail!("{}", trf!("未知的回编方式：{}", "Unknown rebuild kind: {}", edit.kind))
    }
}

impl Game for ParamsGame {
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
        let opts = Opts::from(settings);
        let mut items = match loc {
            Loc::Path(p) if opts.virtual_paths && *p == self.root => self.virtual_root()?,
            Loc::Path(p) if p.is_dir() => vfs::dir_children(p)?,
            Loc::Path(p) => self.archive_children(&self.archive(p)?),
            Loc::Engine(_) => match loc.engine::<ArcLoc>() {
                Some(ArcLoc::Dir { arc, prefix }) => vfs::arc_children(arc, prefix),
                Some(ArcLoc::Group { arc, node, path }) => vfs::group_children(arc, node, path),
                Some(ArcLoc::Entry { .. }) | None => Vec::new(),
            },
        };
        self.tag(&mut items);
        Ok(items)
    }

    fn is_archive(&self, path: &Path) -> bool {
        vfs::is_archive(path)
    }

    fn load(&self, loc: &Loc, settings: &EngineSettings, task: &Task) -> Result<Content> {
        let opts = Opts::from(settings);
        opts.check()?;
        content::load(self, loc, &opts, task)
    }

    fn tools(&self, settings: &EngineSettings) -> Vec<Tool> {
        tools::tools(&Opts::from(settings), self)
    }

    fn item_tools(&self, item: &Item, settings: &EngineSettings) -> Vec<Tool> {
        tools::item_tools(&Opts::from(settings), self, item)
    }

    fn analyze(&self) -> Vec<(String, String)> {
        crate::cmd::game::analyze_with(&self.root, &self.work, Some(self.params()), |p| {
            let a = self.archive(p)?;
            let encrypted = a.archive.entries.iter().filter(|e| e.is_keyed(a.archive.version)).count();
            Ok(crate::cmd::game::ArcSummary {
                version: a.archive.version,
                entries: a.archive.entries.len(),
                encrypted,
                compression: a.archive.compression_summary(),
                bytes: a.file_len(),
                truncated: a.archive.truncated,
            })
        })
        .to_overview(&self.root, &self.work)
    }

    /// 交互菜单提问的列表（见 `cmd::menu`）：`archives` = 游戏目录里的 LINK 封包（参数是文件名，显示带大小）；
    /// `unpacked` = `<工作目录>\archive\unpack` 下的解包目录（参数是目录名，显示时标出有没有 _link.toml）。
    fn menu_choices(&self, source: &str, work: &Path) -> Result<Vec<(String, String)>> {
        let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        match source {
            crate::cmd::menu::ARCHIVES => Ok(crate::cmd::archives(&self.root)?
                .into_iter()
                .map(|p| {
                    let n = name(&p);
                    let size = std::fs::metadata(&p).map_or(0, |m| m.len());
                    let label = format!("{n} · {}", crate::cmd::size(size));
                    (n, label)
                })
                .collect()),
            crate::cmd::menu::AUDIO => Ok(crate::cmd::archives(&self.root)?
                .into_iter()
                // 看不了的（坏了）不算音频包，解包时会报出来。
                .filter(|p| crate::cmd::link::is_audio(p).unwrap_or(false))
                .map(|p| {
                    let n = name(&p);
                    (n.clone(), n)
                })
                .collect()),
            crate::cmd::menu::UNPACKED => {
                let dirs = crate::cmd::game::entries_or_empty(&ARCHIVE_UNPACK.under(work))?;
                Ok(dirs
                    .into_iter()
                    .filter(|p| p.is_dir())
                    .map(|d| {
                        let n = name(&d);
                        let label = if d.join(crate::archive::MANIFEST).is_file() {
                            n.clone()
                        } else {
                            trf!("{n} — 没有 _link.toml，不能回封", "{n} — no _link.toml, cannot be repacked")
                        };
                        (n, label)
                    })
                    .collect())
            }
            _ => anyhow::bail!("{}", trf!("未知的菜单列表 {source}", "unknown menu list {source}")),
        }
    }

    fn rebuild(&self, edit: &Edit, text: &str, settings: &EngineSettings, task: &Task) -> Result<String> {
        self.rebuild_edit(edit, text, &Opts::from(settings), task)
    }

    fn gallery(&self, _settings: &EngineSettings, task: &Task) -> Result<Option<Arc<dyn Gallery>>> {
        // 汉化图（pic\new 里的）在就用；只用原图是 `pic viewer --orig` 启动时（[`vnab_core::workplace::originals_only`]）。
        // 不是人物立绘的方案（“其他素材”）也列出，排在最后（只供浏览，不藏东西）。
        let g = crate::gallery::ParamsGallery::open_shared(self, true, task)?.with_show_other(true);
        Ok(Some(Arc::new(g)))
    }

    fn export_port(&self, out: &Path, options: &vnab_core::port::PortOptions, settings: &EngineSettings, task: &Task) -> Result<String> {
        let opts = Opts::from(settings);
        opts.check()?;
        crate::port::export(self, out, options, opts.read, "", task)
    }

    fn export_actions(&self, item: &Item, _settings: &EngineSettings) -> Vec<ExportAction> {
        if is_missing(item) || item.kind != ItemKind::File {
            return Vec::new();
        }
        let leaf = safe_leaf_name(item);
        let lower = leaf.to_lowercase();
        let ext = lower.rsplit_once('.').map_or("", |(_, e)| e);
        if is_binary(item, ext) {
            return Vec::new();
        }
        let head = sniff_item_head(&item.loc);
        let mut actions = Vec::new();
        if let Some(kind) = head.as_deref().and_then(crate::pic::Kind::detect) {
            if kind.animated() {
                actions.push(
                    ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_frames_dir(), &leaf)
                        .note("PNG + frames.toml + program.toml")
                        .dir()
                        .produces(Produces::Png),
                );
            } else {
                actions.push(
                    ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_png_as(), vnab_core::workplace::png_name(&leaf))
                        .note(tr!("AP-2/3 附 .meta.toml", "AP-2/3 with .meta.toml"))
                        .produces(Produces::Png),
                );
            }
        } else if head.as_deref().is_some_and(is_audio_head) {
            let stem = leaf.rsplit_once('.').map_or(leaf.as_str(), |(s, _)| s);
            actions
                .push(ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_wav_as(), format!("{stem}.wav")).note("WAV").produces(Produces::Wav));
        } else if head.as_deref().is_some_and(|b| b.starts_with(b"[SCR-Ver")) {
            actions.push(
                ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_disasm_as(), crate::cmd::scr::txt_name(&leaf))
                    .note(".txt")
                    .produces(Produces::Text),
            );
        } else if head.as_deref().is_some_and(|b| b.starts_with(b"[SCR-PARAMS]")) {
            actions.push(
                ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_config_as(), crate::cmd::params::PARAMS_TOML)
                    .note(tr!("params.toml（附密钥）", "params.toml (with key)"))
                    .produces(Produces::Text),
            );
        } else if head.as_deref().is_some_and(|b| b.starts_with(b"[SCR-MESSAGE]")) {
            actions.push(
                ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_editable_text(), crate::cmd::msg::MESSAGE_TXT)
                    .note("◇◆")
                    .produces(Produces::Pairs),
            );
        } else if crate::cmd::save::save_kind(&lower).is_some() {
            let stem = leaf.rsplit_once('.').map_or(leaf.as_str(), |(s, _)| s);
            actions.push(
                ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_save_as(), format!("{stem}.toml")).note("TOML").produces(Produces::Text),
            );
        }
        actions.push(ExportAction::raw(safe_raw_name(item)));
        actions
    }

    fn export_item(&self, loc: &Loc, id: &str, dest: &Path, settings: &EngineSettings, task: &Task) -> Result<String> {
        task.check()?;
        let bytes = loc.read()?;
        match id {
            action_id::EXPORT_RAW => {
                crate::fsx::write(dest, &bytes)?;
                Ok(format!("→ {}", self.shown(dest)))
            }
            action_id::EXPORT_EDITABLE => self.export_editable(loc, &bytes, dest, &Opts::from(settings)),
            other => bail!("{}", trf!("不支持的导出操作：{other}", "Unsupported export action: {other}")),
        }
    }

    fn import_actions(&self, item: &Item, _settings: &EngineSettings) -> Vec<ImportAction> {
        if is_missing(item) {
            return Vec::new();
        }
        let out_note = words::into_archive_out_dir();
        let out_dir = ARCHIVE_OUT.under(&self.work);
        let arc_ok = |p: &Path| p.parent() == Some(self.root.as_path()) || p.starts_with(&out_dir);
        if let Loc::Path(p) = &item.loc
            && vfs::is_archive(p)
            && arc_ok(p)
        {
            return vec![ImportAction::add(words::add_member(), out_note)];
        }
        if let Some(ArcLoc::Dir { arc, .. }) = item.loc.engine::<ArcLoc>()
            && arc_ok(&arc.path)
        {
            return vec![ImportAction::add(words::add_member_dir(), out_note)];
        }
        if item.kind != ItemKind::File {
            return Vec::new();
        }
        let is_entry = item.loc.engine::<ArcLoc>().is_some_and(|a| matches!(a, ArcLoc::Entry { arc, .. } if arc_ok(&arc.path)));
        if !is_entry {
            return Vec::new();
        }
        let lower = item.name.to_lowercase();
        let ext = lower.rsplit_once('.').map_or("", |(_, e)| e);
        let binary = is_binary(item, ext);
        let head = sniff_item_head(&item.loc);
        let mut actions = Vec::new();
        if let Some(kind) = head.as_deref().and_then(crate::pic::Kind::detect) {
            if kind.animated() {
                actions.push(
                    ImportAction::replace(action_id::IMPORT_FRAMES, words::import_frames_dir(), words::into_archive_out("frames.toml + program.toml + PNG"))
                        .dir(),
                );
            } else {
                actions.push(
                    ImportAction::replace(
                        action_id::REPLACE_IMAGE,
                        words::replace_image(),
                        words::into_archive_out(tr!("PNG（支持旁车 .meta.toml）", "PNG (supports sidecar .meta.toml)")),
                    )
                    .extensions(["png"]),
                );
            }
        } else if head.as_deref().is_some_and(is_audio_head) {
            actions
                .push(ImportAction::replace(action_id::IMPORT_AUDIO, words::replace_audio(), words::into_archive_out("OGG / WAV")).extensions(["ogg", "wav"]));
        }
        if !binary {
            actions.push(ImportAction::replace_raw(out_note.clone()));
        }
        actions.push(ImportAction::delete(out_note));
        actions
    }

    fn import_item(&self, loc: &Loc, id: &str, source: Option<&Path>, settings: &EngineSettings, task: &Task) -> Result<String> {
        task.check()?;
        match id {
            action_id::REPLACE_RAW => {
                let src = source.context(tr!("缺少待导入文件路径", "Missing source file path"))?;
                self.write_item(loc, action_id::REPLACE_RAW, &crate::fsx::read(src)?, settings, task)
            }
            action_id::REPLACE_IMAGE => {
                let src = source.context(tr!("缺少待导入 PNG 文件路径", "Missing source PNG path"))?;
                let orig = loc.read()?;
                let frame = crate::pic::png::read(src)?;
                let meta = crate::pic::sidecar_meta_path(src).map(|p| crate::pic::read_static_meta(&p)).transpose()?.flatten();
                let new = crate::pic::rebuild_static(&orig, &frame, meta.as_ref())?;
                self.stage_pic_new(loc, &new)?;
                self.write_item(loc, action_id::REPLACE_RAW, &new, settings, task)
            }
            action_id::IMPORT_FRAMES => {
                let src = source.context(tr!("缺少动画帧目录路径", "Missing animation folder path"))?;
                ensure!(src.is_dir(), "{}", trf!("{} 不是目录", "{} is not a directory", src.display()));
                let orig = loc.read()?;
                let new = crate::pic::anm::rebuild_from_dir(&orig, src)?;
                self.stage_pic_new(loc, &new)?;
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
                }
                self.write_item(loc, action_id::REPLACE_RAW, &data, settings, task)
            }
            action_id::ADD_MEMBER => {
                let src = source.context(tr!("缺少待添加文件路径", "Missing file path to add"))?;
                ensure!(src.is_file(), "{}", trf!("{} 不是普通文件", "{} is not a regular file", src.display()));
                let data = crate::fsx::read(src)?;
                let leaf = src.file_name().unwrap_or_default().to_string_lossy().into_owned();
                let (arc_path, member) = match loc {
                    Loc::Path(p) if vfs::is_archive(p) => (p.clone(), leaf),
                    Loc::Engine(_) => match loc.engine::<ArcLoc>() {
                        Some(ArcLoc::Dir { arc, prefix }) => (arc.path.clone(), format!("{prefix}{leaf}")),
                        _ => bail!("{}", tr!("只能向 LINK 封包或封包子目录添加成员", "Members can only be added to a LINK archive or subfolder")),
                    },
                    _ => bail!("{}", tr!("只能向 LINK 封包或封包子目录添加成员", "Members can only be added to a LINK archive or subfolder")),
                };
                let out = self.mutate_link(&arc_path, LinkMutation::Add { name: member.clone(), plain: data })?;
                Ok(trf!("已添加 {member} → {}", "Added {member} → {}", self.shown(&out)))
            }
            action_id::DELETE_MEMBER => {
                let Some(ArcLoc::Entry { arc, index }) = loc.engine::<ArcLoc>() else {
                    bail!("{}", tr!("只能删除封包内的成员", "Only archive members can be deleted"));
                };
                let member = arc.entry_name(*index).to_owned();
                ensure!(!member.is_empty(), "{}", tr!("找不到目标成员", "Target member not found"));
                let out = self.mutate_link(&arc.path, LinkMutation::Delete { name: member.clone() })?;
                Ok(trf!("已删除 {member} → {}", "Deleted {member} → {}", self.shown(&out)))
            }
            other => bail!("{}", trf!("不支持的导入操作：{other}", "Unsupported import action: {other}")),
        }
    }

    fn write_item(&self, loc: &Loc, id: &str, payload: &[u8], _settings: &EngineSettings, task: &Task) -> Result<String> {
        task.check()?;
        ensure!(id == action_id::REPLACE_RAW, "{}", trf!("不支持的写入操作：{id}", "Unsupported write action: {id}"));
        match loc {
            Loc::Engine(_) => {
                let Some(ArcLoc::Entry { arc, index }) = loc.engine::<ArcLoc>() else {
                    bail!("{}", tr!("只能向封包成员写入字节", "Bytes can only be written to an archive member"));
                };
                let member = arc.entry_name(*index).to_owned();
                ensure!(!member.is_empty(), "{}", tr!("找不到目标成员", "Target member not found"));
                let out = self.mutate_link(&arc.path, LinkMutation::Replace { name: member, plain: payload.to_vec() })?;
                Ok(format!("→ {}", self.shown(&out)))
            }
            Loc::Path(p) => {
                ensure!(
                    !p.starts_with(&self.root) || p.starts_with(&self.work),
                    "{}",
                    tr!("游戏目录只读，不能直接覆盖原文件", "The game directory is read-only")
                );
                crate::fsx::write(p, payload)?;
                // 写 data\wk\params.toml 时如果旁边没有 params.key.bin，一并把游戏密钥落盘（失败直接报错）。
                if p == &Text::Data.wk().under(&self.work).join(crate::cmd::params::PARAMS_TOML) {
                    let kp = crate::params::toml_io::key_path(p);
                    if !kp.exists() {
                        let params = self.params()?;
                        crate::fsx::write(&kp, &params.system.key)?;
                    }
                }
                Ok(format!("→ {}", self.shown(p)))
            }
        }
    }
}

enum LinkMutation {
    Replace { name: String, plain: Vec<u8> },
    Add { name: String, plain: Vec<u8> },
    Delete { name: String },
}

impl ParamsGame {
    fn export_editable(&self, loc: &Loc, bytes: &[u8], dest: &Path, opts: &Opts) -> Result<String> {
        opts.check()?;
        let name = loc.file_name();
        if let Some(kind) = crate::pic::Kind::detect(bytes) {
            if kind.animated() {
                let stem = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s);
                crate::pic::anm::export_dir(bytes, dest, stem, crate::pic::png::Level::Fast)?;
                return Ok(format!("→ {}", self.shown(dest)));
            }
            let d = crate::pic::decode(bytes)?;
            crate::fsx::write(dest, &crate::pic::png::encode(&d.frames[0], crate::pic::png::Level::Fast)?)?;
            if kind.has_offset()
                && let Some(mp) = crate::pic::sidecar_meta_path(dest)
            {
                crate::fsx::write(&mp, crate::pic::format_static_meta(&d.info)?.as_bytes())?;
            }
            return Ok(format!("→ {}", self.shown(dest)));
        }
        if (bytes.starts_with(b"OggS") && !vnab_core::media::is_ogg_video(bytes)) || (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WAVE")) {
            let (audio, _) = vnab_core::media::decode_audio(bytes)?;
            crate::fsx::write(dest, &vnab_core::media::encode_wav_pcm16(&audio)?)?;
            return Ok(format!("→ {}", self.shown(dest)));
        }
        if bytes.starts_with(b"[SCR-Ver5") {
            let (text, ..) = crate::cmd::scr::preview(&mut self.ctx(), &name, bytes, opts.read, None)?;
            crate::fsx::write(dest, text.as_bytes())?;
            return Ok(format!("→ {}", self.shown(dest)));
        }
        if bytes.starts_with(b"[SCR-PARAMS]") {
            let text_cp = match opts.read {
                Some(c) => c,
                None => crate::params::probe_text(bytes)?.unwrap_or(crate::text::ENGINE),
            };
            let cp = crate::params::LegacyCp { text: text_cp, names: text_cp };
            let p = crate::params::read(bytes, cp)?;
            crate::params::toml_io::export(&p, dest, cp)?;
            return Ok(format!("→ {}", self.shown(dest)));
        }
        if bytes.starts_with(b"[SCR-MESSAGE]") {
            let msg = crate::msg::MessageFile::parse(bytes)?;
            let cfg = crate::msg::config::Config::of_work(&self.work)?;
            let cp = match opts.read {
                Some(c) => c,
                None => msg.probe(Some(self.params()?.as_ref()), &cfg.placeholders)?,
            };
            let mut texts = crate::msg::textfmt::Texts::decode(&msg, cp, &cfg.placeholders);
            let mut report = crate::msg::workflow::Report::default();
            crate::msg::workflow::adjust_branches(&mut texts, &msg, &cfg, &mut report)?;
            crate::msg::textfmt::write(dest, &crate::msg::textfmt::export(&msg, &texts))?;
            return Ok(format!("→ {}", self.shown(dest)));
        }
        if let Some(res) = crate::cmd::save::preview(&mut self.ctx(), &name, bytes, opts.read) {
            let (text, _, _) = res?;
            crate::fsx::write(dest, text.as_bytes())?;
            return Ok(format!("→ {}", self.shown(dest)));
        }
        bail!("{}", tr!("此项不支持导出可编辑格式", "This item cannot be exported in an editable format"))
    }

    /// 如果目标是封包成员，顺手把转换后的引擎图片同步到 `pic\new\<封包>\<成员>`，让立绘预览和后续 pic import 一致。
    fn stage_pic_new(&self, loc: &Loc, data: &[u8]) -> Result<()> {
        if let Some(ArcLoc::Entry { arc, index }) = loc.engine::<ArcLoc>()
            && let Some(e) = arc.archive.entries.get(*index)
        {
            let target = vnab_core::workplace::join_member(&PIC_NEW.under(&self.work).join(arc.stem()), &e.path())?;
            crate::fsx::write(&target, data)?;
        }
        Ok(())
    }

    /// 增量改写 LINK 封包成员（替换 / 新增 / 删除），流式原样拷贝未改动条目并原子写入 `archive\out\<封包>.arc`，同时记录 `.vnab-base` 指纹。
    fn mutate_link(&self, arc_path: &Path, op: LinkMutation) -> Result<PathBuf> {
        let arc_file = arc_path.file_name().context(tr!("无效的封包路径", "Invalid archive path"))?;
        let orig = if arc_path.parent() == Some(self.root.as_path()) {
            arc_path.to_path_buf()
        } else {
            let candidate = self.root.join(arc_file);
            if candidate.is_file() { candidate } else { arc_path.to_path_buf() }
        };
        let out = ARCHIVE_OUT.under(&self.work).join(arc_file);
        let base = vnab_kit::incremental::base_archive(&orig, &out, |p| Ok(crate::link::is_valid_archive(p)))?;
        let bytes = crate::link::map(&base)?;
        let mut arc = crate::link::Archive::parse(&bytes).with_context(|| trf!("解析 {} 失败", "Failed to parse {}", base.display()))?;
        let version = arc.version;
        enum Slot {
            Orig(usize, usize),
            New(Vec<u8>),
        }
        let mut slots: Vec<Slot> = arc.entries.iter().map(|e| Slot::Orig(e.offset, e.len)).collect();
        match op {
            LinkMutation::Replace { name, plain } => {
                let idx = arc
                    .entries
                    .iter()
                    .position(|e| e.name.eq_ignore_ascii_case(&name))
                    .with_context(|| trf!("封包里没有成员 {name}", "Archive has no member {name}"))?;
                let key = if arc.entries[idx].is_keyed(version) { self.key()? } else { None };
                slots[idx] = Slot::New(arc.entries[idx].encode(&plain, version, key.as_deref())?);
            }
            LinkMutation::Add { name, plain } => {
                let norm = name.replace('/', "\\");
                ensure!(
                    !arc.entries.iter().any(|e| e.name.eq_ignore_ascii_case(&norm)),
                    "{}",
                    trf!("封包里已有成员 {norm}", "Archive already contains member {norm}")
                );
                let name_raw = arc.encode_name(&norm)?;
                arc.entries.push(crate::link::Entry {
                    name: norm,
                    name_raw,
                    reserved: [0, 0],
                    flags: 0,
                    time: crate::link::Timestamp::default(),
                    offset: 0,
                    len: 0,
                });
                slots.push(Slot::New(plain));
            }
            LinkMutation::Delete { name } => {
                let idx = arc
                    .entries
                    .iter()
                    .position(|e| e.name.eq_ignore_ascii_case(&name))
                    .with_context(|| trf!("封包里没有成员 {name}", "Archive has no member {name}"))?;
                arc.entries.remove(idx);
                slots.remove(idx);
            }
        }
        self.forget();
        vnab_kit::incremental::atomic_write(&out, move |tmp| {
            use std::io::Write;
            let refs: Vec<&[u8]> = slots
                .iter()
                .map(|s| match s {
                    Slot::Orig(off, len) => &bytes[*off..*off + *len],
                    Slot::New(v) => v.as_slice(),
                })
                .collect();
            let file = std::fs::File::create(tmp).with_context(|| trf!("无法写入 {}", "Cannot write {}", tmp.display()))?;
            let mut w = std::io::BufWriter::with_capacity(1 << 20, file);
            arc.write_to(&mut w, &refs)?;
            w.flush().with_context(|| trf!("无法写入 {}", "Cannot write {}", tmp.display()))?;
            Ok(())
        })?;
        vnab_kit::incremental::record_base_stamp(&orig, &out)?;
        self.forget();
        Ok(out)
    }

    /// 路径写成相对工作目录或游戏目录的（[`vnab_core::log::path`]）。
    fn shown(&self, p: &Path) -> String {
        vnab_core::log::path(p, &[&self.work, &self.root])
    }

    /// 刷新：丢掉缓存的封包、分组（文件可能换过了）。
    pub fn forget(&self) {
        self.vfs.forget();
        self.trees.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    /// 命令行 `pak list` 用：封包每个成员的标记，和资源浏览器一样（[`Self::tag`]）。
    pub fn member_tags(&self, path: &Path) -> Result<Vec<Tag>> {
        let arc = self.archive(path)?;
        let mut items: Vec<Item> = (0..arc.archive.entries.len()).map(|i| vfs::entry_item(&arc, i, arc.entry_name(i).to_owned())).collect();
        self.tag(&mut items);
        Ok(items.into_iter().map(|i| i.tag).collect())
    }
}

#[cfg(test)]
mod tests {
    use vnab_core::engine::Game;

    use super::ParamsGame;

    /// 菜单列表：封包 = 文件头是 LINK 的 .arc（按名字排序，参数是文件名）；解包目录 = archive\unpack 下的目录
    /// （没有清单的标出来）；别的列表名报错。
    #[test]
    fn menu_choices_lists() {
        let dir = std::env::temp_dir().join(format!("vnab-params-menu-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let unpack = vnab_core::workplace::ARCHIVE_UNPACK.under(&dir.join("workplace"));
        std::fs::create_dir_all(unpack.join("bgd")).unwrap();
        std::fs::create_dir_all(unpack.join("scr")).unwrap();
        std::fs::write(unpack.join("bgd").join(crate::archive::MANIFEST), b"").unwrap();
        std::fs::write(unpack.join("note.txt"), b"").unwrap();
        for n in ["sp.arc", "bgd.arc"] {
            std::fs::write(dir.join(n), b"LINK6\0\0\0").unwrap();
        }
        std::fs::write(dir.join("fake.arc"), b"nope").unwrap();
        std::fs::write(dir.join("params.dat"), b"").unwrap();
        let g = ParamsGame::open(&crate::ENGINE, &dir).unwrap();
        let arcs = g.menu_choices(crate::cmd::menu::ARCHIVES, &g.work()).unwrap();
        assert_eq!(arcs.iter().map(|(v, _)| v.as_str()).collect::<Vec<_>>(), ["bgd.arc", "sp.arc"]);
        assert!(arcs[0].1.starts_with("bgd.arc") && arcs[0].1.ends_with(" B"));
        let dirs = g.menu_choices(crate::cmd::menu::UNPACKED, &g.work()).unwrap();
        assert_eq!(dirs.iter().map(|(v, _)| v.as_str()).collect::<Vec<_>>(), ["bgd", "scr"]);
        assert_eq!(dirs[0].1, "bgd");
        assert!(dirs[1].1.len() > 3, "没有清单的要标出来");
        // 没有音频包：不问“跳过音频包吗”；放进 bgm.arc 后才有。
        assert!(g.menu_choices(crate::cmd::menu::AUDIO, &g.work()).unwrap().is_empty());
        let mut arc = crate::link::Archive { version: 6, flags: 0, name_raw: Vec::new(), entries: Vec::new(), trailing: Vec::new(), truncated: None };
        let name_raw = arc.encode_name("a.ogg").unwrap();
        arc.entries.push(crate::link::Entry { name: "a.ogg".into(), name_raw, reserved: [0; 2], flags: 0, time: Default::default(), offset: 0, len: 0 });
        std::fs::write(dir.join("bgm.arc"), arc.build(&[b"OggS"]).unwrap()).unwrap();
        let audio = g.menu_choices(crate::cmd::menu::AUDIO, &g.work()).unwrap();
        assert_eq!(audio.iter().map(|(v, _)| v.as_str()).collect::<Vec<_>>(), ["bgm.arc"]);
        assert!(g.menu_choices("nope", &g.work()).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 编码设置写错了：用到编码的操作报错，不当没设；工具的命令行照抄原文（命令自己报错）。
    #[test]
    fn bad_encoding_setting() {
        use super::{Opts, keys};
        let mut s = vnab_core::browse::EngineSettings::new();
        assert!(Opts::from(&s).check().is_ok());
        s.insert(keys::WRITE_ENCODING.into(), "gkb".into());
        let o = Opts::from(&s);
        assert!(format!("{:#}", o.check().unwrap_err()).contains("gkb"));
        assert_eq!(o.write_name(), "gkb");
        s.insert(keys::WRITE_ENCODING.into(), "auto".into());
        // auto = 不指定（读取时试出来，写入时用各自的默认）。
        assert_eq!(Opts::from(&s).write, None);
        assert!(Opts::from(&s).check().is_ok());
    }

    /// 预览优先读已有 wk 工作稿且不覆盖；保存校验失败时原 wk 稿不被盲覆。
    #[test]
    fn preview_reads_wk_and_rebuild_validates_first() {
        let dir = std::env::temp_dir().join(format!("vnab-params-wk-preview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("game");
        let work = dir.join("work");
        std::fs::create_dir_all(&root).unwrap();
        let p = crate::params::Params {
            header: "[SCR-PARAMS]v05.4".into(),
            system: crate::params::GameSystem {
                width: 800,
                height: 600,
                slots: vec![0; 4],
                key: vec![1; 32],
                settings_present: Some([false; 3]),
                ..Default::default()
            },
            pattern: Default::default(),
            label_xor_key: 0,
            scene_labels: vec![],
        };
        std::fs::write(root.join("params.dat"), crate::params::write(&p, crate::text::Codepage::Cp932).unwrap()).unwrap();
        let scr_bytes = crate::scr::Script {
            header: "[SCR-Ver5.3]".into(),
            code: vec![crate::scr::Instruction { offset: 0, op: crate::scr::Op::End }],
            saves: vec![],
            layer_offsets: vec![],
            layer_data: vec![],
        }
        .build(crate::scr::SoundLayout { first: 0, second: 0 })
        .unwrap();
        let scr_path = root.join("test.scr");
        std::fs::write(&scr_path, &scr_bytes).unwrap();
        let wk = crate::cmd::scr::wk_dir(&work).join("test.txt");
        let valid_wk = ".header [SCR-Ver5.3]\n.sounds 0 0\n.encoding cp932\n; custom working copy\n    end\n.layers\n";
        crate::fsx::write(&wk, valid_wk.as_bytes()).unwrap();

        let g = ParamsGame::open_with(&crate::ENGINE, &root, work.clone()).unwrap();
        let settings = vnab_core::browse::EngineSettings::new();
        let content = g.load(&vnab_core::browse::Loc::Path(scr_path), &settings, &vnab_core::Task::silent()).unwrap();
        assert!(content.notes.iter().any(|n| n.contains("working copy") || n.contains("工作稿")), "{:?}", content.notes);
        let vnab_core::browse::Body::Text { lines, .. } = &content.body else { panic!("expected text") };
        assert!(lines.iter().any(|l| l.contains("custom working copy")), "{lines:?}");
        assert_eq!(std::fs::read_to_string(&wk).unwrap(), valid_wk);

        let edit = content.edit.unwrap();
        // 非法语法保存失败，绝不覆盖原 wk。
        assert!(g.rebuild(&edit, "not valid script syntax", &settings, &vnab_core::Task::silent()).is_err());
        assert_eq!(std::fs::read_to_string(&wk).unwrap(), valid_wk);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 综合回归：message.dat 分支交换预览/回编同步、params.dat 缺密钥回退、scr 增量打包、外部存档/split/out 工具、ABI 11 全套操作与双语菜单契约。
    #[test]
    fn gui_fixes_incremental_and_item_ops() {
        use std::path::Path;
        use vnab_core::browse::{
            EngineSettings, ExportRole, ImportKind, Item, ItemKind, Loc, Media, Origin, Produces, Tag, action_id, check_item_menu_bilingual, words,
        };
        use vnab_core::workplace::{ARCHIVE_OUT, Text};

        let _ui = crate::test_lock();
        let dir = std::env::temp_dir().join(format!("vnab-params-wave2c-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("game");
        let work = dir.join("work");
        let ext_save = dir.join("ext_save");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&ext_save).unwrap();

        let p = crate::params::Params {
            header: "[SCR-PARAMS]v05.4".into(),
            system: crate::params::GameSystem {
                width: 800,
                height: 600,
                slots: vec![0; 4],
                key: vec![0x5A; 32],
                settings_present: Some([false; 3]),
                ..Default::default()
            },
            pattern: Default::default(),
            label_xor_key: 0,
            scene_labels: vec![],
        };
        std::fs::write(root.join("params.dat"), crate::params::write(&p, crate::text::Codepage::Cp932).unwrap()).unwrap();

        // 1) message.dat 分支交换：cfg 开启 AdjustBranchMessages=True 时，预览与保存回编槽位一致，未修改逐字节一致。
        let msg = crate::msg::MessageFile {
            version: b"4.0".to_vec(),
            encrypted: 0,
            key: 0,
            legacy: None,
            names: vec![b"Hero".to_vec()],
            choices: vec![],
            bodies: vec![
                crate::msg::Body { text: b"first".to_vec(), voices: vec![], extra: vec![] },
                crate::msg::Body { text: b"second".to_vec(), voices: vec![], extra: vec![] },
            ],
            commands: vec![crate::msg::Command { name: 0, bodies: vec![0, 1] }],
            trailing: vec![],
        };
        let orig_msg = msg.build().unwrap();
        std::fs::write(root.join("message.dat"), &orig_msg).unwrap();
        crate::fsx::write(
            &Text::Cfg.wk().under(&work).join(crate::msg::config::FILE),
            b"ConfigurationID=\nAdjustBranchMessages=True\nAdjustMsgDetails=False\nAdjustMsgID=1\n\xE2\x96\xA0[0][x]\n",
        )
        .unwrap();

        // 2) scr.arc（两个脚本）与 bgd.arc（图片 + 音频）。
        let make_scr = || {
            crate::scr::Script {
                header: "[SCR-Ver5.3]".into(),
                code: vec![crate::scr::Instruction { offset: 0, op: crate::scr::Op::End }],
                saves: vec![],
                layer_offsets: vec![],
                layer_data: vec![],
            }
            .build(crate::scr::SoundLayout { first: 0, second: 0 })
            .unwrap()
        };
        let s1 = make_scr();
        let mut scr_arc = crate::link::Archive { version: 6, flags: 0, name_raw: vec![], entries: vec![], trailing: vec![], truncated: None };
        for n in ["a.scr", "b.scr"] {
            let nr = scr_arc.encode_name(n).unwrap();
            scr_arc.entries.push(crate::link::Entry { name: n.into(), name_raw: nr, reserved: [0; 2], flags: 0, time: Default::default(), offset: 0, len: 0 });
        }
        std::fs::write(root.join("scr.arc"), scr_arc.build(&[&s1, &s1]).unwrap()).unwrap();

        let mut ap2 = b"AP-2".to_vec();
        for v in [3i32, 4, 2, 1, 24] {
            ap2.extend(v.to_le_bytes());
        }
        ap2.extend([10u8, 20, 30, 255, 40, 50, 60, 255]);
        let mut pl00 = b"PL00".to_vec();
        pl00.extend(1u16.to_le_bytes());
        for v in [0i32, 0, 2, 1, 0, 0, 2, 1, 4] {
            pl00.extend(v.to_le_bytes());
        }
        pl00.extend([1u8, 2, 3, 255, 4, 5, 6, 255]);
        let wav = vnab_media::audio::encode_wav_pcm16(&vnab_core::browse::Audio { rate: 8000, channels: vec![vec![0.0; 8]], loop_range: None }).unwrap();
        let mut bgd_arc = crate::link::Archive { version: 6, flags: 0, name_raw: vec![], entries: vec![], trailing: vec![], truncated: None };
        for n in ["ui.ap2", "fx.plt", "se.wav"] {
            let nr = bgd_arc.encode_name(n).unwrap();
            bgd_arc.entries.push(crate::link::Entry { name: n.into(), name_raw: nr, reserved: [0; 2], flags: 0, time: Default::default(), offset: 0, len: 0 });
        }
        std::fs::write(root.join("bgd.arc"), bgd_arc.build(&[&ap2, &pl00, &wav]).unwrap()).unwrap();

        let g = ParamsGame::open_with(&crate::ENGINE, &root, work.clone()).unwrap();
        let mut settings = EngineSettings::new();
        settings.insert(super::keys::READ_ENCODING.into(), "cp932".into());
        settings.insert(super::keys::WRITE_ENCODING.into(), "cp932".into());
        let task = vnab_core::Task::silent();

        // 验证 message.dat 预览已应用分支交换，且直接 rebuild 后与原 message.dat 逐字节一致。
        let msg_content = g.load(&Loc::Path(root.join("message.dat")), &settings, &task).unwrap();
        let vnab_core::browse::Body::Text { lines, .. } = &msg_content.body else { panic!("expected text") };
        let preview_text = lines.join("\n");
        let first_pos = preview_text.find("first").unwrap();
        let second_pos = preview_text.find("second").unwrap();
        assert!(second_pos < first_pos, "预览应已按 AdjustBranchMessages 交换 C0/C1");
        g.rebuild(msg_content.edit.as_ref().unwrap(), &preview_text, &settings, &task).unwrap();
        assert_eq!(std::fs::read(ARCHIVE_OUT.under(&work).join("message.dat")).unwrap(), orig_msg);

        // 验证 params.dat 缺 params.key.bin 时 CLI `params import` 直接报错（不静默回退），
        // 通过界面保存写回 data\wk\params.toml 时会自动落盘密钥，之后 `params import` 成功。
        let params_content = g.load(&Loc::Path(root.join("params.dat")), &settings, &task).unwrap();
        let vnab_core::browse::Body::Text { lines: plines, .. } = &params_content.body else { panic!("expected toml") };
        let params_wk = Text::Data.wk().under(&work).join(crate::cmd::params::PARAMS_TOML);
        let params_text = plines.join("\n");
        crate::fsx::write(&params_wk, params_text.as_bytes()).unwrap();
        assert!(!crate::params::toml_io::key_path(&params_wk).exists());
        assert!(
            crate::cmd::run(&["-g".into(), root.display().to_string(), "-w".into(), work.display().to_string(), "params".into(), "import".into()], &task)
                .is_err(),
            "缺少 params.key.bin 时必须报错"
        );
        g.write_item(&Loc::Path(params_wk.clone()), action_id::REPLACE_RAW, params_text.as_bytes(), &settings, &task).unwrap();
        assert!(crate::params::toml_io::key_path(&params_wk).is_file());
        crate::cmd::run(&["-g".into(), root.display().to_string(), "-w".into(), work.display().to_string(), "params".into(), "import".into()], &task).unwrap();
        assert!(ARCHIVE_OUT.under(&work).join("params.dat").is_file());

        // 验证 GUI scr 保存并回编会自动增量打包到 archive\out\scr.arc，连续编辑两个脚本互不覆盖。
        let scr_items = g.children(&Loc::Path(root.join("scr.arc")), &settings).unwrap();
        for (i, marker) in [(0, "edit-a"), (1, "edit-b")] {
            let c = g.load(&scr_items[i].loc, &settings, &task).unwrap();
            let vnab_core::browse::Body::Text { lines: sl, .. } = &c.body else { panic!("expected script") };
            let txt = format!("{}\n; {marker}\n", sl.join("\n"));
            let note = g.rebuild(c.edit.as_ref().unwrap(), &txt, &settings, &task).unwrap();
            assert!(note.contains("scr.arc"), "{note}");
        }
        assert!(ARCHIVE_OUT.under(&work).join("scr.arc").is_file());

        // 验证 ABI 11：export/import 静态图 + 旁车 .meta.toml、动画目录、音频、新增与删除成员。
        let bgd_items = g.children(&Loc::Path(root.join("bgd.arc")), &settings).unwrap();
        let ui_item = bgd_items.iter().find(|i| i.name == "ui.ap2").unwrap();
        let fx_item = bgd_items.iter().find(|i| i.name == "fx.plt").unwrap();
        let se_item = bgd_items.iter().find(|i| i.name == "se.wav").unwrap();
        let check_bilingual = |it: &Item, s: &EngineSettings| {
            check_item_menu_bilingual(it, || (g.item_tools(it, s), g.export_actions(it, s), g.import_actions(it, s))).unwrap_or_else(|e| panic!("{e:#}"));
        };
        for it in [ui_item, fx_item, se_item] {
            check_bilingual(it, &settings);
        }
        assert!(
            g.export_actions(ui_item, &settings)
                .iter()
                .any(|a| a.id == action_id::EXPORT_EDITABLE && a.role == ExportRole::Canonical && a.produces == Produces::Png)
        );
        assert!(g.import_actions(fx_item, &settings).iter().any(|a| a.id == action_id::IMPORT_FRAMES && a.kind == ImportKind::Replace));

        let exp_png = dir.join("exp/ui.ap2.png");
        g.export_item(&ui_item.loc, action_id::EXPORT_EDITABLE, &exp_png, &settings, &task).unwrap();
        let exp_meta = crate::pic::sidecar_meta_path(&exp_png).unwrap();
        assert!(exp_meta.is_file());
        std::fs::write(&exp_meta, "format = \"AP-2\"\nx = 99\ny = -7\n").unwrap();
        g.import_item(&ui_item.loc, action_id::REPLACE_IMAGE, Some(&exp_png), &settings, &task).unwrap();

        let exp_fx = dir.join("exp/fx.plt");
        g.export_item(&fx_item.loc, action_id::EXPORT_EDITABLE, &exp_fx, &settings, &task).unwrap();
        assert!(exp_fx.join(crate::pic::anm::FRAMES_TOML).is_file());
        g.import_item(&fx_item.loc, action_id::IMPORT_FRAMES, Some(&exp_fx), &settings, &task).unwrap();

        let exp_wav = dir.join("exp/se.wav");
        g.export_item(&se_item.loc, action_id::EXPORT_EDITABLE, &exp_wav, &settings, &task).unwrap();
        g.import_item(&se_item.loc, action_id::IMPORT_AUDIO, Some(&exp_wav), &settings, &task).unwrap();

        let extra = dir.join("extra.bin");
        std::fs::write(&extra, b"hello").unwrap();
        g.import_item(&Loc::Path(root.join("bgd.arc")), action_id::ADD_MEMBER, Some(&extra), &settings, &task).unwrap();
        g.import_item(&se_item.loc, action_id::DELETE_MEMBER, None, &settings, &task).unwrap();

        let out_bgd = crate::link::Archive::parse(&std::fs::read(ARCHIVE_OUT.under(&work).join("bgd.arc")).unwrap()).unwrap();
        assert!(out_bgd.entries.iter().any(|e| e.name == "extra.bin"));
        assert!(!out_bgd.entries.iter().any(|e| e.name == "se.wav"));
        let out_bytes = std::fs::read(ARCHIVE_OUT.under(&work).join("bgd.arc")).unwrap();
        let ui_entry = out_bgd.entries.iter().find(|e| e.name == "ui.ap2").unwrap();
        let ui_dec = crate::pic::decode(out_bgd.payload(&out_bytes, ui_entry)).unwrap();
        assert_eq!((ui_dec.info.x, ui_dec.info.y), (99, -7), "前一次 replace_image 的修改在增量 add/delete 后仍保留");

        // 验证外部存档、archive\out 封包、split 拆分文件的右键工具。
        let ext_sec = ext_save.join("secret.ini");
        std::fs::write(&ext_sec, b"x").unwrap();
        let split_txt = Text::Msg.wk().under(&work).join("A0000.txt");
        crate::fsx::write(&split_txt, b"").unwrap();
        let mk_item = |p: &Path, kind: ItemKind| Item {
            name: p.file_name().unwrap().to_string_lossy().into_owned(),
            kind,
            size: 0,
            count: None,
            time: 0,
            loc: Loc::Path(p.to_path_buf()),
            tag: if kind == ItemKind::File { Tag::media(super::vfs::media_of(&p.to_string_lossy())) } else { Tag::default() },
        };
        assert!(g.item_tools(&mk_item(&ext_sec, ItemKind::File), &settings).iter().any(|t| t.args[..2] == ["save", "export"]));
        assert!(g.item_tools(&mk_item(&ext_save, ItemKind::Dir), &settings).iter().any(|t| t.args[..2] == ["save", "unlock"]));
        assert!(g.item_tools(&mk_item(&split_txt, ItemKind::File), &settings).iter().any(|t| t.args[..2] == ["msg", "merge"]));
        assert!(
            g.item_tools(&mk_item(&ARCHIVE_OUT.under(&work).join("bgd.arc"), ItemKind::Archive), &settings).iter().any(|t| t.args[..2] == ["pak", "extract"])
        );
        let top = g.tools(&settings);
        assert!(top.iter().any(|t| t.args[..2] == ["scr", "export"]));
        assert!(top.iter().any(|t| t.args[..2] == ["params", "export"]));

        // 全对象双语菜单契约验证（archive / arc-dir / group / script / params.dat / message.dat / static image / anm / audio / save / exe / dll / missing）。
        let mut sub_arc = crate::link::Archive { version: 6, flags: 0, name_raw: vec![], entries: vec![], trailing: vec![], truncated: None };
        for n in ["sub\\a.bmp", "sub\\s.scr"] {
            let nr = sub_arc.encode_name(n).unwrap();
            sub_arc.entries.push(crate::link::Entry { name: n.into(), name_raw: nr, reserved: [0; 2], flags: 0, time: Default::default(), offset: 0, len: 0 });
        }
        std::fs::write(root.join("sub.arc"), sub_arc.build(&[b"BM", &s1]).unwrap()).unwrap();

        let mut big_arc = crate::link::Archive { version: 6, flags: 0, name_raw: vec![], entries: vec![], trailing: vec![], truncated: None };
        let mut big_names = Vec::new();
        for g_idx in 0..7usize {
            for m_idx in 0..30usize {
                let n = format!("grp{g_idx:02}_{m_idx:02}.bmp");
                let nr = big_arc.encode_name(&n).unwrap();
                big_arc.entries.push(crate::link::Entry {
                    name: n.clone(),
                    name_raw: nr,
                    reserved: [0; 2],
                    flags: 0,
                    time: Default::default(),
                    offset: 0,
                    len: 0,
                });
                big_names.push(n);
            }
        }
        let big_payloads: Vec<&[u8]> = vec![b"BM"; big_names.len()];
        std::fs::write(root.join("big.arc"), big_arc.build(&big_payloads).unwrap()).unwrap();

        std::fs::write(root.join("Start.exe"), b"MZ[SCR-PARAMS][SCR-MESSAGE]").unwrap();
        std::fs::write(root.join("helper.dll"), b"MZ").unwrap();
        std::fs::create_dir_all(root.join("Save")).unwrap();
        std::fs::write(root.join("Save").join("secret.ini"), b"x").unwrap();
        std::fs::write(root.join("Save").join("save0001_01.dat"), b"x").unwrap();

        for it in g.children(&Loc::Path(root.clone()), &settings).unwrap() {
            check_bilingual(&it, &settings);
        }
        // arc-dir（含图片与脚本）使用复数批量措辞。
        let sub_children = g.children(&Loc::Path(root.join("sub.arc")), &settings).unwrap();
        let sub_dir = sub_children.iter().find(|i| i.kind == ItemKind::Dir && i.name == "sub").unwrap();
        check_bilingual(sub_dir, &settings);
        let sub_titles: Vec<String> = g.item_tools(sub_dir, &settings).into_iter().map(|t| t.title).collect();
        assert!(sub_titles.contains(&words::export_all_png().to_owned()) && sub_titles.contains(&words::export_all_disasm().to_owned()), "{sub_titles:?}");
        assert_eq!(g.import_actions(sub_dir, &settings)[0].kind, ImportKind::Add);

        // 虚拟分组（ItemKind::Group）。
        let big_children = g.children(&Loc::Path(root.join("big.arc")), &settings).unwrap();
        let grp = big_children.iter().find(|i| i.kind == ItemKind::Group).expect("big.arc should split into groups");
        check_bilingual(grp, &settings);
        assert!(g.item_tools(grp, &settings).iter().any(|t| t.title == words::export_all_png()));

        // 脚本、params.dat、message.dat、Save、exe、dll、缺失占位项契约逐项核对。
        for it in &scr_items {
            check_bilingual(it, &settings);
        }
        let params_it = mk_item(&root.join("params.dat"), ItemKind::File);
        check_bilingual(&params_it, &settings);
        assert!(g.export_actions(&params_it, &settings)[0].note.contains("params.toml"));
        let msg_it = mk_item(&root.join("message.dat"), ItemKind::File);
        check_bilingual(&msg_it, &settings);
        assert_eq!(g.export_actions(&msg_it, &settings)[0].note, "◇◆");
        assert_eq!(g.export_actions(&msg_it, &settings)[0].produces, Produces::Pairs);
        let save_dir_it = mk_item(&root.join("Save"), ItemKind::Dir);
        check_bilingual(&save_dir_it, &settings);
        assert!(g.item_tools(&save_dir_it, &settings).iter().any(|t| t.title == words::save_export_all() && t.produces == Produces::Text));
        let save_file_it = mk_item(&root.join("Save").join("save0001_01.dat"), ItemKind::File);
        check_bilingual(&save_file_it, &settings);
        assert_eq!(g.export_actions(&save_file_it, &settings)[0].note, "TOML");

        let exe_it = mk_item(&root.join("Start.exe"), ItemKind::File);
        assert_eq!(exe_it.tag.media, Media::Binary);
        check_bilingual(&exe_it, &settings);
        assert_eq!(g.item_tools(&exe_it, &settings).len(), 1);
        assert!(g.export_actions(&exe_it, &settings).is_empty() && g.import_actions(&exe_it, &settings).is_empty());

        let dll_it = mk_item(&root.join("helper.dll"), ItemKind::File);
        assert_eq!(dll_it.tag.media, Media::Binary);
        check_bilingual(&dll_it, &settings);
        assert!(
            g.item_tools(&dll_it, &settings).is_empty() && g.export_actions(&dll_it, &settings).is_empty() && g.import_actions(&dll_it, &settings).is_empty()
        );

        let missing_it = Item {
            name: "missing.bmp".into(),
            kind: ItemKind::File,
            size: 0,
            count: None,
            time: 0,
            loc: Loc::Path(root.join("missing.bmp")),
            tag: Tag { media: Media::Image, origin: Some(Origin { label: "missing".into(), detail: "test".into(), missing: true }), ..Tag::default() },
        };
        check_bilingual(&missing_it, &settings);
        assert!(
            g.item_tools(&missing_it, &settings).is_empty()
                && g.export_actions(&missing_it, &settings).is_empty()
                && g.import_actions(&missing_it, &settings).is_empty()
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 虚拟路径保留全部正常文件与目录（仅隐藏工作目录与 `.bk`），且不产生 exe 硬编码标记；
    /// `tag` 仅把 params.dat 引用到的图标为 `Used`，其余保持 `Unknown`。
    #[test]
    fn virtual_root_keeps_normal_files_and_tags_refs() {
        use vnab_core::browse::{EngineSettings, Loc, Refs, VIRTUAL_PATHS};

        let dir = std::env::temp_dir().join(format!("vnab-params-vroot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("game");
        std::fs::create_dir_all(root.join("workplace")).unwrap();
        std::fs::create_dir_all(root.join(".bk")).unwrap();
        std::fs::create_dir_all(root.join("Save")).unwrap();

        let p = crate::params::Params {
            header: "[SCR-PARAMS]v05.4".into(),
            system: crate::params::GameSystem {
                width: 800,
                height: 600,
                slots: vec![0; 4],
                key: vec![0x5A; 32],
                settings_present: Some([false; 3]),
                ..Default::default()
            },
            pattern: crate::params::Pattern {
                items: vec![crate::params::PatternItem { name: "ui".into(), files: Some(vec!["bgd:\\used.bmp".into()]), ..Default::default() }],
                layer_sets: vec![vec![0]],
                ..Default::default()
            },
            label_xor_key: 0,
            scene_labels: vec![],
        };
        std::fs::write(root.join("params.dat"), crate::params::write(&p, crate::text::Codepage::Cp932).unwrap()).unwrap();
        std::fs::write(root.join("message.dat"), b"[SCR-MESSAGE]").unwrap();
        std::fs::write(root.join("Start.exe"), b"MZ").unwrap();
        std::fs::write(root.join("helper.dll"), b"MZ").unwrap();
        std::fs::write(root.join("config.ini"), b"[opt]\n").unwrap();

        let mut arc = crate::link::Archive { version: 6, flags: 0, name_raw: vec![], entries: vec![], trailing: vec![], truncated: None };
        for n in ["used.bmp", "other.bmp"] {
            let nr = arc.encode_name(n).unwrap();
            arc.entries.push(crate::link::Entry { name: n.into(), name_raw: nr, reserved: [0; 2], flags: 0, time: Default::default(), offset: 0, len: 0 });
        }
        std::fs::write(root.join("bgd.arc"), arc.build(&[b"BM", b"BM"]).unwrap()).unwrap();

        let g = ParamsGame::open(&crate::ENGINE, &root).unwrap();
        let mut vp = EngineSettings::new();
        vp.insert(VIRTUAL_PATHS.into(), toml::Value::Boolean(true));

        let root_items = g.children(&Loc::Path(root.clone()), &vp).unwrap();
        let names: Vec<&str> = root_items.iter().map(|i| i.name.as_str()).collect();
        for want in ["Save", "Start.exe", "helper.dll", "config.ini", "params.dat", "message.dat", "bgd.arc"] {
            assert!(names.contains(&want), "missing {want} in {names:?}");
        }
        assert!(!names.contains(&"workplace"), "workplace should be hidden: {names:?}");
        assert!(!names.contains(&".bk"), ".bk should be hidden: {names:?}");
        assert!(root_items.iter().all(|i| i.tag.origin.is_none()), "no exe-hardcoded origin badge");

        let arc_items = g.children(&Loc::Path(root.join("bgd.arc")), &vp).unwrap();
        let used = arc_items.iter().find(|i| i.name == "used.bmp").unwrap();
        let other = arc_items.iter().find(|i| i.name == "other.bmp").unwrap();
        assert_eq!(used.tag.refs, Refs::Used);
        assert_eq!(other.tag.refs, Refs::Unknown);
        assert!(used.tag.origin.is_none() && other.tag.origin.is_none());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `open_task` 写入单行 `Cat::Read` 结果；`analyze()` 返回结构化概览（徽章、标题、摘要、悬停卡片、键值对、对齐封包表）。
    #[test]
    fn overview_and_open_task_are_structured() {
        use std::sync::{Arc, Mutex};

        use vnab_core::Task;
        use vnab_core::log::{Cat, Record, overview};
        use vnab_core::task::{Level, Sink};

        struct Capture(Arc<Mutex<Vec<Record>>>);
        impl Sink for Capture {
            fn record(&self, r: &Record) {
                self.0.lock().unwrap().push(r.clone());
            }
        }

        let _ui = crate::test_lock();
        let dir = std::env::temp_dir().join(format!("vnab-params-overview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("game");
        std::fs::create_dir_all(root.join("Save")).unwrap();

        let p = crate::params::Params {
            header: "[SCR-PARAMS]v05.4".into(),
            system: crate::params::GameSystem {
                width: 800,
                height: 600,
                title: "TestGame".into(),
                slots: vec![0; 4],
                key: vec![0x5A; 32],
                settings_present: Some([false; 3]),
                ..Default::default()
            },
            pattern: crate::params::Pattern::default(),
            label_xor_key: 0,
            scene_labels: vec![],
        };
        std::fs::write(root.join("params.dat"), crate::params::write(&p, crate::text::Codepage::Cp932).unwrap()).unwrap();
        let msg = crate::msg::MessageFile {
            version: b"4.0".to_vec(),
            encrypted: 0,
            key: 0,
            legacy: None,
            names: vec![b"Hero".to_vec()],
            choices: vec![],
            bodies: vec![crate::msg::Body { text: b"hello".to_vec(), voices: vec![], extra: vec![] }],
            commands: vec![crate::msg::Command { name: 0, bodies: vec![0] }],
            trailing: vec![],
        };
        std::fs::write(root.join("message.dat"), msg.build().unwrap()).unwrap();
        std::fs::write(root.join("Save").join("save0001_01.dat"), b"x").unwrap();

        let mut scr_arc = crate::link::Archive { version: 6, flags: 0, name_raw: vec![], entries: vec![], trailing: vec![], truncated: None };
        let nr = scr_arc.encode_name("a.scr").unwrap();
        scr_arc.entries.push(crate::link::Entry {
            name: "a.scr".into(),
            name_raw: nr,
            reserved: [0; 2],
            flags: 0,
            time: Default::default(),
            offset: 0,
            len: 0,
        });
        std::fs::write(root.join("scr.arc"), scr_arc.build(&[b"[SCR-Ver5.3]"]).unwrap()).unwrap();

        let mut bgd_arc = crate::link::Archive { version: 6, flags: 0, name_raw: vec![], entries: vec![], trailing: vec![], truncated: None };
        for (n, fl) in [("a.bmp", 0u16), ("b.bmp", crate::link::FLAG_KEYED)] {
            let nr = bgd_arc.encode_name(n).unwrap();
            bgd_arc.entries.push(crate::link::Entry { name: n.into(), name_raw: nr, reserved: [0; 2], flags: fl, time: Default::default(), offset: 0, len: 0 });
        }
        std::fs::write(root.join("bgd.arc"), bgd_arc.build(&[b"BM", b"BM"]).unwrap()).unwrap();

        let recs = Arc::new(Mutex::new(Vec::new()));
        let g = vnab_core::i18n::with_zh(true, || {
            let task = Task::new(Capture(recs.clone()));
            ParamsGame::open_task(&crate::ENGINE, &root, &task).unwrap()
        });
        let lines: Vec<_> = recs.lock().unwrap().iter().filter_map(|r| if let Record::Line(l) = r { Some(l.clone()) } else { None }).collect();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].level, Level::Ok);
        assert_eq!(lines[0].cat, vnab_core::i18n::with_zh(true, || Cat::Read.name()));
        assert!(lines[0].text.contains("2 封包") && lines[0].text.contains("3 成员") && lines[0].text.contains("LINK6"), "{:?}", lines[0]);
        assert!(!lines[0].value.is_empty());

        for zh in [true, false] {
            vnab_core::i18n::with_zh(zh, || {
                let raw = g.analyze();
                assert!(raw.iter().all(|(_, v)| !v.contains("依据：") && !v.contains("based on:")), "{raw:?}");
                let (meta, grp) = overview::parse("Atelier Kaguya params", raw);
                assert_eq!(meta.badge.as_deref(), Some("params · v05.4"));
                assert_eq!(meta.title.as_deref(), Some("Atelier Kaguya params · v05.4"));
                assert!(meta.summary.as_deref().is_some_and(|s| s.contains("LINK6")), "{meta:?}");
                assert!(meta.tip.as_deref().is_some_and(|t| t.contains("Atelier Kaguya params · v05.4")), "{meta:?}");
                assert!(!meta.warn, "{meta:?}");
                assert_eq!(grp.head.text, "Atelier Kaguya params · v05.4");
                // 概览不包含存档项，且表格为 5 列（封包/成员>/大小>/压缩/加密）
                assert!(matches!(grp.body.first(), Some(Record::Pairs(ps)) if ps.rows.iter().all(|r| r.key != "存档" && r.key != "Saves")));
                assert!(matches!(grp.body.get(1), Some(Record::Table(tb)) if tb.columns.len() == 5 && tb.rows.len() == 2));
            });
        }

        // 损坏封包触发警告级别与告警行。
        std::fs::write(root.join("bad.arc"), b"LINK9\0\0\0").unwrap();
        let g_warn = ParamsGame::open(&crate::ENGINE, &root).unwrap();
        vnab_core::i18n::with_zh(true, || {
            let (meta, grp) = overview::parse("Atelier Kaguya params", g_warn.analyze());
            assert!(meta.warn, "{meta:?}");
            assert_eq!(grp.head.level, Level::Warn);
            assert!(matches!(grp.body.first(), Some(Record::Pairs(ps)) if ps.rows.iter().any(|r| r.warn)));
        });

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
