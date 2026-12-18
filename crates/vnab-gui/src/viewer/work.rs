//! 立绘查看器的后台任务模块：构建图库、拉取并缓存条目详情（变体、图层名、合成问题）、
//! 缩略图工作池、预览渲染、游戏/自定义背景加载与目录扫描，所有结果通过 [`Msg`] 回传窗口。
//!
//! 打开查看器仅等待引擎分组索引（[`Gallery::index`]：表、名字、图层元数据，不解图），页签与分组列表立即可见；
//! 各组的变体、图层名（用于搜索）及无法合成的原因由后台多线程按“当前页优先”拉取，并存入本地缓存池
//! （`cache/host/viewer`，按 [`Gallery::stamp`] 校验封包路径、大小与修改时间），下次打开直接复用。缩略图与预览按需后台渲染。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use gpui::RenderImage;
use serde::{Deserialize, Serialize};
use vnab_core::Task;
use vnab_core::browse::{Animation, EngineSettings, Frame, Layered, MovieSource};
use vnab_core::engine::{Gallery, GalleryInfo, GalleryItem, GalleryMedia, Game, Shelf};

use super::logic;

/// 缩略图纹理长边像素上限。
pub const THUMB_PX: u32 = 400;
/// 背景列表中缩略图的长边像素上限。
pub const BG_THUMB_PX: u32 = 64;

/// 图库来源：复用主窗口已打开的 `Game`，共享封包索引与恢复的文件名，在查看器内部异步构建图库。
#[derive(Clone)]
pub struct Source {
    pub game: Arc<dyn Game>,
    pub settings: EngineSettings,
}

/// 单个索引分类及其条目列表。
#[derive(Debug, Clone, Default)]
pub struct Category {
    pub name: String,
    /// 所属查看器页签。
    pub shelf: Shelf,
    pub items: Vec<GalleryItem>,
}

/// 一组的详情（后台取，进缓存）：各张图、各张图的图层名（搜索用）、合不成的原因（引擎从数据看出来的）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Detail {
    pub variants: Vec<(String, String)>,
    pub layers: Vec<Vec<String>>,
    pub problems: Vec<Option<String>>,
}

pub struct Loaded {
    pub gallery: Arc<dyn Gallery>,
    pub cats: Vec<Category>,
    pub backgrounds: Vec<(String, String)>,
    /// 游戏工作目录：默认导出到其下的 `gallery\<page>`（[`vnab_core::workplace::gallery`]）。
    pub work: Option<PathBuf>,
    /// 缓存里的详情（同一份数据建的），和缓存文件的位置、游戏根目录、标识（None：引擎不让缓存）。
    pub cached: HashMap<String, Detail>,
    pub cache: Option<(PathBuf, PathBuf, String)>,
    /// 缓存损坏时的降级警告（不阻止打开图库，详情会在后台重建）。
    pub cache_warning: Option<String>,
    /// 读分组用了多久。
    pub took: std::time::Duration,
}

/// 解码后的 Live2D 模型结果与可选预选动作名。
pub type Live2dPreview = (Result<Arc<crate::preview::live2d::Bundle>, String>, Option<String>);

pub struct PreviewData {
    pub scene: Option<vnab_core::scene::Scene>,
    pub images: Vec<Arc<RenderImage>>,
    pub size: (u32, u32),
    /// 各帧的时长（毫秒，引擎给的；0 是没给）。
    pub delays: Vec<u32>,
    /// 各帧的像素（画布信息里取鼠标处的颜色）。
    pub frames: Vec<Arc<Frame>>,
    /// 分层图（图层面板用；不是分层图的是 None）。
    pub layered: Option<Layered>,
    /// 引擎自带动画播放与循环程序（`.amv` / `.asd` / `.ymv` / `.anm` / 动图等）。
    pub animation: Option<Animation>,
    /// 交互式 Live2D 解码结果与预选动作名。
    pub live2d: Option<Live2dPreview>,
    /// 流式影片来源（`.mpg` / `.mp4` / `.webm` / `.wmv` 等）。
    pub video: Option<MovieSource>,
}

/// 背景列表的一张缩略图：图和原图大小，或者画不出来的原因。
pub type BgThumb = Result<(Arc<RenderImage>, (u32, u32)), String>;

pub enum Msg {
    Loaded {
        generation: u64,
        result: Result<Loaded, String>,
    },
    /// 一组的详情（后台）。
    Detail {
        generation: u64,
        key: String,
        detail: Detail,
    },
    /// 详情都取完了。
    DetailsDone {
        generation: u64,
    },
    Thumb {
        generation: u64,
        key: (String, String),
        result: Result<Arc<RenderImage>, String>,
    },
    Infos {
        generation: u64,
        result: Result<Vec<(String, GalleryInfo)>, String>,
    },
    Preview {
        req: u64,
        /// E-mote 首帧已到、完整动画仍在后台生成。
        pending: bool,
        result: Result<PreviewData, String>,
    },
    Background {
        key: String,
        result: Result<(Arc<RenderImage>, Arc<Frame>), String>,
    },
    /// 背景列表的缩略图：键、图和原图大小。
    BgThumb {
        key: String,
        result: Result<(Arc<RenderImage>, (u32, u32)), String>,
    },
    Custom {
        files: Vec<PathBuf>,
        errors: Vec<String>,
    },
    Exported(String),
}

fn err_text(e: &anyhow::Error) -> String {
    format!("{e:#}")
}

// ---------------------------------------------------------------------- 缓存

/// 缓存文件：引擎给的标识（数据变了就不同）和各组的详情。MessagePack（二进制）。
#[derive(Serialize, Deserialize)]
struct CacheFile {
    stamp: String,
    items: Vec<(String, Detail)>,
}

/// 缓存放在本地缓存池的 `host/viewer` 下，文件名按游戏目录、引擎和界面语言隔离（FNV-1a）；里面记着源游戏目录与引擎标识，不一致就重建。
fn cache_path(game: &dyn Game) -> anyhow::Result<PathBuf> {
    let lang = vnab_core::i18n::lang_code();
    let id = format!("{}\u{1}{}\u{1}{lang}", game.engine().id(), game.root().display());
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in id.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    Ok(vnab_core::cache::dir(vnab_core::cache::Scope::host("viewer"))?.join(format!("{h:016x}_{lang}.bin")))
}

/// 读缓存：没有文件、标识不一致的是空的；文件损坏报错（显示在底栏，照样在后台重取）。
fn read_cache(path: &Path, stamp: &str) -> anyhow::Result<HashMap<String, Detail>> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(e) => return Err(anyhow::Error::from(e).context(path.display().to_string())),
    };
    let payload = vnab_core::cache::unwrap_source(&bytes);
    let f: CacheFile = rmp_serde::from_slice(payload).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    Ok(if f.stamp == stamp { f.items.into_iter().collect() } else { HashMap::new() })
}

/// 写缓存（附带游戏目录源路径信封，先写临时文件再改名）；缓存上限设为 0 时不落盘。
pub fn write_cache(path: &Path, source: Option<&Path>, stamp: &str, items: &HashMap<String, Detail>) -> anyhow::Result<()> {
    let limit = vnab_core::cache::max_bytes();
    if limit == 0 {
        return Ok(());
    }
    let mut list: Vec<(String, Detail)> = items.iter().map(|(k, d)| (k.clone(), d.clone())).collect();
    list.sort_by(|a, b| a.0.cmp(&b.0));
    let raw = rmp_serde::to_vec(&CacheFile { stamp: stamp.to_owned(), items: list })?;
    let bytes = match source {
        Some(src) => vnab_core::cache::wrap_source(src, &raw),
        None => raw,
    };
    if let Some(d) = path.parent() {
        vnab_core::fsx::create_dir(d)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(|e| anyhow::Error::from(e).context(tmp.display().to_string()))?;
    std::fs::rename(&tmp, path).map_err(|e| anyhow::Error::from(e).context(path.display().to_string()))?;
    schedule_cache_prune(limit);
    Ok(())
}

/// 将磁盘缓存清理节流至后台线程每 10 秒至多一次，避免频繁写入反复遍历整个缓存目录树。
fn schedule_cache_prune(limit: u64) {
    struct Reset(&'static AtomicBool);
    impl Drop for Reset {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }

    static EPOCH: std::sync::LazyLock<std::time::Instant> = std::sync::LazyLock::new(std::time::Instant::now);
    static LAST_PRUNE_MS: AtomicU64 = AtomicU64::new(0);
    static PRUNE_RUNNING: AtomicBool = AtomicBool::new(false);
    const MIN_INTERVAL_MS: u64 = 10_000;

    let now_ms = u64::try_from(EPOCH.elapsed().as_millis()).unwrap_or(u64::MAX).saturating_add(1);
    let prev = LAST_PRUNE_MS.load(Ordering::Relaxed);
    if prev != 0 && now_ms.saturating_sub(prev) < MIN_INTERVAL_MS {
        return;
    }
    if PRUNE_RUNNING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed).is_err() {
        return;
    }
    LAST_PRUNE_MS.store(now_ms, Ordering::Relaxed);
    std::thread::spawn(move || {
        let _guard = Reset(&PRUNE_RUNNING);
        let _ = vnab_core::cache::prune(limit);
    });
}

// ---------------------------------------------------------------------- 加载

/// 在后台线程构建图库（如需）与分组索引：仅收集分组（不解图、不枚举变体），详情随后由 [`DetailPool`] 拉取。
pub fn load(source: Source, generation: u64, task: Task, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let result = (|| -> anyhow::Result<Loaded> {
            let Source { game, settings } = source;
            task.stage(tr!("读取立绘数据", "Reading character data"), 0);
            let gallery =
                game.gallery(&settings, &task)?.ok_or_else(|| anyhow::anyhow!("{}", tr!("此引擎未提供立绘数据", "This engine provides no character data")))?;
            task.check()?;
            task.stage(tr!("整理分组", "Building groups"), 0);
            let cats = gallery.index().into_iter().map(|g| Category { name: g.name, shelf: g.shelf, items: g.items }).collect();
            task.stage(tr!("列出背景", "Listing backgrounds"), 0);
            let backgrounds = gallery.backgrounds();
            let cache = match gallery.stamp() {
                Some(stamp) => Some((cache_path(game.as_ref())?, game.root().to_path_buf(), stamp)),
                None => None,
            };
            let (cached, cache_warning) = match &cache {
                Some((p, _, stamp)) => match read_cache(p, stamp) {
                    Ok(c) => (c, None),
                    Err(e) => {
                        (HashMap::new(), Some(trf!("查看器缓存已损坏，正在后台重建：{e:#}", "Viewer cache was corrupted; rebuilding in the background: {e:#}")))
                    }
                },
                None => (HashMap::new(), None),
            };
            Ok(Loaded { gallery, cats, backgrounds, work: Some(game.work()), cached, cache, cache_warning, took: started.elapsed() })
        })()
        .map_err(|e| err_text(&e));
        let _ = tx.send(Msg::Loaded { generation, result });
    });
}

/// 一组的详情：各张图；数得出张数的组（不是要打开大文件的动态模型）再取各张图的信息（图层名、合不成的原因）。
fn detail(gallery: &dyn Gallery, key: &str, counted: bool) -> Detail {
    let variants = gallery.variants(key);
    let mut layers = Vec::with_capacity(variants.len());
    let mut problems = Vec::with_capacity(variants.len());
    for (v, _) in &variants {
        let info = if counted { gallery.info(key, v) } else { None };
        layers.push(
            info.as_ref()
                .map(|i| i.layers.iter().flat_map(|l| std::iter::once(l.name.clone()).chain((!l.label.is_empty()).then(|| l.label.clone()))).collect())
                .unwrap_or_default(),
        );
        problems.push(info.and_then(|i| i.problem));
    }
    Detail { variants, layers, problems }
}

/// 取详情的几个线程：队列里的键按顺序取，[`DetailPool::prefer`] 把一些键挪到最前（换到别的页时那一页先取）。
/// 扔掉（关窗口、重建图库）时线程在下一项之前停下。
/// 还没取的组（键, 引擎数得出张数）和叫醒用的条件变量。
type Queue = Arc<(Mutex<VecDeque<(String, bool)>>, Condvar)>;

pub struct DetailPool {
    queue: Queue,
    alive: Arc<AtomicBool>,
    left: Arc<AtomicUsize>,
}

impl DetailPool {
    /// `items`：(键, 引擎数得出张数)，当前页的在前。
    pub fn new(gallery: Arc<dyn Gallery>, items: Vec<(String, bool)>, generation: u64, tx: Sender<Msg>) -> Self {
        let left = Arc::new(AtomicUsize::new(items.len()));
        let queue = Arc::new((Mutex::new(items.into_iter().collect::<VecDeque<_>>()), Condvar::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let n = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(2, 8);
        for _ in 0..n {
            let (queue, alive, left, gallery, tx) = (queue.clone(), alive.clone(), left.clone(), gallery.clone(), tx.clone());
            std::thread::spawn(move || {
                loop {
                    if !alive.load(Ordering::Relaxed) {
                        return;
                    }
                    let next = queue.0.lock().unwrap_or_else(PoisonError::into_inner).pop_front();
                    let Some((key, counted)) = next else { return };
                    let d = detail(gallery.as_ref(), &key, counted);
                    if tx.send(Msg::Detail { generation, key, detail: d }).is_err() {
                        return;
                    }
                    if left.fetch_sub(1, Ordering::Relaxed) == 1 {
                        let _ = tx.send(Msg::DetailsDone { generation });
                    }
                }
            });
        }
        Self { queue, alive, left }
    }

    /// 把这些键挪到队列最前（还没取的）。
    pub fn prefer(&self, keys: &[String]) {
        let mut q = self.queue.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut front, back): (VecDeque<_>, VecDeque<_>) = q.drain(..).partition(|(k, _)| keys.contains(k));
        front.extend(back);
        *q = front;
    }

    /// 还没取完的组。
    #[must_use]
    pub fn left(&self) -> usize {
        self.left.load(Ordering::Relaxed)
    }
}

impl Drop for DetailPool {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
        self.queue.0.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }
}

/// 将 RGBA 帧转换为 GPUI 纹理。
fn texture(f: &Frame) -> anyhow::Result<Arc<RenderImage>> {
    crate::preview::render_image(f)
}

// ---------------------------------------------------------------------- 缩略图

struct Job {
    generation: u64,
    item: String,
    variant: String,
}

struct Shared {
    queue: Mutex<VecDeque<Job>>,
    cv: Condvar,
    generation: AtomicU64,
    alive: AtomicBool,
    busy: AtomicUsize,
}

/// 多线程缩略图渲染池，采用 LIFO 策略优先处理最新进入视野的请求；切换代数即丢弃旧条目排队任务，释放池时停止工作线程。
pub struct ThumbPool {
    shared: Arc<Shared>,
}

impl ThumbPool {
    pub fn new(gallery: Arc<dyn Gallery>, tx: Sender<Msg>) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            generation: AtomicU64::new(0),
            alive: AtomicBool::new(true),
            busy: AtomicUsize::new(0),
        });
        let n = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 4);
        for _ in 0..n {
            let (shared, gallery, tx) = (shared.clone(), gallery.clone(), tx.clone());
            std::thread::spawn(move || worker(&shared, gallery.as_ref(), &tx));
        }
        Self { shared }
    }

    /// 切换至新代数（新条目），丢弃所有旧排队任务。
    pub fn set_generation(&self, generation: u64) {
        self.shared.generation.store(generation, Ordering::Relaxed);
        self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    pub fn push(&self, generation: u64, item: String, variant: String) {
        let mut q = self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
        // 限制队列长度，淘汰早已滚出视野的旧请求。
        while q.len() >= 256 {
            q.pop_front();
        }
        q.push_back(Job { generation, item, variant });
        self.shared.cv.notify_one();
    }

    /// 当前排队中或渲染中的缩略图数量。
    #[must_use]
    pub fn pending(&self) -> usize {
        self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner).len() + self.shared.busy.load(Ordering::Relaxed)
    }
}

impl Drop for ThumbPool {
    fn drop(&mut self) {
        self.shared.alive.store(false, Ordering::Relaxed);
        self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner).clear();
        self.shared.cv.notify_all();
    }
}

fn worker(shared: &Shared, gallery: &dyn Gallery, tx: &Sender<Msg>) {
    loop {
        let job = {
            let mut q = shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if !shared.alive.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(j) = q.pop_back() {
                    break j;
                }
                q = shared.cv.wait(q).unwrap_or_else(PoisonError::into_inner);
            }
        };
        if job.generation != shared.generation.load(Ordering::Relaxed) {
            continue;
        }
        shared.busy.fetch_add(1, Ordering::Relaxed);
        let result = render_thumb(gallery, &job.item, &job.variant);
        shared.busy.fetch_sub(1, Ordering::Relaxed);
        if tx.send(Msg::Thumb { generation: job.generation, key: (job.item, job.variant), result }).is_err() {
            return;
        }
    }
}

fn render_thumb(gallery: &dyn Gallery, item: &str, variant: &str) -> Result<Arc<RenderImage>, String> {
    let single = gallery.thumb(item, variant, THUMB_PX).map_err(|e| err_text(&e))?;
    let first_owned;
    let first = match &single {
        Some(f) => f,
        None => {
            first_owned = gallery.render(item, variant, &Task::silent()).map_err(|e| err_text(&e))?;
            first_owned.first().ok_or_else(|| tr!("没有图像", "No image").to_owned())?
        }
    };
    let thumb = logic::thumbnail(first, THUMB_PX).ok_or_else(|| tr!("没有可显示的像素（整张透明）", "Nothing to show (fully transparent)").to_owned())?;
    texture(&thumb).map_err(|e| err_text(&e))
}

// ---------------------------------------------------------------------- 预览、详情与背景

struct CroppedLayerSource {
    inner: Arc<dyn vnab_core::browse::LayerSource>,
    x0: usize,
    y0: usize,
    cw: usize,
    ch: usize,
}

impl vnab_core::browse::LayerSource for CroppedLayerSource {
    fn compose(&self, own: &[bool]) -> anyhow::Result<Frame> {
        let f = self.inner.compose(own)?;
        Ok(logic::crop_frame(&f, self.x0, self.y0, self.cw, self.ch))
    }

    fn layer(&self, i: usize) -> anyhow::Result<Frame> {
        self.inner.layer(i)
    }
}

/// 裁边模式下保留分层图与图层面板：裁掉画布四周无任何图层覆盖的空白边距，平移各层坐标并包装合成源，
/// 使切换任意隐藏图层也不会被裁断。
fn trim_layered(mut l: Layered) -> anyhow::Result<Layered> {
    let Some((mut x0, mut y0, mut x1, mut y1)) = logic::opaque_box(std::slice::from_ref(&l.composite), 0)? else {
        return Ok(l);
    };
    let (w, h) = (l.width as usize, l.height as usize);
    if w == 0 || h == 0 {
        return Ok(l);
    }
    for layer in &l.layers {
        if !layer.pixels || layer.width <= 0 || layer.height <= 0 {
            continue;
        }
        let lx0 = layer.left.clamp(0, w as i64 - 1) as usize;
        let ly0 = layer.top.clamp(0, h as i64 - 1) as usize;
        let lx1 = (layer.left + layer.width - 1).clamp(0, w as i64 - 1) as usize;
        let ly1 = (layer.top + layer.height - 1).clamp(0, h as i64 - 1) as usize;
        x0 = x0.min(lx0);
        y0 = y0.min(ly0);
        x1 = x1.max(lx1);
        y1 = y1.max(ly1);
    }
    let (cw, ch) = (x1 - x0 + 1, y1 - y0 + 1);
    if cw == w && ch == h {
        return Ok(l);
    }
    l.composite = logic::crop_frame(&l.composite, x0, y0, cw, ch);
    l.width = cw as u32;
    l.height = ch as u32;
    for layer in &mut l.layers {
        layer.left -= x0 as i64;
        layer.top -= y0 as i64;
    }
    l.source = Arc::new(CroppedLayerSource { inner: l.source, x0, y0, cw, ch });
    Ok(l)
}

/// 渲染单个变体的预览（按需裁边）；分层变体（[`Gallery::layered`]）在开启裁边时仍保留完整图层数据供图层面板使用。
pub fn preview(gallery: Arc<dyn Gallery>, item: String, variant: String, trim: bool, req: u64, task: Task, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        // 长 E-mote 时间线先显示一张静图，避免完整帧序列生成期间舞台一直空白。
        if gallery.info(&item, &variant).is_some_and(|info| info.kind == "E-mote" && info.frames > 1) {
            let first = (|| -> anyhow::Result<Option<PreviewData>> {
                task.check()?;
                let Some(frame) = gallery.thumb(&item, &variant, 1024)? else { return Ok(None) };
                task.check()?;
                let frames = if trim { logic::trim_frames(vec![frame])? } else { vec![frame] };
                let size = frames.first().map_or((0, 0), |f| (f.width, f.height));
                let images = crate::preview::render_images(&frames, Some(&task))?;
                Ok(Some(PreviewData {
                    scene: None,
                    images,
                    size,
                    delays: vec![0],
                    frames: frames.into_iter().map(Arc::new).collect(),
                    layered: None,
                    animation: None,
                    live2d: None,
                    video: None,
                }))
            })();
            if let Ok(Some(data)) = first {
                let _ = tx.send(Msg::Preview { req, pending: true, result: Ok(data) });
            }
        }
        let result = (|| -> anyhow::Result<PreviewData> {
            task.check()?;
            match gallery.media(&item, &variant, &task)? {
                Some(GalleryMedia::Scene(scene)) => {
                    return Ok(PreviewData {
                        size: (scene.size[0], scene.size[1]),
                        scene: Some(scene),
                        images: vec![],
                        delays: vec![],
                        frames: vec![],
                        layered: None,
                        animation: None,
                        live2d: None,
                        video: None,
                    });
                }
                Some(GalleryMedia::Live2d { live2d, motion }) => {
                    let bundle = crate::preview::live2d::decode_bundle(&live2d, &task).map(Arc::new).map_err(|e| err_text(&e));
                    return Ok(PreviewData {
                        scene: None,
                        images: Vec::new(),
                        size: (0, 0),
                        delays: Vec::new(),
                        frames: Vec::new(),
                        layered: None,
                        animation: None,
                        live2d: Some((bundle, motion)),
                        video: None,
                    });
                }
                Some(GalleryMedia::Video(src)) => {
                    return Ok(PreviewData {
                        scene: None,
                        images: Vec::new(),
                        size: (0, 0),
                        delays: Vec::new(),
                        frames: Vec::new(),
                        layered: None,
                        animation: None,
                        live2d: None,
                        video: Some(src),
                    });
                }
                Some(GalleryMedia::Animation { frames, anim }) => {
                    let frames = if trim { logic::trim_frames(frames)? } else { frames };
                    let size = frames.first().map_or((0, 0), |f| (f.width, f.height));
                    let images = crate::preview::render_images(&frames, Some(&task))?;
                    let delays = frames.iter().map(|f| f.delay_ms).collect();
                    return Ok(PreviewData {
                        scene: None,
                        images,
                        size,
                        delays,
                        frames: frames.into_iter().map(Arc::new).collect(),
                        layered: None,
                        animation: Some(anim),
                        live2d: None,
                        video: None,
                    });
                }
                Some(GalleryMedia::Layered(l)) => {
                    let l = if trim { trim_layered(l)? } else { l };
                    let frames = vec![l.composite.clone()];
                    let size = (l.width, l.height);
                    let images = crate::preview::render_images(&frames, Some(&task))?;
                    return Ok(PreviewData {
                        scene: None,
                        images,
                        size,
                        delays: vec![0],
                        frames: frames.into_iter().map(Arc::new).collect(),
                        layered: Some(l),
                        animation: None,
                        live2d: None,
                        video: None,
                    });
                }
                None => {}
            }
            let f = gallery.render(&item, &variant, &task)?;
            let frames = if trim { logic::trim_frames(f)? } else { f };
            let size = frames.first().map_or((0, 0), |f| (f.width, f.height));
            let images = crate::preview::render_images(&frames, Some(&task))?;
            let delays = frames.iter().map(|f| f.delay_ms).collect();
            Ok(PreviewData {
                scene: None,
                images,
                size,
                delays,
                frames: frames.into_iter().map(Arc::new).collect(),
                layered: None,
                animation: None,
                live2d: None,
                video: None,
            })
        })()
        .map_err(|e| err_text(&e));
        let _ = tx.send(Msg::Preview { req, pending: false, result });
    });
}

/// 并行采集各变体的元数据并保持原始顺序。
fn collect_infos(gallery: &dyn Gallery, item: &str, variants: Vec<String>) -> Result<Vec<(String, GalleryInfo)>, String> {
    if variants.len() <= 1 {
        return Ok(variants.into_iter().filter_map(|v| gallery.info(item, &v).map(|i| (v, i))).collect());
    }
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(2, 8).min(variants.len());
    let next = AtomicUsize::new(0);
    let results: Vec<Vec<(usize, GalleryInfo)>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let next = &next;
                let variants = &variants;
                s.spawn(move || {
                    let mut local = Vec::new();
                    loop {
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        let Some(v) = variants.get(idx) else { break };
                        if let Some(info) = gallery.info(item, v) {
                            local.push((idx, info));
                        }
                    }
                    local
                })
            })
            .collect();
        let mut out = Vec::with_capacity(handles.len());
        for h in handles {
            out.push(h.join().map_err(|_| tr!("元信息读取工作线程异常中止", "Metadata worker thread panicked").to_owned())?);
        }
        Ok::<_, String>(out)
    })?;
    let mut slots: Vec<Option<GalleryInfo>> = (0..variants.len()).map(|_| None).collect();
    for part in results {
        for (idx, info) in part {
            if let Some(slot) = slots.get_mut(idx) {
                *slot = Some(info);
            }
        }
    }
    Ok(variants.into_iter().zip(slots).filter_map(|(v, i)| i.map(|info| (v, info))).collect())
}

/// 拉取条目下全部变体的元信息（供搜索、悬停提示与信息面板使用）。
pub fn infos(gallery: Arc<dyn Gallery>, item: String, variants: Vec<String>, generation: u64, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = collect_infos(gallery.as_ref(), &item, variants);
        let _ = tx.send(Msg::Infos { generation, result });
    });
}

/// 使用 `image` crate 解码本地图像文件。
pub fn decode_file(path: &Path) -> anyhow::Result<Frame> {
    let bytes = vnab_core::fsx::read(path)?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let e = path.extension().map(|x| x.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if matches!(e.as_str(), "ico" | "cur") || vnab_core::pe_icon::detect_icon(&bytes).is_some() {
        let (_, entries) = crate::model::decode_icon_frames(&bytes, &name)?;
        let best = entries
            .into_iter()
            .max_by_key(|x| u64::from(x.frame.width) * u64::from(x.frame.height))
            .ok_or_else(|| anyhow::anyhow!("{}", tr!("图标不含有效图像帧", "Icon contains no frames")))?;
        return Ok(best.frame);
    }
    let frames = crate::model::decode_standard_image(&e, &bytes, &name)?;
    frames.into_iter().next().ok_or_else(|| anyhow::anyhow!("{}", tr!("图像不含有效帧", "Image contains no frames")))
}

/// 将背景键解析为图像帧：`game:<键>` 取自图库，`custom:<文件>` 读自磁盘，`layer:…` 取自单层像素。
fn background_frame(gallery: &dyn Gallery, key: &str) -> anyhow::Result<Frame> {
    if let Some(path) = key.strip_prefix(super::store::BG_CUSTOM) {
        return decode_file(Path::new(path));
    }
    if let Some(spec) = key.strip_prefix(super::store::BG_LAYER) {
        // 格式：条目 \t 变体 \t 图层索引 \t 图层名
        let bad = || anyhow::anyhow!("{}", trf!("背景设置 {key} 格式无效", "The background setting {key} is broken"));
        let parts: Vec<&str> = spec.split('\t').collect();
        let [item, variant, index, name] = parts.as_slice() else { return Err(bad()) };
        let index = index.parse::<usize>().map_err(|_| bad())?;
        // 只取这一层自己的图；取不到就报错（不按层名去背景里找一张同名的）。
        return gallery
            .layer_image(item, variant, index)?
            .ok_or_else(|| anyhow::anyhow!("{}", trf!("无法获取该图层图像：{name}", "Cannot get the layer image: {name}")));
    }
    let name = key.strip_prefix(super::store::BG_GAME).unwrap_or(key);
    gallery.background(name)?.ok_or_else(|| anyhow::anyhow!("{}", trf!("未找到背景：{name}", "Background not found: {name}")))
}

/// 在后台线程加载指定背景。
pub fn background(gallery: Arc<dyn Gallery>, key: String, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = background_frame(gallery.as_ref(), &key).and_then(|f| Ok((texture(&f)?, Arc::new(f)))).map_err(|e| err_text(&e));
        let _ = tx.send(Msg::Background { key, result });
    });
}

/// 背景列表的缩略图（多线程并行解码并逐张回传）：键是完整的背景设置（`game:…`、`custom:…`）。
pub fn bg_thumbs(gallery: Arc<dyn Gallery>, keys: Vec<String>, tx: Sender<Msg>) {
    if keys.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 4).min(keys.len());
        let next = AtomicUsize::new(0);
        let closed = AtomicBool::new(false);
        std::thread::scope(|s| {
            for _ in 0..workers {
                let gallery = gallery.as_ref();
                let keys = &keys;
                let next = &next;
                let closed = &closed;
                let tx = tx.clone();
                s.spawn(move || {
                    loop {
                        if closed.load(Ordering::Relaxed) {
                            break;
                        }
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        let Some(key) = keys.get(idx) else { break };
                        let result = background_frame(gallery, key)
                            .and_then(|f| {
                                let size = (f.width, f.height);
                                let t = logic::thumbnail(&f, BG_THUMB_PX).ok_or_else(|| anyhow::anyhow!("{}", tr!("整张透明", "fully transparent")))?;
                                Ok((texture(&t)?, size))
                            })
                            .map_err(|e| err_text(&e));
                        if tx.send(Msg::BgThumb { key: key.clone(), result }).is_err() {
                            closed.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                });
            }
        });
    });
}

/// 递归扫描目录及其子目录下的图像文件并排序返回。
#[must_use]
pub fn scan_images(dirs: &[PathBuf]) -> (Vec<PathBuf>, Vec<String>) {
    let mut list = Vec::new();
    let mut errors = Vec::new();
    let mut stack: Vec<PathBuf> = dirs.to_vec();
    while let Some(d) = stack.pop() {
        let rd = match std::fs::read_dir(&d) {
            Ok(rd) => rd,
            Err(e) => {
                errors.push(trf!("无法读取背景目录 {}：{e}", "Cannot read background folder {}: {e}", d.display()));
                continue;
            }
        };
        for entry in rd {
            match entry {
                Ok(e) => {
                    let p = e.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if is_image(&p) {
                        list.push(p);
                    }
                }
                Err(e) => errors.push(trf!("读取目录项失败（{}）：{e}", "Failed to read entry in {}: {e}", d.display())),
            }
        }
    }
    list.sort();
    list.dedup();
    (list, errors)
}

#[must_use]
pub fn is_image(p: &Path) -> bool {
    p.extension().and_then(|x| x.to_str()).is_some_and(|e| crate::model::is_generic_image_ext(&e.to_ascii_lowercase()))
}

pub fn scan_custom(dirs: Vec<PathBuf>, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let (files, errors) = scan_images(&dirs);
        let _ = tx.send(Msg::Custom { files, errors });
    });
}

/// 导出范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Current,
    Group,
    All,
}

/// 单次导出任务参数。
pub struct ExportJob {
    pub gallery: Arc<dyn Gallery>,
    pub scope: Scope,
    /// [`Scope::Current`] / [`Scope::Group`] 时为具体 `(条目, 变体)` 列表；
    /// [`Scope::All`] 时为当前页全部条目 `(条目键, 空串)`，其变体按维度选择解析。
    pub items: Vec<(String, String)>,
    /// 已记忆的维度选择（供 [`Scope::All`] 按条目解析变体）。
    pub facets: BTreeMap<String, String>,
    pub out: PathBuf,
    pub options: vnab_core::engine::GalleryExport,
}

/// 在后台线程执行导出；[`Scope::All`] 按当前页所有条目及其维度选择逐项导出。
pub fn export(job: ExportJob, task: Task, tx: Sender<Msg>) {
    let ExportJob { gallery, scope, items, facets, out, options } = job;
    std::thread::spawn(move || {
        let items = if scope == Scope::All {
            items
                .into_iter()
                .flat_map(|(k, _)| {
                    let chosen = logic::resolve_facets(&gallery.facets_with(&k, &facets), &facets);
                    gallery.variants_with(&k, &chosen).into_iter().map(move |(v, _)| (k.clone(), v))
                })
                .collect()
        } else {
            items
        };
        task.stage(tr!("导出", "Export"), items.len() as u64);
        let msg = match gallery.export_with(&items, &out, &options, &task) {
            Ok(n) => {
                let errors = task.errors();
                match errors.first() {
                    None => format!("{} → {}", vnab_core::log::items(n, "张图", "pictures"), out.display()),
                    Some(e) => trf!(
                        "{} → {}，{} 项失败 — 第一项 {}：{}",
                        "{} → {}, {} failed — first {}: {}",
                        vnab_core::log::items(n, "张图", "pictures"),
                        out.display(),
                        vnab_core::log::count(errors.len()),
                        e.item,
                        e.error
                    ),
                }
            }
            Err(e) if vnab_core::task::is_cancelled(&e) => tr!("导出已停止", "Export stopped").to_owned(),
            Err(e) => trf!("导出失败：{}", "Export failed: {}", err_text(&e)),
        };
        let _ = tx.send(Msg::Exported(msg));
    });
}

/// 图层面板的导出：这一层自己的像素或按现在的显示状态合成的整图，写成 PNG（后台线程），结果写在底栏。
pub fn export_layer(
    source: Arc<dyn vnab_core::browse::LayerSource>, what: crate::preview::layers::LayerExport, own: Vec<bool>, path: PathBuf, tx: Sender<Msg>,
) {
    std::thread::spawn(move || {
        let result = (|| -> anyhow::Result<String> {
            let f = match what {
                crate::preview::layers::LayerExport::Layer(i) => source.layer(i)?,
                crate::preview::layers::LayerExport::Shown | crate::preview::layers::LayerExport::AllLayers => source.compose(&own)?,
            };
            crate::preview::write_png(&f, &path)?;
            Ok(format!("{}×{} → {}", f.width, f.height, path.display()))
        })();
        let _ = tx.send(Msg::Exported(result.unwrap_or_else(|e| trf!("导出失败：{}", "Export failed: {}", err_text(&e)))));
    });
}

/// 图层面板导出全部有像素的图层到一个文件夹（`<序号>_<名字>.png`，后台线程），结果写在底栏。
pub fn export_all_layers(source: Arc<dyn vnab_core::browse::LayerSource>, layers: Vec<(usize, String)>, dir: PathBuf, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = (|| -> anyhow::Result<String> {
            vnab_core::fsx::create_dir(&dir)?;
            for (i, name) in &layers {
                let f = source.layer(*i)?;
                crate::preview::write_png(&f, &dir.join(crate::preview::layer_png_name(*i, name)))?;
            }
            Ok(format!("{} → {}", vnab_core::log::items(layers.len(), "个图层", "layers"), dir.display()))
        })();
        let _ = tx.send(Msg::Exported(result.unwrap_or_else(|e| trf!("导出失败：{}", "Export failed: {}", err_text(&e)))));
    });
}

/// 顶栏“导出当前”在分层图修改过图层显隐时：按当前开关状态所见即所得合成并可选贴背景/裁边，经 `fsx::write` 导出 PNG。
pub fn export_layered_current(
    source: Arc<dyn vnab_core::browse::LayerSource>, own: Vec<bool>, trim: bool, background: Option<Frame>, path: PathBuf, tx: Sender<Msg>,
) {
    std::thread::spawn(move || {
        let result = (|| -> anyhow::Result<String> {
            let mut f = source.compose(&own)?;
            if let Some(bg) = background {
                f = logic::composite_over(&f, &bg)?;
            } else if trim {
                f = logic::trim_frames(vec![f])?.pop().ok_or_else(|| anyhow::anyhow!("{}", tr!("裁边结果为空帧", "Trimmed result has no frame")))?;
            }
            crate::preview::write_png(&f, &path)?;
            Ok(format!("{}×{} → {}", f.width, f.height, path.display()))
        })();
        let _ = tx.send(Msg::Exported(result.unwrap_or_else(|e| trf!("导出失败：{}", "Export failed: {}", err_text(&e)))));
    });
}

/// Export the displayed GPU result, including its exact time and random state.
pub fn export_scene_current(frame: Arc<Frame>, trim: bool, background: Option<Frame>, path: PathBuf, tx: Sender<Msg>) {
    std::thread::spawn(move || {
        let result = (|| -> anyhow::Result<String> {
            let f = if let Some(bg) = background {
                logic::composite_over(&frame, &bg)?
            } else if trim {
                logic::trim_frames(vec![(*frame).clone()])?.pop().ok_or_else(|| anyhow::anyhow!("empty frame"))?
            } else {
                (*frame).clone()
            };
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?
            }
            crate::preview::write_png(&f, &path)?;
            Ok(format!("{}×{} → {}", f.width, f.height, path.display()))
        })();
        let _ = tx.send(Msg::Exported(result.unwrap_or_else(|e| trf!("导出失败：{e:#}", "Export failed: {e:#}"))));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_images_recursively() {
        let dir = std::env::temp_dir().join(format!("vnab-viewer-scan-{}", std::process::id()));
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        for f in [dir.join("a.PNG"), sub.join("b.bmp"), dir.join("c.txt")] {
            std::fs::write(f, b"x").unwrap();
        }
        let (found, errs) = scan_images(std::slice::from_ref(&dir));
        assert!(errs.is_empty());
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|p| is_image(p)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decodes_png() {
        let dir = std::env::temp_dir().join(format!("vnab-viewer-png-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("x.png");
        image::RgbaImage::from_raw(2, 1, vec![1, 2, 3, 255, 4, 5, 6, 128]).unwrap().save(&path).unwrap();
        let f = decode_file(&path).unwrap();
        assert_eq!((f.width, f.height, f.channels), (2, 1, 4));
        assert_eq!(f.pixels, vec![1, 2, 3, 255, 4, 5, 6, 128]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 缓存：写了读得回来；标识换了（封包改过）是空的；坏文件报错。
    #[test]
    fn cache_round_trip() {
        let dir = std::env::temp_dir().join(format!("vnab-viewer-cache-{}", std::process::id()));
        let path = dir.join("x.bin");
        let mut items = HashMap::new();
        items.insert("0/1".to_owned(), Detail { variants: vec![("0".into(), "笑".into())], layers: vec![vec!["face".into()]], problems: vec![None] });
        write_cache(&path, Some(&dir), "a", &items).unwrap();
        assert_eq!(read_cache(&path, "a").unwrap(), items);
        assert!(read_cache(&path, "b").unwrap().is_empty());
        assert!(read_cache(&dir.join("none.bin"), "a").unwrap().is_empty());
        std::fs::write(&path, b"broken").unwrap();
        assert!(read_cache(&path, "a").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
