//! 基于引擎插件 [`Gallery`] 的立绘 / CG 查看器窗口。
//!
//! 包含立绘、CG 与其他 3 个独立页签（分类归属由 [`vnab_core::engine::GalleryGroup::shelf`] 决定）；
//! 列表、预览、缩放、搜索、面板宽度与折叠状态按页签独立保存，当前页签按游戏记忆，空页显示提示。
//!
//! 单页布局：分组列表（分类可折叠，按组名 / 图名 / 图层名搜索）→ 变体缩略图网格（后台工作池按需渲染，支持搜索与维度筛选）
//! → 可缩放预览舞台（含背景与动画控制）→ 右栏属性面板（画布、缩放、指针像素等）及分层图层的共享图层面板
//! （[`crate::preview::layers`]）。分组栏与缩略图栏支持折叠（`Ctrl+[` / `Ctrl+]`）。
//!
//! 打开窗口仅等待引擎分组索引；变体、图层名与无法合成的原因在后台按当前页优先加载并写入本地缓存池（[`work`]）。
//! 默认开启“隐藏无法合成的图”（缺素材、合成失败、仅占位层），并在状态栏显示计数。
//! 导出（当前 / 整组 / 全部）统一经 [`Gallery::export_with`] 执行；所有偏好持久化至 `%APPDATA%\vnab\viewer.toml`。

pub(crate) mod logic;
mod scene;
mod store;
mod view;
mod work;

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use gpui::{prelude::*, *};
use vnab_core::Task;
use vnab_core::browse::{EngineSettings, Frame, Layered};
use vnab_core::engine::{Facet, Gallery, GalleryExport, GalleryInfo, Game, Shelf};

use crate::input::{InputEvent, TextInput};
use crate::preview::layers::{self, LayerExport, LayerHost, LayerState};
use logic::{ItemText, Listed, Row, View};
use store::{BG_CHECKER, BG_CUSTOM, BG_GAME, BG_LAYER, BG_SOLID, ViewerSettings};
use work::{Category, Detail, DetailPool, Msg, PreviewData, Scope, Source, ThumbPool};

/// 触发缓存裁剪前保留的其他条目缩略图纹理上限。
const THUMB_CACHE: usize = 600;

/// 全局界面语言版本号；主窗口切换语言时递增，所有已打开的查看器窗口据此同步刷新。
static LANG_REV: AtomicU64 = AtomicU64::new(0);

/// 通知所有已打开的立绘查看器窗口界面语言已变更。
pub fn bump_language() {
    LANG_REV.fetch_add(1, Ordering::Relaxed);
}

/// 构造窗口标题（查看器名称 + 游戏目录名）。
fn window_title(game: &str) -> String {
    format!("{} — {game}", tr!("立绘查看器", "Character viewer"))
}

/// 图库中的 E-mote 条目使用去扩展名的标题；预览则保留 PSB/MTN 文件名。
fn focused_model_label(file: &str) -> &str {
    let leaf = file.rsplit(['/', '\\', '>']).next().unwrap_or(file);
    match leaf.rsplit_once('.') {
        Some((stem, ext)) if ext.eq_ignore_ascii_case("psb") || ext.eq_ignore_ascii_case("mtn") => stem,
        _ => leaf,
    }
}

/// 为指定游戏打开查看器（`name` 为游戏目录名）：窗口立即弹出并在内部构建图库（显示阶段进度）。
/// 复用主窗口已打开的 `Game` 实例以共享封包索引与恢复的文件名；CLI 传入 `work` 时覆盖默认导出工作目录。
pub fn open_game(game: Arc<dyn Game>, settings: EngineSettings, name: String, work: Option<PathBuf>, cx: &mut App) {
    open_game_with_focus(game, settings, name, work, None, cx);
}

/// 从 E-mote PSB 预览进入查看器；索引加载完毕后定位该模型并显示动作按钮。
pub fn open_game_focused(game: Arc<dyn Game>, settings: EngineSettings, name: String, work: Option<PathBuf>, member: String, cx: &mut App) {
    open_game_with_focus(game, settings, name, work, Some(member), cx);
}

fn open_game_with_focus(game: Arc<dyn Game>, settings: EngineSettings, name: String, work: Option<PathBuf>, focus_file: Option<String>, cx: &mut App) {
    let source = Source { game, settings };
    let screen = cx.primary_display().map(|d| {
        let s = d.bounds().size;
        (f32::from(s.width), f32::from(s.height))
    });
    let ((w, h), (min_w, min_h)) = viewer_window_geometry(screen);
    let bounds = Bounds::centered(None, size(px(w), px(h)), cx);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(min_w), px(min_h))),
        titlebar: Some(TitlebarOptions { title: Some(window_title(&name).into()), ..Default::default() }),
        ..Default::default()
    };
    let _ = cx.open_window(opts, move |window, cx| cx.new(|cx| Viewer::new(source, name, work, focus_file, window, cx)));
}

/// Keep the native title bar and its window controls inside the visible display.
fn viewer_window_geometry(screen: Option<(f32, f32)>) -> ((f32, f32), (f32, f32)) {
    match screen {
        Some((sw, sh)) if sw > 0. && sh > 0. => {
            let width = 1440_f32.min(sw * 0.92);
            let height = 900_f32.min(sh * 0.88);
            ((width, height), (760_f32.min(sw * 0.75), 480_f32.min(sh * 0.75)))
        }
        _ => ((1440., 900.), (760., 480.)),
    }
}

/// 切换页签时暂存的非当前页状态。
struct PageState {
    item: Option<String>,
    variant: Option<String>,
    view: View,
    /// 输入中的搜索文本（缩略图搜索与分组列表搜索）。
    query: String,
    group_query: String,
}

/// 页签在 `viewer.toml` 中的键名。
fn page_key(p: Shelf) -> &'static str {
    match p {
        Shelf::Sprite => "sprite",
        Shelf::Cg => "cg",
        Shelf::Other => "other",
    }
}

fn page_of(key: &str) -> Option<Shelf> {
    Shelf::ALL.into_iter().find(|p| page_key(*p) == key)
}

enum Phase {
    Loading,
    Failed(String),
    Ready,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanelKind {
    Groups,
    Thumbs,
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SliderKind {
    Frame = 0,
    Fps = 1,
    Red = 2,
    Green = 3,
    Blue = 4,
}

enum Drag {
    Pan {
        last: Point<Pixels>,
    },
    Panel {
        which: PanelKind,
        start_x: f32,
        start_w: f32,
    },
    Slider(SliderKind),
    /// 属性区与图层面板之间的分隔线：起始 y 与起始高度。
    Props {
        start_y: f32,
        start_h: f32,
    },
    /// Live2D 画布平移。
    Live2dPan(Point<Pixels>),
    /// Live2D 右侧分析面板调宽。
    Live2dPanel {
        x0: f32,
        w0: f32,
    },
    /// Live2D 参数滑块拖拽。
    Live2dParam {
        index: usize,
    },
    /// Live2D 动作时间轴拖拽。
    Live2dSeek,
    /// 视频时间轴拖拽。
    VideoSeek,
    /// 视频音量拖拽。
    VideoVol,
}

enum Popup {
    Background,
    Colour,
    Menu(crate::menu::MenuState<crate::menu::ViewerAction>),
}

type Key = (String, String);

/// 单次 33 ms 批量处理后台消息期间合并累计的 UI 刷新标记。
#[derive(Default)]
struct ReceiveBatch {
    status: bool,
    rows: bool,
    refilter: bool,
}

/// 计算条目整体不可显示的原因（所有变体均有问题或无变体）。
/// 对每个变体 O(1) 读取 `d.problems.get(idx)`，遇到首个正常变体立即返回 `None`。
fn compute_item_problem(key: &str, d: &Detail, failed: &HashMap<Key, String>) -> Option<String> {
    if d.variants.is_empty() {
        return Some(tr!("这一组没有图", "This group has no pictures").to_owned());
    }
    let mut uniq: Vec<String> = Vec::new();
    for (idx, (vkey, _)) in d.variants.iter().enumerate() {
        let reason = match d.problems.get(idx).and_then(Option::as_deref) {
            Some(r) => r,
            None if failed.is_empty() => return None,
            None => failed.get(&(key.to_owned(), vkey.clone())).map(String::as_str)?,
        };
        if !uniq.iter().any(|u| u == reason) {
            uniq.push(reason.to_owned());
        }
    }
    Some(uniq.join(tr!("；", "; ")))
}

pub struct Viewer {
    /// 游戏目录名（窗口标题见 [`window_title`]，设置按目录名记忆）。
    name: String,
    source: Source,
    /// 图库全部分类；`cats` 仅包含当前页签对应的分类。
    all_cats: Vec<Category>,
    /// 当前显示的页签。
    page: Shelf,
    /// 未显示页签的选中项、缩放与搜索状态（切回时恢复）。
    pages: HashMap<Shelf, PageState>,
    settings: ViewerSettings,
    saved: ViewerSettings,
    tx: Sender<Msg>,
    focus: FocusHandle,
    search: Entity<TextInput>,
    group_search: Entity<TextInput>,
    bg_filter: Entity<TextInput>,
    hex: Entity<TextInput>,
    query: String,
    group_query: String,
    bg_query: String,

    load_gen: u64,
    load_task: Task,
    phase: Phase,
    started: Instant,
    gallery: Option<Arc<dyn Gallery>>,
    cats: Vec<Category>,
    rows: Vec<Row>,
    /// 当前页各分类经搜索与隐藏过滤后的分组列表项。
    listed: Vec<Vec<Listed>>,
    /// 当前页因无可合成图像而被隐藏的分组：`(标签, 原因)`。
    hidden: Vec<(String, String)>,
    backgrounds: Vec<(String, String)>,
    /// 用户通过“更改…”指定的导出目录；`None` 时默认输出至 `<work>\gallery\<page>`。
    out_dir: Option<PathBuf>,
    /// 来自 `--work` 参数的工作目录覆盖值。
    work_override: Option<PathBuf>,
    /// 当前游戏的工作目录。
    work: Option<PathBuf>,
    pool: Option<ThumbPool>,

    /// 各条目详情（变体列表、图层名、合成问题），来自本地缓存或后台线程。
    details: HashMap<String, Detail>,
    /// 由 `details` 构建的变体问题索引 `item -> (variant -> problem)`，供 O(1) 查询。
    known_problems: HashMap<String, HashMap<String, String>>,
    /// 缓存的单条目问题摘要（在 `Detail` 到达或记录渲染失败时更新）。
    item_problems: HashMap<String, Option<String>>,
    texts: HashMap<String, ItemText>,
    detail_pool: Option<DetailPool>,
    /// 缓存文件路径、源游戏根目录与引擎标识；`cache_dirty` 标记写入后是否有新详情到达。
    cache: Option<(PathBuf, PathBuf, String)>,
    cache_dirty: bool,
    /// 分组索引耗时与后台详情加载耗时（运行中为 `None`）。
    load_took: Duration,
    details_started: Instant,
    details_took: Option<Duration>,
    from_cache: usize,

    item: Option<(usize, usize)>,
    /// 从封包 PSB 预览进入时聚焦的文件名；用完整标签匹配，重复名称拒绝猜测。
    focus_file: Option<String>,
    motion_scroll: ScrollHandle,
    facets_scroll: ScrollHandle,
    facets: Vec<Facet>,
    chosen: BTreeMap<String, String>,
    variants: Vec<(String, String)>,
    visible: Vec<usize>,
    variant: Option<String>,
    infos: HashMap<String, GalleryInfo>,
    item_gen: u64,

    thumbs: HashMap<Key, Result<Arc<RenderImage>, String>>,
    thumb_asked: HashSet<Key>,
    /// 缩略图或预览渲染失败的图像及其原因。
    failed: HashMap<Key, String>,

    preview: Option<PreviewData>,
    preview_key: Option<Key>,
    preview_err: Option<String>,
    /// 已显示 E-mote 首帧，完整动画仍在后台准备。
    motion_loading: bool,
    preview_req: u64,
    preview_task: Task,
    /// 当前显示的分层图像及其共享图层面板状态。
    layered: Option<(Layered, LayerState)>,
    /// 当前显示的交互式 Live2D 状态（共享主窗口完整的 2048px 舞台与 5 页分析面板）。
    live2d: Option<crate::preview::live2d::Live2dState>,
    scene: Option<scene::State>,
    scene_dialogue_scroll: ScrollHandle,
    /// 当前显示的流式视频播放器（复用无缝循环与 GPU 短循环缓存）。
    video: Option<crate::preview::VideoState>,
    /// 动画播放时钟（原生执行引擎动画程序的步进、隐藏帧、tick 速率与循环点）。
    anim: Option<crate::preview::anim::Clock>,
    /// Live2D 元数据页的滚动句柄与折叠分区集合。
    l2d_meta_scroll: ScrollHandle,
    l2d_meta_collapsed: HashSet<String>,
    frame: usize,
    last_tick: Instant,
    /// 用户手动设定的帧率；`None` 时按引擎自带逐帧时长播放，切换新分组后重置为 `None`。
    fps_manual: Option<u32>,
    view: View,
    /// 指针所在位置的画布像素坐标。
    pointer: Option<(u32, u32)>,

    bg: Option<(String, Arc<RenderImage>, Arc<Frame>)>,
    bg_pending: Option<String>,
    bg_thumbs: HashMap<String, work::BgThumb>,
    bg_thumbs_asked: bool,
    custom: Vec<PathBuf>,

    export: Option<Task>,
    status: String,

    drag: Option<Drag>,
    popup: Option<Popup>,
    stage_bounds: Rc<Cell<Bounds<Pixels>>>,
    sliders: [Rc<Cell<Bounds<Pixels>>>; 5],
    bg_button: Rc<Cell<Bounds<Pixels>>>,
    colour_button: Rc<Cell<Bounds<Pixels>>>,
    groups_scroll: UniformListScrollHandle,
    thumbs_scroll: UniformListScrollHandle,
    bg_scroll: ScrollHandle,
    props: crate::props::PropsState,
    parts_scroll: ScrollHandle,
    lang_rev: u64,
    title_dirty: bool,
    refocus: bool,
    _poll: gpui::Task<()>,
    _subs: Vec<Subscription>,
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.load_task.cancel();
        self.preview_task.cancel();
        if let Some(t) = &self.export {
            t.cancel();
        }
        self.sync_page_widths();
        let save_settings = if self.settings != self.saved {
            self.settings.normalize();
            Some(self.settings.clone())
        } else {
            None
        };
        let cache_job = if self.cache_dirty {
            self.cache_dirty = false;
            self.cache.take().map(|(path, source, stamp)| (path, source, stamp, std::mem::take(&mut self.details)))
        } else {
            None
        };
        if save_settings.is_some() || cache_job.is_some() {
            std::thread::spawn(move || {
                if let Some(s) = save_settings
                    && let Err(e) = ViewerSettings::path().and_then(|p| s.save(&p))
                {
                    eprintln!("{}", trf!("关闭查看器时保存设置失败：{e:#}", "Failed to save viewer settings on close: {e:#}"));
                }
                if let Some((path, source, stamp, details)) = cache_job {
                    let _ = work::write_cache(&path, Some(&source), &stamp, &details);
                }
            });
        }
    }
}

impl Viewer {
    fn new(source: Source, name: String, work_override: Option<PathBuf>, focus_file: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (mut settings, init_status) = match ViewerSettings::path().and_then(|p| ViewerSettings::load(&p)) {
            Ok(s) => (s, String::new()),
            Err(e) => (ViewerSettings::default(), format!("{e:#}")),
        };
        if let Some([g, t, i]) = settings.page_widths.get(page_key(Shelf::Sprite)).copied() {
            (settings.groups_w, settings.thumbs_w, settings.info_w) = (g, t, i);
        }
        let (tx, rx) = channel::<Msg>();
        let poll = cx.spawn(async move |weak, cx| {
            let mut fast = false;
            loop {
                cx.background_executor().timer(Duration::from_millis(if fast { 8 } else { 33 })).await;
                let msgs: Vec<Msg> = rx.try_iter().collect();
                let alive = weak.update(cx, |this, cx| {
                    let mut dirty = !msgs.is_empty();
                    let mut batch = ReceiveBatch::default();
                    for m in msgs {
                        this.receive(m, &mut batch, cx);
                    }
                    if batch.status {
                        this.update_status();
                    }
                    if batch.rows {
                        this.rebuild_rows();
                    }
                    if batch.refilter {
                        this.refilter();
                    }
                    dirty |= this.tick(cx);
                    if dirty {
                        cx.notify();
                    }
                    this.scene.as_ref().is_some_and(|s| this.settings.playing || s.pending())
                        || this.live2d.as_ref().is_some_and(|l| l.motion_playing)
                        || this.video.as_ref().is_some_and(|v| v.playing())
                        || this.anim.as_ref().is_some_and(|c| c.playing)
                        || (this.settings.playing && this.preview.as_ref().is_some_and(|p| p.images.len() > 1))
                });
                match alive {
                    Ok(active) => fast = active,
                    Err(_) => break,
                }
            }
        });
        let search = cx.new(|cx| TextInput::new(tr!("搜索：名字或图层", "Search: name or layer"), cx));
        let group_search = cx.new(|cx| TextInput::new(tr!("搜索分组、图名、图层名（Ctrl+F）", "Search groups, pictures, layers (Ctrl+F)"), cx));
        let bg_filter = cx.new(|cx| TextInput::new(tr!("筛选背景…", "Filter backgrounds…"), cx));
        let hex = cx.new(|cx| {
            let mut t = TextInput::new("#rrggbb", cx).monospace();
            t.set_text(settings.solid.clone(), cx);
            t
        });
        let subs = vec![
            cx.subscribe(&search, |this, inp, ev: &InputEvent, cx| match ev {
                InputEvent::Changed(t) => {
                    this.query = logic::normalize_query(t);
                    this.refilter();
                    cx.notify();
                }
                InputEvent::Submitted(_) | InputEvent::Dismissed => {
                    this.refocus = true;
                    cx.notify();
                }
                InputEvent::ContextMenu(pos) => this.open_text_input_menu(inp.clone(), *pos, cx),
            }),
            cx.subscribe(&group_search, |this, inp, ev: &InputEvent, cx| match ev {
                InputEvent::Changed(t) => {
                    this.group_query = logic::normalize_query(t);
                    this.rebuild_rows();
                    cx.notify();
                }
                InputEvent::Submitted(_) | InputEvent::Dismissed => {
                    this.refocus = true;
                    cx.notify();
                }
                InputEvent::ContextMenu(pos) => this.open_text_input_menu(inp.clone(), *pos, cx),
            }),
            cx.subscribe(&bg_filter, |this, _, ev: &InputEvent, cx| match ev {
                InputEvent::Changed(t) => {
                    this.bg_query = logic::normalize_query(t);
                    cx.notify();
                }
                InputEvent::Dismissed => {
                    this.popup = None;
                    this.refocus = true;
                    cx.notify();
                }
                InputEvent::Submitted(_) | InputEvent::ContextMenu(_) => {}
            }),
            cx.subscribe(&hex, |this, input, ev: &InputEvent, cx| match ev {
                InputEvent::Changed(t) | InputEvent::Submitted(t) => {
                    if let Some(c) = logic::parse_color(t) {
                        input.update(cx, |i, cx| i.set_invalid(false, cx));
                        this.settings.solid = logic::color_hex(c);
                        this.settings.background = BG_SOLID.into();
                        cx.notify();
                    } else {
                        let bad = !t.trim().is_empty();
                        input.update(cx, |i, cx| i.set_invalid(bad, cx));
                    }
                }
                InputEvent::Dismissed => {
                    this.popup = None;
                    this.refocus = true;
                    cx.notify();
                }
                InputEvent::ContextMenu(_) => {}
            }),
        ];
        let focus = cx.focus_handle();
        window.focus(&focus);
        let mut this = Self {
            name,
            source,
            all_cats: Vec::new(),
            page: Shelf::Sprite,
            pages: HashMap::new(),
            saved: settings.clone(),
            settings,
            tx,
            focus,
            search,
            group_search,
            bg_filter,
            hex,
            query: String::new(),
            group_query: String::new(),
            bg_query: String::new(),
            load_gen: 0,
            load_task: Task::silent(),
            phase: Phase::Loading,
            started: Instant::now(),
            gallery: None,
            cats: Vec::new(),
            rows: Vec::new(),
            listed: Vec::new(),
            hidden: Vec::new(),
            backgrounds: Vec::new(),
            out_dir: None,
            work_override,
            work: None,
            pool: None,
            details: HashMap::new(),
            known_problems: HashMap::new(),
            item_problems: HashMap::new(),
            texts: HashMap::new(),
            detail_pool: None,
            cache: None,
            cache_dirty: false,
            load_took: Duration::ZERO,
            details_started: Instant::now(),
            details_took: None,
            from_cache: 0,
            item: None,
            focus_file,
            motion_scroll: ScrollHandle::new(),
            facets_scroll: ScrollHandle::new(),
            facets: Vec::new(),
            chosen: BTreeMap::new(),
            variants: Vec::new(),
            visible: Vec::new(),
            variant: None,
            infos: HashMap::new(),
            item_gen: 0,
            thumbs: HashMap::new(),
            thumb_asked: HashSet::new(),
            failed: HashMap::new(),
            preview: None,
            preview_key: None,
            preview_err: None,
            motion_loading: false,
            preview_req: 0,
            preview_task: Task::silent(),
            layered: None,
            live2d: None,
            scene: None,
            scene_dialogue_scroll: ScrollHandle::new(),
            video: None,
            anim: None,
            l2d_meta_scroll: ScrollHandle::new(),
            l2d_meta_collapsed: HashSet::new(),
            frame: 0,
            last_tick: Instant::now(),
            fps_manual: None,
            view: View::default(),
            pointer: None,
            bg: None,
            bg_pending: None,
            bg_thumbs: HashMap::new(),
            bg_thumbs_asked: false,
            custom: Vec::new(),
            export: None,
            status: init_status,
            drag: None,
            popup: None,
            stage_bounds: Rc::default(),
            sliders: Default::default(),
            bg_button: Rc::default(),
            colour_button: Rc::default(),
            groups_scroll: UniformListScrollHandle::new(),
            thumbs_scroll: UniformListScrollHandle::new(),
            bg_scroll: ScrollHandle::new(),
            props: crate::props::PropsState::new(),
            parts_scroll: ScrollHandle::new(),
            lang_rev: LANG_REV.load(Ordering::Relaxed),
            title_dirty: false,
            refocus: false,
            _poll: poll,
            _subs: subs,
        };
        this.custom = this.settings.custom_files.iter().map(PathBuf::from).collect();
        if !this.settings.custom_dirs.is_empty() {
            work::scan_custom(this.settings.custom_dirs.iter().map(PathBuf::from).collect(), this.tx.clone());
        }
        this.start_load(cx);
        this
    }

    // ------------------------------------------------------------------ 加载

    /// （重新）构建图库及其分组索引，并重置当前显示状态。
    fn start_load(&mut self, cx: &mut Context<Self>) {
        self.load_task.cancel();
        self.load_task = Task::silent();
        self.load_gen += 1;
        self.phase = Phase::Loading;
        self.started = Instant::now();
        self.pool = None;
        self.detail_pool = None;
        self.gallery = None;
        self.cats.clear();
        self.all_cats.clear();
        self.pages.clear();
        self.rows.clear();
        self.details.clear();
        self.known_problems.clear();
        self.item_problems.clear();
        self.texts.clear();
        self.clear_item(cx);
        self.item = None;
        let source = self.source.clone();
        self.status = tr!("正在建图库…", "Building the gallery…").into();
        work::load(source, self.load_gen, self.load_task.clone(), self.tx.clone());
    }

    fn on_loaded(&mut self, l: work::Loaded, cx: &mut Context<Self>) {
        self.pool = Some(ThumbPool::new(l.gallery.clone(), self.tx.clone()));
        self.gallery = Some(l.gallery.clone());
        self.all_cats = l.cats;
        self.backgrounds = l.backgrounds;
        self.work = self.work_override.clone().or(l.work);
        self.cache = l.cache;
        self.load_took = l.took;
        self.from_cache = l.cached.len();
        for (k, d) in l.cached {
            self.add_detail(k, d);
        }
        self.phase = Phase::Ready;
        let focus = self.focus_file.as_ref().map(|name| {
            let name = focused_model_label(name);
            self.all_cats
                .iter()
                .flat_map(|cat| cat.items.iter().filter(move |item| item.label.eq_ignore_ascii_case(name)).map(move |item| (cat.shelf, item.key.clone())))
                .collect::<Vec<_>>()
        });
        if let Some(matches) = &focus
            && matches.len() != 1
        {
            let name = self.focus_file.as_deref().unwrap_or_default();
            self.phase = Phase::Failed(if matches.is_empty() {
                trf!("图库中找不到动作模型 {name}", "The gallery has no motion model named {name}")
            } else {
                trf!(
                    "图库中有 {} 个同名动作模型 {name}，无法确定当前文件",
                    "The gallery has {} motion models named {name}; the selected file is ambiguous",
                    matches.len()
                )
            });
            return;
        }
        let focus = focus.and_then(|matches| matches.into_iter().next());
        // 优先打开该游戏上次停留的页签，否则选择首个非空页签。
        let remembered = self.settings.last_page.get(&self.name).and_then(|k| page_of(k));
        let page = focus
            .as_ref()
            .map(|(shelf, _)| *shelf)
            .or_else(|| remembered.filter(|p| self.page_count(*p).0 > 0))
            .or_else(|| Shelf::ALL.into_iter().find(|p| self.page_count(*p).0 > 0))
            .unwrap_or(Shelf::Sprite);
        // 未命中缓存的条目按当前页签优先排队拉取详情。
        let mut todo: Vec<(String, bool)> = Vec::new();
        for first in [true, false] {
            for c in self.all_cats.iter().filter(|c| (c.shelf == page) == first) {
                todo.extend(c.items.iter().filter(|i| !self.details.contains_key(&i.key)).map(|i| (i.key.clone(), i.count.is_some())));
            }
        }
        self.details_started = Instant::now();
        self.details_took = todo.is_empty().then_some(Duration::ZERO);
        if !todo.is_empty() {
            self.detail_pool = Some(DetailPool::new(l.gallery, todo, self.load_gen, self.tx.clone()));
        }
        self.update_status();
        if let Some(warn) = l.cache_warning {
            self.status = warn;
        }
        let initial =
            focus.map(|(_, key)| PageState { item: Some(key), variant: None, view: View::default(), query: String::new(), group_query: String::new() });
        self.open_page(page, initial, cx);
        self.load_background(cx);
    }

    fn add_detail(&mut self, key: String, d: Detail) {
        self.texts.insert(key.clone(), ItemText::new(&d.variants, &d.layers));
        let mut known = HashMap::new();
        for (idx, (vkey, _)) in d.variants.iter().enumerate() {
            if let Some(Some(p)) = d.problems.get(idx) {
                known.insert(vkey.clone(), p.clone());
            }
        }
        if known.is_empty() {
            self.known_problems.remove(&key);
        } else {
            self.known_problems.insert(key.clone(), known);
        }
        let summary = compute_item_problem(&key, &d, &self.failed);
        self.item_problems.insert(key.clone(), summary);
        self.details.insert(key, d);
    }

    fn refresh_item_problem(&mut self, key: &str) {
        if let Some(d) = self.details.get(key) {
            let summary = compute_item_problem(key, d, &self.failed);
            self.item_problems.insert(key.to_owned(), summary);
        }
    }

    /// 更新加载完成后的状态栏：分组数、图像数、耗时及后台详情进度。
    fn update_status(&mut self) {
        let items: usize = self.all_cats.iter().map(|c| c.items.len()).sum();
        let pictures: usize = self.all_cats.iter().flat_map(|c| &c.items).map(|i| self.count_of(i)).sum();
        let mut s = trf!(
            "{}、{}、{} · 分组 {:.2} 秒",
            "{}, {}, {} · grouping {:.2} s",
            vnab_core::log::items(self.all_cats.len(), "个分类", "categories"),
            vnab_core::log::items(items, "组", "groups"),
            vnab_core::log::items(pictures, "张", "pictures"),
            self.load_took.as_secs_f32()
        );
        match (self.details_took, &self.detail_pool) {
            (Some(t), _) => {
                s += &trf!(
                    "，组内信息 {:.1} 秒（缓存 {}）",
                    ", details {:.1} s ({} cached)",
                    t.as_secs_f32(),
                    vnab_core::log::items(self.from_cache, "组", "groups")
                )
            }
            (None, Some(p)) => s += &trf!("，组内信息后台读取中（剩余 {} 组）", ", reading details in the background ({} left)", p.left()),
            (None, None) => {}
        }
        self.status = s;
    }

    /// 获取条目变体数：优先取索引值，其次取详情缓存，尚未读取时返回 0。
    fn count_of(&self, i: &vnab_core::engine::GalleryItem) -> usize {
        i.count.or_else(|| self.details.get(&i.key).map(|d| d.variants.len())).unwrap_or(0)
    }

    /// 统计指定页签的 `(分组数, 图像数)`。
    fn page_count(&self, page: Shelf) -> (usize, usize) {
        let cats = self.all_cats.iter().filter(|c| c.shelf == page);
        cats.flat_map(|c| &c.items).fold((0, 0), |(g, v), i| (g + 1, v + self.count_of(i)))
    }

    /// 当前页签对应的 `last_item` 记忆键。
    fn item_memory(&self) -> String {
        format!("{}\u{1}{}", self.name, page_key(self.page))
    }

    /// 切换页签：保存离开页的选中项、缩放、搜索与面板宽度。
    fn switch_page(&mut self, page: Shelf, cx: &mut Context<Self>) {
        if page == self.page || !matches!(self.phase, Phase::Ready) {
            return;
        }
        let query = self.search.read(cx).text().to_owned();
        let group_query = self.group_search.read(cx).text().to_owned();
        let left = PageState { item: self.item_key(), variant: self.variant.clone(), view: self.view, query, group_query };
        self.pages.insert(self.page, left);
        let old = page_key(self.page).to_owned();
        self.settings.page_widths.insert(old, [self.settings.groups_w, self.settings.thumbs_w, self.settings.info_w]);
        let state = self.pages.remove(&page);
        // 优先加载新页签的条目详情。
        if let Some(p) = &self.detail_pool {
            let keys: Vec<String> = self.all_cats.iter().filter(|c| c.shelf == page).flat_map(|c| c.items.iter().map(|i| i.key.clone())).collect();
            p.prefer(&keys);
        }
        self.open_page(page, state, cx);
    }

    /// 展示指定页签：载入其分类、面板宽度与选中项（优先用 `state`，其次用记忆项，否则选首项）。
    fn open_page(&mut self, page: Shelf, state: Option<PageState>, cx: &mut Context<Self>) {
        self.page = page;
        self.settings.last_page.insert(self.name.clone(), page_key(page).to_owned());
        if let Some([g, t, i]) = self.settings.page_widths.get(page_key(page)).copied() {
            (self.settings.groups_w, self.settings.thumbs_w, self.settings.info_w) = (g, t, i);
        }
        self.cats = self.all_cats.iter().filter(|c| c.shelf == page).cloned().collect();
        self.clear_item(cx);
        self.item = None;
        self.groups_scroll = UniformListScrollHandle::new();
        let query = state.as_ref().map(|s| s.query.clone()).unwrap_or_default();
        self.query = logic::normalize_query(&query);
        self.search.update(cx, |t, cx| t.set_text(query, cx));
        let group_query = state.as_ref().map(|s| s.group_query.clone()).unwrap_or_default();
        self.group_query = logic::normalize_query(&group_query);
        self.group_search.update(cx, |t, cx| t.set_text(group_query, cx));
        self.rebuild_rows();
        let wanted = state.as_ref().and_then(|s| s.item.clone()).or_else(|| self.settings.last_item.get(&self.item_memory()).cloned());
        let listed = |c: usize, i: usize| self.listed.get(c).is_some_and(|l| l.iter().any(|x| x.item == i));
        let pos = wanted
            .and_then(|k| self.cats.iter().enumerate().find_map(|(c, cat)| cat.items.iter().position(|i| i.key == k).map(|i| (c, i))))
            .filter(|&(c, i)| listed(c, i))
            .or_else(|| self.listed.iter().enumerate().find_map(|(c, l)| l.first().map(|x| (c, x.item))));
        let Some((c, i)) = pos else { return };
        // 展开所属分类，确保选中条目可见。
        if let Some(cat) = self.cats.get(c)
            && self.settings.collapsed.remove(&cat.name)
        {
            self.rebuild_rows();
        }
        self.select_item(c, i, state.as_ref().and_then(|s| s.variant.clone()), cx);
        if let Some(r) = self.rows.iter().position(|r| *r == Row::Item { cat: c, item: i }) {
            self.groups_scroll.scroll_to_item(r, ScrollStrategy::Center);
        }
        if let Some(s) = state {
            self.view = s.view;
        }
    }

    /// 将当前页的面板宽度同步写入 `settings.page_widths`。
    fn sync_page_widths(&mut self) {
        self.settings.page_widths.insert(page_key(self.page).to_owned(), [self.settings.groups_w, self.settings.thumbs_w, self.settings.info_w]);
    }

    /// 结束当前拖拽状态（包含鼠标在窗口外松开的情况）。
    fn finish_drag(&mut self) -> bool {
        let had = self.drag.take().is_some();
        if had {
            self.sync_page_widths();
        }
        if let Some((_, s)) = &mut self.layered {
            s.drag_end();
        }
        had
    }

    /// 查询单张图像无法显示的原因（引擎数据标注或渲染错误）。
    fn problem(&self, item: &str, variant: &str) -> Option<String> {
        if let Some(p) = self.known_problems.get(item).and_then(|m| m.get(variant)) {
            return Some(p.clone());
        }
        if self.failed.is_empty() {
            return None;
        }
        self.failed.get(&(item.to_owned(), variant.to_owned())).cloned()
    }

    /// O(1) 查询整组条目无法显示的缓存原因。
    fn item_problem(&self, key: &str) -> Option<String> {
        self.item_problems.get(key).cloned().flatten()
    }

    fn rebuild_rows(&mut self) {
        let hide = self.settings.hide_broken;
        self.hidden.clear();
        let mut listed = Vec::with_capacity(self.cats.len());
        for cat in &self.cats {
            let labels: Vec<&str> = cat.items.iter().map(|i| i.label.as_str()).collect();
            let texts: Vec<Option<&ItemText>> = cat.items.iter().map(|i| self.texts.get(&i.key)).collect();
            let mut hidden = vec![false; cat.items.len()];
            if hide {
                for (n, it) in cat.items.iter().enumerate() {
                    if let Some(why) = self.item_problem(&it.key)
                        && self.focus_file.as_ref().is_none_or(|name| !it.label.eq_ignore_ascii_case(focused_model_label(name)))
                    {
                        hidden[n] = true;
                        self.hidden.push((it.label.clone(), why));
                    }
                }
            }
            listed.push(logic::filter_items(&cat.name, &labels, &texts, &hidden, &self.group_query));
        }
        let names: Vec<String> = self.cats.iter().map(|c| c.name.clone()).collect();
        let counts: Vec<Vec<(usize, usize)>> =
            listed.iter().zip(&self.cats).map(|(l, cat)| l.iter().map(|x| (x.item, cat.items.get(x.item).map_or(0, |i| self.count_of(i)))).collect()).collect();
        self.rows = logic::flatten(&names, &counts, &self.settings.collapsed);
        self.listed = listed;
    }

    fn toggle_category(&mut self, cat: usize) {
        let Some(name) = self.cats.get(cat).map(|c| c.name.clone()) else { return };
        if !self.settings.collapsed.remove(&name) {
            self.settings.collapsed.insert(name);
        }
        self.rebuild_rows();
    }

    fn set_hide_broken(&mut self, on: bool) {
        self.settings.hide_broken = on;
        self.rebuild_rows();
        self.refilter();
    }

    /// 返回当前页的面板折叠状态：`[分组列表, 缩略图栏]`。
    fn folded(&self) -> [bool; 2] {
        self.settings.folded_panels.get(page_key(self.page)).copied().unwrap_or_default()
    }

    fn toggle_fold(&mut self, which: usize) {
        let mut f = self.folded();
        if let Some(x) = f.get_mut(which) {
            *x = !*x;
        }
        self.settings.folded_panels.insert(page_key(self.page).to_owned(), f);
    }

    fn info_folded(&self) -> bool {
        self.settings.info_folded.get(page_key(self.page)).copied().unwrap_or(false)
    }

    fn toggle_info_fold(&mut self) {
        let next = !self.info_folded();
        self.settings.info_folded.insert(page_key(self.page).to_owned(), next);
    }

    // ------------------------------------------------------------------ 后台消息

    fn receive(&mut self, m: Msg, batch: &mut ReceiveBatch, cx: &mut Context<Self>) {
        match m {
            Msg::Loaded { generation, result } if generation == self.load_gen => match result {
                Ok(l) => self.on_loaded(l, cx),
                Err(e) => {
                    self.status.clear();
                    self.phase = Phase::Failed(e);
                }
            },
            Msg::Loaded { .. } => {}
            Msg::Detail { generation, key, detail } if generation == self.load_gen => {
                let selected = self.item_key().as_deref() == Some(key.as_str()) && self.variants.is_empty();
                self.add_detail(key, detail);
                if selected && let Some((c, i)) = self.item {
                    self.select_item(c, i, None, cx);
                }
                self.cache_dirty = true;
                batch.status = true;
                batch.rows = true;
                batch.refilter = true;
            }
            Msg::DetailsDone { generation } if generation == self.load_gen => {
                self.details_took = Some(self.details_started.elapsed());
                self.write_cache();
                batch.status = true;
                batch.rows = true;
                batch.refilter = true;
            }
            Msg::Detail { .. } | Msg::DetailsDone { .. } => {}
            Msg::Thumb { generation, key, result } => {
                self.thumb_asked.remove(&key);
                if generation != self.item_gen {
                    if let Ok(img) = result {
                        cx.drop_image(img, None);
                    }
                    return;
                }
                if let Err(e) = &result {
                    let item_key = key.0.clone();
                    self.failed.insert(key.clone(), e.clone());
                    self.refresh_item_problem(&item_key);
                    if self.settings.hide_broken {
                        batch.rows = true;
                        batch.refilter = true;
                    }
                }
                if let Some(Ok(old)) = self.thumbs.insert(key, result) {
                    cx.drop_image(old, None);
                }
            }
            Msg::Infos { generation, result } if generation == self.item_gen => match result {
                Ok(infos) => {
                    self.infos = infos.into_iter().collect();
                    batch.refilter = true;
                }
                Err(e) => {
                    self.status = e;
                }
            },
            Msg::Infos { .. } => {}
            Msg::Preview { req, pending, result } if req == self.preview_req => {
                self.motion_loading = pending && result.is_ok();
                match result {
                    Ok(mut p) => {
                        self.drop_preview(cx);
                        self.frame = 0;
                        self.last_tick = Instant::now();
                        if let Some(scene) = p.scene.take() {
                            self.scene = Some(scene::State::new(scene));
                            self.scene_dialogue_scroll = ScrollHandle::new();
                        } else if let Some((bundle, motion)) = p.live2d.take() {
                            let mut l2d = crate::preview::live2d::Live2dState::new(bundle, cx);
                            if let Some(m) = motion.as_deref() {
                                l2d.select_motion_by_name(m);
                            }
                            self.live2d = Some(l2d);
                        } else if let Some(src) = p.video.take() {
                            let sound = crate::settings::Settings::load().map(|s| s.movie_sound).unwrap_or(true);
                            self.video = Some(crate::preview::VideoState::open_with(&src, self.settings.playing, sound));
                        } else {
                            let show_frame = self.settings.layer_frame;
                            self.layered = p.layered.take().map(|l| {
                                let s = LayerState::new(&l, show_frame, cx);
                                (l, s)
                            });
                            if let Some(anim) = p.animation.clone() {
                                let clock =
                                    crate::preview::anim::Clock::from_animation(anim, p.images.len(), self.settings.playing, 12.0, self.settings.anim_loop);
                                self.frame = clock.frame;
                                self.anim = Some(clock);
                            }
                        }
                        self.preview = Some(p);
                        self.preview_err = None;
                    }
                    Err(e) => {
                        self.drop_preview(cx);
                        if let Some(k) = self.preview_key.clone() {
                            let item_key = k.0.clone();
                            self.failed.insert(k, e.clone());
                            self.refresh_item_problem(&item_key);
                            if self.settings.hide_broken {
                                batch.rows = true;
                                batch.refilter = true;
                            }
                        }
                        self.preview_err = Some(e);
                    }
                }
            }
            Msg::Preview { result: Ok(p), .. } => {
                for img in p.images {
                    cx.drop_image(img, None);
                }
            }
            Msg::Preview { .. } => {}
            Msg::Background { key, result } => {
                if self.bg_pending.as_deref() == Some(key.as_str()) {
                    self.bg_pending = None;
                }
                match result {
                    Ok((img, frame)) if self.settings.background == key => {
                        if let Some((_, old, _)) = self.bg.replace((key, img, frame)) {
                            cx.drop_image(old, None);
                        }
                    }
                    Ok((img, _)) => cx.drop_image(img, None),
                    Err(e) => {
                        self.status = trf!("背景读取失败：{e}", "Cannot read the background: {e}");
                        if self.settings.background == key {
                            self.settings.background = BG_CHECKER.into();
                        }
                    }
                }
            }
            Msg::BgThumb { key, result } => {
                if let Some(Ok((old, _))) = self.bg_thumbs.insert(key, result) {
                    cx.drop_image(old, None);
                }
            }
            Msg::Custom { files, errors } => {
                let mut all: Vec<PathBuf> = self.settings.custom_files.iter().map(PathBuf::from).collect();
                for p in files {
                    if !all.contains(&p) {
                        all.push(p);
                    }
                }
                self.custom = all;
                if let Some(first_err) = errors.first() {
                    self.status = first_err.clone();
                }
            }
            Msg::Exported(s) => {
                self.export = None;
                self.status = s;
            }
        }
    }

    /// 有新增详情时在后台将详情缓存落盘。
    fn write_cache(&mut self) {
        if !self.cache_dirty {
            return;
        }
        let Some((path, source, stamp)) = self.cache.clone() else { return };
        let details = self.details.clone();
        self.cache_dirty = false;
        std::thread::spawn(move || {
            let _ = work::write_cache(&path, Some(&source), &stamp, &details);
        });
    }

    /// 当前帧停留时长：优先使用手动帧率，否则采用引擎逐帧时长（未提供时返回 `None`）。
    fn frame_step(&self) -> Option<Duration> {
        if let Some(fps) = self.fps_manual {
            return Some(Duration::from_secs_f32(1.0 / fps.clamp(1, 60) as f32));
        }
        let d = self.preview.as_ref()?.delays.get(self.frame).copied()?;
        (d > 0).then(|| Duration::from_millis(u64::from(d)))
    }

    /// 推进动画帧、同步界面语言与自动保存设置；需要重绘时返回 `true`。
    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        let mut dirty = false;
        let lang_now = LANG_REV.load(Ordering::Relaxed);
        if lang_now != self.lang_rev {
            self.lang_rev = lang_now;
            self.title_dirty = true;
            self.search.update(cx, |t, cx| t.set_placeholder(tr!("搜索：名字或图层", "Search: name or layer"), cx));
            self.group_search.update(cx, |t, cx| t.set_placeholder(tr!("搜索分组、图名、图层名（Ctrl+F）", "Search groups, pictures, layers (Ctrl+F)"), cx));
            self.bg_filter.update(cx, |t, cx| t.set_placeholder(tr!("筛选背景…", "Filter backgrounds…"), cx));
            if let Some((_, s)) = &mut self.layered {
                s.refresh_language(cx);
            }
            if let Some(l2d) = &mut self.live2d {
                l2d.refresh_language(cx);
            }
            self.start_load(cx);
            dirty = true;
        }
        // 拖拽面板或滑块期间暂不落盘，避免每次鼠标移动都写文件。
        if self.drag.is_none() && self.settings != self.saved {
            self.settings.normalize();
            if let Err(e) = ViewerSettings::path().and_then(|p| self.settings.save(&p)) {
                self.status = trf!("保存设置失败：{e:#}", "Cannot save the settings: {e:#}");
            }
            self.saved = self.settings.clone();
        }
        dirty |= matches!(self.phase, Phase::Loading) || self.export.is_some() || self.pool.as_ref().is_some_and(|p| p.pending() > 0);
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f64().min(0.25);
        if let Some(scene) = &mut self.scene {
            let elapsed = now.duration_since(self.last_tick).as_secs_f64();
            self.last_tick = now;
            // The worker performs bounded logical catch-up; UI stalls must not
            // silently discard elapsed time like a capped frame-delta clock.
            if let Some(result) = scene.tick(elapsed, self.settings.playing) {
                match result.and_then(|frame| crate::preview::render_image(&frame).map(|img| (frame, img)).map_err(|e| format!("{e:#}"))) {
                    Ok((frame, image)) => {
                        if let Some(p) = &mut self.preview {
                            for old in p.images.drain(..) {
                                cx.drop_image(old, None)
                            }
                            p.size = (frame.width, frame.height);
                            p.images.push(image);
                            p.frames = vec![Arc::new(frame)];
                        }
                        self.preview_err = None;
                    }
                    Err(error) => {
                        self.preview_err = Some(error);
                        self.settings.playing = false;
                    }
                }
                dirty = true;
            }
            return dirty || self.settings.playing;
        }
        if let Some(l2d) = &mut self.live2d {
            self.last_tick = now;
            dirty |= l2d.tick(dt, cx);
            return dirty;
        }
        if let Some(v) = &mut self.video {
            self.last_tick = now;
            let (redraw, _) = v.tick_with(self.settings.anim_loop, cx);
            dirty |= redraw;
            return dirty;
        }
        if let Some(clock) = &mut self.anim {
            self.last_tick = now;
            clock.loop_all = self.settings.anim_loop;
            if let Some(fps) = self.fps_manual.filter(|_| !clock.synced()) {
                clock.by_program = false;
                clock.fps = f64::from(fps.clamp(1, 60));
            } else if clock.program.is_some() {
                clock.by_program = true;
            }
            if clock.playing != self.settings.playing {
                clock.set_playing(self.settings.playing);
            }
            if clock.advance(dt) {
                if clock.synced() {
                    self.settings.playing = clock.playing;
                }
                self.frame = clock.frame;
                dirty = true;
            }
            return dirty;
        }
        let n = self.preview.as_ref().map_or(0, |p| p.images.len());
        if n > 1
            && self.settings.playing
            && let Some(step) = self.frame_step()
            && self.last_tick.elapsed() >= step
        {
            self.frame = (self.frame + 1) % n;
            self.last_tick = Instant::now();
            dirty = true;
        }
        dirty
    }

    // ------------------------------------------------------------------ 选择与切换

    fn drop_preview(&mut self, cx: &mut Context<Self>) {
        self.scene = None;
        if let Some(p) = self.preview.take() {
            for img in p.images {
                cx.drop_image(img, None);
            }
        }
        if let Some((_, s)) = self.layered.take() {
            s.release(cx);
        }
        if let Some(l2d) = self.live2d.take() {
            l2d.release(cx);
        }
        if let Some(v) = self.video.take() {
            for img in v.into_images() {
                cx.drop_image(img, None);
            }
        }
        self.anim = None;
        self.pointer = None;
    }

    /// 清空当前条目的变体列表（缩略图纹理按 [`THUMB_CACHE`] 上限继续缓存）。
    fn clear_item(&mut self, cx: &mut Context<Self>) {
        self.preview_task.cancel();
        self.preview_req += 1;
        self.drop_preview(cx);
        self.preview_key = None;
        self.preview_err = None;
        self.motion_loading = false;
        self.variants.clear();
        self.visible.clear();
        self.variant = None;
        self.facets.clear();
        self.chosen.clear();
        self.infos.clear();
        self.item_gen += 1;
        if let Some(p) = &self.pool {
            p.set_generation(self.item_gen);
        }
        self.thumb_asked.clear();
        if self.gallery.is_none() {
            for (_, t) in self.thumbs.drain() {
                if let Ok(img) = t {
                    cx.drop_image(img, None);
                }
            }
            self.failed.clear();
        }
    }

    fn item_key(&self) -> Option<String> {
        let (c, i) = self.item?;
        self.cats.get(c)?.items.get(i).map(|x| x.key.clone())
    }

    fn select_item(&mut self, c: usize, i: usize, prefer_variant: Option<String>, cx: &mut Context<Self>) {
        let keep = prefer_variant.or_else(|| self.variant.clone());
        let same = self.item == Some((c, i));
        self.clear_item(cx);
        self.item = Some((c, i));
        self.motion_scroll = ScrollHandle::new();
        if !same {
            self.facets_scroll = ScrollHandle::new();
            // 仅切换分组时重置缩放与平移；同组内切换变体保持当前视角。
            self.view = View::default();
        }
        // 每个分组初始均采用自带帧率。
        self.fps_manual = None;
        let (Some(g), Some(key)) = (self.gallery.clone(), self.item_key()) else { return };
        // 限制纹理缓存规模：超出上限时淘汰其他条目的缩略图。
        if self.thumbs.len() > THUMB_CACHE {
            let old: Vec<Key> = self.thumbs.keys().filter(|k| k.0 != key).cloned().collect();
            for k in old {
                if let Some(Ok(img)) = self.thumbs.remove(&k) {
                    cx.drop_image(img, None);
                }
            }
        }
        let memory = self.item_memory();
        self.settings.last_item.insert(memory, key.clone());
        self.facets = g.facets_with(&key, &self.settings.facets);
        self.chosen = logic::resolve_facets(&self.facets, &self.settings.facets);
        // 无维度筛选覆盖时直接复用已缓存的详情列表，避免阻塞 UI 线程。
        let dynamic = self.cats.get(c).and_then(|cat| cat.items.get(i)).is_some_and(|entry| entry.count.is_none());
        self.variants = if self.chosen.is_empty() {
            self.details.get(&key).map(|d| d.variants.clone()).unwrap_or_else(|| if dynamic { Vec::new() } else { g.variants(&key) })
        } else {
            g.variants_with(&key, &self.chosen)
        };
        if dynamic
            && self.variants.is_empty()
            && let Some(pool) = &self.detail_pool
        {
            pool.prefer(std::slice::from_ref(&key));
        }
        work::infos(g, key, self.variants.iter().map(|v| v.0.clone()).collect(), self.item_gen, self.tx.clone());
        self.refilter();
        self.thumbs_scroll = UniformListScrollHandle::new();
        let pick =
            keep.filter(|k| self.variants.iter().any(|v| &v.0 == k)).or_else(|| self.visible.first().and_then(|&i| self.variants.get(i)).map(|v| v.0.clone()));
        if let Some(v) = pick {
            self.select_variant(v);
        }
    }

    /// 在分组列表中选中条目：仅当组内图像命中搜索（`hits > 0`）时将分组搜索词同步到缩略图搜索框。
    fn pick_item(&mut self, c: usize, i: usize, cx: &mut Context<Self>) {
        if !self.group_query.is_empty() {
            let hits = self.listed.get(c).and_then(|l| l.iter().find(|x| x.item == i)).map_or(0, |x| x.hits);
            if hits > 0 {
                let q = self.group_search.read(cx).text().to_owned();
                self.query = logic::normalize_query(&q);
                self.search.update(cx, |t, cx| t.set_text(q, cx));
            } else if !self.query.is_empty() {
                self.query.clear();
                self.search.update(cx, |t, cx| t.set_text(String::new(), cx));
            }
        }
        self.select_item(c, i, None, cx);
    }

    fn set_facet(&mut self, key: String, value: String, cx: &mut Context<Self>) {
        self.settings.facets.insert(key, value);
        if let Some((c, i)) = self.item {
            let cur = self.variant.clone();
            self.select_item(c, i, cur, cx);
        }
    }

    fn refilter(&mut self) {
        let q = &self.query;
        let item = self.item_key().unwrap_or_default();
        let hide = self.settings.hide_broken;
        self.visible = self
            .variants
            .iter()
            .enumerate()
            .filter(|(_, (k, label))| {
                let layers: Vec<String> = self.infos.get(k).map(|i| i.layers.iter().map(|l| l.name.clone()).collect()).unwrap_or_default();
                logic::matches(q, label, k, &layers)
            })
            .filter(|(_, (k, _))| !hide || (self.problem(&item, k).is_none() && self.infos.get(k).is_none_or(|i| i.problem.is_none())))
            .map(|(i, _)| i)
            .collect();
    }

    fn select_variant(&mut self, v: String) {
        self.variant = Some(v);
        self.parts_scroll = ScrollHandle::new();
        self.request_preview();
    }

    fn request_preview(&mut self) {
        self.scene = None;
        // Never keep a previous item's audio device running while the next preview loads.
        if self.anim.as_ref().is_some_and(|clock| clock.synced()) {
            self.anim = None;
        }
        self.preview_task.cancel();
        self.preview_task = Task::silent();
        self.preview_req += 1;
        self.preview_err = None;
        self.motion_loading = false;
        let (Some(g), Some(item), Some(v)) = (self.gallery.clone(), self.item_key(), self.variant.clone()) else { return };
        self.preview_key = Some((item.clone(), v.clone()));
        work::preview(g, item, v, self.settings.trim, self.preview_req, self.preview_task.clone(), self.tx.clone());
    }

    fn request_thumb(&mut self, item: &str, variant: &str) {
        let key = (item.to_owned(), variant.to_owned());
        if self.thumbs.contains_key(&key) || self.thumb_asked.contains(&key) {
            return;
        }
        let Some(pool) = &self.pool else { return };
        pool.push(self.item_gen, key.0.clone(), key.1.clone());
        self.thumb_asked.insert(key);
    }

    /// 键盘在可见缩略图网格中按 `delta` 步进（左右 `±1`，上下 `±cols`）。
    fn step_grid(&mut self, delta: isize) {
        let keys: Vec<String> = self.visible.iter().filter_map(|&i| self.variants.get(i).map(|v| v.0.clone())).collect();
        let Some(next) = logic::grid_step(&keys, self.variant.as_ref(), delta) else { return };
        if self.variant.as_ref() != Some(&next) {
            if let Some(pos) = keys.iter().position(|k| *k == next) {
                let cols = logic::grid_cols(view::grid_width(self.settings.thumbs_w), view::CELL_W, view::GAP);
                self.thumbs_scroll.scroll_to_item(pos / cols, if delta < 0 { ScrollStrategy::Top } else { ScrollStrategy::Bottom });
            }
            self.select_variant(next);
        }
    }

    fn set_trim(&mut self, on: bool) {
        self.settings.trim = on;
        self.request_preview();
    }

    fn info(&self) -> Option<&GalleryInfo> {
        self.variant.as_ref().and_then(|v| self.infos.get(v))
    }

    // ------------------------------------------------------------------ 背景管理

    fn set_background(&mut self, key: String, cx: &mut Context<Self>) {
        self.settings.background = key;
        self.load_background(cx);
    }

    /// 延迟加载所选的游戏背景或自定义背景。
    fn load_background(&mut self, cx: &mut Context<Self>) {
        let key = self.settings.background.clone();
        if !(key.starts_with(BG_GAME) || key.starts_with(BG_CUSTOM) || key.starts_with(BG_LAYER)) {
            return;
        }
        if self.bg.as_ref().is_some_and(|b| b.0 == key) || self.bg_pending.as_deref() == Some(key.as_str()) {
            return;
        }
        let Some(g) = self.gallery.clone() else { return };
        if let Some((_, old, _)) = self.bg.take() {
            cx.drop_image(old, None);
        }
        self.bg_pending = Some(key.clone());
        work::background(g, key, self.tx.clone());
    }

    /// 打开背景列表弹窗；首次打开时在后台解码缩略图。
    fn open_bg_popup(&mut self) {
        self.popup = if matches!(self.popup, Some(Popup::Background)) { None } else { Some(Popup::Background) };
        if matches!(self.popup, Some(Popup::Background))
            && !self.bg_thumbs_asked
            && let Some(g) = self.gallery.clone()
        {
            self.bg_thumbs_asked = true;
            let keys = self.backgrounds.iter().map(|(k, _)| format!("{BG_GAME}{k}")).chain(self.custom.iter().map(|p| format!("{BG_CUSTOM}{}", p.display())));
            work::bg_thumbs(g, keys.collect(), self.tx.clone());
        }
    }

    fn open_context_menu(
        &mut self, id: &'static str, anchor: crate::menu::MenuAnchor, model: crate::menu::MenuModel<crate::menu::ViewerAction>, cx: &mut Context<Self>,
    ) {
        self.popup = crate::menu::MenuState::new(id, anchor, model).map(Popup::Menu);
        cx.notify();
    }

    fn open_text_input_menu(&mut self, input: Entity<TextInput>, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let (has_sel, has_text) = {
            let r = input.read(cx);
            (r.has_selection(), !r.text().is_empty())
        };
        let target = input.clone();
        let model =
            crate::menu::registry::build_text_input_menu(has_sel, has_text, move |op| crate::menu::ViewerAction::TextInput { input: target.clone(), op });
        self.open_context_menu("viewer-input-menu", crate::menu::MenuAnchor::Cursor(pos), model, cx);
    }

    fn open_props_menu(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let model = crate::menu::registry::build_props_menu(
            self.props.selected_text(),
            self.props.all_text(),
            crate::menu::ViewerAction::CopyText,
            crate::menu::ViewerAction::SelectAllProps,
        );
        self.open_context_menu("viewer-props-menu", crate::menu::MenuAnchor::Cursor(pos), model, cx);
    }

    fn menu_action(&mut self, act: crate::menu::ViewerAction, window: &mut Window, cx: &mut Context<Self>) {
        self.popup = None;
        match act {
            crate::menu::ViewerAction::Layer(la) => layers::dispatch_menu_action(self, la, cx),
            crate::menu::ViewerAction::CopyText(t) => {
                cx.write_to_clipboard(ClipboardItem::new_string(t));
            }
            crate::menu::ViewerAction::SelectAllProps => self.props.select_all(),
            crate::menu::ViewerAction::StageFit => self.view = View::default(),
            crate::menu::ViewerAction::StageActual => self.view.actual(),
            crate::menu::ViewerAction::StageToggleTrim => {
                let on = !self.settings.trim;
                self.set_trim(on);
            }
            crate::menu::ViewerAction::ExportCurrent => self.export(Scope::Current, cx),
            crate::menu::ViewerAction::ExportGroup => self.export(Scope::Group, cx),
            crate::menu::ViewerAction::ExportPage => self.export(Scope::All, cx),
            crate::menu::ViewerAction::PickGroup { cat, item } => {
                window.focus(&self.focus);
                if self.item != Some((cat, item)) {
                    self.pick_item(cat, item, cx);
                }
            }
            crate::menu::ViewerAction::SelectVariant(v) => {
                window.focus(&self.focus);
                if self.variant.as_deref() != Some(v.as_str()) {
                    self.select_variant(v);
                }
            }
            crate::menu::ViewerAction::TextInput { input, op } => {
                input.update(cx, |e, cx| e.apply_menu_op(op, window, cx));
                window.focus(&input.read(cx).focus_handle(cx));
            }
        }
        cx.notify();
    }

    fn on_capture_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match &mut self.popup {
            Some(Popup::Menu(state)) => match crate::menu::handle_menu_key(state, ev) {
                crate::menu::MenuKeyOutcome::Ignored => {}
                crate::menu::MenuKeyOutcome::Consumed => {
                    cx.stop_propagation();
                    window.prevent_default();
                    cx.notify();
                }
                crate::menu::MenuKeyOutcome::Dismiss => {
                    cx.stop_propagation();
                    window.prevent_default();
                    self.popup = None;
                    cx.notify();
                }
                crate::menu::MenuKeyOutcome::Activate(act) => {
                    cx.stop_propagation();
                    window.prevent_default();
                    self.menu_action(act, window, cx);
                }
            },
            Some(Popup::Background | Popup::Colour) if ev.keystroke.key.as_str() == "escape" => {
                cx.stop_propagation();
                window.prevent_default();
                self.popup = None;
                self.refocus = true;
                cx.notify();
            }
            _ => {}
        }
    }

    /// 获取用于“带背景导出”的背景帧（棋盘格返回 `Ok(None)`，表示无背景）。
    /// 若游戏背景或自定义背景尚未就绪或加载失败则返回错误，避免导出尺寸与观感不符的图像。
    fn background_frame(&self) -> Result<Option<Frame>, String> {
        match self.settings.background.as_str() {
            BG_CHECKER => Ok(None),
            BG_SOLID => Ok(Some(logic::solid_frame(self.settings.solid_rgb()))),
            k => match self.bg.as_ref().filter(|b| b.0 == k) {
                Some(b) => Ok(Some(b.2.as_ref().clone())),
                None if self.bg_pending.as_deref() == Some(k) => {
                    Err(tr!("背景还没载入完，等一下再导出", "The background is still loading; export again in a moment").to_owned())
                }
                None => Err(tr!("背景没有载入（读取失败），不能带背景导出", "The background is not loaded (it failed); cannot export with it").to_owned()),
            },
        }
    }

    /// “设为背景”：通过图库加载当前图像的底层作为背景。
    fn bottom_as_background(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.info().and_then(|i| i.layers.first()).map(|l| l.name.clone()) else { return };
        let (Some(item), Some(variant)) = (self.item_key(), self.variant.clone()) else { return };
        self.set_background(format!("{BG_LAYER}{item}\t{variant}\t0\t{name}"), cx);
    }

    fn import_images(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(tr!("选择背景图片（PNG / BMP / JPEG…）", "Choose background images (PNG / BMP / JPEG…)").into()),
        });
        cx.spawn(async move |weak, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let _ = weak.update(cx, |this, cx| {
                let files: Vec<PathBuf> = paths.into_iter().filter(|p| work::is_image(p)).collect();
                if files.is_empty() {
                    this.status = tr!("没有可用的图片（支持 PNG、BMP、JPEG、GIF、WebP、TGA）", "No usable image (PNG, BMP, JPEG, GIF, WebP, TGA)").into();
                }
                for f in &files {
                    let s = f.display().to_string();
                    if !this.settings.custom_files.contains(&s) {
                        this.settings.custom_files.push(s);
                    }
                    if !this.custom.contains(f) {
                        this.custom.insert(0, f.clone());
                    }
                }
                this.bg_thumbs_asked = false;
                if let Some(f) = files.first() {
                    this.set_background(format!("{BG_CUSTOM}{}", f.display()), cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn import_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr!("选择放背景图片的文件夹", "Choose a folder of background images").into()),
        });
        cx.spawn(async move |weak, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let _ = weak.update(cx, |this, cx| {
                for p in paths {
                    let s = p.display().to_string();
                    if !this.settings.custom_dirs.contains(&s) {
                        this.settings.custom_dirs.push(s);
                    }
                }
                this.bg_thumbs_asked = false;
                work::scan_custom(this.settings.custom_dirs.iter().map(PathBuf::from).collect(), this.tx.clone());
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_custom(&mut self) {
        self.settings.custom_files.clear();
        self.settings.custom_dirs.clear();
        self.custom.clear();
        if self.settings.background.starts_with(BG_CUSTOM) {
            self.settings.background = BG_CHECKER.into();
        }
    }

    fn set_colour_channel(&mut self, channel: usize, value: u8, cx: &mut Context<Self>) {
        let mut c = self.settings.solid_rgb();
        if let Some(x) = c.get_mut(channel) {
            *x = value;
        }
        self.settings.solid = logic::color_hex(c);
        self.settings.background = BG_SOLID.into();
        let text = self.settings.solid.clone();
        self.hex.update(cx, |t, cx| t.set_text(text, cx));
    }

    fn set_solid(&mut self, c: [u8; 3], cx: &mut Context<Self>) {
        self.settings.solid = logic::color_hex(c);
        self.settings.background = BG_SOLID.into();
        let text = self.settings.solid.clone();
        self.hex.update(cx, |t, cx| t.set_text(text, cx));
    }

    // ------------------------------------------------------------------ 导出

    fn group_items(&self) -> Vec<(String, String)> {
        let Some(item) = self.item_key() else { return Vec::new() };
        self.visible.iter().filter_map(|&i| self.variants.get(i)).map(|v| (item.clone(), v.0.clone())).collect()
    }

    fn export(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if self.export.is_some() {
            return;
        }
        let items = match scope {
            Scope::Current => match (self.item_key(), self.variant.clone()) {
                (Some(i), Some(v)) => vec![(i, v)],
                _ => return,
            },
            Scope::Group => self.group_items(),
            // 导出当前页全部条目（各条目变体按已记忆的维度选择解析）。
            Scope::All => self.cats.iter().flat_map(|c| &c.items).map(|i| (i.key.clone(), String::new())).collect(),
        };
        if items.is_empty() {
            return;
        }
        match self.export_dir() {
            Some(dir) => self.start_export(scope, items, dir),
            None => self.ask_out_dir(Some((scope, items)), cx),
        }
    }

    fn start_export(&mut self, scope: Scope, items: Vec<(String, String)>, out: PathBuf) {
        let Some(gallery) = self.gallery.clone() else { return };
        let background = if self.settings.with_background {
            match self.background_frame() {
                Ok(b) => b,
                Err(e) => {
                    self.status = e;
                    return;
                }
            }
        } else {
            None
        };
        if scope == Scope::Current && self.scene.is_some() {
            let Some((scene, request)) = self.scene.as_ref().and_then(|s| s.snapshot()) else {
                self.status = tr!("画面尚未就绪", "The frame is not ready").into();
                return;
            };
            let label = self.variant.as_ref().and_then(|v| self.variants.iter().find(|x| &x.0 == v)).map(|x| x.1.as_str()).unwrap_or("frame");
            let base = crate::preview::sanitize_file_name(label);
            self.export = Some(Task::silent());
            work::export_scene_sample(scene, request, self.settings.trim, background, out.join(format!("{base}.png")), self.tx.clone());
            return;
        }
        // 分层图在图层面板改过显隐时，“导出当前”按当前开关所见即所得合成导出。
        if scope == Scope::Current
            && let Some((l, s)) = &self.layered
            && s.own != l.own()
        {
            let label = self.variant.as_ref().and_then(|v| self.variants.iter().find(|x| &x.0 == v)).map(|x| x.1.clone()).unwrap_or_default();
            let base = crate::preview::sanitize_file_name(if label.is_empty() { "image" } else { &label });
            let path = out.join(format!("{base}.png"));
            let task = Task::silent();
            self.export = Some(task);
            work::export_layered_current(l.source.clone(), s.own.clone(), self.settings.trim, background, path, self.tx.clone());
            return;
        }
        let options = GalleryExport { trim: self.settings.trim && background.is_none(), background };
        let task = Task::silent();
        self.export = Some(task.clone());
        let job = work::ExportJob { gallery, scope, items, facets: self.settings.facets.clone(), out, options };
        work::export(job, task, self.tx.clone());
    }

    /// 当前页的默认导出目录：用户指定目录优先，否则为 `<work>\gallery\<page>`。
    fn export_dir(&self) -> Option<PathBuf> {
        self.out_dir.clone().or_else(|| self.work.as_ref().map(|w| vnab_core::workplace::gallery(self.page).under(w)))
    }

    /// 弹出目录选择框设置输出路径；提供 `then` 时选完后立即开始导出。
    fn ask_out_dir(&mut self, then: Option<(Scope, Vec<(String, String)>)>, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr!("选择导出到的文件夹", "Choose the export folder").into()),
        });
        cx.spawn(async move |weak, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(dir) = paths.into_iter().next() else { return };
            let _ = weak.update(cx, |this, cx| {
                this.out_dir = Some(dir.clone());
                if let Some((scope, items)) = then {
                    this.start_export(scope, items, dir);
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ------------------------------------------------------------------ 输入与交互

    fn inputs_focused(&self, window: &Window, cx: &App) -> bool {
        [&self.search, &self.group_search, &self.bg_filter, &self.hex].iter().any(|e| e.focus_handle(cx).is_focused(window))
            || self.layered.as_ref().is_some_and(|(_, s)| s.search.focus_handle(cx).is_focused(window))
            || self.live2d.as_ref().is_some_and(|l| [&l.skel_search, &l.param_search, &l.flow_search].iter().any(|e| e.focus_handle(cx).is_focused(window)))
    }

    fn stage_fit(&self) -> f32 {
        let b = self.stage_bounds.get();
        let img = self.preview.as_ref().map_or((0., 0.), |p| (p.size.0 as f32, p.size.1 as f32));
        logic::fit_scale((f32::from(b.size.width), f32::from(b.size.height)), img)
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        if self.popup.is_some() {
            return;
        }
        if key == "escape" && self.inputs_focused(window, cx) {
            window.focus(&self.focus);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if ev.keystroke.modifiers.control {
            // Ctrl+1 / 2 / 3：切换立绘、CG 与其他页签。
            if let Some(page) = ["1", "2", "3"].iter().position(|k| *k == key).and_then(|i| Shelf::ALL.get(i).copied()) {
                self.switch_page(page, cx);
            } else if key == "f" {
                // Ctrl+F：若分组栏已折叠则先展开，再聚焦分组搜索框。
                if self.folded()[0] {
                    self.toggle_fold(0);
                }
                window.focus(&self.group_search.focus_handle(cx));
            } else if key == "[" || key == "]" {
                // Ctrl+[ / Ctrl+]：折叠或展开分组栏 / 缩略图栏。
                self.toggle_fold(usize::from(key == "]"));
            } else if key == "\\" {
                // Ctrl+\：折叠或展开右侧信息 / 图层 / Live2D 面板。
                if self.live2d.is_some() {
                    self.settings.live2d_panel = !self.settings.live2d_panel;
                } else {
                    self.toggle_info_fold();
                }
            } else {
                return;
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.inputs_focused(window, cx) {
            return;
        }
        if self.layered.as_ref().is_some_and(|(_, s)| s.focus.is_focused(window)) {
            match key {
                "up" => layers::step_selected(self, -1, cx),
                "down" => layers::step_selected(self, 1, cx),
                "space" => layers::toggle_selected_eye(self, cx),
                _ => return,
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let cols = logic::grid_cols(view::grid_width(self.settings.thumbs_w), view::CELL_W, view::GAP) as isize;
        match key {
            "left" => self.step_grid(-1),
            "right" => self.step_grid(1),
            "up" => self.step_grid(-cols),
            "down" => self.step_grid(cols),
            "space" => {
                if let Some(l2d) = &mut self.live2d {
                    l2d.toggle_play();
                    crate::preview::live2d::flush_render(self, cx);
                } else if let Some(v) = &mut self.video {
                    let on = !v.playing();
                    v.set_playing(on);
                    self.settings.playing = on;
                } else {
                    self.settings.playing = !self.settings.playing;
                    if let Some(clock) = &mut self.anim {
                        clock.set_playing(self.settings.playing);
                        self.frame = clock.frame;
                    }
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.drag.is_none() {
            return;
        }
        if ev.pressed_button != Some(MouseButton::Left) {
            self.finish_drag();
            cx.notify();
            return;
        }
        let fit = self.stage_fit();
        let Some(drag) = &mut self.drag else { return };
        match drag {
            Drag::Pan { last } => {
                let d = ev.position - *last;
                *last = ev.position;
                self.view.pan_by((f32::from(d.x), f32::from(d.y)), fit);
            }
            Drag::Panel { which, start_x, start_w } => {
                let dx = f32::from(ev.position.x) - *start_x;
                let (which, start_w) = (*which, *start_w);
                match which {
                    PanelKind::Groups => self.settings.groups_w = (start_w + dx).clamp(store::GROUPS_W.0, store::GROUPS_W.1),
                    PanelKind::Thumbs => self.settings.thumbs_w = (start_w + dx).clamp(store::THUMBS_W.0, store::THUMBS_W.1),
                    PanelKind::Info => self.settings.info_w = (start_w - dx).clamp(store::INFO_W.0, store::INFO_W.1),
                }
            }
            Drag::Slider(kind) => {
                let kind = *kind;
                self.slide(kind, ev.position.x, cx);
            }
            Drag::Props { start_y, start_h } => {
                let h = *start_h + f32::from(ev.position.y) - *start_y;
                self.settings.props_h = h.clamp(store::PROPS_H.0, store::PROPS_H.1);
            }
            Drag::Live2dPan(last) => {
                let d = ev.position - *last;
                *last = ev.position;
                if let Some(l2d) = &mut self.live2d {
                    l2d.pan_by((f32::from(d.x), f32::from(d.y)));
                }
            }
            Drag::Live2dPanel { x0, w0 } => {
                let (x0, w0) = (*x0, *w0);
                self.settings.live2d_panel_w =
                    (w0 - (f32::from(ev.position.x) - x0)).clamp(crate::preview::live2d::PANEL_W.0, crate::preview::live2d::PANEL_W.1);
            }
            Drag::Live2dParam { index } => {
                let idx = *index;
                if let Some(l2d) = &mut self.live2d {
                    l2d.drag_param(idx, ev.position.x);
                }
                crate::preview::live2d::flush_render(self, cx);
            }
            Drag::Live2dSeek => {
                if let Some(l2d) = &mut self.live2d {
                    l2d.seek_motion_at(ev.position.x);
                }
                crate::preview::live2d::flush_render(self, cx);
            }
            Drag::VideoSeek => {
                if let Some(v) = &mut self.video {
                    let b = v.bar.get();
                    let w = f32::from(b.size.width);
                    if w > 0.0 {
                        let frac = ((f32::from(ev.position.x - b.origin.x)) / w).clamp(0.0, 1.0);
                        let t = f64::from(frac) * v.total();
                        v.seek(t);
                    }
                }
            }
            Drag::VideoVol => {
                if let Some(v) = &mut self.video {
                    let b = v.vol_bar.get();
                    let w = f32::from(b.size.width);
                    if w > 0.0 {
                        let frac = ((f32::from(ev.position.x - b.origin.x)) / w).clamp(0.0, 1.0);
                        v.set_volume(frac);
                    }
                }
            }
        }
        cx.notify();
    }

    /// 拖拽面板边界调整宽度；双击折叠分组栏 / 缩略图栏（信息栏双击恢复默认宽度）。
    fn start_panel_drag(&mut self, which: PanelKind, x: Pixels, double: bool) {
        if double {
            self.drag = None;
            match which {
                PanelKind::Groups => self.toggle_fold(0),
                PanelKind::Thumbs => self.toggle_fold(1),
                PanelKind::Info => {
                    self.settings.info_w = store::INFO_W.2;
                    self.sync_page_widths();
                }
            }
            return;
        }
        let w = match which {
            PanelKind::Groups => self.settings.groups_w,
            PanelKind::Thumbs => self.settings.thumbs_w,
            PanelKind::Info => self.settings.info_w,
        };
        self.drag = Some(Drag::Panel { which, start_x: f32::from(x), start_w: w });
    }

    /// 根据指针 x 坐标更新滑块数值。
    fn slide(&mut self, kind: SliderKind, x: Pixels, cx: &mut Context<Self>) {
        let b = self.sliders[kind as usize].get();
        let w = f32::from(b.size.width);
        if w <= 0. {
            return;
        }
        let frac = ((f32::from(x) - f32::from(b.origin.x)) / w).clamp(0., 1.);
        match kind {
            SliderKind::Frame => {
                if let Some(clock) = &mut self.anim
                    && clock.synced()
                {
                    clock.seek_fraction(f64::from(frac));
                    self.frame = clock.frame;
                    self.settings.playing = false;
                    return;
                }
                let n = self.preview.as_ref().map_or(0, |p| p.images.len());
                if n > 1 {
                    let f = ((frac * (n - 1) as f32).round() as usize).min(n - 1);
                    self.frame = f;
                    self.settings.playing = false;
                    if let Some(clock) = &mut self.anim {
                        clock.playing = false;
                        clock.frame = f;
                        clock.hidden = false;
                    }
                }
            }
            // 拖动帧率滑块后，当前分组切换为手动帧率模式。
            SliderKind::Fps => self.fps_manual = Some(1 + (frac * 59.).round() as u32),
            SliderKind::Red | SliderKind::Green | SliderKind::Blue => {
                let ch = kind as usize - SliderKind::Red as usize;
                self.set_colour_channel(ch, (frac * 255.).round() as u8, cx);
            }
        }
    }

    fn on_wheel(&mut self, ev: &ScrollWheelEvent, cx: &mut Context<Self>) {
        let b = self.stage_bounds.get();
        let dy = f32::from(ev.delta.pixel_delta(px(20.)).y);
        let c = b.center();
        let pointer = (f32::from(ev.position.x - c.x), f32::from(ev.position.y - c.y));
        let fit = self.stage_fit();
        self.view.zoom_at(logic::wheel_factor(dy), pointer, fit);
        cx.notify();
    }

    /// 更新指针所在画布像素坐标（供属性面板显示）。
    fn track_pointer(&mut self, at: Point<Pixels>) {
        let b = self.stage_bounds.get();
        let Some(size) = self.preview.as_ref().map(|p| (p.size.0 as f32, p.size.1 as f32)) else { return };
        let ((x, y, w, h), _) = logic::view_rect(&self.view, (f32::from(b.size.width), f32::from(b.size.height)), size);
        let px_ = (f32::from(at.x - b.origin.x) - x) / w * size.0;
        let py_ = (f32::from(at.y - b.origin.y) - y) / h * size.1;
        self.pointer = (px_ >= 0. && py_ >= 0. && px_ < size.0 && py_ < size.1).then_some((px_ as u32, py_ as u32));
    }

    /// 零分配精确查询画布指定像素的 RGBA（兼容切换图层显隐及“仅看此层”模式）。
    fn pixel_at(&self, (x, y): (u32, u32)) -> Option<[u8; 4]> {
        if let Some((l, s)) = &self.layered {
            return s.pixel_rgba(l, x, y);
        }
        self.preview.as_ref()?.frames.get(self.frame)?.pixel_rgba(x, y)
    }
}

impl LayerHost for Viewer {
    fn layers(&self) -> Option<(&Layered, &LayerState)> {
        self.layered.as_ref().map(|(l, s)| (l, s))
    }

    fn layers_mut(&mut self) -> Option<(&Layered, &mut LayerState)> {
        self.layered.as_mut().map(|(l, s)| (&*l, s))
    }

    fn layers_key(&self) -> Option<String> {
        self.preview_key.as_ref().map(|(i, v)| format!("{i}\u{1}{v}\u{1}{}", self.preview_req))
    }

    fn export_layers(&mut self, what: LayerExport, cx: &mut Context<Self>) {
        let Some((l, s)) = &self.layered else { return };
        let (source, own) = (l.source.clone(), s.own.clone());
        let label = self.variant.as_ref().and_then(|v| self.variants.iter().find(|x| &x.0 == v)).map(|x| x.1.clone()).unwrap_or_default();
        if what == LayerExport::AllLayers {
            let layers: Vec<(usize, String)> = l.layers.iter().enumerate().filter(|(_, x)| x.pixels).map(|(i, x)| (i, x.name.clone())).collect();
            if layers.is_empty() {
                self.status = tr!("没有可导出的图层", "No layers to export").to_owned();
                return;
            }
            let folder = crate::preview::sanitize_file_name(if label.is_empty() { "layers" } else { &label });
            let rx = cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some(tr!("选择导出到的文件夹", "Choose the export folder").into()),
            });
            let tx = self.tx.clone();
            cx.spawn(async move |_, _| {
                if let Ok(Ok(Some(paths))) = rx.await
                    && let Some(dir) = paths.into_iter().next()
                {
                    work::export_all_layers(source, layers, dir.join(folder), tx);
                }
            })
            .detach();
            return;
        }
        let name = match what {
            LayerExport::Layer(i) => format!(
                "{}_{i:03}_{}.png",
                crate::preview::sanitize_file_name(&label),
                crate::preview::sanitize_file_name(l.layers.get(i).map(|x| x.name.as_str()).unwrap_or_default())
            ),
            LayerExport::Shown | LayerExport::AllLayers => format!("{}.png", crate::preview::sanitize_file_name(&label)),
        };
        let dir = self.export_dir().unwrap_or_else(|| PathBuf::from("."));
        if let Err(e) = vnab_core::fsx::create_dir(&dir) {
            self.status = format!("{e:#}");
            return;
        }
        let rx = cx.prompt_for_new_path(&dir, Some(&name));
        let tx = self.tx.clone();
        cx.spawn(async move |_, _| {
            if let Ok(Ok(Some(path))) = rx.await {
                work::export_layer(source, what, own, path, tx);
            }
        })
        .detach();
    }

    fn layers_width(&self) -> f32 {
        self.settings.info_w
    }

    fn set_layers_width(&mut self, w: f32) {
        self.settings.info_w = w.clamp(store::INFO_W.0, store::INFO_W.1);
    }

    fn finish_layers_resize(&mut self) {
        self.sync_page_widths();
    }

    fn set_layer_frame(&mut self, on: bool) {
        self.settings.layer_frame = on;
        if let Err(e) = ViewerSettings::path().and_then(|p| self.settings.save(&p)) {
            self.status = trf!("保存设置失败：{e:#}", "Cannot save the settings: {e:#}");
        }
        self.saved.layer_frame = on;
    }

    fn embedded(&self) -> bool {
        true
    }

    fn has_layer_menu(&self) -> bool {
        self.popup.is_some()
    }

    fn open_layer_menu(&mut self, pos: Point<Pixels>, layer_idx: usize, cx: &mut Context<Self>) {
        if let Some(model) = layers::build_layer_menu_model(self, layer_idx, crate::menu::ViewerAction::Layer) {
            self.open_context_menu("viewer-layers-menu", crate::menu::MenuAnchor::Cursor(pos), model, cx);
        }
    }

    fn open_input_menu(&mut self, input: Entity<TextInput>, pos: Point<Pixels>, cx: &mut Context<Self>) {
        self.open_text_input_menu(input, pos, cx);
    }
}

impl crate::preview::live2d::Live2dHost for Viewer {
    fn live2d(&self) -> Option<&crate::preview::live2d::Live2dState> {
        self.live2d.as_ref()
    }
    fn live2d_mut(&mut self) -> Option<&mut crate::preview::live2d::Live2dState> {
        self.live2d.as_mut()
    }
    fn live2d_panel(&self) -> bool {
        self.settings.live2d_panel
    }
    fn set_live2d_panel(&mut self, open: bool) {
        self.settings.live2d_panel = open;
    }
    fn live2d_panel_w(&self) -> f32 {
        self.settings.live2d_panel_w
    }
    fn set_live2d_panel_w(&mut self, w: f32) {
        self.settings.live2d_panel_w = w.clamp(crate::preview::live2d::PANEL_W.0, crate::preview::live2d::PANEL_W.1);
    }
    fn live2d_dragging_pan(&self) -> bool {
        matches!(self.drag, Some(Drag::Live2dPan(_)))
    }
    fn focus_live2d(&self, window: &mut Window) {
        window.focus(&self.focus);
    }
    fn start_live2d_pan(&mut self, pos: Point<Pixels>) {
        self.drag = Some(Drag::Live2dPan(pos));
    }
    fn start_live2d_panel_resize(&mut self, x0: f32, w0: f32) {
        self.drag = Some(Drag::Live2dPanel { x0, w0 });
    }
    fn start_live2d_param_drag(&mut self, index: usize) {
        self.drag = Some(Drag::Live2dParam { index });
    }
    fn start_live2d_seek(&mut self) {
        self.drag = Some(Drag::Live2dSeek);
    }
    fn open_live2d_input_menu(&mut self, input: Entity<TextInput>, pos: Point<Pixels>, cx: &mut Context<Self>) {
        self.open_text_input_menu(input, pos, cx);
    }
    fn live2d_meta_panel(&self, b: &crate::preview::live2d::Bundle, cx: &mut Context<Self>) -> AnyElement {
        let st = crate::theme::studio();
        let weak = cx.entity().downgrade();
        let body = vnab_studio::render_inspect_report(
            Some(&b.inspect),
            &[],
            "",
            &self.l2d_meta_collapsed,
            st,
            move |sec_id, _, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if !this.l2d_meta_collapsed.remove(&sec_id) {
                        this.l2d_meta_collapsed.insert(sec_id);
                    }
                    cx.notify();
                });
            },
            None,
        );
        crate::scrollbar::area_with("viewer-l2d-meta", &self.l2d_meta_scroll)
            .flex_1()
            .min_h_0()
            .w_full()
            .pr(px(crate::scrollbar::GUTTER))
            .child(body)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Detail, HashMap, compute_item_problem, viewer_window_geometry};

    #[test]
    fn viewer_window_fits_smaller_displays() {
        for (sw, sh) in [(1536., 864.), (1366., 768.), (800., 600.), (1920., 1080.)] {
            let ((w, h), (min_w, min_h)) = viewer_window_geometry(Some((sw, sh)));
            assert!(w < sw && h < sh);
            assert!(min_w <= w && min_h <= h);
            assert!(w <= 1440. && h <= 900.);
        }
    }

    #[test]
    fn compute_item_problem_is_linear_and_deduplicates_reasons() {
        let empty = Detail::default();
        assert!(compute_item_problem("k", &empty, &HashMap::new()).is_some());

        // 1000 个变体中仅最后一个正常时，命中首个正常变体立即返回 None。
        let n = 1000usize;
        let variants: Vec<(String, String)> = (0..n).map(|i| (format!("v{i}"), format!("V{i}"))).collect();
        let mut problems: Vec<Option<String>> = (0..n).map(|i| Some(if i % 2 == 0 { "missing base".into() } else { "bad mask".into() })).collect();
        let all_broken = Detail { variants: variants.clone(), layers: Vec::new(), problems: problems.clone() };
        let summary = compute_item_problem("char1", &all_broken, &HashMap::new());
        assert!(summary.as_deref().is_some_and(|s| s.contains("missing base") && s.contains("bad mask")));

        // 任一变体恢复正常即清除条目级问题，除非 `failed` 中仍记录了该变体的渲染失败。
        problems[n - 1] = None;
        let partial = Detail { variants, layers: Vec::new(), problems };
        assert_eq!(compute_item_problem("char1", &partial, &HashMap::new()), None);

        let mut failed = HashMap::new();
        failed.insert(("char1".to_owned(), format!("v{}", n - 1)), "decode error".to_owned());
        let with_fail = compute_item_problem("char1", &partial, &failed);
        assert!(with_fail.as_deref().is_some_and(|s| s.contains("decode error")));
    }
}
