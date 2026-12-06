//! 资源浏览后端：目录 → 封包（`NAME.idx` + `NAME.pak` 一对）→
//! 封包里的成员和虚拟文件夹；预览、工具菜单、修改后保存并回封。实现 [`vnab_core::engine::Game`]。

pub mod archive;
pub mod content;
pub mod groups;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, bail};
use vnab_core::Task;
use vnab_core::browse::{
    Content, Edit, EngineSettings, ExportAction, ImportAction, Item, ItemKind, Loc, Media, Produces, Tag, Tool, action_id, setting_str, words,
};
use vnab_core::engine::{Engine, Gallery, Game};
use vnab_core::workplace::{ARCHIVE_OUT, ARCHIVE_UNPACK, Dir, PIC_FIX_FINISH, PIC_NEW, PIC_PNG, SAVE_OUT, Text};
use vnab_kit::incremental::{atomic_write, base_archive, record_base_stamp};

use crate::game::{self, ext_of, stem};
use crate::pak::Archive;
use crate::text::Codepage;
use archive::{EaglsLoc, OpenArchive};
use groups::{Node, Plan};

/// 设置键。
/// 全局读取编码（GUI 设置给每个引擎的同一项；空 = 自动，每种文件按自己的规则判断）。
pub const SET_READ_ENCODING: &str = "read_encoding";
/// 全局写入编码（空 = 默认，每种文件按自己的规则：脚本按文本里 `.encoding` 写的）。
pub const SET_WRITE_ENCODING: &str = "write_encoding";

/// 设置里的编码（空、`auto` = 引擎自己的 / 文本里写的；认不出的名字报错）。
fn codepage(s: &EngineSettings, key: &str) -> Result<Option<Codepage>> {
    let v = setting_str(s, key, "");
    if v.is_empty() || v.eq_ignore_ascii_case("auto") { Ok(None) } else { Codepage::parse(v).map(Some) }
}

/// 传给命令行的编码名（设置里写的原样；空时不传，认不出的由命令报错）。
fn codepage_arg<'a>(s: &'a EngineSettings, key: &str) -> Option<&'a str> {
    Some(setting_str(s, key, "")).filter(|v| !v.is_empty())
}

type TreeCache = HashMap<(PathBuf, Option<Codepage>), Option<Arc<Node>>>;

/// 一个打开的 EAGLS 游戏。
pub struct EaglsGame {
    pub game: game::Game,
    /// 打开过的封包（只缓存看过的）。
    archives: Mutex<HashMap<PathBuf, Arc<OpenArchive>>>,
    /// 图库分类（虚拟文件夹用，按读取编码缓存）：算过一次就留着。
    plan: Mutex<HashMap<Option<Codepage>, Arc<Plan>>>,
    /// 封包的虚拟文件夹分组树缓存（按 `(封包路径, CG 包的读取编码)` 缓存）。
    trees: Mutex<TreeCache>,
    /// 影片配音（脚本里算出的配法和声音文件索引，按读取编码缓存）：第一次要的时候算。
    movie: Mutex<HashMap<Option<Codepage>, Arc<MovieMedia>>>,
    /// 合并视图（散文件、封包）：第一次用时算。
    merged: Mutex<Option<Arc<crate::merged::Merged>>>,
    /// 当前会话的脚本资源目录缓存（首次预览脚本时构建，避免每次点击脚本重扫整棵游戏目录树）。
    script_catalog: Mutex<Option<Arc<crate::resources::Catalog>>>,
}

/// 声音文件在哪。
enum SoundRef {
    File(PathBuf),
    Member(PathBuf, usize),
}

/// 一个游戏的影片配音数据：脚本里算出来的配法，和“声音名 → 文件”的索引。
pub struct MovieMedia {
    pub links: crate::movies::Links,
    /// 文件名（小写、不带扩展名）→ 游戏里叫这个名字的文件（散文件在前，再是封包成员）。
    bank: HashMap<String, Vec<SoundRef>>,
    /// 读封包成员用的索引密钥。
    index_key: Vec<u8>,
}

impl MovieMedia {
    /// 脚本里写的声音名对应的声音：同名（不看扩展名）、内容是 OGG / WAV 的那个；名字带目录时，那个目录里的散文件优先。
    fn sound(&self, name: &str) -> Result<vnab_core::browse::Audio> {
        use content::{Kind, detect_head};
        let dir = name.rsplit_once(['\\', '/']).map(|(d, _)| d.rsplit(['\\', '/']).next().unwrap_or(d).to_lowercase());
        let mut found: Vec<&SoundRef> = self.bank.get(&crate::movies::stem_of(name)).map(|v| v.iter().collect()).unwrap_or_default();
        let in_dir = |r: &SoundRef| match (r, &dir) {
            (SoundRef::File(p), Some(d)) => p.parent().is_some_and(|q| game::file_name(q).to_lowercase() == *d),
            _ => false,
        };
        found.sort_by_key(|r| !in_dir(r));
        for r in found {
            let bytes = match r {
                SoundRef::File(p) => crate::fsx::read(p)?,
                SoundRef::Member(idx, i) => Archive::open(idx, &self.index_key)?.read(*i)?.to_vec(),
            };
            match detect_head(bytes.get(..bytes.len().min(64)).unwrap_or_default()) {
                Kind::Ogg => return vnab_core::media::decode_audio(&bytes).map(|x| x.0),
                Kind::Wav => return Ok(vnab_core::media::decode_audio(&bytes)?.0),
                _ => {}
            }
        }
        anyhow::bail!("{}", trf!("{name}：游戏里没找到叫这个名字的声音文件", "{name}: no sound file with this name in the game"))
    }
}

fn mtime(meta: &std::fs::Metadata) -> i64 {
    meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// 紧凑计数表达：中文用 `3 封包` / `1 200 成员`，英文自动处理单复数 `1 archive` / `3 archives`。
use vnab_kit::cli::qty;

impl EaglsGame {
    pub fn open(root: &Path) -> Result<Self> {
        Self::open_task(root, &Task::silent())
    }

    /// 打开：读全部封包索引、从 exe 里找密钥（没有原样的密钥串时试出来、用索引核对），报一个阶段；
    /// 预热封包缓存后写一行 `Cat::Read` 汇总（封包数、成员数、世代、用时）。
    pub fn open_task(root: &Path, task: &Task) -> Result<Self> {
        use vnab_core::log::{Cat, Line, secs};

        let started = std::time::Instant::now();
        task.check()?;
        task.stage(tr!("读取封包索引和密钥", "Reading archive indexes and keys"), 0);
        let game = game::Game::open(Some(root.to_path_buf()), None, None)?;
        let this = Self {
            game,
            archives: Mutex::new(HashMap::new()),
            plan: Mutex::new(HashMap::new()),
            trees: Mutex::new(HashMap::new()),
            movie: Mutex::new(HashMap::new()),
            merged: Mutex::new(None),
            script_catalog: Mutex::new(None),
        };
        let list = this.game.archives()?;
        let mut members = 0usize;
        let mut unreadable = 0usize;
        for p in &list {
            task.check()?;
            match this.open_archive(p) {
                Ok(arc) => members += arc.index.entries.len(),
                Err(err) => {
                    unreadable += 1;
                    task.put(Line::warn(Cat::Read, format!("{}: {err:#}", game::file_name(p))));
                }
            }
        }
        task.end_quiet();
        let base = format!("{} · {}", crate::cmd::counted(list.len(), "封包", "archives"), crate::cmd::counted(members, "成员", "members"));
        let line = if unreadable > 0 {
            Line::warn(Cat::Read, trf!("{base}（{}无法读取）", "{base} ({} unreadable)", crate::cmd::counted(unreadable, "封包", "archives")))
        } else if let Some(generation) = this.game.generation() {
            Line::ok(Cat::Read, trf!("{base}（{generation}）", "{base} ({generation})"))
        } else {
            Line::ok(Cat::Read, base)
        };
        task.put(line.value(secs(started.elapsed().as_secs_f64())));
        Ok(this)
    }

    /// 当前会话的脚本资源目录（首次预览脚本时建一次，后续点击脚本直接复用）。
    pub(crate) fn script_catalog(&self) -> Result<Arc<crate::resources::Catalog>> {
        if let Some(cat) = self.script_catalog.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            return Ok(cat.clone());
        }
        let cat = crate::script_resources::catalog(&self.game)?;
        let mut slot = self.script_catalog.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(slot.get_or_insert(cat).clone())
    }

    /// 打开封包（`idx` 是它的 `.idx`）。游戏自己的封包内存映射，工作目录里的按需读。
    pub fn open_archive(&self, idx: &Path) -> Result<Arc<OpenArchive>> {
        if let Some(a) = self.archives.lock().unwrap_or_else(PoisonError::into_inner).get(idx) {
            return Ok(a.clone());
        }
        let mapped = !idx.starts_with(&self.game.work);
        let category = self.game.category_of(idx);
        let a = Arc::new(OpenArchive::open(idx, self.game.keys.clone(), &self.game.root, category, mapped)?);
        self.archives.lock().unwrap_or_else(PoisonError::into_inner).insert(idx.to_path_buf(), a.clone());
        Ok(a)
    }

    /// 合并视图。第一次建时每个封包一格（细节是封包名），封包之间看取消。
    fn merged(&self, task: &Task) -> Result<Arc<crate::merged::Merged>> {
        let mut slot = self.merged.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(m) = &*slot {
            return Ok(m.clone());
        }
        task.stage(tr!("读封包索引", "Reading archive indexes"), self.game.archives()?.len() as u64);
        let m = Arc::new(crate::merged::Merged::build(&self.game, |p| {
            task.check()?;
            task.detail(p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
            task.advance(1);
            self.open_archive(p)
        })?);
        task.end_quiet();
        *slot = Some(m.clone());
        Ok(m)
    }

    /// 游戏的图库分类（读全部脚本和图名、跑一遍沙箱；结果另有磁盘缓存）。失败不吞错，交给调用方报出。
    fn plan(&self, read: Option<Codepage>, task: &Task) -> Result<Arc<Plan>> {
        if let Some(p) = self.plan.lock().unwrap_or_else(PoisonError::into_inner).get(&read) {
            return Ok(p.clone());
        }
        let cp = self.game.read_codepage(read)?;
        let (g, _) = crate::images::load(&self.game, cp, task)?;
        let p = Arc::new(groups::plan(&g));
        self.plan.lock().unwrap_or_else(PoisonError::into_inner).insert(read, p.clone());
        Ok(p)
    }

    /// 影片配音数据：读全部脚本、跑一遍沙箱（[`crate::movies::trace_with`]），再给声音文件建索引。按读取编码缓存。
    pub fn movie_media(&self, read: Option<Codepage>, task: &Task) -> Result<Arc<MovieMedia>> {
        if let Some(m) = self.movie.lock().unwrap_or_else(PoisonError::into_inner).get(&read) {
            return Ok(m.clone());
        }
        let cp = self.game.read_codepage(read)?;
        let sources = crate::port::scripts(&self.game, task)?;
        let programs: HashMap<String, crate::vm::Program> =
            sources.iter().map(|s| (s.member.to_lowercase(), crate::vm::Program::parse(&crate::text::decode(&s.script.body, cp)))).collect();
        let consts = crate::vm::Consts::new(programs.values());
        let links = crate::movies::Links::build(crate::movies::trace_with(&programs, &consts, cp));
        let mut bank: HashMap<String, Vec<SoundRef>> = HashMap::new();
        for p in crate::port::loose_files(&self.game.root, &self.game.work)? {
            bank.entry(crate::movies::stem_of(&game::file_name(&p))).or_default().push(SoundRef::File(p));
        }
        for idx in self.game.archives()? {
            task.check()?;
            let arc = self.open_archive(&idx)?;
            for (i, e) in arc.index.entries.iter().enumerate() {
                bank.entry(crate::movies::stem_of(&e.name)).or_default().push(SoundRef::Member(idx.clone(), i));
            }
        }
        let m = Arc::new(MovieMedia { links, bank, index_key: self.game.keys.index.clone() });
        self.movie.lock().unwrap_or_else(PoisonError::into_inner).insert(read, m.clone());
        Ok(m)
    }

    /// 没有声音的影片 `file_name` 按脚本配的声音：全部配法（出现多的在前），每种的声音在选中时才解码、混成一路。
    /// 脚本里没放过它时是空的；没有循环声音的配法（等于无声）不列。还返回说明行。
    pub fn movie_scores(&self, file_name: &str, read: Option<Codepage>, task: &Task) -> Result<(Vec<vnab_core::browse::MovieScore>, Vec<String>)> {
        let media = self.movie_media(read, task)?;
        let Some((written, variants)) = media.links.find(file_name) else { return Ok((Vec::new(), Vec::new())) };
        let mut notes = Vec::new();
        if !written.eq_ignore_ascii_case(file_name) {
            notes.push(vnab_core::browse::prop(tr!("脚本中的名称", "Name in the scripts"), written));
        }
        let scores: Vec<vnab_core::browse::MovieScore> = variants
            .iter()
            .filter(|v| !v.sounds.is_empty())
            .map(|v| {
                let (media, names) = (media.clone(), v.sounds.iter().map(|s| s.name.clone()).collect::<Vec<_>>());
                let audio: vnab_core::browse::AudioLoader = Arc::new(move || {
                    let mut tracks = Vec::new();
                    let mut missing = Vec::new();
                    for n in &names {
                        match media.sound(n) {
                            Ok(a) => tracks.push(a),
                            Err(e) => missing.push(format!("{e:#}")),
                        }
                    }
                    crate::movies::mix(&tracks).map(Arc::new).with_context(|| missing.join("; "))
                });
                vnab_core::browse::MovieScore { label: v.describe(), places: v.scripts.clone(), looping: true, audio }
            })
            .collect();
        if !scores.is_empty() {
            notes.push(vnab_core::browse::prop_hint(
                tr!("脚本配乐", "Script scores"),
                vnab_core::log::items(scores.len(), "种", "scores"),
                tr!(
                    "影片本身无音轨；按脚本播放它时循环的声音配乐，按出现次数排序。默认用不用由设置“无声影片按脚本配乐”决定，预览里可改选。",
                    "The movie has no audio track; scored with the sounds the scripts loop while playing it, most frequent first. Whether one is used by default follows the setting “Score silent movies”; the preview can switch."
                ),
            ));
        }
        Ok((scores, notes))
    }

    /// 封包的成员列表：一层多于 [`groups::LEVEL_MAX`] 个成员时按图库 / 名字分成虚拟文件夹（固定这样：EAGLS 的封包是一层
    /// 平铺、动辄上千个成员，分开才看得过来；分组只供浏览，成员不会因此消失，筛选时照样平铺着搜）。
    /// 仅 CG 图片封包按图库分组（声音/脚本封包绝不触发脚本解析与图库构建），并按封包缓存分组树。
    fn archive_items(&self, arc: &Arc<OpenArchive>, read: Option<Codepage>, task: &Task) -> Vec<Item> {
        let count = arc.index.entries.len();
        if count > groups::LEVEL_MAX {
            let is_cg = arc.category == Some(crate::ini::Category::Cg);
            let cache_key = (arc.path.clone(), if is_cg { read } else { None });
            let cached = self.trees.lock().unwrap_or_else(PoisonError::into_inner).get(&cache_key).cloned();
            let tree = match cached {
                Some(t) => t,
                None => {
                    let plan = if is_cg {
                        match self.plan(read, task) {
                            Ok(p) => Some(p),
                            Err(e) => {
                                task.warn(
                                    vnab_core::log::Cat::Read,
                                    trf!("未能按图库分组，改按名字分组：{e:#}", "Could not group by gallery; falling back to names: {e:#}"),
                                );
                                None
                            }
                        }
                    } else {
                        None
                    };
                    let names: Vec<String> = arc.index.entries.iter().map(|e| e.name.clone()).collect();
                    let t = groups::tree(&names, plan.as_deref(), groups::LEVEL_MAX).map(Arc::new);
                    self.trees.lock().unwrap_or_else(PoisonError::into_inner).insert(cache_key, t.clone());
                    t
                }
            };
            if let Some(tree) = tree {
                return node_items(arc, &tree, &[]);
            }
        }
        (0..count).map(|i| member_item(arc, i)).collect()
    }

    /// 目录：子目录在前，再按名字排序；成对的 `NAME.idx` + `NAME.pak` 是一项（大小是 `.pak` 的），只按名字配对，不打开文件。
    /// 虚拟路径开启且在游戏非工作子目录内时，跳过已经合并进虚拟树的 `.idx` / `.pak` 封包文件，保留其他散文件。
    fn list_dir(&self, p: &Path, skip_merged: Option<&crate::merged::Merged>) -> Result<Vec<Item>> {
        let mut found = Vec::new();
        for e in std::fs::read_dir(p).with_context(|| trf!("无法读取 {}", "Cannot read {}", p.display()))? {
            let e = e.with_context(|| p.display().to_string())?;
            let path = e.path();
            let meta = e.metadata().with_context(|| path.display().to_string())?;
            if !meta.is_dir() && skip_merged.is_some_and(|m| m.is_merged_archive(&path)) {
                continue;
            }
            found.push((path, e.file_name().to_string_lossy().into_owned(), meta));
        }
        let stem_of = |n: &str| n.rsplit_once('.').map_or(n, |(s, _)| s).to_lowercase();
        let stems = |ext: &str| -> HashSet<String> { found.iter().filter(|(_, n, m)| m.is_file() && ext_of(n) == ext).map(|(_, n, _)| stem_of(n)).collect() };
        let (idx, paks) = (stems("idx"), stems("pak"));
        let pak_len = |n: &str| found.iter().find(|(_, m, _)| ext_of(m) == "pak" && stem_of(m) == stem_of(n)).map_or(0, |(_, _, m)| m.len());
        let mut items = Vec::new();
        for (path, name, meta) in &found {
            let paired = idx.contains(&stem_of(name)) && paks.contains(&stem_of(name));
            let item = |kind, size, tag| Item { name: name.clone(), kind, size, count: None, time: mtime(meta), loc: Loc::Path(path.clone()), tag };
            if meta.is_dir() {
                items.push(item(ItemKind::Dir, 0, Tag::default()));
            } else if paired && ext_of(name) == "idx" {
                items.push(item(ItemKind::Archive, pak_len(name), Tag::default()));
            } else if !(paired && ext_of(name) == "pak") {
                items.push(item(ItemKind::File, meta.len(), Tag::media(file_media(&self.game, path))));
            }
        }
        items.sort_by(|a, b| (a.kind != ItemKind::Dir).cmp(&(b.kind != ItemKind::Dir)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        Ok(items)
    }
}

/// 内容种类 → 列表里报的 [`Media`]：和 [`content::load`] 按同样的种类解（其他的按 [`content::text_ext`] 当文本，别的是十六进制）。
fn media_of(kind: content::Kind, name: &str) -> Media {
    use content::Kind;
    match kind {
        Kind::Gr | Kind::Bmp | Kind::Png => Media::Image,
        Kind::Script => Media::Script,
        Kind::Save => Media::Data,
        Kind::Ogg | Kind::Wav => Media::Audio,
        Kind::Video => Media::Video,
        Kind::Other if content::text_ext(name) => Media::Text,
        Kind::Other => Media::Binary,
    }
}

/// 封包成员的种类：按引擎怎么用它（不读内容），其余看开头的签名（读 64 字节）。读不了是 Unknown（预览时报错）。
pub(crate) fn member_media(arc: &OpenArchive, index: usize) -> Media {
    let Some(e) = arc.index.entries.get(index) else { return Media::Unknown };
    let class = crate::classes::Class::of(arc.category, &e.name);
    let kind = if class == crate::classes::Class::Other {
        let mut head = [0u8; 64];
        match arc.read_at(index, 0, &mut head) {
            Ok(n) => content::detect_head(&head[..n]),
            Err(_) => return Media::Unknown,
        }
    } else {
        content::member_kind_in(arc.category, &e.name, &[])
    };
    media_of(kind, &e.name)
}

/// 散文件的种类（同 [`content::file_kind`]）：脚本目录按引擎约定归类，其余读开头 64 字节按文件头签名识别；读不了是 Unknown。
pub(crate) fn file_media(game: &game::Game, path: &Path) -> Media {
    let name = game::file_name(path);
    let parent = path.parent().map(|p| p.to_string_lossy().to_lowercase());
    let is_dir = |c: crate::ini::Category| game.loose_dir(c).is_some_and(|d| Some(d.to_string_lossy().to_lowercase()) == parent);
    if is_dir(crate::ini::Category::Script) && !path.starts_with(&game.work) {
        return Media::Script;
    }
    let mut head = [0u8; 64];
    let n = match std::fs::File::open(path).and_then(|mut f| std::io::Read::read(&mut f, &mut head)) {
        Ok(n) => n,
        Err(_) => return Media::Unknown,
    };
    if head[..n].starts_with(b"MZ") {
        return Media::Binary;
    }
    media_of(content::file_kind(game, path, &head[..n]), &name)
}

/// 封包的第 `index` 个成员在列表里的那一项。
fn member_item(arc: &Arc<OpenArchive>, index: usize) -> Item {
    let (name, size) = arc.index.entries.get(index).map_or_else(|| (String::new(), 0), |e| (e.name.clone(), e.size));
    let tag = Tag::media(member_media(arc, index));
    Item { name, kind: ItemKind::File, size, count: None, time: 0, loc: Loc::Engine(Arc::new(EaglsLoc::Entry { arc: arc.clone(), index })), tag }
}

/// 虚拟文件夹 `node` 这一层的内容：子文件夹（零分配一次遍历统计成员数与总大小）在前，然后是直接在这一层的成员。
fn node_items(arc: &Arc<OpenArchive>, node: &Node, path: &[String]) -> Vec<Item> {
    let entry_size = |i: usize| arc.index.entries.get(i).map_or(0, |e| e.size);
    let folders = node.folders.iter().map(|f| {
        let mut path = path.to_vec();
        path.push(f.label());
        let loc = EaglsLoc::Group { arc: arc.clone(), node: f.clone(), path };
        let (count, size) = f.sum_by(&entry_size);
        Item { name: f.label(), kind: ItemKind::Group, size, count: Some(count), time: 0, loc: Loc::Engine(Arc::new(loc)), tag: Tag::default() }
    });
    folders.chain(node.members.iter().map(|&i| member_item(arc, i))).collect()
}

impl Game for EaglsGame {
    fn engine(&self) -> &'static dyn Engine {
        &crate::engine::EaglsEngine
    }

    fn root(&self) -> &Path {
        &self.game.root
    }

    fn work(&self) -> PathBuf {
        self.game.work.clone()
    }

    fn children(&self, loc: &Loc, settings: &EngineSettings) -> Result<Vec<Item>> {
        self.children_task(loc, settings, &Task::silent())
    }

    fn children_task(&self, loc: &Loc, settings: &EngineSettings, task: &Task) -> Result<Vec<Item>> {
        match loc {
            // 虚拟路径（顶栏的开关）：游戏目录就是引擎看到的资源（散文件和封包合并之后），算不出来报错。
            Loc::Path(p) if *p == self.game.root && vnab_core::browse::virtual_paths(settings) => Ok(self.merged(task)?.items(None)),
            Loc::Path(p) if p.is_dir() => {
                let merged = if vnab_core::browse::virtual_paths(settings) && *p != self.game.root && !p.starts_with(&self.game.work) {
                    match self.merged(task) {
                        Ok(m) => Some(m),
                        Err(e) if vnab_core::task::is_cancelled(&e) => return Err(e),
                        Err(_) => None,
                    }
                } else {
                    None
                };
                self.list_dir(p, merged.as_deref())
            }
            Loc::Path(p) if archive::is_archive(p) => Ok(self.archive_items(&self.open_archive(p)?, codepage(settings, SET_READ_ENCODING)?, task)),
            Loc::Path(_) => Ok(Vec::new()),
            Loc::Engine(_) if loc.engine::<crate::merged::MergedLoc>().is_some() => {
                Ok(loc.engine::<crate::merged::MergedLoc>().map(|m| m.merged.items(m.dir.as_deref())).unwrap_or_default())
            }
            Loc::Engine(_) => Ok(match loc.engine::<EaglsLoc>() {
                Some(EaglsLoc::Group { arc, node, path }) => node_items(arc, node, path),
                _ => Vec::new(),
            }),
        }
    }

    fn is_archive(&self, path: &Path) -> bool {
        archive::is_archive(path)
    }

    fn load(&self, loc: &Loc, settings: &EngineSettings, task: &Task) -> Result<Content> {
        let enc = content::Encodings { read: codepage(settings, SET_READ_ENCODING)?, thumb: None };
        let mut c = content::load(self, loc, enc, task)?;
        // 游戏自己的文件：有 update，或者是谁的 update。
        let own = match loc {
            Loc::Path(p) => p.starts_with(&self.game.root) && !p.starts_with(&self.game.work),
            Loc::Engine(_) => loc.engine::<EaglsLoc>().is_some(),
        };
        if own {
            match self.merged(&Task::silent()) {
                Ok(m) => {
                    c.notes.extend(m.note(loc).cloned());
                    if let vnab_core::browse::Body::Text { lines: new_lines, .. } = &c.body
                        && !c.info.starts_with(tr!("二进制", "Binary"))
                        && let Some((base_loc, base_name)) = m.overridden_base(loc)
                        && let Ok(base_c) = content::load(self, &base_loc, enc, task)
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

    fn tools(&self, settings: &EngineSettings) -> Vec<Tool> {
        tools_with(&self.game, settings, |idx| self.open_archive(idx))
    }

    fn item_tools(&self, item: &Item, settings: &EngineSettings) -> Vec<Tool> {
        item_tools(self, item, settings)
    }

    fn menu_choices(&self, source: &str, _work: &Path) -> Result<Vec<(String, String)>> {
        crate::cmd::menu_choices(&self.game, source)
    }

    /// 引擎概览（资源浏览器顶栏徽章、悬停卡片、精简键值对与对齐封包表），复用已打开封包缓存。
    fn analyze(&self) -> Vec<(String, String)> {
        use vnab_core::log::{Table, count, overview, size};

        let g = &self.game;
        let mut out = Vec::new();
        let mut warnings: Vec<String> = Vec::new();

        let generation = g.generation();
        let badge = match generation {
            Some(tag) => format!("EAGLS · {tag}"),
            None => "EAGLS".to_owned(),
        };

        // 1. 读取封包列表（复用 `self.archives` 缓存）与散文件 update 计数。
        let archive_paths = match g.archives() {
            Ok(list) => list,
            Err(e) => {
                warnings.push(trf!("封包：{e:#}", "Archives: {e:#}"));
                Vec::new()
            }
        };
        let mut updated_by_path: HashMap<PathBuf, usize> = HashMap::new();
        if let Ok(merged) = self.merged(&Task::silent()) {
            for (path, _) in merged.updates().into_keys() {
                *updated_by_path.entry(path).or_default() += 1;
            }
        }

        struct ArcRow {
            rel: String,
            category: &'static str,
            members: Option<usize>,
            updated: usize,
            bytes: u64,
            comp: &'static str,
            enc: &'static str,
            layout: String,
        }

        let mut rows = Vec::with_capacity(archive_paths.len());
        let mut total_members = 0usize;
        let mut total_updates = 0usize;
        let mut unreadable_count = 0usize;
        let mut layout_set = std::collections::HashSet::new();

        for p in &archive_paths {
            let rel = p.strip_prefix(&g.root).unwrap_or(p).to_string_lossy().replace('\\', "/");
            let cat = g.category_of(p);
            let category = crate::game::category_name(cat);
            match self.open_archive(p) {
                Ok(arc) => {
                    let n = arc.index.entries.len();
                    total_members += n;
                    let up = updated_by_path.get(&arc.path).copied().unwrap_or(0);
                    total_updates += up;
                    let bytes = match std::fs::metadata(&arc.pak) {
                        Ok(m) => {
                            let len = m.len();
                            let miss = arc.index.missing(len);
                            if miss > 0 {
                                warnings.push(trf!(
                                    "{rel}：.pak 不完整，{}超出文件末尾",
                                    "{rel}: incomplete .pak, {} past end of file",
                                    crate::cmd::counted(miss, "成员", "members")
                                ));
                            }
                            len
                        }
                        Err(e) => {
                            warnings.push(trf!("{rel}：无法读取 .pak：{e}", "{rel}: cannot read .pak: {e}"));
                            0
                        }
                    };
                    let comp = crate::game::archive_compression_summary(cat, &arc.index);
                    let enc = crate::game::archive_encryption_summary(cat, &arc.index);
                    let lay = arc.index.layout.label();
                    layout_set.insert((arc.index.layout.row(), arc.index.capacity()));
                    rows.push(ArcRow { rel, category, members: Some(n), updated: up, bytes, comp, enc, layout: lay });
                }
                Err(e) => {
                    unreadable_count += 1;
                    warnings.push(trf!("{rel}：{e:#}", "{rel}: {e:#}"));
                    let bytes = crate::pak::pak_of(p).and_then(|q| std::fs::metadata(q).ok()).map_or(0, |m| m.len());
                    rows.push(ArcRow {
                        rel,
                        category,
                        members: None,
                        updated: 0,
                        bytes,
                        comp: "-",
                        enc: tr!("无法读取", "Unreadable"),
                        layout: "-".to_owned(),
                    });
                }
            }
        }
        let any_update = total_updates > 0;
        let mixed_layout = layout_set.len() > 1;

        // 2. 密钥、画面、编码信息。
        let key_text = crate::game::keys_summary_text(g);
        let screen_text = match g.ini.screen() {
            Ok((w, h)) => Some(format!("{w}×{h}")),
            Err(e) => {
                warnings.push(trf!("EAGLS.INI：{e:#}", "EAGLS.INI: {e:#}"));
                None
            }
        };
        let (encoding_text, encoding_warn) = match g.auto_codepage() {
            Ok(cp) => (cp.name().to_owned(), false),
            Err(e) => {
                warnings.push(format!("{e:#}"));
                (tr!("未确定", "Undetermined").to_owned(), true)
            }
        };

        // 3. 顶栏徽章、标题、右侧摘要、告警级别与悬停卡片。
        let n_arc = rows.len();
        let base_summary = format!("MSVC CRand / Lehmer XOR · {}", qty(n_arc, "封包", "archives"));
        let summary = if total_updates > 0 { format!("{base_summary} · {}", qty(total_updates, "update", "updates")) } else { base_summary };
        let has_warn = unreadable_count > 0 || !warnings.is_empty();

        let mut tip_lines = vec![badge.clone(), trf!("密钥：{key_text}", "Keys: {key_text}")];
        if let Some(scr) = &screen_text {
            tip_lines.push(trf!("画面：{scr} · 编码：{encoding_text}", "Screen: {scr} · Encoding: {encoding_text}"));
        } else {
            tip_lines.push(trf!("编码：{encoding_text}", "Encoding: {encoding_text}"));
        }
        tip_lines.push(trf!("封包：{} · {}", "Archives: {} · {}", qty(n_arc, "封包", "archives"), qty(total_members, "成员", "members")));
        if let Some(first_warn) = warnings.first() {
            tip_lines.push(trf!("警告：{first_warn}", "Warning: {first_warn}"));
        }

        overview::push_badge(&mut out, badge.clone());
        overview::push_title(&mut out, badge);
        overview::push_summary(&mut out, summary);
        if has_warn {
            overview::push_warn_level(&mut out);
        }
        overview::push_tip(&mut out, tip_lines.join("\n"));

        // 4. 精简语义键值对。
        let (shape_layout, shape_cap) = g.shape;
        let gen_text = match generation {
            Some(tag) => trf!("{tag}（{} × {}）", "{tag} ({} × {})", shape_layout.label(), count(shape_cap)),
            None => trf!("{} × {}", "{} × {}", shape_layout.label(), count(shape_cap)),
        };
        overview::push_pair(&mut out, tr!("世代", "Generation"), gen_text);
        let exe_text = crate::game::exe_summary_text(g);
        if !exe_text.is_empty() {
            overview::push_pair(&mut out, tr!("主程序", "Executable"), exe_text);
        }
        if let Some(scr) = screen_text {
            overview::push_pair(&mut out, tr!("画面", "Screen"), scr);
        }
        if encoding_warn {
            overview::push_warn_pair(&mut out, tr!("编码", "Encoding"), encoding_text);
        } else {
            overview::push_pair(&mut out, tr!("编码", "Encoding"), encoding_text);
        }
        overview::push_pair(&mut out, tr!("密钥", "Keys"), key_text);
        overview::push_pair(&mut out, tr!("算法", "Algorithms"), crate::game::algo_summary_text());
        for w in warnings {
            overview::push_warn_pair(&mut out, tr!("警告", "Warning"), w);
        }

        // 5. 对齐封包汇总表：封包 | 成员> | [update>] | 大小> | 压缩 | 加密 | 类别 | [布局]
        let mut cols: Vec<&str> = vec![tr!("封包", "Archive"), tr!("成员>", "Members>")];
        if any_update {
            cols.push("update>");
        }
        cols.push(tr!("大小>", "Size>"));
        cols.push(tr!("压缩", "Compression"));
        cols.push(tr!("加密", "Encryption"));
        cols.push(tr!("类别", "Category"));
        if mixed_layout {
            cols.push(tr!("布局", "Layout"));
        }
        let mut table = Table::new(&cols);
        for r in rows {
            let mut row = vec![r.rel, r.members.map_or_else(|| "-".to_owned(), count)];
            if any_update {
                row.push(if r.members.is_some() { count(r.updated) } else { "-".to_owned() });
            }
            row.push(size(r.bytes));
            row.push(r.comp.to_owned());
            row.push(r.enc.to_owned());
            row.push(r.category.to_owned());
            if mixed_layout {
                row.push(r.layout);
            }
            table.row(row);
        }
        overview::push_table(&mut out, &table);
        out
    }

    /// 预览里改过的脚本或存档先完成语法/结构校验，0 失败后再原子更新工作稿并增量回封到 `archive\out\` 或 `save\out\`。
    fn rebuild(&self, edit: &Edit, text: &str, settings: &EngineSettings, task: &Task) -> Result<String> {
        if let Some(sav) = content::edit_save(&edit.kind) {
            return rebuild_save_with(&self.game, &sav, &edit.saved, text, codepage(settings, SET_WRITE_ENCODING)?, task);
        }
        let Some(idx) = content::edit_archive(&edit.kind) else {
            crate::fsx::write(&edit.saved, text.as_bytes())?;
            return Ok(format!("→ {}", vnab_core::log::path(&edit.saved, &crate::cmd::bases(&self.game))));
        };
        rebuild_script_with(self, &idx, &edit.saved, text, codepage(settings, SET_WRITE_ENCODING)?, task)
    }

    fn export_port(&self, out: &Path, options: &vnab_core::port::PortOptions, settings: &EngineSettings, task: &Task) -> Result<String> {
        let cp = self.game.read_codepage(codepage(settings, SET_READ_ENCODING)?)?;
        crate::port::export(&self.game, out, options, cp, task)
    }

    fn gallery(&self, settings: &EngineSettings, task: &Task) -> Result<Option<Arc<dyn Gallery>>> {
        let cp = self.game.read_codepage(codepage(settings, SET_READ_ENCODING)?)?;
        let (gallery, images) = crate::images::load(&self.game, cp, task)?;
        let viewer = crate::viewer::Viewer::new(gallery, images, self.game.work.clone());
        Ok(Some(Arc::new(viewer)))
    }

    fn export_actions(&self, item: &Item, _settings: &EngineSettings) -> Vec<ExportAction> {
        if is_missing(item) || is_container(item) || item.tag.media == Media::Binary {
            return Vec::new();
        }
        match &item.loc {
            Loc::Engine(_) => {
                let Some(EaglsLoc::Entry { arc, index }) = item.loc.engine::<EaglsLoc>() else { return Vec::new() };
                let Some(entry) = arc.index.entries.get(*index) else { return Vec::new() };
                let leaf = leaf_suggested(&entry.name);
                let mut out = Vec::new();
                match item.tag.media {
                    Media::Script => out.push(
                        ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_editable_text(), format!("{leaf}.txt"))
                            .note(".txt")
                            .produces(Produces::Text),
                    ),
                    Media::Image => out.push(
                        ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_png_as(), png_name(&leaf)).note(".png").produces(Produces::Png),
                    ),
                    Media::Audio => out.push(
                        ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_audio_as(), leaf.clone()).note("OGG / WAV").produces(Produces::Wav),
                    ),
                    _ => {}
                }
                out.push(ExportAction::raw(leaf));
                out
            }
            Loc::Path(p) if p.is_file() && !archive::is_archive(p) && ext_of(&game::file_name(p)) == "sav" => {
                let fname = game::file_name(p);
                let leaf = leaf_suggested(&fname);
                let mut out = vec![
                    ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_save_as(), format!("{leaf}.toml"))
                        .note("state.toml")
                        .produces(Produces::Text),
                ];
                if crate::save::kind_of(&fname) == crate::save::Kind::Slot {
                    out.push(
                        ExportAction::secondary(action_id::EXPORT_THUMBNAIL, words::export_save_thumb(), crate::cmd::sav::THUMB_NAME)
                            .note(".png")
                            .produces(Produces::Png),
                    );
                }
                out.push(ExportAction::raw(leaf));
                out
            }
            Loc::Path(p) if p.is_file() && !archive::is_archive(p) && matches!(item.tag.media, Media::Script | Media::Image | Media::Audio) => {
                let fname = game::file_name(p);
                let leaf = leaf_suggested(&fname);
                let mut out = Vec::new();
                match item.tag.media {
                    Media::Script => out.push(
                        ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_editable_text(), format!("{leaf}.txt"))
                            .note(".txt")
                            .produces(Produces::Text),
                    ),
                    Media::Image => {
                        if !matches!(ext_of(&fname).as_str(), "jpg" | "jpeg") {
                            out.push(
                                ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_png_as(), png_name(&leaf))
                                    .note(".png")
                                    .produces(Produces::Png),
                            );
                        }
                    }
                    Media::Audio => out.push(
                        ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_audio_as(), leaf.clone()).note("OGG / WAV").produces(Produces::Wav),
                    ),
                    _ => {}
                }
                out.push(ExportAction::raw(leaf));
                out
            }
            Loc::Path(_) => Vec::new(),
        }
    }

    fn export_item(&self, loc: &Loc, id: &str, dest: &Path, settings: &EngineSettings, task: &Task) -> Result<String> {
        task.check()?;
        let read_opt = codepage(settings, SET_READ_ENCODING)?;
        match (loc, id) {
            (Loc::Engine(_), action_id::EXPORT_RAW) => {
                let Some(EaglsLoc::Entry { arc, index }) = loc.engine::<EaglsLoc>() else {
                    bail!("{}", tr!("不是 EAGLS 封包成员", "not an EAGLS archive member"));
                };
                let raw = arc.read(*index)?;
                crate::fsx::write(dest, &raw)?;
                Ok(format!("→ {}", dest.display()))
            }
            (Loc::Engine(_), action_id::EXPORT_EDITABLE) => {
                let Some(EaglsLoc::Entry { arc, index }) = loc.engine::<EaglsLoc>() else {
                    bail!("{}", tr!("不是 EAGLS 封包成员", "not an EAGLS archive member"));
                };
                let member = arc.index.entries.get(*index).context(tr!("成员序号越界", "member index out of range"))?.name.clone();
                let raw = arc.read(*index)?;
                let head = &raw[..raw.len().min(64)];
                match content::member_kind_in(arc.category, &member, head) {
                    content::Kind::Script => {
                        let cp = self.game.read_codepage(read_opt)?;
                        let s = crate::script::Script::parse(&raw, &self.game.keys.data)?;
                        let text = s.to_text(&format!("{}/{member}", arc.name()), cp);
                        crate::fsx::write(dest, text.as_bytes())?;
                    }
                    content::Kind::Gr => {
                        let px = crate::images::format_pixels(&raw, crate::images::PicFormat::Gr, &self.game.keys.data)?;
                        crate::fsx::write(dest, &crate::png::encode(&px.rgba, px.width, px.height)?)?;
                    }
                    content::Kind::Bmp => {
                        let px = crate::images::format_pixels(&raw, crate::images::PicFormat::RawBmp, &self.game.keys.data)?;
                        crate::fsx::write(dest, &crate::png::encode(&px.rgba, px.width, px.height)?)?;
                    }
                    content::Kind::Png => {
                        let _ = crate::png::decode(&raw)?;
                        crate::fsx::write(dest, &raw)?;
                    }
                    content::Kind::Wav | content::Kind::Ogg => {
                        crate::fsx::write(dest, &raw)?;
                    }
                    _ => bail!("{}", tr!("此成员没有可编辑导出格式", "this member has no editable export format")),
                }
                Ok(format!("→ {}", dest.display()))
            }
            (Loc::Path(p), action_id::EXPORT_RAW) => {
                let raw = crate::fsx::read(p)?;
                crate::fsx::write(dest, &raw)?;
                Ok(format!("→ {}", dest.display()))
            }
            (Loc::Path(p), action_id::EXPORT_THUMBNAIL) => {
                let fname = game::file_name(p);
                let raw = crate::fsx::read(p)?;
                let s = crate::save::Save::parse(&raw, &self.game.keys.index, crate::save::kind_of(&fname))?;
                let t = crate::cmd::sav::locate(&s, None)?.context(tr!("全局存档没有缩略图", "a global save has no thumbnail"))?;
                let rgba = t.rgba(crate::cmd::sav::first(&s)?)?;
                crate::fsx::write(dest, &crate::png::encode(&rgba, t.width, t.height)?)?;
                Ok(format!("→ {}", dest.display()))
            }
            (Loc::Path(p), action_id::EXPORT_EDITABLE) => {
                let fname = game::file_name(p);
                let raw = crate::fsx::read(p)?;
                let head = &raw[..raw.len().min(64)];
                match content::file_kind(&self.game, p, head) {
                    content::Kind::Save => {
                        let s = crate::save::Save::parse(&raw, &self.game.keys.index, crate::save::kind_of(&fname))?;
                        let block0 = crate::cmd::sav::first(&s)?;
                        let layout = crate::savevars::Layout::find(block0, crate::cmd::sav::area(&s))
                            .context(tr!("这一版 exe 的状态块结构没有核实过，无法导出变量", "the state block layout for this exe build is not verified"))?;
                        let cp = match read_opt {
                            Some(cp) => cp,
                            None => self.game.auto_codepage().unwrap_or(game::ENGINE_CODEPAGE),
                        };
                        let toml_text = crate::savevars::export(block0, &layout, "state.bin", cp);
                        crate::fsx::write(dest, toml_text.as_bytes())?;
                    }
                    content::Kind::Script => {
                        let cp = self.game.read_codepage(read_opt)?;
                        let s = crate::script::Script::parse(&raw, &self.game.keys.data)?;
                        let text = s.to_text(&fname, cp);
                        crate::fsx::write(dest, text.as_bytes())?;
                    }
                    content::Kind::Gr => {
                        let px = crate::images::format_pixels(&raw, crate::images::PicFormat::Gr, &self.game.keys.data)?;
                        crate::fsx::write(dest, &crate::png::encode(&px.rgba, px.width, px.height)?)?;
                    }
                    content::Kind::Bmp => {
                        let px = crate::images::format_pixels(&raw, crate::images::PicFormat::RawBmp, &self.game.keys.data)?;
                        crate::fsx::write(dest, &crate::png::encode(&px.rgba, px.width, px.height)?)?;
                    }
                    content::Kind::Png => {
                        let _ = crate::png::decode(&raw)?;
                        crate::fsx::write(dest, &raw)?;
                    }
                    content::Kind::Wav | content::Kind::Ogg => {
                        crate::fsx::write(dest, &raw)?;
                    }
                    _ => bail!("{}", tr!("此文件没有可编辑导出格式", "this file has no editable export format")),
                }
                Ok(format!("→ {}", dest.display()))
            }
            _ => bail!("{}", trf!("不支持的导出动作：{id}", "unsupported export action: {id}")),
        }
    }

    fn import_actions(&self, item: &Item, _settings: &EngineSettings) -> Vec<ImportAction> {
        if is_missing(item) {
            return Vec::new();
        }
        let own = |p: &Path| p.starts_with(&self.game.root) && !p.starts_with(&self.game.work);
        match &item.loc {
            Loc::Path(p) if archive::is_archive(p) && own(p) => vec![ImportAction::add(words::add_member(), words::into_archive_out_dir())],
            Loc::Path(p) if p.is_file() && !archive::is_archive(p) && ext_of(&game::file_name(p)) == "sav" && own(p) && item.tag.media != Media::Binary => {
                let mut out = Vec::new();
                if crate::save::kind_of(&game::file_name(p)) == crate::save::Kind::Slot {
                    out.push(ImportAction::replace(action_id::REPLACE_THUMBNAIL, words::replace_save_thumb(), words::into_save_out()).extensions(["png"]));
                }
                out.push(ImportAction::replace_raw(words::into_save_out()).extensions(["sav"]));
                out
            }
            Loc::Engine(_) => {
                let Some(EaglsLoc::Entry { arc, .. }) = item.loc.engine::<EaglsLoc>() else { return Vec::new() };
                if !own(&arc.path) {
                    return Vec::new();
                }
                let mut out = Vec::new();
                match item.tag.media {
                    Media::Image => {
                        out.push(ImportAction::replace(action_id::REPLACE_IMAGE, words::replace_image(), words::into_archive_out_dir()).extensions(["png"]));
                    }
                    Media::Audio => out
                        .push(ImportAction::replace(action_id::IMPORT_AUDIO, words::replace_audio(), words::into_archive_out_dir()).extensions(["ogg", "wav"])),
                    _ => {}
                }
                if item.tag.media != Media::Binary {
                    out.push(ImportAction::replace_raw(words::into_archive_out_dir()));
                }
                out.push(ImportAction::delete(words::into_archive_out_dir()));
                out
            }
            Loc::Path(_) => Vec::new(),
        }
    }

    fn import_item(&self, loc: &Loc, id: &str, source: Option<&Path>, settings: &EngineSettings, task: &Task) -> Result<String> {
        task.check()?;
        let own = |p: &Path| p.starts_with(&self.game.root) && !p.starts_with(&self.game.work);
        let bases = crate::cmd::bases(&self.game);
        match (loc, id) {
            (Loc::Path(idx), action_id::ADD_MEMBER) if archive::is_archive(idx) && own(idx) => {
                let src = source.context(tr!("请指定要添加的文件", "missing source file to add"))?;
                let member = game::file_name(src);
                anyhow::ensure!(
                    !member.is_empty() && member != "." && member != ".." && !member.contains(['\\', '/', ':']),
                    "{}",
                    trf!("成员名 {member} 不能当文件名", "member name {member} cannot be used as a file name")
                );
                let data = crate::fsx::read(src)?;
                let out_idx = self.game.at(ARCHIVE_OUT).join(game::file_name(idx));
                crate::pak::repack_incremental(idx, &out_idx, &self.game.keys.index, &HashMap::new(), &HashSet::new(), &[(member.clone(), data)])?;
                Ok(trf!("已添加 {member} → {}", "Added {member} → {}", vnab_core::log::path(&out_idx, &bases)))
            }
            (Loc::Engine(_), action_id::DELETE_MEMBER) => self.write_item(loc, action_id::DELETE_MEMBER, &[], settings, task),
            (Loc::Engine(_), action_id::REPLACE_RAW) => {
                let src = source.context(tr!("请指定替换文件", "missing replacement file"))?;
                let bytes = crate::fsx::read(src)?;
                self.write_item(loc, action_id::REPLACE_RAW, &bytes, settings, task)
            }
            (Loc::Engine(_), action_id::REPLACE_IMAGE) => {
                let src = source.context(tr!("请指定 PNG 图片文件", "missing PNG image file"))?;
                let bytes = crate::fsx::read(src)?;
                self.write_item(loc, action_id::REPLACE_IMAGE, &bytes, settings, task)
            }
            (Loc::Engine(_), action_id::IMPORT_AUDIO) => {
                let src = source.context(tr!("请指定音频文件（OGG / WAV）", "missing audio file (OGG / WAV)"))?;
                let bytes = crate::fsx::read(src)?;
                self.write_item(loc, action_id::IMPORT_AUDIO, &bytes, settings, task)
            }
            (Loc::Path(sav), action_id::REPLACE_THUMBNAIL) if own(sav) && ext_of(&game::file_name(sav)) == "sav" => {
                let src = source.context(tr!("请指定缩略图 PNG 文件", "missing thumbnail PNG file"))?;
                let bytes = crate::fsx::read(src)?;
                self.write_item(loc, action_id::REPLACE_THUMBNAIL, &bytes, settings, task)
            }
            (Loc::Path(sav), action_id::REPLACE_RAW) if own(sav) && ext_of(&game::file_name(sav)) == "sav" => {
                let src = source.context(tr!("请指定替换存档文件", "missing replacement save file"))?;
                let bytes = crate::fsx::read(src)?;
                self.write_item(loc, action_id::REPLACE_RAW, &bytes, settings, task)
            }
            _ => bail!("{}", trf!("不支持的导入动作：{id}", "unsupported import action: {id}")),
        }
    }

    fn write_item(&self, loc: &Loc, id: &str, payload: &[u8], _settings: &EngineSettings, task: &Task) -> Result<String> {
        task.check()?;
        let own = |p: &Path| p.starts_with(&self.game.root) && !p.starts_with(&self.game.work);
        let bases = crate::cmd::bases(&self.game);
        match (loc, id) {
            (Loc::Engine(_), action_id::REPLACE_RAW) => {
                let Some(EaglsLoc::Entry { arc, index }) = loc.engine::<EaglsLoc>() else {
                    bail!("{}", tr!("不是 EAGLS 封包成员", "not an EAGLS archive member"));
                };
                anyhow::ensure!(own(&arc.path), "{}", tr!("只允许修改游戏原封包", "only original game archives can be modified"));
                let member = arc.index.entries.get(*index).context(tr!("成员序号越界", "member index out of range"))?.name.clone();
                let out_idx = self.game.at(ARCHIVE_OUT).join(arc.name());
                crate::pak::repack_incremental(
                    &arc.path,
                    &out_idx,
                    &self.game.keys.index,
                    &HashMap::from([(member.clone(), payload.to_vec())]),
                    &HashSet::new(),
                    &[],
                )?;
                Ok(trf!("{member} → {}", "{member} → {}", vnab_core::log::path(&out_idx, &bases)))
            }
            (Loc::Engine(_), action_id::REPLACE_IMAGE) => {
                let Some(EaglsLoc::Entry { arc, index }) = loc.engine::<EaglsLoc>() else {
                    bail!("{}", tr!("不是 EAGLS 封包成员", "not an EAGLS archive member"));
                };
                anyhow::ensure!(own(&arc.path), "{}", tr!("只允许修改游戏原封包", "only original game archives can be modified"));
                let member = arc.index.entries.get(*index).context(tr!("成员序号越界", "member index out of range"))?.name.clone();
                let raw = arc.read(*index)?;
                let fmt = match content::member_kind_in(arc.category, &member, &raw[..raw.len().min(64)]) {
                    content::Kind::Gr => crate::images::PicFormat::Gr,
                    content::Kind::Bmp => crate::images::PicFormat::RawBmp,
                    content::Kind::Png => crate::images::PicFormat::Png,
                    _ => bail!("{}", tr!("目标成员不是支持的图片格式", "target member is not a supported image format")),
                };
                let (encoded, _) = crate::cmd::picture_from_png(&raw, fmt, payload, &self.game.keys.data)?;
                let pic_new_path = vnab_core::workplace::join_member(&self.game.at(PIC_NEW).join(stem(&arc.path)), &member)?;
                crate::fsx::write(&pic_new_path, &encoded)?;
                let out_idx = self.game.at(ARCHIVE_OUT).join(arc.name());
                crate::pak::repack_incremental(&arc.path, &out_idx, &self.game.keys.index, &HashMap::from([(member.clone(), encoded)]), &HashSet::new(), &[])?;
                Ok(trf!("{member} → {}", "{member} → {}", vnab_core::log::path(&out_idx, &bases)))
            }
            (Loc::Engine(_), action_id::IMPORT_AUDIO) => {
                let Some(EaglsLoc::Entry { arc, index }) = loc.engine::<EaglsLoc>() else {
                    bail!("{}", tr!("不是 EAGLS 封包成员", "not an EAGLS archive member"));
                };
                anyhow::ensure!(own(&arc.path), "{}", tr!("只允许修改游戏原封包", "only original game archives can be modified"));
                let _ = vnab_core::media::decode_audio(payload)?;
                let member = arc.index.entries.get(*index).context(tr!("成员序号越界", "member index out of range"))?.name.clone();
                let out_idx = self.game.at(ARCHIVE_OUT).join(arc.name());
                crate::pak::repack_incremental(
                    &arc.path,
                    &out_idx,
                    &self.game.keys.index,
                    &HashMap::from([(member.clone(), payload.to_vec())]),
                    &HashSet::new(),
                    &[],
                )?;
                Ok(trf!("{member} → {}", "{member} → {}", vnab_core::log::path(&out_idx, &bases)))
            }
            (Loc::Engine(_), action_id::DELETE_MEMBER) => {
                let Some(EaglsLoc::Entry { arc, index }) = loc.engine::<EaglsLoc>() else {
                    bail!("{}", tr!("不是 EAGLS 封包成员", "not an EAGLS archive member"));
                };
                anyhow::ensure!(own(&arc.path), "{}", tr!("只允许修改游戏原封包", "only original game archives can be modified"));
                let member = arc.index.entries.get(*index).context(tr!("成员序号越界", "member index out of range"))?.name.clone();
                let out_idx = self.game.at(ARCHIVE_OUT).join(arc.name());
                crate::pak::repack_incremental(&arc.path, &out_idx, &self.game.keys.index, &HashMap::new(), &HashSet::from([member.clone()]), &[])?;
                Ok(trf!("已删除 {member} → {}", "Deleted {member} → {}", vnab_core::log::path(&out_idx, &bases)))
            }
            (Loc::Path(sav), action_id::REPLACE_THUMBNAIL) if own(sav) && ext_of(&game::file_name(sav)) == "sav" => {
                let fname = game::file_name(sav);
                let kind = crate::save::kind_of(&fname);
                let out_sav = self.game.at(SAVE_OUT).join(&fname);
                let base_path = base_archive(sav, &out_sav, |p| Ok(crate::save::Save::parse(&crate::fsx::read(p)?, &self.game.keys.index, kind).is_ok()))?;
                let mut s = crate::save::Save::parse(&crate::fsx::read(&base_path)?, &self.game.keys.index, kind)?;
                let t = crate::cmd::sav::locate(&s, None)?.context(tr!("全局存档没有缩略图", "a global save has no thumbnail"))?;
                let (rgba, w, h) = crate::png::decode(payload)?;
                anyhow::ensure!(
                    (w, h) == (t.width, t.height),
                    "{}",
                    trf!("缩略图尺寸为 {w}×{h}，应为 {}×{}", "thumbnail size is {w}×{h}, expected {}×{}", t.width, t.height)
                );
                let block = s.blocks.first_mut().context(tr!("存档里没有状态块", "the save has no state block"))?;
                t.put(&mut block.data, &rgba)?;
                let built = s.build(&self.game.keys.index)?;
                let wk_thumb = self.game.at(Text::Save.wk()).join(&fname).join(crate::cmd::sav::THUMB_NAME);
                crate::fsx::write(&wk_thumb, payload)?;
                atomic_write(&out_sav, |tmp| std::fs::write(tmp, &built).with_context(|| tmp.display().to_string()))?;
                record_base_stamp(sav, &out_sav)?;
                Ok(trf!("{fname} → {}", "{fname} → {}", vnab_core::log::path(&out_sav, &bases)))
            }
            (Loc::Path(p), action_id::REPLACE_RAW) if own(p) && ext_of(&game::file_name(p)) == "sav" => {
                let fname = game::file_name(p);
                let _ = crate::save::Save::parse(payload, &self.game.keys.index, crate::save::kind_of(&fname))?;
                let out_sav = self.game.at(SAVE_OUT).join(&fname);
                atomic_write(&out_sav, |tmp| std::fs::write(tmp, payload).with_context(|| tmp.display().to_string()))?;
                record_base_stamp(p, &out_sav)?;
                Ok(trf!("{fname} → {}", "{fname} → {}", vnab_core::log::path(&out_sav, &bases)))
            }
            (Loc::Path(p), action_id::REPLACE_RAW) if p.starts_with(&self.game.work) => {
                atomic_write(p, |tmp| std::fs::write(tmp, payload).with_context(|| tmp.display().to_string()))?;
                Ok(format!("→ {}", vnab_core::log::path(p, &bases)))
            }
            _ => bail!("{}", trf!("此项不支持直接写回动作：{id}", "this item does not support direct write action: {id}")),
        }
    }
}

fn is_missing(item: &Item) -> bool {
    item.tag.origin.as_ref().is_some_and(|o| o.missing)
}

fn is_container(item: &Item) -> bool {
    matches!(item.kind, ItemKind::Archive | ItemKind::Dir | ItemKind::Group)
}

fn leaf_suggested(name: &str) -> String {
    let leaf = name.rsplit(['/', '\\']).next().filter(|s| !s.is_empty()).unwrap_or(name);
    let clean: String =
        leaf.chars().map(|c| if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() { '_' } else { c }).collect();
    if clean.trim().is_empty() { "file".to_owned() } else { clean }
}

fn png_name(leaf: &str) -> String {
    if leaf.to_ascii_lowercase().ends_with(".png") { leaf.to_owned() } else { format!("{leaf}.png") }
}

/// 预览保存存档 `state.toml`：先在内存中完整校验并压回，0 失败后再原子写入工作稿与 `save\out\`；
/// 若 `save\out\<存档>` 已存在且基底未变，在其基础上累积写入以保留之前的缩略图等改动。
fn rebuild_save_with(game: &game::Game, sav_path: &Path, saved: &Path, text: &str, write_cp: Option<Codepage>, task: &Task) -> Result<String> {
    task.check()?;
    let fname = game::file_name(sav_path);
    let kind = crate::save::kind_of(&fname);
    let out_sav = game.at(SAVE_OUT).join(&fname);
    let base_path = base_archive(sav_path, &out_sav, |p| Ok(crate::save::Save::parse(&crate::fsx::read(p)?, &game.keys.index, kind).is_ok()))?;
    let base_bytes = crate::fsx::read(&base_path)?;
    let mut s = crate::save::Save::parse(&base_bytes, &game.keys.index, kind)?;
    let area = crate::cmd::sav::area(&s);
    let block0 = s.blocks.first_mut().context(tr!("存档里没有状态块", "the save has no state block"))?;
    let layout = crate::savevars::Layout::find(&block0.data, area)
        .context(tr!("这一版 exe 的状态块结构没有核实过，无法写回变量", "the state block layout for this exe build is not verified"))?;
    let changed = crate::savevars::import_with(&mut block0.data, &layout, text, write_cp)?;
    let built = s.build(&game.keys.index)?;
    crate::fsx::write(saved, text.as_bytes())?;
    if changed == 0 && built == base_bytes {
        return Ok(trf!("{fname} 没有改动，不写", "{fname} has no changes; not written"));
    }
    atomic_write(&out_sav, |tmp| std::fs::write(tmp, &built).with_context(|| tmp.display().to_string()))?;
    record_base_stamp(sav_path, &out_sav)?;
    Ok(trf!(
        "{fname} → {} · 改了 {}",
        "{fname} → {} · {} changed",
        vnab_core::log::path(&out_sav, &crate::cmd::bases(game)),
        vnab_core::log::items(changed, "项", "fields")
    ))
}

/// 回封：把工作稿 `<工作目录>\scr\wk\<封包>\` 里的脚本文本（连同以前改过的；wk 里没有的先从 `scr\txt` 复制）
/// 预览保存回编：只对当前编辑的这 1 份脚本做语法/结构校验并回编，0 失败后再原子写入 `saved`，
/// 再以单条替换表调用 `pak::repack_incremental` 增量合入 `archive\out\`（保留之前其他脚本的改动，不再逐一重编封包内全部脚本）。
fn rebuild_script_with(eg: &EaglsGame, idx: &Path, saved: &Path, text: &str, write: Option<Codepage>, task: &Task) -> Result<String> {
    use vnab_core::log::{Cat, path};
    task.check()?;
    let game = &eg.game;
    let arc = eg.open_archive(idx)?;
    let item_lower = game::file_name(saved).to_lowercase();
    let (member_idx, member_name) = arc
        .index
        .entries
        .iter()
        .enumerate()
        .find(|(_, e)| format!("{}.txt", e.name).to_lowercase() == item_lower)
        .map(|(i, e)| (i, e.name.clone()))
        .with_context(|| trf!("封包 {} 里没有对应成员 {}", "archive {} has no member matching {}", arc.name(), game::file_name(saved)))?;
    let raw = arc.read(member_idx)?;
    let built = crate::cmd::build_script_text_raw(game, &raw, &member_name, text, write)?;
    // 校验通过后再落盘工作稿（绝不在校验失败时覆盖已有 wk）。
    crate::fsx::write(saved, text.as_bytes())?;
    let out = game.at(ARCHIVE_OUT).join(arc.name());
    let (new_bytes, notes) = match built {
        Some((b, n)) => (b, n),
        None => {
            // 与原封包逐字节一致：若 archive\out 已存在且其中此成员与原版不同，则写回原版字节以撤销改动；否则不生成 out。
            let needs_revert = out.is_file()
                && Archive::open(&out, &game.keys.index)
                    .ok()
                    .and_then(|o| o.find(&member_name).and_then(|i| o.read(i).ok().map(|b| b != raw.as_slice())))
                    .unwrap_or(false);
            if !needs_revert {
                return Ok(trf!("{} 没有改动，不回封", "{} has no changes; not packed", arc.name()));
            }
            (raw, Vec::new())
        }
    };
    for note in &notes {
        task.warn(Cat::Note, note);
    }
    let by_name = HashMap::from([(member_name, new_bytes)]);
    crate::pak::repack_incremental(&arc.path, &out, &game.keys.index, &by_name, &HashSet::new(), &[])?;
    Ok(trf!("{} → {} · 换了 {}", "{} → {} · {} replaced", arc.name(), path(&out, &crate::cmd::bases(game)), vnab_core::log::items(1, "成员", "members")))
}

/// 命令参数：`head` 之后是封包，再是每个 `--only`；导出类带读取编码、导入类带写回编码，存档类带 `--thumb`，
/// 显式配置密钥时附加 `--index-key` 与 `--data-key`（未配置时不附加）。
fn args(head: &[&str], arcs: &[String], only: &[String], s: &EngineSettings) -> Vec<String> {
    let mut v: Vec<String> = head.iter().map(|x| (*x).to_owned()).collect();
    v.extend(arcs.iter().cloned());
    for o in only {
        v.extend(["--only".to_owned(), o.clone()]);
    }
    let (read, write) = (codepage_arg(s, SET_READ_ENCODING), codepage_arg(s, SET_WRITE_ENCODING));
    let mut add = |flag: &str, val: Option<&str>| {
        if let Some(val) = val {
            v.extend([flag.to_owned(), val.to_owned()]);
        }
    };
    match head {
        ["scr" | "msg" | "save", "export"] => add("--encoding", read),
        ["scr" | "save", "import"] => add("--encoding", write),
        ["msg", "import"] => {
            add("--read", read);
            add("--encoding", write);
        }
        _ => {}
    }
    v
}

/// 脚本是加密的源码（不是字节码）：导出的是解开、排好版的源码文本。
fn export_source() -> &'static str {
    tr!("导出脚本源码", "Export script source")
}

fn export_all_source() -> &'static str {
    tr!("导出全部脚本源码", "Export all script source")
}

/// 一个封包（或其中的一些成员）能做的：按封包的类别（`EAGLS.INI` 定的，引擎只这样用它）。`only` 空 = 整个封包。
/// 成员、虚拟文件夹只给导出；写回（回编、回注、导入 PNG、重新封包）是整个封包的事，只在封包上给。
fn archive_tools(arc: &OpenArchive, only: &[String], member: bool, s: &EngineSettings) -> Vec<Tool> {
    use crate::classes::Class;
    use crate::ini::Category;
    if arc.index.entries.is_empty() {
        return Vec::new();
    }
    let category = arc.category;
    let arcs = [arc.path.display().to_string()];
    let stem_name = stem(&arc.path);
    let whole = only.is_empty();
    let a = |head: &[&str]| args(head, &arcs, only, s);
    let mut out = Vec::new();
    // 成员的“导出原文件…”由界面给（另存为）；虚拟文件夹、封包解包到 archive\unpack（回封读的就是它）。
    let under = |d: Dir| format!("{}\\{stem_name}", d.note());
    if !member {
        out.push(Tool::new(words::unpack_all(), format!("→ {}", under(ARCHIVE_UNPACK)), a(&["pak", "extract"])).produces(Produces::Original));
    }
    let picked = |e: &crate::pak::Entry| whole || only.iter().any(|o| o.eq_ignore_ascii_case(&e.name));
    let pics = arc.index.entries.iter().filter(|e| picked(e)).any(|e| Class::of(category, &e.name).is_image());
    match category {
        Some(Category::Script) => {
            let title = if member { export_source() } else { export_all_source() };
            out.push(Tool::new(title, format!("→ {}", under(Text::Scr.txt())), a(&["scr", "export"])).produces(Produces::Text));
            let pairs = if member { words::export_pairs() } else { words::export_all_pairs() };
            out.push(Tool::new(pairs, format!("→ {}", under(Text::Msg.txt())), a(&["msg", "export"])).produces(Produces::Pairs));
            if whole {
                out.push(Tool::new(words::build_scripts(), words::into_archive_out(&under(Text::Scr.wk())), a(&["scr", "import"])).write());
                out.push(Tool::new(words::import_pairs(), words::into_archive_out(&under(Text::Msg.wk())), a(&["msg", "import"])).write());
            }
        }
        Some(Category::Cg) if pics && !member => {
            out.push(Tool::new(words::export_all_png(), format!("→ {}", under(PIC_PNG)), a(&["pic", "export"])).produces(Produces::Png));
            if whole {
                let convert = format!("{} → {}", under(PIC_FIX_FINISH), under(PIC_NEW));
                out.push(Tool::new(words::convert_png(), convert, a(&["pic", "convert"])).write());
                out.push(Tool::new(words::import_png(), words::into_archive_out(&under(PIC_NEW)), a(&["pic", "import"])).write());
            }
        }
        _ => {}
    }
    if whole {
        out.push(Tool::new(words::repack(), words::into_archive_out(&under(ARCHIVE_UNPACK)), a(&["pak", "pack"])).write());
    }
    out
}

/// 右键一项时的工具，目标就是这一项：封包是整个封包的；虚拟文件夹只处理它里面的成员（每个成员一个 `--only`）；
/// 脚本成员给导出源码 / 双行文本（`--only`），单图另存由 `export_actions` 提供；游戏目录里的存档只解开 / 压回这一个（`--only`）。
/// 只认游戏自己的封包（工作目录里回封出来的不给）。参数不带 `-g`（宿主补上）。
pub fn item_tools(g: &EaglsGame, item: &Item, settings: &EngineSettings) -> Vec<Tool> {
    if is_missing(item) {
        return Vec::new();
    }
    let own = |p: &Path| p.starts_with(&g.game.root) && !p.starts_with(&g.game.work);
    match &item.loc {
        Loc::Path(p) if archive::is_archive(p) && own(p) => g.open_archive(p).map(|a| archive_tools(&a, &[], false, settings)).unwrap_or_default(),
        Loc::Path(p) if ext_of(&game::file_name(p)) == "sav" && own(p) => {
            let name = game::file_name(p);
            let only = std::slice::from_ref(&name);
            vec![
                Tool::new(words::save_export(), format!("→ {}\\{name}", Text::Save.txt().note()), args(&["save", "export"], &[], only, settings))
                    .produces(Produces::Text),
                Tool::new(
                    words::save_import(),
                    format!("{}\\{name} → {}", Text::Save.wk().note(), SAVE_OUT.note()),
                    args(&["save", "import"], &[], only, settings),
                )
                .write(),
            ]
        }
        Loc::Path(_) => Vec::new(),
        Loc::Engine(_) => {
            if let Some(merged) = item.loc.engine::<crate::merged::MergedLoc>() {
                return merged_dir_tools(g, merged.dir.as_deref(), settings);
            }
            match item.loc.engine::<EaglsLoc>() {
                Some(EaglsLoc::Group { arc, node, .. }) if own(&arc.path) => {
                    let names: Vec<String> = node.all().iter().filter_map(|&i| arc.index.entries.get(i).map(|e| e.name.clone())).collect();
                    if names.is_empty() { Vec::new() } else { archive_tools(arc, &names, false, settings) }
                }
                Some(EaglsLoc::Entry { arc, index }) if own(&arc.path) => match arc.index.entries.get(*index) {
                    Some(e) => archive_tools(arc, std::slice::from_ref(&e.name), true, settings),
                    None => Vec::new(),
                },
                _ => Vec::new(),
            }
        }
    }
}

/// 虚拟路径视图下目录节点（`MergedLoc`）的工具：找出该虚拟目录下对应的游戏封包或存档，暴露与封包一致的导出 / 写回工具。
fn merged_dir_tools(g: &EaglsGame, dir: Option<&str>, settings: &EngineSettings) -> Vec<Tool> {
    use crate::classes::Class;
    use crate::ini::Category;
    let Some(dir) = dir.filter(|d| !d.is_empty()) else { return Vec::new() };
    let own = |p: &Path| p.starts_with(&g.game.root) && !p.starts_with(&g.game.work);
    let dir_low = dir.replace('/', "\\").to_lowercase();
    let arcs_in_dir: Vec<PathBuf> = g
        .game
        .archives()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| {
            own(p)
                && p.parent()
                    .and_then(|d| d.strip_prefix(&g.game.root).ok())
                    .is_some_and(|rel| rel.to_string_lossy().replace('/', "\\").to_lowercase() == dir_low)
        })
        .collect();
    if arcs_in_dir.len() == 1 {
        return g.open_archive(&arcs_in_dir[0]).map(|a| archive_tools(&a, &[], false, settings)).unwrap_or_default();
    }
    if arcs_in_dir.len() > 1 {
        let mut opened = Vec::new();
        for p in &arcs_in_dir {
            if let Ok(a) = g.open_archive(p)
                && !a.index.entries.is_empty()
            {
                opened.push(a);
            }
        }
        if opened.is_empty() {
            return Vec::new();
        }
        let arc_args: Vec<String> = opened.iter().map(|a| a.path.display().to_string()).collect();
        let a = |head: &[&str]| args(head, &arc_args, &[], settings);
        let mut out = vec![Tool::new(words::unpack_all(), words::into(ARCHIVE_UNPACK), a(&["pak", "extract"])).produces(Produces::Original)];
        let has_script = opened.iter().any(|arc| arc.category == Some(Category::Script));
        let has_pic =
            opened.iter().any(|arc| arc.category == Some(Category::Cg) && arc.index.entries.iter().any(|e| Class::of(Some(Category::Cg), &e.name).is_image()));
        if has_script {
            out.push(Tool::new(export_all_source(), words::into(Text::Scr.txt()), a(&["scr", "export"])).produces(Produces::Text));
            out.push(Tool::new(words::export_all_pairs(), words::into(Text::Msg.txt()), a(&["msg", "export"])).produces(Produces::Pairs));
            out.push(Tool::new(words::build_scripts(), words::into_archive_out(&Text::Scr.wk().note()), a(&["scr", "import"])).write());
            out.push(Tool::new(words::import_pairs(), words::into_archive_out(&Text::Msg.wk().note()), a(&["msg", "import"])).write());
        }
        if has_pic {
            out.push(Tool::new(words::export_all_png(), words::into(PIC_PNG), a(&["pic", "export"])).produces(Produces::Png));
            out.push(Tool::new(words::convert_png(), format!("{} → {}", PIC_FIX_FINISH.note(), PIC_NEW.note()), a(&["pic", "convert"])).write());
            out.push(Tool::new(words::import_png(), words::into_archive_out(&PIC_NEW.note()), a(&["pic", "import"])).write());
        }
        out.push(Tool::new(words::repack(), words::into_archive_out(&ARCHIVE_UNPACK.note()), a(&["pak", "pack"])).write());
        return out;
    }
    let disk_dir = g.game.root.join(dir);
    let has_sav = std::fs::read_dir(&disk_dir).ok().into_iter().flatten().flatten().any(|e| e.path().is_file() && ext_of(&game::file_name(&e.path())) == "sav");
    if has_sav {
        return vec![
            Tool::new(words::save_export_all(), words::into(Text::Save.txt()), args(&["save", "export"], &[], &[], settings)).produces(Produces::Text),
            Tool::new(words::save_import_all(), format!("{} → {}", Text::Save.wk().note(), SAVE_OUT.note()), args(&["save", "import"], &[], &[], settings))
                .write(),
        ];
    }
    Vec::new()
}

/// 工具菜单（顶栏“工具 ▾”）：整个游戏的，和每个封包的（同右键封包时的那些）。输出都在工作目录里，编码按设置加上。
pub fn tools(game: &game::Game, settings: &EngineSettings) -> Vec<Tool> {
    tools_with(game, settings, |idx| OpenArchive::open(idx, game.keys.clone(), &game.root, game.category_of(idx), false).map(Arc::new))
}

fn tools_with(game: &game::Game, settings: &EngineSettings, open: impl Fn(&Path) -> Result<Arc<OpenArchive>>) -> Vec<Tool> {
    let whole = tr!("整个游戏", "Whole game");
    let a = |head: &[&str]| args(head, &[], &[], settings);
    let t = |title: &str, note: &str, head: &[&str]| Tool::new(title, note, a(head)).group(whole);
    let mut out = vec![
        t(words::unpack_all(), &words::into(ARCHIVE_UNPACK), &["pak", "extract"]).produces(Produces::Original),
        t(export_all_source(), &words::into(Text::Scr.txt()), &["scr", "export"]).produces(Produces::Text),
        t(words::export_all_pairs(), &words::into(Text::Msg.txt()), &["msg", "export"]).produces(Produces::Pairs),
        t(words::export_all_png(), &words::into(PIC_PNG), &["pic", "export"]).produces(Produces::Png),
        t(words::save_export_all(), &words::into(Text::Save.txt()), &["save", "export"]).produces(Produces::Text),
        t(words::build_scripts(), &words::into_archive_out(&Text::Scr.wk().note()), &["scr", "import"]).write(),
        t(words::import_pairs(), &words::into_archive_out(&Text::Msg.wk().note()), &["msg", "import"]).write(),
        t(words::convert_png(), &format!("{} → {}", PIC_FIX_FINISH.note(), PIC_NEW.note()), &["pic", "convert"]).write(),
        t(words::import_png(), &words::into_archive_out(&PIC_NEW.note()), &["pic", "import"]).write(),
        t(words::repack(), &words::into_archive_out(&ARCHIVE_UNPACK.note()), &["pak", "pack"]).write(),
        t(words::save_import_all(), &format!("{} → {}", Text::Save.wk().note(), SAVE_OUT.note()), &["save", "import"]).write(),
        t(words::gallery_list(), "", &["pic", "gallery"]).info(),
        t(words::game_info(), "", &["info"]).info(),
    ];
    match game.archives() {
        Ok(list) => {
            for idx in list {
                let group = idx.strip_prefix(&game.root).unwrap_or(&idx).display().to_string();
                match open(&idx) {
                    Ok(arc) => out.extend(archive_tools(&arc, &[], false, settings).into_iter().map(|t| t.group(group.clone()))),
                    Err(e) => out.push(Tool::new(words::game_info(), format!("{e:#}"), a(&["info"])).group(group).info()),
                }
            }
        }
        Err(e) => out.push(Tool::new(words::game_info(), format!("{e:#}"), a(&["info"])).group(tr!("封包", "Archives")).info()),
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::crypt::Keys;
    use crate::gr;
    use crate::pak::{self, Layout};
    use crate::script::Script;
    use vnab_core::browse::Body;

    /// 测试用的脚本：一个标签、一行调用、一行台词。
    pub fn sample_script() -> Vec<u8> {
        let body = b"$start\n52(\"_GRPName\",\"black\")\r\n&1\"\x82\xa0\"\r\n".to_vec();
        Script { body, tail: [0, 0x3A], labels: None }.build(&Keys::default().data).unwrap()
    }

    /// 测试用的 GR：2×2 的 32 位图。
    pub fn sample_gr() -> Vec<u8> {
        let px = gr::Pixels { width: 2, height: 2, rgba: vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 9, 9, 9, 255], bits: 32 };
        gr::encode(&gr::new_bmp(&px, &[]), &Keys::default().data, 0x14).unwrap()
    }

    /// 在临时目录里建一个“游戏”：`Script\SC.idx/.pak`、`CG\PIC.idx/.pak`、exe、EAGLS.INI。
    pub fn make_game(tag: &str) -> crate::samples::TempDir {
        let t = crate::samples::TempDir::new(tag);
        let dir = &t.0;
        let key = Keys::default().index;
        let scripts = vec![("a01.dat".to_owned(), sample_script())];
        pak::create(&scripts, Layout::Long, 10000, 7, &dir.join("Script").join("SC.idx"), &key).unwrap();
        pak::create(
            &[("pic.gr".to_owned(), sample_gr()), ("note.bin".to_owned(), vec![1, 2, 3])],
            Layout::Long,
            10000,
            9,
            &dir.join("CG").join("PIC.idx"),
            &key,
        )
        .unwrap();
        // 引擎 exe：识别和取密钥用的字节。
        std::fs::write(dir.join("game.exe"), crate::exe::fake(0xA0, false)).unwrap();
        std::fs::write(
            dir.join("EAGLS.INI"),
            b"[WindowState]\r\n\r\nWindowTitle=\x83\x65\x83\x58\x83\x67\r\nScreenXsize=800 ; w\r\n[SystemState]\r\nScriptClassName=SC\r\nCGClassName=PIC\r\n",
        )
        .unwrap();
        t
    }

    /// 菜单提问：封包列表（参数是 .idx 路径，显示相对路径去扩展名）；带提问的菜单项按各种回答补上参数后都是能跑的命令。
    #[test]
    fn menu_asks_make_real_commands() {
        use vnab_core::engine::{Ask, Engine as _};
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let t = make_game("menu-asks");
        let dir = &t.0;
        let g = EaglsGame::open(dir).unwrap();
        let choices = g.menu_choices(crate::cmd::CHOICE_ARCHIVES, &g.work()).unwrap();
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(
            choices,
            [
                (dir.join("CG").join("PIC.idx").display().to_string(), format!("CG{sep}PIC")),
                (dir.join("Script").join("SC.idx").display().to_string(), format!("Script{sep}SC"))
            ]
        );
        assert!(g.menu_choices("nothing", &g.work()).is_err());
        let entries = crate::engine::EaglsEngine.menu();
        let asking: Vec<_> = entries.iter().filter(|e| !e.asks.is_empty()).collect();
        assert_eq!(asking.iter().map(|e| e.args.join(" ")).collect::<Vec<_>>(), ["pak list", "pak extract"]);
        for e in asking {
            // 每种回答：选一个；多选时还有“全部”（不加参数）和选两个。
            let mut answers: Vec<Vec<String>> = vec![vec![choices[1].0.clone()]];
            for a in &e.asks {
                let Ask::Pick { source, multi, flag, .. } = a else { panic!("{:?}", e.args) };
                assert_eq!(source, crate::cmd::CHOICE_ARCHIVES);
                assert!(flag.is_none());
                if *multi {
                    answers.push(Vec::new());
                    answers.push(choices.iter().map(|c| c.0.clone()).collect());
                }
            }
            for extra in answers {
                let mut args = vec!["-g".to_owned(), dir.display().to_string()];
                args.extend(e.args.iter().cloned());
                args.extend(extra);
                crate::cmd::run(&args, &Task::silent()).unwrap_or_else(|err| panic!("{args:?}: {err:#}"));
            }
        }
        let unpack = ARCHIVE_UNPACK.under(&dir.join("workplace"));
        assert!(unpack.join("SC").join("a01.dat").is_file());
        assert!(unpack.join("PIC").join("pic.gr").is_file());
    }

    /// 无声影片的配乐方案：脚本里放影片时循环着的声音，每种配法一项，出现多的在前；
    /// 选中时才解码（这里声音文件是假的，解不出来就报错）。脚本里没放过的影片没有方案。
    #[test]
    fn movie_scores_list_variants() {
        let t = make_game("movie-scores");
        let dir = &t.0;
        let keys = Keys::default();
        let mk = |body: &[u8]| Script { body: body.to_vec(), tail: [0, 0x3A], labels: None }.build(&keys.data).unwrap();
        // 两个脚本配 bgm01，一个配 se02（通道 3）；放一遍的（方式 0）不算。
        let a = mk(b"$a\r\n100(\"bgm01\",1,0,0,0)\r\n61(0,\"op.mpg\",0,0,0,0,0)\r\n62(0,1,0)\r\n");
        let b = mk(b"$b\r\n100(\"bgm01\",1,0,0,0)\r\n100(\"x\",0,2,0,0)\r\n61(0,\"op.mpg\",0,0,0,0,0)\r\n62(0,1,0)\r\n");
        let c = mk(b"$c\r\n100(\"se02\",1,3,0,0)\r\n61(0,\"op.mpg\",0,0,0,0,0)\r\n62(0,1,0)\r\n");
        pak::create(&[("a.dat".into(), a), ("b.dat".into(), b), ("c.dat".into(), c)], Layout::Long, 10000, 7, &dir.join("Script").join("SC.idx"), &keys.index)
            .unwrap();
        std::fs::create_dir_all(dir.join("Wave")).unwrap();
        std::fs::write(dir.join("Wave").join("bgm01.ogg"), b"OggS not really").unwrap();
        let g = EaglsGame::open(dir).unwrap();
        let (scores, notes) = g.movie_scores("OP.MPG", None, &Task::silent()).unwrap();
        assert_eq!(scores.len(), 2);
        assert!(scores[0].label.contains("bgm01") && scores[1].label.contains("se02"), "{:?}", scores);
        assert_eq!(scores[0].places, ["a.dat", "b.dat"]);
        assert_eq!(scores[1].places, ["c.dat"]);
        assert!(scores.iter().all(|s| s.looping) && !notes.is_empty());
        assert!((scores[1].audio)().is_err(), "se02 游戏里没有");
        assert!(g.movie_scores("other.mpg", None, &Task::silent()).unwrap().0.is_empty());
    }

    /// 右键工具，目标就是这一项：封包给整个封包的（导出、写回各一次），脚本成员给“导出脚本源码 / 双行文本”（`--only`），
    /// 图片成员给 PNG，别的成员什么都不给（导出原文件由界面给）；存档只处理这一个；菜单的规矩（不重复、不带名字、写回标危险）。
    /// `--only` 真的只处理那一个成员；游戏分析有密钥、封包这些行。
    #[test]
    fn item_tools_and_analysis() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let t = make_game("item-tools");
        let dir = &t.0;
        pak::create(&[], Layout::Long, 10000, 7, &dir.join("Script").join("EMPTY.idx"), &Keys::default().index).unwrap();
        let g = EaglsGame::open(dir).unwrap();
        let mut s = EngineSettings::new();
        s.insert(SET_READ_ENCODING.into(), "cp932".into());
        let idx = dir.join("Script").join("SC.idx");
        let arc_item = g.children(&Loc::Path(dir.join("Script")), &s).unwrap().into_iter().find(|i| i.name == "SC.idx").unwrap();
        let tools = g.item_tools(&arc_item, &s);
        let heads = |t: &[Tool]| t.iter().map(|t| t.args[..2].join(" ")).collect::<Vec<_>>();
        assert_eq!(heads(&tools), ["pak extract", "scr export", "msg export", "scr import", "msg import", "pak pack"]);
        assert!(tools.iter().all(|t| t.args.contains(&idx.display().to_string()) && !t.args.contains(&"-g".to_owned())));
        assert!(tools.iter().all(|t| t.danger == (t.args[1] == "import" || t.args[1] == "pack")));
        let members = g.children(&arc_item.loc, &s).unwrap();
        assert_eq!(members[0].tag.media, Media::Script);
        let script_tools = g.item_tools(&members[0], &s);
        assert_eq!(heads(&script_tools), ["scr export", "msg export"]);
        assert_eq!(script_tools[0].args[2..], [idx.display().to_string(), "--only".into(), "a01.dat".into(), "--encoding".into(), "cp932".into()]);
        let pic_arc = g.children(&Loc::Path(dir.join("CG")), &s).unwrap().into_iter().find(|i| i.kind == ItemKind::Archive).unwrap();
        assert_eq!(heads(&g.item_tools(&pic_arc, &s)), ["pak extract", "pic export", "pic convert", "pic import", "pak pack"]);
        let pics = g.children(&pic_arc.loc, &s).unwrap();
        assert_eq!((pics[0].tag.media, pics[1].tag.media), (Media::Image, Media::Binary));
        // 单张图片成员不再暴露冲突的 `pic export` 工具（由 `export_actions` 的 Canonical PNG 另存负责）。
        assert!(g.item_tools(&pics[0], &s).is_empty());
        assert_eq!(g.export_actions(&pics[0], &s).iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), [action_id::EXPORT_EDITABLE, action_id::EXPORT_RAW]);
        // 图片封包里不是 .gr / .bmp 的成员：没有工具、不暴露 Raw 导出。
        assert!(g.item_tools(&pics[1], &s).is_empty());
        assert!(g.export_actions(&pics[1], &s).is_empty());
        // 存档：只处理这一个。
        std::fs::create_dir_all(dir.join("Save")).unwrap();
        std::fs::write(dir.join("Save").join("GlobalSave.sav"), b"x").unwrap();
        let sav = g.children(&Loc::Path(dir.join("Save")), &s).unwrap().remove(0);
        let save_tools = g.item_tools(&sav, &s);
        assert_eq!(
            save_tools.iter().map(|t| t.args.join(" ")).collect::<Vec<_>>(),
            ["save export --only GlobalSave.sav --encoding cp932", "save import --only GlobalSave.sav"]
        );
        // 三通道中英双语契约：每类对象都过一遍。
        for item in [&arc_item, &members[0], &pic_arc, &pics[0], &pics[1], &sav] {
            vnab_core::browse::check_item_menu_bilingual(item, || (g.item_tools(item, &s), g.export_actions(item, &s), g.import_actions(item, &s))).unwrap();
        }
        // 游戏目录里别的文件（exe、ini）：没有工具。
        assert!(g.children(&Loc::Path(dir.clone()), &s).unwrap().iter().filter(|i| i.kind == ItemKind::File).all(|i| g.item_tools(i, &s).is_empty()));
        // 空封包：什么都不给。
        let empty = Item {
            name: "EMPTY.idx".into(),
            kind: ItemKind::Archive,
            size: 0,
            count: None,
            time: 0,
            loc: Loc::Path(dir.join("Script").join("EMPTY.idx")),
            tag: Tag::default(),
        };
        assert!(g.item_tools(&empty, &s).is_empty());
        // 跑封包上的“导出全部 PNG”：写出图成员。
        let mut args = vec!["-g".to_owned(), dir.display().to_string()];
        args.extend(g.item_tools(&pic_arc, &s).into_iter().find(|t| t.args[..2] == ["pic", "export"]).unwrap().args);
        crate::cmd::run(&args, &Task::silent()).unwrap();
        assert!(PIC_PNG.under(&dir.join("workplace")).join("PIC").join("pic.gr.png").is_file());
        // 工具菜单：整个游戏的 + 每个封包的；写回都标危险。
        let all = g.tools(&s);
        assert!(
            all.iter().all(|t| t.danger == (t.section == vnab_core::browse::Section::Write))
                && all.iter().any(|t| t.group == "Script\\SC.idx" || t.group == "Script/SC.idx")
        );
        let (meta, group) = vnab_core::log::overview::parse("EAGLS", g.analyze());
        assert!(meta.badge.as_deref().is_some_and(|b| b.starts_with("EAGLS")), "{meta:?}");
        assert!(meta.title.as_deref().is_some_and(|t| t.starts_with("EAGLS")), "{meta:?}");
        assert!(meta.summary.is_some() && meta.tip.is_some(), "{meta:?}");
        assert!(
            group.body.iter().any(|r| matches!(r, vnab_core::log::Record::Pairs(p) if p.rows.iter().all(|row| row.key != "概览" && row.key != "Overview"))),
            "{group:?}"
        );
        assert!(group.body.iter().any(|r| matches!(r, vnab_core::log::Record::Table(t) if t.rows.iter().any(|row| row[0].contains("SC.idx")))), "{group:?}");
    }

    /// 虚拟路径开着：游戏目录列出合并之后的资源目录 + 根目录正常磁盘文件/目录（不屏蔽 exe/ini 等）。关着是普通的目录。
    #[test]
    fn virtual_paths() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let t = make_game("vfs");
        let dir = &t.0;
        let g = EaglsGame::open(dir).unwrap();
        let mut on = EngineSettings::new();
        on.insert(vnab_core::browse::VIRTUAL_PATHS.into(), true.into());
        let root = g.children(&Loc::Path(dir.clone()), &on).unwrap();
        let shown: Vec<(&str, ItemKind)> = root.iter().map(|i| (i.name.as_str(), i.kind)).collect();
        assert_eq!(shown, [("CG", ItemKind::Group), ("Script", ItemKind::Group), ("EAGLS.INI", ItemKind::File), ("game.exe", ItemKind::File)]);
        assert!(matches!(&root[2].loc, Loc::Path(p) if p.ends_with("EAGLS.INI")));
        assert_eq!(root[3].tag.media, Media::Binary);
        let scripts = g.children(&root[1].loc, &on).unwrap();
        assert!(scripts.iter().any(|i| i.name == "a01.dat" && i.tag.origin.is_none() && i.tag.media == Media::Script));
        // 关着：普通目录，没有虚拟的那一项。
        let off = g.children(&Loc::Path(dir.clone()), &EngineSettings::new()).unwrap();
        assert!(off.iter().all(|i| i.kind != ItemKind::Group) && off.iter().any(|i| i.name == "game.exe" && i.tag.media == Media::Binary));

        // 虚拟路径开启时进入磁盘子目录（非 workplace）：跳过已合并的 .idx/.pak，保留同目录内的散文件；关闭或 workplace 下仍正常列出。
        let sub = dir.join("Script");
        std::fs::write(sub.join("readme.txt"), b"note").unwrap();
        let sub_vp = g.children(&Loc::Path(sub.clone()), &on).unwrap();
        let sub_vp_names: Vec<&str> = sub_vp.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(sub_vp_names, ["readme.txt"], "merged SC.idx/SC.pak should be skipped in subdir when virtual_paths is on");
        let sub_off = g.children(&Loc::Path(sub), &EngineSettings::new()).unwrap();
        let sub_off_names: Vec<&str> = sub_off.iter().map(|i| i.name.as_str()).collect();
        assert!(sub_off_names.contains(&"SC.idx") && sub_off_names.contains(&"readme.txt"), "{sub_off_names:?}");
        let work_out = vnab_core::workplace::ARCHIVE_OUT.under(&vnab_core::workplace::default_for(dir));
        std::fs::create_dir_all(&work_out).unwrap();
        std::fs::copy(dir.join("Script").join("SC.idx"), work_out.join("SC.idx")).unwrap();
        std::fs::copy(dir.join("Script").join("SC.pak"), work_out.join("SC.pak")).unwrap();
        let work_items = g.children(&Loc::Path(work_out), &on).unwrap();
        assert!(work_items.iter().any(|i| i.name == "SC.idx"), "workplace subdir must not skip archives");
    }

    #[test]
    fn lists_pairs_and_previews_members() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let t = make_game("browse");
        let dir = &t.0;
        let sub = dir.join("Script");
        // 没有配对的 .pak / .idx 是普通文件。
        std::fs::write(sub.join("lonely.pak"), b"x").unwrap();
        std::fs::write(sub.join("orphan.idx"), b"y").unwrap();
        std::fs::write(dir.join("raw.bin"), [0u8, 1, 2, 3, 0xFF, 0xFE, 0, 0]).unwrap();
        let g = EaglsGame::open(dir).unwrap();
        let s = EngineSettings::new();
        let items = g.children(&Loc::Path(sub.clone()), &s).unwrap();
        let shown: Vec<(&str, ItemKind)> = items.iter().map(|i| (i.name.as_str(), i.kind)).collect();
        assert_eq!(shown, [("lonely.pak", ItemKind::File), ("orphan.idx", ItemKind::File), ("SC.idx", ItemKind::Archive)]);
        assert_eq!(items[2].size, std::fs::metadata(sub.join("SC.pak")).unwrap().len());
        assert!(g.is_archive(&sub.join("SC.idx")) && !g.is_archive(&sub.join("orphan.idx")));

        let members = g.children(&items[2].loc, &s).unwrap();
        assert_eq!(members.iter().map(|m| (m.name.as_str(), m.size)).collect::<Vec<_>>(), [("a01.dat", sample_script().len() as u64)]);

        let task = Task::silent();
        let c = g.load(&members[0].loc, &s, &task).unwrap();
        let Body::Text { lines, table, tree, .. } = &c.body else { panic!("脚本应当是文本") };
        // 脚本文本默认是排过版的（`.layout 1`，一句一行、逗号后面有空格），前面三行说明。
        assert_eq!(&lines[3..6], [".encoding cp932", ".layout 1", ".seed 3A"]);
        assert!(lines.iter().any(|l| l.starts_with("set_string(\"_GRPName\", \"black\")")), "{lines:?}");
        assert!(table.is_some() && tree.is_some());
        let edit = c.edit.as_ref().unwrap();
        assert_eq!(edit.saved, Text::Scr.wk().under(&dir.join("workplace")).join("SC").join("a01.dat.txt"));
        // 文本读回与原成员逐字节相同。
        let original_text = lines.join("\r\n");
        let (back, _) = Script::from_text(&original_text).unwrap();
        assert_eq!(back.build(&Keys::default().data).unwrap(), sample_script());

        // 读取编码指定成别的：按它解。
        let mut gbk = EngineSettings::new();
        gbk.insert(SET_READ_ENCODING.into(), "gbk".into());
        let c2 = g.load(&members[0].loc, &gbk, &task).unwrap();
        let Body::Text { lines, .. } = &c2.body else { panic!() };
        assert_eq!(lines[3], ".encoding gbk");

        // 改一行台词，写回编码 gbk：存进 scr\wk，archive\out 里的封包换了这个成员，另一个成员原样，游戏目录没动。
        let text = original_text;
        let out_idx = ARCHIVE_OUT.under(&dir.join("workplace")).join("SC.idx");
        let r = g.rebuild(edit, &text, &s, &task).unwrap();
        assert!(!out_idx.exists(), "{r}");
        let changed = text.replace("あ", "好");
        let mut w = EngineSettings::new();
        w.insert(SET_WRITE_ENCODING.into(), "gbk".into());
        g.rebuild(edit, &changed, &w, &task).unwrap();
        assert!(std::fs::read_to_string(&edit.saved).unwrap().contains("好"));
        let out = Archive::open(&out_idx, &Keys::default().index).unwrap();
        let new = Script::parse(out.read(0).unwrap(), &Keys::default().data).unwrap();
        assert!(new.body.ends_with(b"&1\"\xba\xc3\"\r\n"), "{:?}", new.body);
        drop(out);

        // 图片成员扩展名是 .x，照样认成 GR。
        let pics = g.children(&Loc::Path(dir.join("CG").join("PIC.idx")), &s).unwrap();
        let c = g.load(&pics[0].loc, &s, &task).unwrap();
        let Body::Image(f) = &c.body else { panic!("GR 应当是图片") };
        assert_eq!((f[0].width, f[0].height, &f[0].pixels[..4]), (2, 2, &[255u8, 0, 0, 255][..]));

        // ini 按内容认出来（cp932），按节折成树；游戏目录里的文件只读。
        let c = g.load(&Loc::Path(dir.join("EAGLS.INI")), &s, &task).unwrap();
        let Body::Text { table, tree, .. } = &c.body else { panic!() };
        let tb = table.as_ref().unwrap();
        assert!(tb.kind == vnab_core::browse::TableKind::Kv && tree.is_some() && c.edit.is_none() && c.info.contains("cp932"), "{}", c.info);
        let rows: Vec<String> = tb.rows.iter().map(|r| [r.label.as_str(), &r.op, &r.args, &r.comment].join("|")).collect();
        assert_eq!(rows, ["[WindowState]|||", "|WindowTitle|テスト|", "|ScreenXsize|800|w", "[SystemState]|||", "|ScriptClassName|SC|", "|CGClassName|PIC|"]);
        // 二进制：十六进制。
        let c = g.load(&Loc::Path(dir.join("raw.bin")), &s, &task).unwrap();
        let Body::Text { lines, table, .. } = &c.body else { panic!() };
        assert!(table.is_none() && lines[0].starts_with("00000000  00 01 02 03 FF FE 00 00"), "{}", lines[0]);

        // 工具：整个游戏的和每个封包的，都是真命令。
        let tools = g.tools(&w);
        assert!(tools.iter().any(|t| t.args == ["scr", "import", "--encoding", "gbk"]));
        // 任何编码名都行（代码页号、WHATWG 标签），命令行上写规范名；认不出的不传。
        let mut alias = EngineSettings::new();
        alias.insert(SET_READ_ENCODING.into(), "koi8_r".into());
        alias.insert(SET_WRITE_ENCODING.into(), "1252".into());
        let tools = g.tools(&alias);
        assert!(tools.iter().any(|t| t.args == ["scr", "import", "--encoding", "1252"]));
        assert!(tools.iter().any(|t| t.args == ["msg", "import", "--read", "koi8_r", "--encoding", "1252"]));
        alias.insert(SET_WRITE_ENCODING.into(), "nope".into());
        assert!(g.tools(&alias).iter().any(|t| t.args == ["scr", "import", "--encoding", "nope"]));
        alias.insert(SET_READ_ENCODING.into(), "nope".into());
        assert!(g.load(&members[0].loc, &alias, &task).is_err(), "无法识别的读取编码报错");
        assert!(tools.iter().any(|t| t.args.first().is_some_and(|a| a == "pak") && t.group.contains("SC.idx")));
        drop((members, pics, items));
    }

    /// 预览优先读已有 wk 且不覆盖；保存先校验再写 wk，校验失败不覆盖已有 wk。
    #[test]
    fn preview_reads_wk_and_rebuild_validates_before_writing_wk() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let t = make_game("wk-preview-rebuild");
        let dir = &t.0;
        let g = EaglsGame::open(dir).unwrap();
        let s = EngineSettings::new();
        let task = Task::silent();
        let members = g.children(&Loc::Path(dir.join("Script").join("SC.idx")), &s).unwrap();
        let c0 = g.load(&members[0].loc, &s, &task).unwrap();
        let Body::Text { lines, .. } = &c0.body else { panic!() };
        let edit = c0.edit.clone().unwrap();
        let wk_text = lines.join("\n").replace("black", "blue");
        crate::fsx::write(&edit.saved, wk_text.as_bytes()).unwrap();
        // 再次预览直接读工作稿并标注来源。
        let c1 = g.load(&members[0].loc, &s, &task).unwrap();
        let Body::Text { lines: shown, .. } = &c1.body else { panic!() };
        assert!(shown.iter().any(|l| l.contains("blue")));
        assert!(c1.notes.iter().any(|n| n.contains("a01.dat.txt")));
        // 保存坏脚本时校验失败且绝不覆盖已有 wk。
        assert!(g.rebuild(&edit, "broken script without header\n", &s, &task).is_err());
        assert_eq!(std::fs::read_to_string(&edit.saved).unwrap(), wk_text);
    }

    /// 存档 GUI 预览 + state.toml 行内编辑 + 缩略图导出/替换累积 + MergedLoc 右键工具 + ABI 9 自由编辑动作。
    #[test]
    fn save_preview_edit_thumb_merged_tools_and_abi9_actions() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let t = make_game("eagls-abi9");
        let dir = &t.0;
        let keys = Keys::default();
        // 1) 构造 0xE4D90 核实过结构的存档槽（含 1 个整型变量 _flag=7 和 128×96 缩略图）。
        let mut block = vec![0u8; 0xE4D90];
        let var_at = 0x18usize;
        block[var_at] = 1;
        block[var_at + 1..var_at + 6].copy_from_slice(b"_flag");
        block[var_at + 0x44..var_at + 0x48].copy_from_slice(&7i32.to_le_bytes());
        let thumb = crate::save::Thumb::known(block.len()).unwrap();
        let orig_thumb_rgba: Vec<u8> = (0..(thumb.width * thumb.height)).flat_map(|_| [10u8, 20, 30, 255]).collect();
        thumb.put(&mut block, &orig_thumb_rgba).unwrap();
        let mut header = crate::save::TEXT.to_vec();
        header.resize(crate::save::HEADER, 0);
        let sav_bytes = crate::save::Save {
            header,
            blocks: vec![crate::save::Block::new(block.clone()), crate::save::Block::new(vec![0u8; 0xE4D90])],
            seed: 0x2A,
            tail: Vec::new(),
        }
        .build(&keys.index)
        .unwrap();
        let sav_path = dir.join("Save").join("Save001.sav");
        crate::fsx::write(&sav_path, &sav_bytes).unwrap();
        // 另放一个声音封包以验证 import_audio。
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&40u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&22050u32.to_le_bytes());
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&4u32.to_le_bytes());
        wav.extend_from_slice(&[0u8, 0, 10, 0]);
        pak::create(&[("se01.wav".into(), wav.clone())], Layout::Long, 10000, 11, &dir.join("Wave").join("WAVE.idx"), &keys.index).unwrap();
        let mut ini = std::fs::read(dir.join("EAGLS.INI")).unwrap();
        ini.extend_from_slice(b"WaveClassName=WAVE\r\n");
        std::fs::write(dir.join("EAGLS.INI"), ini).unwrap();

        let g = EaglsGame::open(dir).unwrap();
        let task = Task::silent();
        let mut s = EngineSettings::new();
        s.insert(SET_READ_ENCODING.into(), "cp932".into());

        // 2) 存档预览：识别为 Data，解析出 state.toml + KV 表 + 树 + Edit。
        let sav_item = g.children(&Loc::Path(dir.join("Save")), &s).unwrap().into_iter().find(|i| i.name == "Save001.sav").unwrap();
        assert_eq!(sav_item.tag.media, Media::Data);
        let c = g.load(&sav_item.loc, &s, &task).unwrap();
        let Body::Text { lines, table, tree, .. } = &c.body else { panic!("存档应当预览为 state.toml") };
        assert!(table.as_ref().is_some_and(|tb| tb.kind == vnab_core::browse::TableKind::Kv) && tree.is_some());
        let edit = c.edit.clone().unwrap();
        let edited_toml = lines.join("\n").replace("[7]", "[99]");
        g.rebuild(&edit, &edited_toml, &s, &task).unwrap();
        // 再次预览优先读 save\wk\Save001.sav\state.toml。
        let c_wk = g.load(&sav_item.loc, &s, &task).unwrap();
        let Body::Text { lines: wk_lines, .. } = &c_wk.body else { panic!() };
        assert!(wk_lines.iter().any(|l| l.contains("[99]")));
        assert!(c_wk.notes.iter().any(|n| n.contains("state.toml")));

        // 3) 存档缩略图 ABI 11 导出/替换，且保留之前的 _flag=99 修改（增量累积）。
        let sav_exp = g.export_actions(&sav_item, &s);
        assert!(
            sav_exp.iter().any(|a| a.id == action_id::EXPORT_EDITABLE)
                && sav_exp.iter().any(|a| a.id == action_id::EXPORT_THUMBNAIL)
                && sav_exp.iter().any(|a| a.id == action_id::EXPORT_RAW)
        );
        let thumb_out = dir.join("workplace").join("thumb_export.png");
        g.export_item(&sav_item.loc, action_id::EXPORT_THUMBNAIL, &thumb_out, &s, &task).unwrap();
        let (mut new_thumb_rgba, tw, th) = crate::png::decode(&crate::fsx::read(&thumb_out).unwrap()).unwrap();
        assert_eq!((tw, th), (128, 96));
        new_thumb_rgba[..4].copy_from_slice(&[200, 150, 100, 255]);
        let thumb_in = dir.join("workplace").join("thumb_new.png");
        crate::fsx::write(&thumb_in, &crate::png::encode(&new_thumb_rgba, tw, th).unwrap()).unwrap();
        let sav_imp = g.import_actions(&sav_item, &s);
        assert!(sav_imp.iter().any(|a| a.id == action_id::REPLACE_THUMBNAIL) && sav_imp.iter().any(|a| a.id == action_id::REPLACE_RAW));
        g.import_item(&sav_item.loc, action_id::REPLACE_THUMBNAIL, Some(&thumb_in), &s, &task).unwrap();
        let out_sav = SAVE_OUT.under(&dir.join("workplace")).join("Save001.sav");
        let parsed = crate::save::Save::parse(&crate::fsx::read(&out_sav).unwrap(), &keys.index, crate::save::Kind::Slot).unwrap();
        assert_eq!(i32::from_le_bytes(parsed.blocks[0].data[var_at + 0x44..var_at + 0x48].try_into().unwrap()), 99);
        assert_eq!(&thumb.rgba(&parsed.blocks[0].data).unwrap()[..4], &[200, 150, 100, 255]);

        // 4) MergedLoc 虚拟目录右键工具。
        let mut vfs_s = s.clone();
        vfs_s.insert(vnab_core::browse::VIRTUAL_PATHS.into(), true.into());
        let vroot = g.children(&Loc::Path(dir.clone()), &vfs_s).unwrap();
        for group in vroot.iter().filter(|i| i.kind == ItemKind::Group) {
            let mtools = g.item_tools(group, &vfs_s);
            assert!(!mtools.is_empty(), "虚拟目录 {} 应当暴露工具", group.name);
            vnab_core::browse::check_item_menu_bilingual(group, || {
                (g.item_tools(group, &vfs_s), g.export_actions(group, &vfs_s), g.import_actions(group, &vfs_s))
            })
            .unwrap();
        }

        // 5) ABI 11 封包自由编辑：replace_image（改尺寸 3×2）+ add_member + delete_member + import_audio + write_item 增量累积。
        let pic_idx = dir.join("CG").join("PIC.idx");
        let pic_arc_item = g.children(&Loc::Path(dir.join("CG")), &s).unwrap().into_iter().find(|i| i.kind == ItemKind::Archive).unwrap();
        assert!(g.import_actions(&pic_arc_item, &s).iter().any(|a| a.id == action_id::ADD_MEMBER));
        let pic_members = g.children(&pic_arc_item.loc, &s).unwrap();
        let pic_item = pic_members.iter().find(|i| i.name == "pic.gr").unwrap();
        let note_item = pic_members.iter().find(|i| i.name == "note.bin").unwrap();
        assert!(g.export_actions(pic_item, &s).iter().any(|a| a.id == action_id::EXPORT_EDITABLE));
        let exp_png = dir.join("workplace").join("pic_export.png");
        g.export_item(&pic_item.loc, action_id::EXPORT_EDITABLE, &exp_png, &s, &task).unwrap();
        assert_eq!(crate::png::decode(&crate::fsx::read(&exp_png).unwrap()).unwrap().1, 2);

        let resized_png = dir.join("workplace").join("pic_3x2.png");
        let resized_rgba: Vec<u8> = (0..6).flat_map(|i| [i * 30, 50, 100, 255]).collect();
        crate::fsx::write(&resized_png, &crate::png::encode(&resized_rgba, 3, 2).unwrap()).unwrap();
        g.import_item(&pic_item.loc, action_id::REPLACE_IMAGE, Some(&resized_png), &s, &task).unwrap();

        let add_file = dir.join("workplace").join("extra.bin");
        crate::fsx::write(&add_file, b"HELLO").unwrap();
        g.import_item(&pic_arc_item.loc, action_id::ADD_MEMBER, Some(&add_file), &s, &task).unwrap();
        g.import_item(&note_item.loc, action_id::DELETE_MEMBER, None, &s, &task).unwrap();

        let out_pic = Archive::open(&ARCHIVE_OUT.under(&dir.join("workplace")).join("PIC.idx"), &keys.index).unwrap();
        assert!(out_pic.find("note.bin").is_none(), "delete_member 生效");
        assert_eq!(out_pic.read(out_pic.find("extra.bin").unwrap()).unwrap(), b"HELLO");
        let px = crate::images::format_pixels(out_pic.read(out_pic.find("pic.gr").unwrap()).unwrap(), crate::images::PicFormat::Gr, &keys.data).unwrap();
        assert_eq!((px.width, px.height), (3, 2));
        drop(out_pic);

        let wave_members = g.children(&Loc::Path(dir.join("Wave").join("WAVE.idx")), &s).unwrap();
        let se_item = &wave_members[0];
        assert!(g.import_actions(se_item, &s).iter().any(|a| a.id == action_id::IMPORT_AUDIO));
        let mut wav2 = wav;
        wav2[44] = 99;
        let wav_src = dir.join("workplace").join("se_new.wav");
        crate::fsx::write(&wav_src, &wav2).unwrap();
        g.import_item(&se_item.loc, action_id::IMPORT_AUDIO, Some(&wav_src), &s, &task).unwrap();
        let out_wave = Archive::open(&ARCHIVE_OUT.under(&dir.join("workplace")).join("WAVE.idx"), &keys.index).unwrap();
        assert_eq!(out_wave.read(0).unwrap(), wav2.as_slice());
        drop(out_wave);

        let _ = pic_idx;
        g.write_item(&se_item.loc, action_id::REPLACE_RAW, b"RAW_BYTES", &s, &task).unwrap();
        let out_wave2 = Archive::open(&ARCHIVE_OUT.under(&dir.join("workplace")).join("WAVE.idx"), &keys.index).unwrap();
        assert_eq!(out_wave2.read(0).unwrap(), b"RAW_BYTES");
    }

    #[test]
    fn menu_contracts_bilingual_across_all_object_kinds() {
        use vnab_core::browse::{ExportRole, ImportKind, check_item_menu_bilingual};
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let t = make_game("eagls-menu-bilingual");
        let dir = &t.0;
        let keys = Keys::default();

        // 添加音频封包、散脚本/图片/音频、全局存档、存档槽及空封包。
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&40u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&22050u32.to_le_bytes());
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&4u32.to_le_bytes());
        wav.extend_from_slice(&[0u8, 0, 10, 0]);
        pak::create(&[("se01.wav".into(), wav.clone())], Layout::Long, 10000, 11, &dir.join("Wave").join("WAVE.idx"), &keys.index).unwrap();
        pak::create(&[], Layout::Long, 10000, 13, &dir.join("Script").join("EMPTY.idx"), &keys.index).unwrap();
        let mut ini = std::fs::read(dir.join("EAGLS.INI")).unwrap();
        ini.extend_from_slice(b"WaveClassName=WAVE\r\n");
        std::fs::write(dir.join("EAGLS.INI"), ini).unwrap();

        crate::fsx::write(&dir.join("Script").join("loose.dat"), &sample_script()).unwrap();
        crate::fsx::write(&dir.join("CG").join("loose.gr"), &sample_gr()).unwrap();
        crate::fsx::write(&dir.join("Wave").join("loose.wav"), &wav).unwrap();

        let mut header = crate::save::TEXT.to_vec();
        header.resize(crate::save::HEADER, 0);
        let slot_sav = crate::save::Save {
            header: header.clone(),
            blocks: vec![crate::save::Block::new(vec![0u8; 0xE4D90]), crate::save::Block::new(vec![0u8; 0xE4D90])],
            seed: 0x2A,
            tail: Vec::new(),
        }
        .build(&keys.index)
        .unwrap();
        let global_sav =
            crate::save::Save { header, blocks: vec![crate::save::Block::new(vec![0u8; 64])], seed: 0x11, tail: Vec::new() }.build(&keys.index).unwrap();
        crate::fsx::write(&dir.join("Save").join("Save001.sav"), &slot_sav).unwrap();
        crate::fsx::write(&dir.join("Save").join("GlobalSave.sav"), &global_sav).unwrap();

        let g = EaglsGame::open(dir).unwrap();
        let s = EngineSettings::new();
        let check = |item: &Item, settings: &EngineSettings| {
            check_item_menu_bilingual(item, || (g.item_tools(item, settings), g.export_actions(item, settings), g.import_actions(item, settings))).unwrap();
        };

        // 常规目录遍历：根目录、子目录、封包、封包成员、存档、散文件及 exe/ini。
        let root_items = g.children(&Loc::Path(dir.clone()), &s).unwrap();
        for it in &root_items {
            check(it, &s);
            if it.kind == ItemKind::Dir {
                for sub in g.children(&it.loc, &s).unwrap() {
                    check(&sub, &s);
                    if sub.kind == ItemKind::Archive {
                        for m in g.children(&sub.loc, &s).unwrap() {
                            check(&m, &s);
                        }
                    }
                }
            }
        }

        // 验证关键类型上的 ABI 11 角色与动作 ID 精确匹配。
        let sav_items = g.children(&Loc::Path(dir.join("Save")), &s).unwrap();
        let slot_item = sav_items.iter().find(|i| i.name == "Save001.sav").unwrap();
        let global_item = sav_items.iter().find(|i| i.name == "GlobalSave.sav").unwrap();
        let slot_exp = g.export_actions(slot_item, &s);
        assert_eq!(
            slot_exp.iter().map(|a| (a.id.as_str(), a.role)).collect::<Vec<_>>(),
            [
                (action_id::EXPORT_EDITABLE, ExportRole::Canonical),
                (action_id::EXPORT_THUMBNAIL, ExportRole::Secondary),
                (action_id::EXPORT_RAW, ExportRole::Raw),
            ]
        );
        let slot_imp = g.import_actions(slot_item, &s);
        assert_eq!(
            slot_imp.iter().map(|a| (a.id.as_str(), a.kind)).collect::<Vec<_>>(),
            [(action_id::REPLACE_THUMBNAIL, ImportKind::Replace), (action_id::REPLACE_RAW, ImportKind::Replace)]
        );
        assert_eq!(g.export_actions(global_item, &s).len(), 2);
        assert_eq!(g.import_actions(global_item, &s).len(), 1);
        assert_eq!(g.item_tools(slot_item, &s)[0].produces, Produces::Text);

        let exe_item = root_items.iter().find(|i| i.name == "game.exe").unwrap();
        assert_eq!(exe_item.tag.media, Media::Binary);
        assert!(g.item_tools(exe_item, &s).is_empty() && g.export_actions(exe_item, &s).is_empty() && g.import_actions(exe_item, &s).is_empty());

        // 虚拟路径遍历：MergedLoc 目录与合成缺失源项保护。
        let mut vfs_s = EngineSettings::new();
        vfs_s.insert(vnab_core::browse::VIRTUAL_PATHS.into(), true.into());
        let vroot = g.children(&Loc::Path(dir.clone()), &vfs_s).unwrap();
        for it in &vroot {
            check(it, &vfs_s);
            if it.kind == ItemKind::Group {
                for child in g.children(&it.loc, &vfs_s).unwrap() {
                    check(&child, &vfs_s);
                }
            }
        }
        let missing_item = Item {
            name: crate::exe::START_SCRIPT.into(),
            kind: ItemKind::File,
            size: 0,
            count: None,
            time: 0,
            loc: Loc::Path(dir.join("Script").join(crate::exe::START_SCRIPT)),
            tag: Tag { origin: Some(vnab_core::browse::Origin { label: "missing".into(), detail: "test".into(), missing: true }), ..Tag::media(Media::Script) },
        };
        check(&missing_item, &vfs_s);
        assert!(
            g.item_tools(&missing_item, &vfs_s).is_empty()
                && g.export_actions(&missing_item, &vfs_s).is_empty()
                && g.import_actions(&missing_item, &vfs_s).is_empty()
        );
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
        let t = make_game("overview-eagls");
        let dir = &t.0;

        // 1. open_task 发出单条 Cat::Read 完成行（封包数、成员数、世代、用时）。
        let captured = Arc::new(Mutex::new(Vec::new()));
        let task = Task::new(Cap(captured.clone()));
        let g = with_zh(true, || EaglsGame::open_task(dir, &task).unwrap());
        let recs = captured.lock().unwrap();
        assert_eq!(recs.len(), 1, "{recs:?}");
        match &recs[0] {
            Record::Line(l) => {
                assert_eq!(l.level, Level::Ok);
                assert_eq!(l.cat, with_zh(true, || Cat::Read.name()));
                assert!(l.text.contains("2 封包") && l.text.contains("3 成员") && l.text.contains("g2/g3"), "{l:?}");
                assert!(!l.value.is_empty());
            }
            other => panic!("expected Cat::Read Line, got {other:?}"),
        }
        drop(recs);

        // 2. 结构化概览（中文与英文双语）：无散文件覆盖时隐藏 update 列。
        with_zh(true, || {
            let (meta, group) = overview::parse("EAGLS", g.analyze());
            assert_eq!(meta.badge.as_deref(), Some("EAGLS · g2/g3"));
            assert_eq!(meta.title.as_deref(), Some("EAGLS · g2/g3"));
            let summary = meta.summary.as_deref().unwrap_or_default();
            assert!(summary.contains("MSVC CRand / Lehmer XOR") && summary.contains("2 封包") && !summary.contains("update"), "{summary}");
            assert!(!meta.warn);
            let tip = meta.tip.as_deref().unwrap_or_default();
            assert!(
                tip.contains("EAGLS · g2/g3") && tip.contains("800×480") && tip.contains("cp932") && tip.contains("2 封包") && tip.contains("3 成员"),
                "{tip}"
            );
            assert_eq!(group.body.len(), 2);
            match &group.body[0] {
                Record::Pairs(p) => {
                    assert!(p.rows.iter().all(|r| r.key != "概览"), "{p:?}");
                    assert!(p.rows.iter().any(|r| r.key == "世代" && r.value.contains("g2/g3")), "{p:?}");
                    assert!(p.rows.iter().any(|r| r.key == "主程序" && r.value.contains("game.exe")), "{p:?}");
                    assert!(p.rows.iter().any(|r| r.key == "密钥" && r.value.contains("标准密钥")), "{p:?}");
                    assert!(p.rows.iter().any(|r| r.key == "算法" && r.value.contains("Lehmer XOR")), "{p:?}");
                    assert!(p.rows.iter().any(|r| r.key == "画面" && r.value == "800×480"), "{p:?}");
                    assert!(p.rows.iter().any(|r| r.key == "编码" && r.value == "cp932"), "{p:?}");
                }
                other => panic!("expected Pairs, got {other:?}"),
            }
            match &group.body[1] {
                Record::Table(tb) => {
                    assert_eq!(tb.rows.len(), 2, "{tb:?}");
                    assert_eq!(tb.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["封包", "成员", "大小", "压缩", "加密", "类别"]);
                    assert!(
                        tb.rows.iter().any(|r| r[0] == "Script/SC.idx" && r[1] == "1" && r[3] == "无" && r[4] == "CRand 隔字节 XOR" && r[5] == "脚本"),
                        "{tb:?}"
                    );
                    assert!(tb.rows.iter().any(|r| r[0] == "CG/PIC.idx" && r[1] == "2" && r[3] == "LZSS" && r[4] == "Lehmer XOR" && r[5] == "图片"), "{tb:?}");
                }
                other => panic!("expected Table, got {other:?}"),
            }
        });

        with_zh(false, || {
            let (meta, group) = overview::parse("EAGLS", g.analyze());
            assert_eq!(meta.badge.as_deref(), Some("EAGLS · g2/g3"));
            assert_eq!(meta.title.as_deref(), Some("EAGLS · g2/g3"));
            let summary = meta.summary.as_deref().unwrap_or_default();
            assert!(summary.contains("MSVC CRand / Lehmer XOR") && summary.contains("2 archives"), "{summary}");
            assert!(meta.tip.as_deref().is_some_and(|s| s.contains("2 archives") && s.contains("3 members")));
            assert!(matches!(&group.body[0], Record::Pairs(p) if p.rows.iter().all(|r| r.key != "Overview")));
            assert!(matches!(&group.body[1], Record::Table(tb) if tb.rows.len() == 2));
        });

        // 3. 存在散文件覆盖时摘要带 update 计数且封包表自动显示 update 列。
        std::fs::write(dir.join("Script").join("a01.dat"), sample_script()).unwrap();
        let g2 = EaglsGame::open(dir).unwrap();
        with_zh(true, || {
            let (meta, group) = overview::parse("EAGLS", g2.analyze());
            let summary = meta.summary.as_deref().unwrap_or_default();
            assert!(summary.contains("1 update"), "{summary}");
            match &group.body[1] {
                Record::Table(tb) => {
                    assert!(tb.columns.iter().any(|c| c.name == "update"), "{tb:?}");
                    assert!(tb.rows.iter().any(|r| r[0] == "Script/SC.idx" && r[2] == "1"), "{tb:?}");
                    assert!(tb.rows.iter().any(|r| r[0] == "CG/PIC.idx" && r[2] == "0"), "{tb:?}");
                }
                other => panic!("expected Table, got {other:?}"),
            }
        });
    }
}

#[cfg(test)]
#[path = "../../test/content_resources.rs"]
mod resource_tests;

#[cfg(test)]
#[path = "../../test/samples_browse.rs"]
mod sample_tests;

#[cfg(test)]
#[path = "../../test/samples_movies.rs"]
mod sample_movies;
