//! 图层合成：按 params.dat 的 Pattern 把图层叠成完整的图。
//!
//! 每个图层组（`layer_sets`）一个方案，组里的资源按顺序叠放。CG 画布是所有图层的外接矩形，其余画在游戏画面大小的画布上。
//! 素材取自游戏封包（内存映射，看到哪张才解码哪张）；`prefer_new` 时工作目录 `pic\new` 里的汉化图优先（查看器以 `--orig` 启动时不用）。
//! 资源引用照引擎的找法解析（见 [`crate::res`]）。有动画图层时按它们各自的播放程序算出合成的时间轴。
//!
//! 方案的分类（CG / 立绘 / 其他、人物、服装）只供浏览。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use rayon::prelude::*;

use crate::cmd::game::read_if_exists;
use crate::params::{Params, PatternItem};
use crate::pic::program::{Program, Timeline};
use crate::pic::{self, Frame, Kind, png::Level};

/// 一个图层素材：若干帧（静态图 1 帧）及每帧在画面上的位置、播放程序。帧都是 BGRA。
#[derive(Clone)]
pub struct Asset {
    pub frames: Vec<(i32, i32, Frame)>,
    /// 文件头里的原点（帧的位置 = 原点 + 帧偏移）。Pattern 的位置项用坐标取代它，见 [`place`]。
    pub origin: (i32, i32),
    pub program: Option<Program>,
}

/// 内存映射的游戏封包：只读索引，取素材时才解码那一个条目（不解包到磁盘）。
struct MappedArchive {
    map: memmap2::Mmap,
    archive: crate::link::Archive,
    /// LINK 密钥（几 MB）：各封包共用一份。
    key: Option<Arc<[u8]>>,
}

/// 素材表里的封包来源：独立内存映射或复用浏览器的已打开封包。
enum SourceArchive {
    Mapped(MappedArchive),
    Shared(Arc<crate::browse::vfs::OpenArchive>),
}

/// 素材表里的一个封包：名字、成员名（封包顺序）、映射（测试里没有）。
struct Source {
    name: String,
    members: Vec<String>,
    mapped: Option<SourceArchive>,
}

/// 解码素材（多线程共用）。解码结果按字节预算缓存，超出时先丢最久没用的。
pub struct Library {
    arcs: Vec<Source>,
    index: crate::res::Index,
    /// (封包下标, 成员名小写) → 工作目录里代替它的文件。
    files: HashMap<(usize, String), PathBuf>,
    /// 打不开、不完整的封包（给人看的说明）。
    pub problems: Vec<String>,
    cache: std::sync::Mutex<AssetCache>,
}

/// 解码好的素材：键 → (素材, 字节数, 最近一次使用)。
struct AssetCache {
    map: HashMap<String, (std::sync::Arc<Asset>, usize, u64)>,
    used: usize,
    clock: u64,
    limit: usize,
}

impl Default for AssetCache {
    fn default() -> Self {
        // 合成整套 CG / 立绘时，底图被很多方案共用，留得多一点；资源浏览器会调小。
        Self { map: HashMap::new(), used: 0, clock: 0, limit: 512 << 20 }
    }
}

impl AssetCache {
    fn get(&mut self, key: &str) -> Option<std::sync::Arc<Asset>> {
        self.clock += 1;
        let clock = self.clock;
        self.map.get_mut(key).map(|e| {
            e.2 = clock;
            e.0.clone()
        })
    }

    fn put(&mut self, key: &str, a: std::sync::Arc<Asset>) {
        let size: usize = a.frames.iter().map(|(_, _, f)| f.pixels.len()).sum();
        if size > self.limit {
            return;
        }
        if let Some(old) = self.map.remove(key) {
            self.used -= old.1;
        }
        self.trim(size);
        self.clock += 1;
        self.used += size;
        self.map.insert(key.to_owned(), (a, size, self.clock));
    }

    /// 丢最久没用的，直到再放 `room` 字节也不超上限。
    fn trim(&mut self, room: usize) {
        while self.used + room > self.limit {
            let Some(oldest) = self.map.iter().min_by_key(|(_, e)| e.2).map(|(k, _)| k.clone()) else { break };
            if let Some(e) = self.map.remove(&oldest) {
                self.used -= e.1;
            }
        }
    }
}

/// 某个方案的图层用到的封包名（小写）。
pub fn layer_archives(params: &Params) -> HashSet<String> {
    let p = &params.pattern;
    let items = p.layer_sets.iter().flatten().filter_map(|&id| p.items.get(id as usize));
    items.flat_map(resources).filter_map(|(r, _)| crate::res::parse(&r).map(|r| r.arc().to_lowercase())).collect()
}

impl Library {
    /// 映射游戏目录里图层用到的封包；`prefer_new` 时工作目录 `work` 的 `pic\new` 里有的图从那里读。
    pub fn open_game(game_dir: &Path, work: &Path, params: &Params, prefer_new: bool) -> Result<Self> {
        Self::open_game_with(game_dir, work, params, prefer_new, &Progress::default(), true)
    }

    /// 复用 [`crate::browse::ParamsGame`] 的封包缓存（并行打开尚未缓存的封包并命中本地索引缓存），避免重复映射与扫描。
    pub(crate) fn open_shared(game: &crate::browse::ParamsGame, params: &Params, prefer_new: bool) -> Result<Self> {
        let wanted = layer_archives(params);
        let mut arcs: Vec<PathBuf> = crate::cmd::archives(&game.root)?;
        arcs.retain(|p| wanted.contains(&p.file_stem().unwrap_or_default().to_string_lossy().to_lowercase()));
        let results: Vec<(String, Result<Arc<crate::browse::vfs::OpenArchive>>)> = arcs
            .into_par_iter()
            .map(|path| {
                let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                let opened = game.archive(&path);
                (name, opened)
            })
            .collect();
        let mut out = Vec::new();
        let mut problems = Vec::new();
        for (name, opened) in results {
            match opened {
                Ok(arc) => {
                    if let Some(at) = arc.archive.truncated {
                        problems
                            .push(trf!("{name}.arc 不完整（条目表在 0x{at:X} 处断掉）", "{name}.arc is incomplete (the entry table breaks off at 0x{at:X})"));
                    }
                    let members = arc.archive.entries.iter().map(|e| e.name.clone()).collect();
                    out.push(Source { name, members, mapped: Some(SourceArchive::Shared(arc)) });
                }
                Err(e) => problems.push(trf!("{name}.arc 无法打开 — {e:#}", "{name}.arc cannot be opened — {e:#}")),
            }
        }
        if out.is_empty() {
            bail!(
                "{}",
                trf!(
                    "{} 里没有能打开的、图层用到的封包{}",
                    "{} has no readable archive that the layer sets use{}",
                    game.root.display(),
                    problems.iter().map(|p| format!("\n  {p}")).collect::<String>()
                )
            );
        }
        let mut lib = Self::with(out, problems);
        if prefer_new && !vnab_core::workplace::originals_only() {
            lib.add_new_dir(&game.work)?;
        }
        Ok(lib)
    }

    /// 同 [`Library::open_game`]，报告进度（读到第几个封包），`use_cache` 为真时通过 [`crate::cache`] 复用本地索引缓存：
    /// 第一次要顺着条目链读遍整个封包（几 GB 时冷启动要好几秒），之后封包没变就直接用缓存，不碰封包里的数据。
    /// 打不开的封包记在 [`Library::problems`]，其余照常。
    pub fn open_game_with(game_dir: &Path, work: &Path, params: &Params, prefer_new: bool, progress: &Progress, use_cache: bool) -> Result<Self> {
        let wanted = layer_archives(params);
        let mut arcs: Vec<PathBuf> = crate::cmd::archives(game_dir)?;
        arcs.retain(|p| wanted.contains(&p.file_stem().unwrap_or_default().to_string_lossy().to_lowercase()));
        let key: Option<Arc<[u8]>> = if params.system.key.is_empty() { None } else { Some(Arc::from(params.link_key()?)) };
        progress.total.store(arcs.len(), std::sync::atomic::Ordering::Relaxed);
        progress.done.store(0, std::sync::atomic::Ordering::Relaxed);
        let results: Vec<(String, Result<MappedArchive>)> = arcs
            .into_par_iter()
            .map(|path| {
                let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                progress.set_stage(&trf!("读封包 {name}.arc 的成员表", "Reading the member table of {name}.arc"));
                let opened = (|| -> Result<MappedArchive> {
                    let file = std::fs::File::open(&path)?;
                    // SAFETY: read-only mapping; archive files in the game directory are never modified.
                    let map = unsafe { memmap2::Mmap::map(&file) }?;
                    // 成员表：缓存里有、封包没变就用缓存；否则解析（被截断的封包前面完整的成员照样用）再存进缓存。
                    let archive = match use_cache.then(|| crate::cache::load_archive(&path, map.len())).flatten() {
                        Some(a) => a,
                        None => {
                            let a = crate::link::Archive::parse_partial(&map)?;
                            if use_cache {
                                crate::cache::store_archive(&path, &a);
                            }
                            a
                        }
                    };
                    Ok(MappedArchive { map, archive, key: key.clone() })
                })();
                progress.done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                (name, opened)
            })
            .collect();
        let mut out = Vec::new();
        let mut problems = Vec::new();
        for (name, opened) in results {
            match opened {
                Ok(m) => {
                    if let Some(at) = m.archive.truncated {
                        problems
                            .push(trf!("{name}.arc 不完整（条目表在 0x{at:X} 处断掉）", "{name}.arc is incomplete (the entry table breaks off at 0x{at:X})"));
                    }
                    out.push(Source { name, members: m.archive.entries.iter().map(|e| e.name.clone()).collect(), mapped: Some(SourceArchive::Mapped(m)) });
                }
                Err(e) => problems.push(trf!("{name}.arc 无法打开 — {e:#}", "{name}.arc cannot be opened — {e:#}")),
            }
        }
        progress.done.store(progress.total.load(std::sync::atomic::Ordering::Relaxed), std::sync::atomic::Ordering::Relaxed);
        if out.is_empty() {
            bail!(
                "{}",
                trf!(
                    "{} 里没有能打开的、图层用到的封包{}",
                    "{} has no readable archive that the layer sets use{}",
                    game_dir.display(),
                    problems.iter().map(|p| format!("\n  {p}")).collect::<String>()
                )
            );
        }
        let mut lib = Self::with(out, problems);
        if prefer_new && !vnab_core::workplace::originals_only() {
            progress.set_stage(tr!("扫描 pic\\new", "Scanning pic\\new"));
            lib.add_new_dir(work)?;
        }
        Ok(lib)
    }

    /// 测试用：直接给出解码好的素材（键为 `封包:\成员名`）。
    #[cfg(test)]
    pub(crate) fn from_assets(assets: Vec<(String, Asset)>) -> Self {
        let mut arcs: Vec<Source> = Vec::new();
        for (k, _) in &assets {
            let Some(crate::res::Ref::Path { arc, path }) = crate::res::parse(k) else { continue };
            match arcs.iter_mut().find(|a| a.name == arc) {
                Some(a) => a.members.push(path.to_owned()),
                None => arcs.push(Source { name: arc.to_owned(), members: vec![path.to_owned()], mapped: None }),
            }
        }
        let lib = Self::with(arcs, Vec::new());
        {
            let mut c = lib.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for (k, a) in assets {
                c.put(&k.to_lowercase(), Arc::new(a));
            }
        }
        lib
    }

    fn with(arcs: Vec<Source>, problems: Vec<String>) -> Self {
        let mut index = crate::res::Index::default();
        for (a, s) in arcs.iter().enumerate() {
            index.add(a, &s.name, s.members.iter().map(String::as_str));
        }
        Self { arcs, index, files: HashMap::new(), problems, cache: Default::default() }
    }

    /// 工作目录 `pic\new\<封包>\<成员>` 里的汉化图代替同名成员。
    fn add_new_dir(&mut self, work: &Path) -> Result<()> {
        for (arc, files) in vnab_kit::pic::new_files(work)? {
            let Some(a) = self.arcs.iter().position(|s| s.name.eq_ignore_ascii_case(&arc)) else { continue };
            for (member, path) in files {
                self.files.insert((a, member.replace('/', "\\").to_lowercase()), path);
            }
        }
        Ok(())
    }

    fn resolve(&self, reference: &str) -> Option<(usize, usize, &str)> {
        let (a, i) = self.index.resolve(reference)?;
        Some((a, i, self.arcs.get(a)?.members.get(i)?))
    }

    /// 资源引用在素材表里的统一键 `封包:\成员名`（小写）；用来比较两个写法是不是同一个文件。
    pub fn key_of(&self, reference: &str) -> Option<String> {
        self.resolve(reference).map(|(a, _, member)| format!("{}:\\{member}", self.arcs[a].name).to_lowercase())
    }

    /// 素材从哪里来：游戏封包（`sp.arc`）或工作目录里的文件路径。
    pub fn source(&self, reference: &str) -> Option<String> {
        let (a, _, member) = self.resolve(reference)?;
        Some(match self.files.get(&(a, member.to_lowercase())) {
            Some(p) => p.display().to_string(),
            None => format!("{}.arc", self.arcs[a].name),
        })
    }

    /// 有没有这个素材（不解码）。
    pub fn has(&self, reference: &str) -> bool {
        self.resolve(reference).is_some()
    }

    /// 解码缓存的上限（字节）。默认 512 MB；资源浏览器只是顺手补齐差分，用小一点的。
    pub fn set_cache_limit(&self, bytes: usize) {
        let mut c = self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        c.limit = bytes;
        c.trim(0);
    }

    /// 预填已解码的图层素材（缓存里尚无该键时才写入），供预览拼合差分复用，避免二次读封包 / 解压 / 解码。
    pub(crate) fn seed_decoded(&self, key: &str, d: &pic::Decoded, program: Option<Program>) -> Result<()> {
        {
            let c = self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if c.map.contains_key(key) {
                return Ok(());
            }
        }
        let frames = match d.kind {
            Kind::Anm | Kind::Plt => d
                .frames
                .iter()
                .zip(&d.info.frames)
                .map(|(f, fi)| Ok((d.info.x.saturating_add(fi.x), d.info.y.saturating_add(fi.y), pic::convert_channels(f, 4)?)))
                .collect::<Result<_>>()?,
            _ => {
                let f = d.frames.first().context(tr!("没有图片", "no image"))?;
                vec![(d.info.x, d.info.y, pic::convert_channels(f, 4)?)]
            }
        };
        let asset = Arc::new(Asset { frames, origin: (d.info.x, d.info.y), program });
        self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).put(key, asset);
        Ok(())
    }

    /// 按引用取素材；没有这个成员时返回 None，解不出来报错。
    pub fn get(&self, reference: &str) -> Result<Option<Arc<Asset>>> {
        let Some((a, i, member)) = self.resolve(reference) else { return Ok(None) };
        let src = &self.arcs[a];
        let key = format!("{}:\\{member}", src.name).to_lowercase();
        if let Some(a) = self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&key) {
            return Ok(Some(a));
        }
        let asset = (|| -> Result<Asset> {
            let data = match (self.files.get(&(a, member.to_lowercase())), &src.mapped) {
                (Some(p), _) => crate::fsx::read(p)?,
                (None, Some(SourceArchive::Mapped(m))) => {
                    let e = m.archive.entries.get(i).context("entry")?;
                    e.decode(m.archive.payload(&m.map, e), m.archive.version, m.key.as_deref())?
                }
                (None, Some(SourceArchive::Shared(arc))) => arc.read(i)?,
                (None, None) => bail!("{}", tr!("没有数据", "no data")),
            };
            let d = pic::decode(&data)?;
            let frames = match d.kind {
                Kind::Anm | Kind::Plt => d
                    .frames
                    .into_iter()
                    .zip(&d.info.frames)
                    // 偏移来自文件头，不可信：饱和相加，画布大小在 render 里再查。
                    .map(|(f, fi)| Ok((d.info.x.saturating_add(fi.x), d.info.y.saturating_add(fi.y), pic::convert_channels(&f, 4)?)))
                    .collect::<Result<_>>()?,
                _ => {
                    let f = d.frames.first().context(tr!("没有图片", "no image"))?;
                    vec![(d.info.x, d.info.y, pic::convert_channels(f, 4)?)]
                }
            };
            Ok(Asset { frames, origin: (d.info.x, d.info.y), program: pic::program::parse(&data)? })
        })()
        .with_context(|| key.clone())?;
        let asset = Arc::new(asset);
        self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).put(&key, asset.clone());
        Ok(Some(asset))
    }

    /// 背景候选（**只供浏览**，立绘查看器的换背景列表）：`bg*` 封包里的图片成员，不含 .alp 遮罩，按名字排序。
    pub fn backgrounds(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .arcs
            .iter()
            .filter(|s| s.name.to_lowercase().starts_with("bg"))
            .flat_map(|s| s.members.iter().filter(|m| !m.to_lowercase().ends_with(".alp")).map(|m| format!("{}:\\{m}", s.name).to_lowercase()))
            .collect();
        v.sort();
        v
    }
}

/// 打开素材表的进度（查看器建图库时显示）：在做什么、第几个封包 / 共几个。
#[derive(Default)]
pub struct Progress {
    pub stage: std::sync::Mutex<String>,
    pub done: std::sync::atomic::AtomicUsize,
    pub total: std::sync::atomic::AtomicUsize,
}

impl Progress {
    pub fn set_stage(&self, s: &str) {
        *self.stage.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = s.to_owned();
    }

    pub fn stage(&self) -> String {
        self.stage.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
}

/// 带磁盘索引缓存地读取单个 LINK 封包索引及文件字节数（供 CLI `info` 与概览复用，避免重复冷扫大封包）。
pub(crate) fn load_archive_cached(path: &Path) -> Result<(crate::link::Archive, u64)> {
    let bytes = std::fs::metadata(path).with_context(|| path.display().to_string())?.len();
    if let Some(a) = usize::try_from(bytes).ok().and_then(|n| crate::cache::load_archive(path, n)) {
        return Ok((a, bytes));
    }
    let map = crate::link::map(path)?;
    let a = crate::link::Archive::parse_partial(&map)?;
    crate::cache::store_archive(path, &a);
    Ok((a, bytes))
}

/// params.dat Pattern 引用的全部资源（原样的引用写法）。脚本只通过这张表引用资源。
pub fn referenced(params: &Params) -> Vec<String> {
    params.pattern.items.iter().flat_map(resources).map(|(r, _)| r).collect()
}

/// 一个 Pattern 项的资源引用（`cg00:\cg01_1.bmp`、`cg01_1.cg00`）与位置项的坐标（取代文件的原点，见 [`place`]）。
pub fn resources(item: &PatternItem) -> Vec<(String, Place)> {
    if let Some(files) = &item.files {
        files.iter().filter(|f| !f.is_empty()).map(|f| (f.clone(), None)).collect()
    } else if let Some(p) = &item.position {
        vec![(p.name.clone(), Some((p.x as i32, p.y as i32)))]
    } else if let Some(c) = &item.convert {
        vec![(c.name.clone(), None)]
    } else if item.name.is_empty() {
        Vec::new()
    } else {
        vec![(item.name.clone(), None)]
    }
}

/// 图层组的图层（引用, 位置项的坐标）；编号越界的资源写成 `#编号`（找不到素材，合成时报出来）。
pub fn layers_of(params: &Params, set: usize) -> Vec<(String, Place)> {
    let p = &params.pattern;
    let Some(ids) = p.layer_sets.get(set) else { return vec![(format!("layer_set #{set}"), None)] };
    ids.iter()
        .flat_map(|&id| match p.items.get(id as usize) {
            Some(item) => resources(item),
            None => vec![(format!("#{id}"), None)],
        })
        .collect()
}

/// CG 鉴赏的分组：缩略图表（`thumbnails`）逐个取第一个字符串，在 `pattern.groups` 里找同名组（不分大小写，取第一个；
/// 找不到的引擎也跳过，见 [`crate::save::secret`]）。返回 (组名, 图层组编号)。
pub fn cg_groups(params: &Params) -> Vec<(String, Vec<u32>)> {
    let groups = &params.pattern.groups;
    let mut by_name: HashMap<String, usize> = HashMap::with_capacity(groups.len());
    for (i, g) in groups.iter().enumerate() {
        by_name.entry(g.name.to_ascii_lowercase()).or_insert(i);
    }
    let mut out: Vec<(String, Vec<u32>)> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for t in &params.system.thumbnails {
        if let Some(&idx) = by_name.get(&t.strings[0].to_ascii_lowercase()) {
            let g = &groups[idx];
            if seen.insert(g.name.as_str()) {
                out.push((g.name.clone(), g.items.clone()));
            }
        }
    }
    out
}

/// 方案的类别（只供浏览）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanKind {
    /// CG 分组里的。
    Cg,
    /// 图层都在 `sp*` 封包里的（按封包名归的类）。
    Sprite,
    Other,
}

/// 一组要合成的图层。
#[derive(Clone)]
pub struct Plan {
    /// 输出相对路径（不含扩展名），如 `sp/sp00/0012_st01a+fa03`。
    pub name: String,
    /// CG 分组名，或第一层所在的封包名。
    pub group: String,
    /// 图层组编号（`layer_sets` 下标）。
    pub index: usize,
    /// 图层名连起来的说明，如 `st01a+fa03`。
    pub label: String,
    /// 资源引用与位置项的坐标，按叠放顺序。
    pub layers: Vec<(String, Place)>,
    /// 固定画布（游戏画面大小），None 时取外接矩形（CG）。
    pub canvas: Option<(u32, u32)>,
    pub kind: PlanKind,
    /// 立绘的人物名（只供浏览，见 [`classify`]）；图标、特效之类不是人物立绘的为 None。
    pub character: Option<String>,
    /// 立绘的服装 / 姿势（只供浏览）：底层图层名去掉人物名，如 `制服帽子小`；其他素材是封包名。
    pub outfit: String,
}

fn label(layers: &[(String, Place)]) -> String {
    let joined = layers.iter().map(|(r, _)| stem(r)).collect::<Vec<_>>().join("+");
    let safe: String = joined.chars().map(|c| if "<>:\"/\\|?*".contains(c) || c.is_control() { '_' } else { c }).collect();
    safe.chars().take(120).collect()
}

/// 由 params.dat 列出全部合成方案（每个图层组一个；图层完全相同的只出现一次）。
/// 分类与人物归纳**仅用于查看器与浏览展示**，不进入移植包、不影响回封。
pub fn plans(params: &Params) -> Vec<Plan> {
    plans_with_speakers(params, &[])
}

/// 同 [`plans`]，再用 message.dat 里的说话人名给立绘定人物（见 [`classify`]，仅用于浏览展示）。
pub fn plans_with_speakers(params: &Params, speakers: &[String]) -> Vec<Plan> {
    let p = &params.pattern;
    let canvas = Some((params.system.width, params.system.height));
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut groups = cg_groups(params);
    let mut group_names: HashSet<String> = groups.iter().map(|(n, _)| n.clone()).collect();
    // 鉴赏表里没有、但名字以 cg 开头的分组也归在 CG 页（只供浏览）。
    for g in p.groups.iter().filter(|g| g.name.to_lowercase().starts_with("cg")) {
        if group_names.insert(g.name.clone()) {
            groups.push((g.name.clone(), g.items.clone()));
        }
    }
    for (name, items) in &groups {
        for &i in items {
            let layers = layers_of(params, i as usize);
            if !layers.is_empty() && seen.insert(layers.clone()) {
                let label = label(&layers);
                out.push(Plan {
                    name: format!("cg/{name}/{i:04}_{label}"),
                    group: name.clone(),
                    index: i as usize,
                    label,
                    layers,
                    canvas: None,
                    kind: PlanKind::Cg,
                    character: None,
                    outfit: String::new(),
                });
            }
        }
    }
    for i in 0..p.layer_sets.len() {
        let layers = layers_of(params, i);
        if layers.is_empty() || !seen.insert(layers.clone()) {
            continue;
        }
        let arcs: Vec<String> = layers.iter().map(|(r, _)| crate::res::parse(r).map(|r| r.arc().to_lowercase()).unwrap_or_default()).collect();
        let kind = if arcs.iter().all(|a| a.starts_with("sp")) { PlanKind::Sprite } else { PlanKind::Other };
        let top = if kind == PlanKind::Sprite { "sp" } else { "other" };
        let arc = arcs.first().cloned().unwrap_or_default();
        let label = label(&layers);
        out.push(Plan { name: format!("{top}/{arc}/{i:04}_{label}"), group: arc.clone(), index: i, label, layers, canvas, kind, character: None, outfit: arc });
    }
    classify(&mut out, speakers);
    out
}

/// 从已解析的 message.dat 与编码提取说话人名（A 段），给 [`plans_with_speakers`] 用（只供浏览）。带控制码的不要。
pub fn speakers_from(m: &crate::msg::MessageFile, cp: crate::text::Codepage) -> Vec<String> {
    let mut out: Vec<String> = m.names.iter().map(|n| crate::text::decode(n, cp)).filter(|n| !n.is_empty() && !n.contains("{\\x")).collect();
    out.sort();
    out.dedup();
    out
}

/// message.dat 里的说话人名（A 段），复用已加载的 `params`（避免重复解析 params.dat）。没有 message.dat 时为空。
pub fn speakers_with(game_dir: &Path, work: &Path, params: &Params) -> Result<Vec<String>> {
    let Some(bytes) = read_if_exists(&game_dir.join("message.dat"))? else { return Ok(Vec::new()) };
    let m = crate::msg::MessageFile::parse(&bytes).context("message.dat")?;
    let ph = crate::msg::config::Config::of_work(work)?.placeholders;
    let cp = m.probe(Some(params), &ph)?;
    Ok(speakers_from(&m, cp))
}

/// message.dat 里的说话人名（A 段），给 [`plans_with_speakers`] 用（只供浏览）。带控制码的（玩家起的名字）不要。没有 message.dat 时为空。
pub fn speakers(game_dir: &Path, work: &Path) -> Result<Vec<String>> {
    let Some(bytes) = read_if_exists(&game_dir.join("message.dat"))? else { return Ok(Vec::new()) };
    let m = crate::msg::MessageFile::parse(&bytes).context("message.dat")?;
    let ph = crate::msg::config::Config::of_work(work)?.placeholders;
    let cp = m.probe(Some(&Params::load(game_dir)?), &ph)?;
    Ok(speakers_from(&m, cp))
}

/// 不带封包名和扩展名的图层名（显示用）。
pub fn stem(resource: &str) -> &str {
    match crate::res::parse(resource) {
        Some(crate::res::Ref::Title { title, .. }) => title,
        Some(crate::res::Ref::Path { path, .. }) => crate::res::title(path).unwrap_or(path),
        None => resource,
    }
}

/// 给立绘分人物和服装。引擎里没有这种数据，这是按图层名和说话人名的归类，**只供浏览**（图库、虚拟文件夹的分组），
/// 不进移植包、不影响写回，也不会让方案不列出来。
fn classify(plans: &mut [Plan], speakers: &[String]) {
    let trim = |s: &str| -> String { s.trim_end_matches(|c: char| c == '_' || c == '＿' || c == '・' || c.is_whitespace()).to_owned() };
    // 底层是动画命令表（`.anm`）的方案是叠在画面上播放的演出，不是站着的立绘：身体总是一张图，动画只当上层（表情、口型）。
    let animation_base = |p: &Plan| p.layers.first().is_some_and(|(r, _)| r.to_ascii_lowercase().ends_with(".anm"));
    let mut votes: HashMap<String, HashMap<String, usize>> = HashMap::new();
    for p in plans.iter().filter(|p| p.kind == PlanKind::Sprite && p.layers.len() >= 2 && !animation_base(p)) {
        let stems: Vec<&str> = p.layers.iter().map(|(r, _)| stem(r)).collect();
        let first: Vec<char> = stems[0].chars().collect();
        let n = stems[1..].iter().map(|s| first.iter().zip(s.chars()).take_while(|(a, b)| **a == *b).count()).min().unwrap_or(0);
        let prefix = trim(&first[..n].iter().collect::<String>());
        // 前缀太短（一个字的巧合）或把底层名用光了（身体名就是人物名）都不可信。
        if prefix.chars().count() >= 2 && prefix.chars().count() < first.len() {
            *votes.entry(stems[0].to_owned()).or_default().entry(prefix).or_default() += 1;
        }
    }
    let mut winner: HashMap<String, String> =
        votes.into_iter().filter_map(|(base, v)| v.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0))).map(|(c, _)| (base, c))).collect();
    if !speakers.is_empty() {
        let named = |c: &str| -> Option<String> {
            let inside = speakers.iter().filter(|s| (s.chars().count() >= 2 || s.as_str() == c) && c.contains(s.as_str())).max_by_key(|s| s.len());
            match inside {
                Some(s) => {
                    let at = c.find(s.as_str()).unwrap_or(0) + s.len();
                    Some(c[..at].to_owned())
                }
                None => speakers.iter().any(|s| s.contains(c)).then(|| c.to_owned()),
            }
        };
        let mut bases_of: HashMap<String, usize> = HashMap::new();
        for c in winner.values() {
            *bases_of.entry(c.clone()).or_default() += 1;
        }
        winner = winner
            .into_iter()
            .filter_map(|(base, c)| match named(&c) {
                Some(name) => Some((base, name)),
                None if bases_of.get(&c).copied().unwrap_or(0) <= 1 => None,
                None => Some((base, c)),
            })
            .collect();
    }
    for p in plans.iter_mut().filter(|p| p.kind == PlanKind::Sprite) {
        let base = stem(&p.layers[0].0);
        if animation_base(p) {
            p.outfit = base.to_owned();
            p.character = None;
            continue;
        }
        if let Some(c) = winner.get(base) {
            let outfit = base.strip_prefix(c.as_str()).map(|s| s.trim_start_matches(['_', '＿'])).filter(|s| !s.is_empty()).unwrap_or(base);
            p.outfit = outfit.to_owned();
            p.character = Some(c.clone());
        } else {
            p.outfit = base.to_owned();
        }
    }
}

/// 直通 alpha 的 “源盖在目标上”。
/// 位置用 i64：图层偏移来自文件头，相加可能超出 i32。
fn blend(dst: &mut Frame, src: &Frame, x: i64, y: i64) {
    let (dw, dh) = (i64::from(dst.width), i64::from(dst.height));
    let (sw, sh) = (i64::from(src.width), i64::from(src.height));
    if x >= dw || y >= dh || x.saturating_add(sw) <= 0 || y.saturating_add(sh) <= 0 {
        return;
    }
    let sy0 = 0i64.saturating_sub(y).max(0) as usize;
    let sy1 = sh.min(dh.saturating_sub(y)) as usize;
    let sx0 = 0i64.saturating_sub(x).max(0) as usize;
    let sx1 = sw.min(dw.saturating_sub(x)) as usize;
    let dst_w = dst.width as usize;
    let src_w = src.width as usize;
    let tx0 = (x + sx0 as i64) as usize;
    let ty0 = (y + sy0 as i64) as usize;
    let span = sx1 - sx0;
    for row in 0..(sy1 - sy0) {
        let src_row = &src.pixels[((sy0 + row) * src_w + sx0) * 4..][..span * 4];
        let dst_row = &mut dst.pixels[((ty0 + row) * dst_w + tx0) * 4..][..span * 4];
        for (s, d) in src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<4>().0) {
            let sa = u32::from(s[3]);
            if sa == 0 {
                continue;
            }
            if sa == 255 {
                *d = *s;
                continue;
            }
            let da = u32::from(d[3]) * (255 - sa) / 255;
            let a = sa + da;
            for c in 0..3 {
                d[c] = ((u32::from(s[c]) * sa + u32::from(d[c]) * da) / a) as u8;
            }
            d[3] = a as u8;
        }
    }
}

/// 合成结果：不重复的画面，和时间轴的每一步（画面下标, 拍数；最后停住的一步是 0 拍）。
pub struct Rendered {
    pub frames: Vec<Frame>,
    pub steps: Vec<(usize, u32)>,
}

/// 多图层合成时间轴最多展开步数（每步需分配一张整画布 RGBA 帧，防不同周期图层公倍数爆炸导致 OOM）。
const MAX_COMPOSE_TIMELINE_STEPS: usize = 200;

/// 一组图层的时间轴：各层这一步显示第几帧（None = 不显示），停多少拍。只有一步时是静止的图。
fn timeline_of(plan: &Plan, layers: &[(usize, Arc<Asset>, Place)]) -> Result<Vec<(Vec<Option<usize>>, u32)>> {
    let name = |i: usize| plan.layers.get(i).map_or("", |l| l.0.as_str());
    let mut lines: Vec<Option<Timeline>> = Vec::with_capacity(layers.len());
    for (i, a, _) in layers {
        lines.push(match &a.program {
            Some(p) => {
                let t = p.timeline().with_context(|| name(*i).to_owned())?;
                if t.slots() > 1 {
                    bail!(
                        "{}",
                        tr!(
                            format!("{}：动画程序用到 {} 个槽位，合成没有实现", name(*i), t.slots()),
                            format!(
                                "{}: the animation uses {} {}, which composing does not support",
                                name(*i),
                                t.slots(),
                                vnab_core::log::noun(t.slots(), "slots")
                            )
                        )
                    );
                }
                (!t.steps.is_empty()).then_some(t)
            }
            None if a.frames.len() > 1 => {
                bail!(
                    "{}",
                    tr!(
                        format!("{}：{} 帧但没有播放程序，不知道怎么放", name(*i), a.frames.len()),
                        format!("{}: {} {} but no program; how it plays is unknown", name(*i), a.frames.len(), vnab_core::log::noun(a.frames.len(), "frames"))
                    )
                )
            }
            None => None,
        });
    }
    // 各层：(现在在第几步, 这一步还剩几拍；停住的为 None)。
    let left = |t: &Timeline, step: usize| t.next(step).map(|_| t.steps[step].ticks);
    let mut state: Vec<(usize, Option<u32>)> = lines.iter().map(|t| t.as_ref().map_or((0, None), |t| (0, left(t, 0)))).collect();
    let mut seen: Vec<Vec<(usize, Option<u32>)>> = Vec::new();
    let mut out = Vec::new();
    loop {
        let shown: Vec<Option<usize>> = layers
            .iter()
            .zip(&lines)
            .zip(&state)
            .map(|(((_, a, _), t), s)| match t {
                // 图号越界时引擎什么都不画。
                Some(t) => usize::try_from(t.image(s.0)).ok().filter(|&k| k < a.frames.len()),
                None => Some(0),
            })
            .collect();
        let Some(ticks) = state.iter().filter_map(|s| s.1).min() else {
            out.push((shown, 0));
            return Ok(out);
        };
        if seen.contains(&state) {
            return Ok(out);
        }
        seen.push(state.clone());
        if out.len() >= MAX_COMPOSE_TIMELINE_STEPS {
            bail!(
                "{}",
                trf!(
                    "各层动画合起来超过 {MAX_COMPOSE_TIMELINE_STEPS} 步还没有循环",
                    "the combined animation does not repeat within {MAX_COMPOSE_TIMELINE_STEPS} steps"
                )
            );
        }
        out.push((shown, ticks));
        for (s, t) in state.iter_mut().zip(&lines) {
            let (Some(rest), Some(t)) = (s.1, t) else { continue };
            *s = if rest > ticks { (s.0, Some(rest - ticks)) } else { t.next(s.0).map_or((s.0, None), |n| (n, left(t, n))) };
        }
    }
}

/// 合成一组图层（BGRA 画布）。缺素材、合不了的报错。
pub fn render(lib: &Library, plan: &Plan) -> Result<Rendered> {
    let layers = load_layers(lib, plan)?;
    let (ox, oy, w, h) = canvas_of(plan, &layers)?;
    let mut unique: Vec<Vec<Option<usize>>> = Vec::new();
    let mut steps = Vec::new();
    for (shown, ticks) in timeline_of(plan, &layers)? {
        let i = unique.iter().position(|u| *u == shown).unwrap_or_else(|| {
            unique.push(shown);
            unique.len() - 1
        });
        steps.push((i, ticks));
    }
    let frames = unique
        .iter()
        .map(|shown| {
            let mut canvas = Frame::new(w, h, 4);
            for ((_, a, at), k) in layers.iter().zip(shown) {
                if let Some((x, y, f)) = k.and_then(|k| a.frames.get(k)) {
                    let (l, t) = place(a, (*x, *y), *at);
                    blend(&mut canvas, f, l - ox, t - oy);
                }
            }
            canvas
        })
        .collect();
    Ok(Rendered { frames, steps })
}

/// 方案里的一层（`layer` 是 `plan.layers` 的下标，自下而上），取时间轴第一步显示的那帧，画在与 [`render`] 相同的画布上。
/// 下标越界或第一步不显示这一层时为 None。
pub fn render_layer(lib: &Library, plan: &Plan, layer: usize) -> Result<Option<Frame>> {
    if layer >= plan.layers.len() {
        return Ok(None);
    }
    let layers = load_layers(lib, plan)?;
    let (ox, oy, w, h) = canvas_of(plan, &layers)?;
    let first = timeline_of(plan, &layers)?.into_iter().next().map(|(shown, _)| shown).unwrap_or_default();
    let Some(((_, a, at), k)) = layers.iter().zip(first).find(|((i, _, _), _)| *i == layer) else { return Ok(None) };
    let Some((x, y, f)) = k.and_then(|k| a.frames.get(k)) else { return Ok(None) };
    let mut canvas = Frame::new(w, h, 4);
    let (l, t) = place(a, (*x, *y), *at);
    blend(&mut canvas, f, l - ox, t - oy);
    Ok(Some(canvas))
}

/// 参与叠放的图层：(在 `plan.layers` 里的下标, 素材, 位置项的坐标)。
type Layers = Vec<(usize, Arc<Asset>, Place)>;

/// Pattern 位置项的坐标：精灵的原点，**取代**图片文件头里的原点（引擎 PatternResourceExecutor 的 NamedCommit →
/// SetReceiverOrigin，4CC704 一带）；None 时用文件自己的原点（SpriteResourceNativeLoad 480650）。
pub type Place = Option<(i32, i32)>;

/// 一帧在画面上的位置：帧的位置是“原点 + 帧偏移”，位置项把原点换成它的坐标（动画的帧偏移照旧，PatternLayerNativeDrawing 444230）。
/// 偏移来自文件头，不可信，用 i64 算。
pub fn place(asset: &Asset, (x, y): (i32, i32), at: Place) -> (i64, i64) {
    match at {
        Some((px, py)) => (i64::from(px) + i64::from(x) - i64::from(asset.origin.0), i64::from(py) + i64::from(y) - i64::from(asset.origin.1)),
        None => (i64::from(x), i64::from(y)),
    }
}

/// 一个方案的图层素材。缺素材、没有图片（只有命令表的动画）都报错，不缺层地合成。
fn load_layers(lib: &Library, plan: &Plan) -> Result<Layers> {
    let mut layers = Vec::with_capacity(plan.layers.len());
    for (i, (res, at)) in plan.layers.iter().enumerate() {
        match lib.get(res)? {
            Some(a) if a.frames.is_empty() => {
                bail!("{}", trf!("{}：{res} 没有图片（只有命令表）", "{}: {res} has no images (program only)", plan.name))
            }
            Some(a) => layers.push((i, a, *at)),
            None => bail!("{}", trf!("{}：缺少素材 {res}", "{}: missing asset {res}", plan.name)),
        }
    }
    Ok(layers)
}

/// 画布 (原点 x, 原点 y, 宽, 高)：固定画面，或所有图层（第一帧）的外接矩形。偏移不可信，用 i64 算。
/// 画布过大（损坏的偏移）时不分配，报错。
fn canvas_of(plan: &Plan, layers: &[(usize, Arc<Asset>, Place)]) -> Result<(i64, i64, u32, u32)> {
    let (ox, oy, w, h): (i64, i64, i64, i64) = match plan.canvas {
        Some((w, h)) => (0, 0, i64::from(w), i64::from(h)),
        None => {
            let rects: Vec<(i64, i64, i64, i64)> = layers
                .iter()
                .filter_map(|(_, a, at)| {
                    let (x, y, f) = a.frames.first()?;
                    let (l, t) = place(a, (*x, *y), *at);
                    Some((l, t, l + i64::from(f.width), t + i64::from(f.height)))
                })
                .collect();
            let (x0, y0) = (rects.iter().map(|r| r.0).min().unwrap_or(0), rects.iter().map(|r| r.1).min().unwrap_or(0));
            let (x1, y1) = (rects.iter().map(|r| r.2).max().unwrap_or(0), rects.iter().map(|r| r.3).max().unwrap_or(0));
            (x0, y0, x1 - x0, y1 - y0)
        }
    };
    if w <= 0 || h <= 0 || (w as u64).saturating_mul(h as u64) > pic::MAX_PIXELS {
        bail!("{}", trf!("{}：画布 {w}×{h} 不对（图层偏移异常）", "{}: bad canvas {w}×{h} (abnormal layer offsets)", plan.name));
    }
    Ok((ox, oy, w as u32, h as u32))
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Stats {
    pub cg: usize,
    pub other: usize,
    pub images: usize,
}

/// 方案的种类对应查看器的哪一页。
#[must_use]
pub fn shelf_of(kind: PlanKind) -> vnab_core::engine::Shelf {
    match kind {
        PlanKind::Sprite => vnab_core::engine::Shelf::Sprite,
        PlanKind::Cg => vnab_core::engine::Shelf::Cg,
        PlanKind::Other => vnab_core::engine::Shelf::Other,
    }
}

/// 全部方案合成：`out` 给了就都写到那里，否则按种类写到工作目录的 `gallery\{sprite,cg,other}`。
/// 合不了的（缺素材……）、打不开的封包记进 `task`，其余照常。
pub fn compose(game_dir: &Path, work: &Path, params: &Params, out: Option<&Path>, prefer_new: bool, task: &vnab_core::Task) -> Result<Stats> {
    let lib = Library::open_game(game_dir, work, params, prefer_new)?;
    for p in &lib.problems {
        task.item_failed(tr!("封包", "Archive"), &anyhow::anyhow!("{p}"))?;
    }
    let plans = plans(params);
    task.set_total(plans.len() as u64);
    let results: Vec<Result<usize>> = plans
        .par_iter()
        .map(|plan| {
            let r = (|| -> Result<usize> {
                task.check()?;
                let frames = render(&lib, plan)?.frames;
                let out = out.map_or_else(|| vnab_core::workplace::gallery(shelf_of(plan.kind)).under(work), Path::to_path_buf);
                for (i, canvas) in frames.iter().enumerate() {
                    let name = if frames.len() > 1 { format!("{}/{i:04}.png", plan.name) } else { format!("{}.png", plan.name) };
                    crate::fsx::write(&out.join(name), &pic::png::encode(canvas, Level::Fast)?)?;
                }
                Ok(frames.len())
            })();
            task.advance(1);
            r
        })
        .collect();
    task.check()?;
    let mut stats = Stats::default();
    for (plan, r) in plans.iter().zip(results) {
        match r {
            Ok(n) => {
                stats.images += n;
                if plan.kind == PlanKind::Cg {
                    stats.cg += 1;
                } else {
                    stats.other += 1;
                }
            }
            Err(e) => task.item_failed(&plan.name, &e)?,
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sp(index: usize, layers: &[&str]) -> Plan {
        Plan {
            name: String::new(),
            group: "sp".into(),
            index,
            label: String::new(),
            layers: layers.iter().map(|s| ((*s).to_owned(), None)).collect(),
            canvas: Some((800, 600)),
            kind: PlanKind::Sprite,
            character: None,
            outfit: String::new(),
        }
    }

    /// 人物、服装只看图层怎么叠和说话人名（仅用于查看器浏览分组）：身体上叠打码层的也算这个人的立绘；
    /// 底层是动画命令表的（叠在画面上播放的演出）不算人物；说话人名在前缀中间时人物名取到名字为止。
    #[test]
    fn classify_by_structure_and_speakers() {
        let mut plans = vec![
            sp(0, &["sp:\\山田花子制服.alp", "sp:\\山田花子笑い.alp"]),
            sp(1, &["sp:\\山田花子制服.alp", "sp:\\山田花子怒り.alp"]),
            sp(2, &["sp:\\山田花子裸.alp", "sp:\\山田花子打码.alp", "sp:\\山田花子笑い.alp"]),
            sp(3, &["sp:\\演出　花子1アニメ.anm", "sp:\\演出　花子1.plt"]),
            sp(4, &["sp:\\演出　花子2アニメ.anm", "sp:\\演出　花子1.plt"]),
        ];
        classify(&mut plans, &["花子".to_owned()]);
        let got: Vec<(Option<&str>, &str)> = plans.iter().map(|p| (p.character.as_deref(), p.outfit.as_str())).collect();
        assert_eq!(
            got,
            [(Some("山田花子"), "制服"), (Some("山田花子"), "制服"), (Some("山田花子"), "裸"), (None, "演出　花子1アニメ"), (None, "演出　花子2アニメ")]
        );
    }

    fn dot(v: u8) -> Frame {
        Frame { width: 1, height: 1, channels: 4, pixels: vec![v, v, v, 255] }
    }

    fn anim(frames: &[u8], steps: &[(i32, i32)]) -> Asset {
        use crate::pic::program::Op;
        let ops = steps.iter().flat_map(|&(image, wait)| [Op::Show { slot: 0, image }, Op::Wait(wait)]).collect();
        Asset { frames: frames.iter().map(|&v| (0, 0, dot(v))).collect(), origin: (0, 0), program: Some(Program { looping: true, ops, tables: Vec::new() }) }
    }

    /// 位置项的坐标取代文件的原点（不是叠加）：BB07 有原点 (669, 115)、位置 (608, 279) 的图，叠加会画出画面。
    /// 动画的帧偏移照旧跟着原点走。
    #[test]
    fn position_replaces_the_origin() {
        let still = Asset { frames: vec![(669, 115, dot(1))], origin: (669, 115), program: None };
        assert_eq!(place(&still, (669, 115), Some((608, 279))), (608, 279));
        assert_eq!(place(&still, (669, 115), None), (669, 115));
        // 原点 (10, 20)，第二帧偏移 (3, 4)：帧位置 (13, 24)，位置项 (100, 200) 时画在 (103, 204)。
        let anim = Asset { frames: vec![(10, 20, dot(1)), (13, 24, dot(2))], origin: (10, 20), program: None };
        assert_eq!(place(&anim, (13, 24), Some((100, 200))), (103, 204));
        assert_eq!(place(&anim, (13, 24), Some((0, 0))), (3, 4));
    }

    /// 两层动画按各自的程序合时间轴（不是按帧序号对齐）；缺素材、没有程序的多帧图、只有命令表的层都报错。
    #[test]
    fn animated_layers_follow_their_programs() {
        let still = |v: u8| Asset { frames: vec![(0, 0, dot(v))], origin: (0, 0), program: None };
        let lib = Library::from_assets(vec![
            ("sp:\\a.anm".into(), anim(&[1, 2], &[(0, 1), (1, 1)])),
            ("sp:\\b.anm".into(), anim(&[3, 4, 5], &[(0, 3)])),
            ("sp:\\c.bmp".into(), still(9)),
            ("sp:\\d.plt".into(), Asset { frames: vec![(0, 0, dot(1)), (0, 0, dot(2))], origin: (0, 0), program: None }),
            ("sp:\\e.anm".into(), Asset { frames: Vec::new(), origin: (0, 0), program: None }),
        ]);
        let plan = |layers: &[&str]| Plan { name: "t".into(), canvas: Some((1, 1)), ..sp(0, layers) };
        let r = render(&lib, &plan(&["sp:\\c.bmp"])).unwrap();
        assert_eq!((r.frames.len(), r.steps), (1, vec![(0, 0)]));
        // a：每步 2 拍，两张图轮流；b：一直是第 0 张。画面只有两种。
        let r = render(&lib, &plan(&["sp:\\b.anm", "sp:\\a.anm"])).unwrap();
        assert_eq!(r.frames.len(), 2);
        assert!(r.steps.iter().all(|&(_, t)| t == 2) && r.steps[0].0 != r.steps[1].0);
        for bad in ["sp:\\d.plt", "sp:\\e.anm", "sp:\\zz.bmp", "#12"] {
            assert!(render(&lib, &plan(&["sp:\\c.bmp", bad])).is_err(), "{bad}");
        }
    }

    /// 样本：打开素材表（第二次走缓存，结果相同）、列出合成方案，引用全部解析得到，立绘分出几个人物。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_open_and_classify() {
        for g in crate::samples::games_with("scr.arc") {
            let t = std::time::Instant::now();
            let params = Params::load(&g).unwrap();
            let no_pic = std::env::temp_dir().join("__no_workplace__");
            let lib = Library::open_game_with(&g, &no_pic, &params, false, &Progress::default(), true).unwrap();
            let t_lib = t.elapsed();
            let again = Library::open_game_with(&g, &no_pic, &params, false, &Progress::default(), true).unwrap();
            assert!(again.arcs.iter().zip(&lib.arcs).all(|(a, b)| a.members == b.members));
            assert!(lib.problems.is_empty(), "{:?}", lib.problems);
            let all = plans(&params);
            let missing: Vec<&str> = all.iter().flat_map(|p| &p.layers).map(|l| l.0.as_str()).filter(|r| !lib.has(r)).collect();
            eprintln!(
                "{:<4} 素材表 {:>6.0} ms  方案 {}（CG {}、其他 {}），找不到的引用 {:?}",
                crate::samples::short(&g),
                t_lib.as_secs_f64() * 1000.0,
                all.len(),
                all.iter().filter(|p| p.kind == PlanKind::Cg).count(),
                all.iter().filter(|p| p.kind != PlanKind::Cg).count(),
                missing,
            );
        }
    }
}
