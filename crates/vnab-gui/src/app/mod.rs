//! 资源浏览器主界面：左侧 Finder 风格多栏导航、右侧预览区、底部控制台停靠栏。
//!
//! 目录列举与引擎工具均携 [`vnab_core::Task`] 运行在后台线程；预览由 [`crate::cache`] 解码池异步解码，
//! 结果经通道每 16 ms 轮询回主线程。切换选中项会立即取消上一项预览解码，控制台任务均支持手动停止。

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use gpui::{prelude::*, *};
use vnab_core::Task;
use vnab_core::browse::{Body, Content, EngineSettings, ExportAction, ImportAction, Item, ItemKind, Loc, Tool};
use vnab_core::engine::{self, Game};
use vnab_core::log::{Cat, Group, Line, Record};
use vnab_core::task::{Level, Sink};

use crate::console_log::ConsoleLog;

use crate::cache::{Decoder, Job};
use crate::input::{InputEvent, TextInput};
use crate::nav::{self, COLUMN_W};
use crate::settings::{CONSOLE_MAX, CONSOLE_MIN, Settings, Sort, SortKey, WindowState};
use crate::theme::{self, *};
use crate::{model, preview};

actions!(
    browser,
    [
        MoveUp,
        MoveDown,
        SelectUp,
        SelectDown,
        MoveHome,
        MoveEnd,
        PageUp,
        PageDown,
        MoveRight,
        Enter,
        Back,
        CopySelection,
        Refresh,
        ToggleConsole,
        OpenSettings,
        CloseOverlay,
        PlayPause,
        SelectAll,
        ToggleBig,
        GlobalFind,
        ToggleProps,
        EditAddress,
        CompleteAddress,
        SaveEdit
    ]
);

pub fn bind_keys(cx: &mut App) {
    let c = Some("Browser");
    cx.bind_keys([
        KeyBinding::new("up", MoveUp, c),
        KeyBinding::new("down", MoveDown, c),
        KeyBinding::new("shift-up", SelectUp, c),
        KeyBinding::new("shift-down", SelectDown, c),
        KeyBinding::new("home", MoveHome, c),
        KeyBinding::new("end", MoveEnd, c),
        KeyBinding::new("pageup", PageUp, c),
        KeyBinding::new("pagedown", PageDown, c),
        KeyBinding::new("right", MoveRight, c),
        KeyBinding::new("enter", Enter, c),
        KeyBinding::new("left", Back, c),
        KeyBinding::new("backspace", Back, c),
        KeyBinding::new("ctrl-c", CopySelection, c),
        KeyBinding::new("ctrl-a", SelectAll, c),
        KeyBinding::new("ctrl-s", SaveEdit, c),
        KeyBinding::new("f5", Refresh, c),
        KeyBinding::new("ctrl-`", ToggleConsole, c),
        KeyBinding::new("ctrl-,", OpenSettings, c),
        KeyBinding::new("escape", CloseOverlay, c),
        KeyBinding::new("space", PlayPause, c),
        KeyBinding::new("ctrl-f", GlobalFind, c),
        KeyBinding::new("ctrl-i", ToggleProps, c),
        KeyBinding::new("ctrl-l", EditAddress, c),
        KeyBinding::new("alt-d", EditAddress, c),
        KeyBinding::new("tab", CompleteAddress, c),
    ]);
    preview::bind_keys(cx);
}

mod actions;
pub mod address;
mod bar;
mod column;
pub mod find;
mod later;
pub mod menu;
mod thumbs;
mod top;
mod view;

use column::sort_deep;
pub use column::{Column, DeepView};
pub use menu::BrowserPopup;

pub use crate::preview::{Mode, Preview};

/// 后台解码线程预先读取的可编辑文本初始数据。
pub type DecodedEdit = Result<preview::EditInit, String>;

/// 单份已解码预览载荷（同时作为预览 LRU 缓存值）。
#[derive(Clone)]
pub struct Loaded {
    pub loc: Loc,
    pub content: Arc<Content>,
    pub game: Option<Arc<dyn Game>>,
    /// 单项导出动作（后台线程查询，避免阻塞 UI）。
    pub export_actions: Vec<ExportAction>,
    /// 单项导入 / 替换动作（后台线程查询，避免阻塞 UI）。
    pub import_actions: Vec<ImportAction>,
    pub images: Vec<Arc<RenderImage>>,
    pub spectrogram: Option<Arc<RenderImage>>,
    /// 后台预计算的音频波形包络（避免在 UI 线程扫描全部 PCM 样本）。
    pub waveform: Option<Arc<preview::WaveformPeaks>>,
    /// 字节是字体时读出来的（[`preview::font`]），阅读页是字体展示页。
    pub font: Option<Arc<preview::font::Analysis>>,
    /// 字节是 PE 文件（`MZ` + `PE\0\0`）时静态解析的结果（[`preview::pe`]），默认打开 PE 检测页。
    pub pe: Option<Arc<preview::pe::Analysis>>,
    /// 后台预格式化的 JSON（非 JSON 文件为 None）。
    pub json: Option<Result<Arc<preview::json::Pretty>, preview::json::Error>>,
    /// 后台预读的编辑模式行数据。
    pub edit: Option<Arc<DecodedEdit>>,
    /// 后台解码的 Live2D 模型、贴图、信息流与初始画面。
    pub live2d: Option<Result<Arc<preview::live2d::Bundle>, String>>,
}

/// 执行预览解码（运行于 [`crate::cache`] 工作线程）。
pub fn decode(
    loc: &Loc, item: Option<&Item>, game: Option<&Arc<dyn Game>>, settings: &EngineSettings, scale: vnab_media::audio::Scale, task: &Task,
) -> anyhow::Result<Loaded> {
    // 拼合差分由宿主按全局设置选（引擎给了 `merged` 就有）；导出等别的地方用 `model::load`，一律是这一项自己。
    let mut loaded_content = model::load(loc, game, settings, task)?.for_preview(vnab_core::browse::fill_diff(settings));
    model::enrich_inspect(&mut loaded_content);
    let content = Arc::new(loaded_content);
    task.check()?;
    let (export_actions, import_actions) = match (game, item) {
        (Some(g), Some(it)) => (g.export_actions(it, settings), g.import_actions(it, settings)),
        _ => (Vec::new(), Vec::new()),
    };
    let images = match &content.body {
        Body::Image(frames) | Body::Animation { frames, .. } => preview::render_images(frames, Some(task))?,
        Body::Layered(l) => vec![preview::render_image(&l.composite)?],
        Body::Text { .. } => match content.merged.as_deref().and_then(|m| m.body.frames()) {
            Some(frames) => preview::render_images(frames, Some(task))?,
            None => Vec::new(),
        },
        _ => Vec::new(),
    };
    let (spectrogram, waveform) = match &content.body {
        Body::Audio(a) => {
            task.check()?;
            let spec = preview::spectrogram(a, scale)?;
            task.check()?;
            let peaks = preview::waveform_peaks(a);
            (Some(spec), Some(peaks))
        }
        _ => (None, None),
    };
    let font = preview::font::analyze(&content);
    let pe = if font.is_none() { preview::pe::analyze(loc, game, &content) } else { None };
    let json = match &content.body {
        Body::Text { lines, .. } if preview::json::is_json_name(&content.name) => Some(preview::json::format(lines).map(Arc::new)),
        Body::Text { lines, .. } if lines.iter().find_map(|l| l.trim_start().chars().next()).is_some_and(|c| c == '{' || c == '[') => {
            preview::json::format(lines).ok().map(|j| Ok(Arc::new(j)))
        }
        _ => None,
    };
    let edit = matches!(&content.body, Body::Text { .. }).then(|| Arc::new(preview::decode_edit_lines(&content, loc)));
    let live2d = match &content.body {
        Body::Live2d(l) => {
            task.check()?;
            match preview::live2d::decode_bundle(l, task) {
                Ok(b) => Some(Ok(Arc::new(b))),
                Err(e) if task.is_cancelled() || vnab_core::task::is_cancelled(&e) => return Err(e),
                Err(e) => Some(Err(format!("{e:#}"))),
            }
        }
        _ => None,
    };
    Ok(Loaded { loc: loc.clone(), content, game: game.cloned(), export_actions, import_actions, images, spectrogram, waveform, font, pe, json, edit, live2d })
}

pub enum Event {
    Listed {
        id: u64,
        /// 对应分栏的列举序号（用于丢弃已被新请求取代的过期回包）。
        seq: u64,
        result: Result<model::Listing, String>,
        /// 是否被中止（点击停止、关闭分栏或触发新列举）。
        cancelled: bool,
    },
    Deep {
        id: u64,
        result: Result<model::Deep, String>,
    },
    Loaded {
        req: u64,
        result: Result<Box<Loaded>, String>,
    },
    Log(Record),
    TaskEnded {
        id: u64,
        result: Result<(), String>,
        cancelled: bool,
    },
    /// 右键菜单要的引擎工具、单项导出 / 导入动作与 exe 壳检测结果（后台取到的）。
    MenuTools {
        req: u64,
        tools: Vec<Tool>,
        export_actions: Vec<ExportAction>,
        import_actions: Vec<ImportAction>,
        packer: Option<(PathBuf, vnab_core::unpack::PackerInfo)>,
    },
    /// 顶栏“工具 ▾”的整游戏工具（后台取到的）。
    GameTools {
        root: PathBuf,
        tools: Vec<Tool>,
    },
    /// 游戏概览与顶栏元数据（后台经 `Game::analyze()` 解析得到；`group` 为 `Some` 时同步写入控制台）。
    Analyzed {
        root: PathBuf,
        meta: vnab_core::log::overview::OverviewMeta,
        group: Option<Group>,
    },
    /// 全局搜索：一个文件的命中。
    Found {
        id: u64,
        hits: crate::search::FileHits,
    },
    /// 全局搜索结束（出错的原因、是不是停下的）。
    SearchEnded {
        id: u64,
        error: Option<String>,
        cancelled: bool,
    },
    /// 一栏列出的游戏已经有一份读取在做：这一栏改为显示、停止那一份读取的任务（不另开一份）。
    Joined {
        id: u64,
        seq: u64,
        task: Task,
    },
    /// 一栏列出时认出了游戏（还在打开）：顶栏马上显示引擎名和游戏目录。
    Identified {
        id: u64,
        seq: u64,
        engine: &'static dyn engine::Engine,
        root: PathBuf,
    },
    /// 地址栏输入的路径走完了（走通的路，或哪一段找不到）。
    Resolved {
        req: u64,
        result: Result<address::Route, String>,
    },
    /// 地址栏的目录补全。
    Suggested {
        req: u64,
        base: String,
        list: Vec<address::Suggestion>,
    },
    /// 本地磁盘缓存池的异步统计结果（避免在 UI 线程遍历缓存目录）。
    CacheStats(vnab_core::cache::CacheStats),
}

/// 将后台任务日志实时转发至控制台通道，并计时记录运行阶段。
struct GuiSink {
    tx: Sender<Event>,
    trace: vnab_core::run_log::TaskTrace,
}

impl GuiSink {
    fn new(tx: Sender<Event>) -> Self {
        Self { tx, trace: vnab_core::run_log::TaskTrace::new() }
    }
}

impl Sink for GuiSink {
    fn record(&self, r: &Record) {
        let _ = self.tx.send(Event::Log(r.clone()));
    }

    fn stage(&self, title: &str, total: u64) {
        self.trace.stage(title, total);
    }

    fn progress(&self, done: u64, total: u64) {
        self.trace.progress(done, total);
    }

    fn detail(&self, text: &str) {
        self.trace.detail(text);
    }

    fn end_stage(&self, line: Option<&Line>) {
        self.trace.end();
        if let Some(line) = line {
            self.record(&Record::Line(line.clone()));
        }
    }
}

/// 控制台任务结束状态（以枚举存储，切换界面语言时可动态重译既有记录）。
#[derive(Debug, Clone)]
pub enum TaskOutcome {
    Done,
    Stopped,
    Cancelled,
    Failed(String),
}

pub struct Running {
    pub id: u64,
    pub title: String,
    pub task: Task,
    pub started: Instant,
    /// 结束后的 `(结果, 耗时秒数)`。
    pub ended: Option<(TaskOutcome, f64)>,
    /// 由耗时分栏列举升级而成的控制台任务序号；其结束时不触发二次刷新列表。
    pub listing: Option<u64>,
    /// 任务成功完成后是否清空预览缓存并重载当前预览。
    pub refresh_preview: bool,
    /// 任务写入/另存为产生的新文件或修改文件路径（刷新列表后立即对其实时重解析）。
    pub written_path: Option<PathBuf>,
}

/// 在途文本回封任务：仅在 `Game::rebuild` 成功后才提交预览区的已保存状态。
struct PendingRebuild {
    key: String,
    lines_rev: u64,
    saved: PathBuf,
    text: String,
}

pub struct Console {
    pub log: ConsoleLog,
    pub tasks: Vec<Running>,
    pub tasks_scroll: ScrollHandle,
    pub scroll: UniformListScrollHandle,
    /// 控制台可见日志中的字符级选区。
    pub sel: Option<preview::Sel>,
    /// 使用 ↑↓ 翻阅命令历史时的游标位置。
    pub history_pos: Option<usize>,
    /// 任务区里已完成的收起（None = 没点过，任务多时自动收起）。
    pub done_folded: Option<bool>,
}

/// 进行中的鼠标拖拽状态。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Drag {
    Column {
        d: usize,
        x0: f32,
        w0: f32,
    },
    Console {
        y0: f32,
        h0: f32,
    },
    /// 控制台日志内的自由字符拖选。
    LogSelect {
        down: Point<Pixels>,
        moved: bool,
        last: Point<Pixels>,
    },
}

/// 起始位置栏从空白处开始的鼠标框选；未超过阈值时仍按普通单击处理。
#[derive(Debug, Clone)]
pub struct RootMarquee {
    pub start: Point<Pixels>,
    pub end: Point<Pixels>,
    pub additive: bool,
    pub original: BTreeSet<usize>,
    pub moved: bool,
}

/// 按住起始位置行左侧把手时的重排状态；`slot` 是两行之间的插入位置。
#[derive(Debug, Clone)]
pub struct RootReorder {
    pub path: PathBuf,
    pub start: Point<Pixels>,
    pub slot: usize,
    pub moved: bool,
}

/// 拖拽尺寸分隔条时由 GPUI 携带的占位拖拽载荷。
pub struct ResizeDrag;

/// `Ctrl+C` 当前作用的复制目标区域。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CopyTarget {
    #[default]
    Preview,
    Props,
    Console,
}

/// 等待“未保存修改”确认对话框决断后继续执行的延后动作。
type Pending = Box<dyn FnOnce(&mut Browser, &mut Context<Browser>)>;

pub struct Browser {
    pub settings: Settings,
    pub columns: Vec<Column>,
    pub active: usize,
    next_id: u64,
    pub preview: Option<Preview>,
    pub(crate) unpack_prompt: Option<preview::PasswordPrompt>,
    mount_questions: crate::vfs::Questions,
    preview_task: Task,
    preview_req: u64,
    pub preview_loading: bool,
    pub preview_error: Option<String>,
    pub mode: Mode,
    pub console: Console,
    tx: Sender<Event>,
    decoder: Decoder,
    thumbs: thumbs::ThumbStore,
    pub focus: FocusHandle,
    pub show_settings: bool,
    /// 设置窗口里打开着的引擎设置页（点“引擎插件”里的那一行）。
    pub settings_engine: Option<&'static str>,
    /// 窗口唯一活跃浮动弹层（右键菜单 / 顶栏下拉 / 预览菜单 / 图层菜单 / 动画滑块互斥共享）。
    pub popup: Option<BrowserPopup>,
    /// 顶栏“工具 ▾”按钮的屏幕位置（供菜单精准锚定）。
    pub tools_anchor: Rc<Cell<Bounds<Pixels>>>,
    /// 顶栏“导出…”按钮的屏幕位置（供下拉菜单锚定在按钮下缘）。
    pub export_anchor: Rc<Cell<Bounds<Pixels>>>,
    /// 顶栏窄窗“更多 ▾”按钮的屏幕位置（供下拉菜单锚定在按钮下缘）。
    pub game_more_anchor: Rc<Cell<Bounds<Pixels>>>,
    /// 设置弹窗主体滚动句柄。
    pub settings_scroll: ScrollHandle,
    /// 编码选择器列表滚动句柄。
    pub enc_scroll: ScrollHandle,
    /// 全宽预览模式（隐藏左侧分栏，仅显示预览区）。
    pub big: bool,
    /// 专注预览模式：仅保留最内层文件列表分栏，最大化右侧预览区。
    pub focus_preview: bool,
    /// 设置弹窗中展示的本地磁盘缓存池统计快照。
    pub cache_stats: Option<vnab_core::cache::CacheStats>,
    /// 后台磁盘缓存统计/清理/清空任务是否正在执行。
    pub cache_stats_loading: bool,
    /// `#preview-pane` 的屏幕区域（用于区分拖放到预览区还是分栏区）。
    pub preview_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// 等待 `Game::rebuild` 完成以提交文本已保存状态的在途任务表。
    pending_rebuilds: HashMap<u64, PendingRebuild>,
    /// 等待当前激活栏刷新完成后再重载预览（避免在异步 `relist` 返回前读到旧条目或旧游戏实例）。
    pub(crate) pending_preview_reload: bool,
    /// 另存为 / 脱壳 / 保存写入后等待在对应目录栏刷新完毕时主动预解析的新文件或修改文件。
    pending_reparse_paths: Vec<PathBuf>,
    /// JSON 预览是否默认开启格式化显示（切换至下一个 JSON 文件时保持该开关）。
    pub json_pretty: bool,
    pub drag: Option<Drag>,
    pub root_marquee: Option<RootMarquee>,
    pub root_reorder: Option<RootReorder>,
    pub copy_target: CopyTarget,
    pub filter: Entity<TextInput>,
    pub search: Entity<TextInput>,
    pub search_text: String,
    /// 控制台命令行输入框。
    pub cmd: Entity<TextInput>,
    /// 控制台日志搜索框。
    pub log_search: Entity<TextInput>,
    cmd_text: String,
    /// 设置窗口按字段 ID 索引的数值输入框。
    pub num_inputs: HashMap<String, Entity<TextInput>>,
    num_subs: Vec<Subscription>,
    /// 设置窗口当前展开的编码选择器：`(true = 写回编码, 筛选输入框)`。
    pub enc_picker: Option<(bool, Entity<TextInput>)>,
    pub enc_filter: String,
    /// 标记引擎设置已改动，关闭设置窗口时统一重建目录列表。
    pub engine_dirty: bool,
    /// 待后续分栏加载完成后依次自动选中的路径段队列（用于恢复上次位置或定位单文件）。
    restore: VecDeque<String>,
    /// 等待“保存 / 放弃 / 取消”确认的延后动作。
    pending: Option<Pending>,
    /// 上次切换选中项的时间戳（停留 200 ms 后触发后台预取）。
    dwell: Option<Instant>,
    /// 按游戏根目录索引的立绘查看器窗口句柄（每部游戏至多一个窗口）。
    viewers: HashMap<PathBuf, AnyWindowHandle>,
    export_dir: Option<PathBuf>,
    /// 已向控制台输出过引擎分析摘要的游戏根目录集合。
    analyzed: HashSet<PathBuf>,
    /// 已打开游戏的顶栏引擎徽章与悬停卡片缓存（按游戏根目录索引）。
    pub(super) game_meta: HashMap<PathBuf, vnab_core::log::overview::OverviewMeta>,
    /// 离开了栏、还在读的列出（[`later`]）。
    detached: Vec<later::Detached>,
    /// 改为等别处那份读取的列出（编号）：不另显示成控制台任务。
    joined: HashSet<u64>,
    /// 游戏打开后在后台做的事。
    background: Vec<later::Background>,
    /// 右键菜单的编号（后台取的工具匹配才放进去）。
    menu_req: u64,
    /// 整游戏工具：游戏目录 → 工具（None = 还在取）。
    pub tool_cache: HashMap<PathBuf, Option<Vec<Tool>>>,
    /// 要先问一句的动作（全部移除）。
    pub confirm: Option<menu::Confirm>,
    /// 光暗、虚拟路径切换时的过渡（从点的地方扩开的圆）。
    pub ripple: Option<view::Ripple>,
    /// 这次鼠标按下落在某一行上（栏目空白处的点击用来清空预览）。
    row_down: bool,
    /// 搜索结果点过来的：载入这一项后在预览里定位。
    locate: Option<(String, crate::search::Where)>,
    /// 全局搜索（Ctrl+F）。
    pub global: Option<find::Global>,
    /// 顶栏的地址栏。
    pub address: top::AddressBar,
    /// 地址栏走通的路：每一栏列出后要选的项（位置的键）。
    goto: VecDeque<String>,
    _poll: gpui::Task<()>,
    _subs: Vec<Subscription>,
}

fn root_item(p: &Path) -> Item {
    Item {
        name: p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned()),
        kind: ItemKind::Dir,
        size: 0,
        count: None,
        time: 0,
        loc: Loc::Path(p.to_path_buf()),
        tag: vnab_core::browse::Tag::default(),
    }
}

/// 向上查找最近存在的目录（供系统文件对话框作为初始目录）。
pub(crate) fn existing_dir(p: &Path) -> PathBuf {
    p.ancestors().find(|a| a.is_dir()).map_or_else(std::env::temp_dir, Path::to_path_buf)
}

impl Browser {
    pub fn new(roots: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (tx, rx) = channel::<Event>();
        // 列表与菜单等无返回错误通道的插件调用错误实时写入本控制台，并同步影响下一任务；
        // 窗口关闭后虽无控制台，错误仍会在后续任务中显式失败。
        let teller = tx.clone();
        vnab_core::plugin::on_failure(move |title, error| {
            let _ = teller.send(Event::Log(Line::error(Cat::Plugin, error.to_owned()).value(title.to_owned()).into()));
        });
        // 若设置文件损坏，通常已在 `run_gui` 首次读取时备份并上报；若此前未读取过，则在此处同样上报。
        let (mut settings, problem) = match Settings::load() {
            Ok(s) => (s, None),
            Err(e) => (Settings::default(), Some(format!("{e:#}"))),
        };
        theme::set_dark(settings.dark);
        settings.apply_cache_limit();
        let start = roots.first().cloned();
        for r in roots {
            settings.add_root(r);
        }
        let poll = Self::poll(rx, cx);
        let filter = cx.new(|cx| TextInput::new(tr!("筛选", "Filter"), cx));
        let search = cx.new(|cx| TextInput::new(tr!("查找", "Find"), cx));
        let cmd = cx.new(|cx| TextInput::new(tr!("输入命令，回车运行（↑↓ 历史）", "Type a command, Enter runs it (↑↓ history)"), cx).monospace());
        let log_search = cx.new(|cx| TextInput::new(tr!("搜索日志", "Search the log"), cx));
        let address_input = cx.new(|cx| TextInput::new(tr!("输入路径，回车转到（Tab 补全）", "Type a path, Enter goes there (Tab completes)"), cx));
        let mut subs = vec![
            cx.subscribe_in(&address_input, window, |this, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Changed(t) => this.address_changed(t.clone(), true, cx),
                InputEvent::Submitted(t) => this.submit_address(t.clone(), cx),
                InputEvent::Dismissed => this.cancel_address(window, cx),
                InputEvent::ContextMenu(pos) => this.open_text_input_menu(input.clone(), *pos, cx),
            }),
            cx.subscribe_in(&filter, window, |this, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Changed(t) => this.filter_changed(t.clone(), cx),
                InputEvent::Submitted(_) => window.focus(&this.focus),
                InputEvent::Dismissed => {
                    this.filter.update(cx, |f, cx| f.set_text("", cx));
                    this.filter_changed(String::new(), cx);
                    window.focus(&this.focus);
                }
                InputEvent::ContextMenu(pos) => this.open_text_input_menu(input.clone(), *pos, cx),
            }),
            cx.subscribe_in(&search, window, |this, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Changed(t) => {
                    this.search_text.clone_from(t);
                    this.find(false, cx);
                    cx.notify();
                }
                InputEvent::Submitted(_) => {
                    this.find(true, cx);
                    cx.notify();
                }
                InputEvent::Dismissed => {
                    this.search_text.clear();
                    this.search.update(cx, |s, cx| s.set_text("", cx));
                    this.find(false, cx);
                    window.focus(&this.focus);
                    cx.notify();
                }
                InputEvent::ContextMenu(pos) => this.open_text_input_menu(input.clone(), *pos, cx),
            }),
            cx.subscribe_in(&log_search, window, |this, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Changed(t) => {
                    this.console.log.set_query(t);
                    this.console_changed();
                    cx.notify();
                }
                InputEvent::Submitted(_) => window.focus(&this.focus),
                InputEvent::Dismissed => {
                    this.log_search.update(cx, |s, cx| s.set_text("", cx));
                    this.console.log.set_query("");
                    this.console_changed();
                    window.focus(&this.focus);
                    cx.notify();
                }
                InputEvent::ContextMenu(pos) => this.open_text_input_menu(input.clone(), *pos, cx),
            }),
            cx.subscribe_in(&cmd, window, |this, input, ev: &InputEvent, window, cx| match ev {
                InputEvent::Changed(t) => this.cmd_text.clone_from(t),
                InputEvent::Submitted(_) => this.submit_command(cx),
                InputEvent::Dismissed => {
                    window.focus(&this.focus);
                    cx.notify();
                }
                InputEvent::ContextMenu(pos) => this.open_text_input_menu(input.clone(), *pos, cx),
            }),
        ];
        subs.push(cx.on_focus_out(&address_input.focus_handle(cx), window, |this, _, window, cx| this.cancel_address(window, cx)));
        let focus = cx.focus_handle();
        window.focus(&focus);
        let weak = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let maximized = window.is_maximized();
            let size = match window.window_bounds() {
                WindowBounds::Windowed(b) | WindowBounds::Maximized(b) | WindowBounds::Fullscreen(b) => b.size,
            };
            if let Some(this) = weak.upgrade() {
                this.update(cx, |this, _| {
                    this.settings.window = Some(WindowState { width: f32::from(size.width), height: f32::from(size.height), maximized });
                    this.settings.last_path = this.current_path();
                    this.save_settings();
                    // 读取只在这里（关窗口）统一停下，别的时候只有用户点停止才停。
                    this.cancel_everything();
                });
            }
            true
        });
        let json_pretty = settings.json_pretty;
        let decoder = Decoder::new(tx.clone());
        let mut this = Self {
            settings,
            columns: Vec::new(),
            active: 0,
            next_id: 1,
            preview: None,
            unpack_prompt: None,
            mount_questions: preview::listen_for_mounts(window, cx),
            preview_task: Task::silent(),
            preview_req: 0,
            preview_loading: false,
            preview_error: None,
            mode: Mode::Read,
            console: Console {
                log: ConsoleLog::default(),
                tasks: Vec::new(),
                tasks_scroll: ScrollHandle::new(),
                scroll: UniformListScrollHandle::new(),
                sel: None,
                history_pos: None,
                done_folded: None,
            },
            tx,
            decoder,
            thumbs: thumbs::ThumbStore::new(),
            focus,
            show_settings: false,
            settings_engine: None,
            popup: None,
            tools_anchor: Rc::new(Cell::new(Bounds::default())),
            export_anchor: Rc::new(Cell::new(Bounds::default())),
            game_more_anchor: Rc::new(Cell::new(Bounds::default())),
            settings_scroll: ScrollHandle::new(),
            enc_scroll: ScrollHandle::new(),
            big: false,
            focus_preview: false,
            cache_stats: None,
            cache_stats_loading: false,
            preview_bounds: Rc::new(Cell::new(Bounds::default())),
            pending_rebuilds: HashMap::new(),
            pending_preview_reload: false,
            pending_reparse_paths: Vec::new(),
            json_pretty,
            drag: None,
            root_marquee: None,
            root_reorder: None,
            copy_target: CopyTarget::Preview,
            filter,
            search,
            search_text: String::new(),
            cmd,
            log_search,
            cmd_text: String::new(),
            num_inputs: HashMap::new(),
            num_subs: Vec::new(),
            enc_picker: None,
            enc_filter: String::new(),
            engine_dirty: false,
            restore: VecDeque::new(),
            pending: None,
            dwell: None,
            viewers: HashMap::new(),
            export_dir: None,
            analyzed: HashSet::new(),
            game_meta: HashMap::new(),
            detached: Vec::new(),
            joined: HashSet::new(),
            background: Vec::new(),
            menu_req: 0,
            tool_cache: HashMap::new(),
            confirm: None,
            ripple: None,
            row_down: false,
            locate: None,
            global: None,
            address: top::AddressBar::new(address_input),
            goto: VecDeque::new(),
            _poll: poll,
            _subs: subs,
        };
        this.reset_roots();
        if let Some(p) = problem {
            this.put(Line::error(Cat::Settings, p));
        }
        if let Some(s) = start {
            if let Some(i) = this.root_row(&s) {
                this.select_now(0, i, Some(ScrollStrategy::Center), cx);
            }
        } else if !this.restore_last(cx) && this.settings.roots.len() == 1 {
            this.select_now(0, 0, None, cx);
        }
        // 启动时后台清扫一次已删除游戏对应的失效缓存与旧版遗留目录（仅在盘符在线时判定已删）。
        std::thread::spawn(|| {
            let _ = vnab_core::cache::prune_stale();
        });
        this
    }

    /// 在第 0 栏查找匹配 `root` 的可见行（必要时清空第 0 栏筛选词）。
    fn root_row(&mut self, root: &Path) -> Option<usize> {
        let key = root.display().to_string();
        if let Some(row) = self.columns.first().and_then(|c| c.row_of_key(&key)) {
            return Some(row);
        }
        if let Some(c) = self.columns.get_mut(0)
            && !c.filter.is_empty()
        {
            c.filter.clear();
            c.refilter();
        }
        self.columns.first().and_then(|c| c.row_of_key(&key))
    }

    /// 恢复到上次关闭窗口时的浏览位置。
    fn restore_last(&mut self, cx: &mut Context<Self>) -> bool {
        let path = self.settings.last_path.clone();
        self.restore_path(path, cx)
    }

    /// 按保存的路径段序列（起始目录 + 后续各栏选中项名）重新导航。
    pub(crate) fn restore_path(&mut self, path: Vec<String>, cx: &mut Context<Self>) -> bool {
        let mut path: VecDeque<String> = path.into_iter().collect();
        let Some(first) = path.pop_front() else { return false };
        let Some(row) = self.root_row(Path::new(&first)) else { return false };
        self.restore = path;
        self.select_now(0, row, Some(ScrollStrategy::Center), cx);
        true
    }

    /// 收集当前起始目录与各栏选中项名（写入 `last_path` 持久化）。
    pub(crate) fn current_path(&self) -> Vec<String> {
        let mut v = Vec::new();
        let Some(Loc::Path(root)) = self.columns.first().and_then(Column::selected_item).map(|i| i.loc.clone()) else { return v };
        v.push(root.display().to_string());
        for c in self.columns.iter().skip(1) {
            match c.selected_item() {
                Some(i) if !c.deep_active() => v.push(i.name.clone()),
                _ => break,
            }
        }
        v
    }

    fn poll(rx: Receiver<Event>, cx: &mut Context<Self>) -> gpui::Task<()> {
        cx.spawn(async move |weak, cx| {
            let mut fast = false;
            loop {
                // 高帧率视频/动画播放时用 8 ms 轮询，避开 Windows 15.6 ms 系统时钟粒度把 16 ms 向上舍入为 31.25 ms（~32 Hz）。
                cx.background_executor().timer(Duration::from_millis(if fast { 8 } else { 16 })).await;
                let events: Vec<Event> = rx.try_iter().collect();
                let res = weak.update(cx, |this, cx| {
                    let mut had_logs = false;
                    let follow = this.console_at_bottom();
                    let had_events = !events.is_empty();
                    for e in events {
                        if let Event::Log(r) = e {
                            this.put_deferred(r);
                            had_logs = true;
                        } else {
                            this.receive(e, cx);
                        }
                    }
                    if had_logs {
                        this.console.log.refresh();
                        if follow {
                            let n = this.console.log.len();
                            this.console.scroll.scroll_to_item(n.saturating_sub(1), ScrollStrategy::Bottom);
                        }
                    }
                    if this.tick(cx) || had_events {
                        cx.notify();
                    }
                    this.preview.as_ref().is_some_and(|p| {
                        p.video.as_ref().is_some_and(preview::VideoState::playing)
                            || (p.clock.animated() && p.clock.playing)
                            || p.live2d.as_ref().is_some_and(|l| l.motion_playing)
                    })
                });
                match res {
                    Ok(active) => fast = active,
                    Err(_) => break,
                }
            }
        })
    }

    /// 判断控制台日志是否贴底（用户未上滚且未拖选时自动跟随新日志）。
    fn console_at_bottom(&self) -> bool {
        if self.console.sel.is_some_and(|s| !s.is_empty()) || matches!(self.drag, Some(Drag::LogSelect { .. })) {
            return false;
        }
        let base = self.console.scroll.0.borrow().base_handle.clone();
        let max_y = f32::from(base.max_offset().height);
        let scrolled_y = -f32::from(base.offset().y);
        max_y < 1. || (max_y - scrolled_y) <= 24.
    }

    /// 周期调度：推进动画、音视频进度、任务进度与延迟预取；返回是否需要重绘。
    fn tick(&mut self, cx: &mut Context<Self>) -> bool {
        if self.unpack_prompt.as_ref().is_some_and(preview::PasswordPrompt::cancelled) {
            self.unpack_prompt = None;
            cx.notify();
        }
        // 光暗、虚拟路径的过渡按时间结束（不靠哪一次画面恰好画到它结束之后）。
        if self.ripple.as_ref().is_some_and(|r| r.frame().is_none()) {
            self.ripple = None;
            cx.notify();
        }
        self.promote_listings();
        self.promote_detached();
        let mut redraw = self.console.tasks.iter().any(|t| t.ended.is_none())
            || self.ripple.is_some()
            || self.address.busy.is_some()
            || self.columns.iter().any(|c| c.loading)
            || self.global.as_ref().is_some_and(|g| g.task.is_some());
        redraw |= preview::tick(self, cx);
        redraw |= crate::console::autoscroll(self);
        redraw |= self.thumbs.drain();
        redraw |= self.thumbs.has_pending();
        // 应用立绘查看器窗口提交的设置补丁（如主题、引擎设置）。
        for p in crate::settings::take_patches() {
            p.apply(&mut self.settings);
            redraw = true;
        }
        if self.dwell.is_some_and(|t| t.elapsed() >= Duration::from_millis(200)) {
            self.dwell = None;
            self.prefetch();
        }
        redraw
    }

    fn receive(&mut self, e: Event, cx: &mut Context<Self>) {
        match e {
            Event::Listed { id, seq, result, cancelled } => self.listed(id, seq, result, cancelled, cx),
            Event::Deep { id, result } => {
                let Some(col) = self.columns.iter_mut().find(|c| c.id == id) else { return };
                col.deep_loading = false;
                match result {
                    Ok(d) => {
                        let (items, chains) = d.files.into_iter().unzip();
                        let mut dv = DeepView { items, chains, children: d.children };
                        sort_deep(&mut dv, col.sort);
                        col.deep = Some(dv);
                        col.refilter();
                    }
                    Err(e) => self.put(Line::warn(Cat::List, e)),
                }
            }
            Event::Loaded { req, result } if req == self.preview_req => {
                self.preview_loading = false;
                match result {
                    Ok(l) => self.show(*l, cx),
                    Err(e) => {
                        self.locate = None;
                        self.put(Line::error(Cat::Preview, e.clone()));
                        self.preview_error = Some(e);
                    }
                }
            }
            Event::Loaded { .. } => {}
            Event::Log(r) => self.put(r),
            Event::TaskEnded { id, result, cancelled } => {
                let ok = result.is_ok() && !cancelled;
                if let Some(pending) = self.pending_rebuilds.remove(&id)
                    && ok
                    && let Some(p) = &mut self.preview
                    && p.content.key == pending.key
                    && p.lines_rev == pending.lines_rev
                {
                    preview::mark_saved(p, &pending.saved, &pending.text, cx);
                }
                let (should_refresh, written_path) = if ok {
                    self.console.tasks.iter().find(|t| t.id == id).map_or((false, None), |t| (t.refresh_preview, t.written_path.clone()))
                } else {
                    (false, None)
                };
                self.background_ended(id);
                self.end_task(|t| t.id == id, result.as_ref().map(|_| ()).map_err(String::as_str), cancelled, TaskOutcome::Stopped);
                if ok && (should_refresh || written_path.is_some()) {
                    // 失效解码缓存（含 PE 静态分析与内嵌载荷缓存），确保新文件或被改写文件重新解析而非命中旧缓存。
                    self.clear_cache();
                }
                if let Some(path) = written_path
                    && let Some(parent) = path.parent()
                    && self.columns.iter().skip(1).any(|c| matches!(&c.loc, Some(Loc::Path(dir)) if vnab_core::pe_audit::is_same_file_path(dir, parent)))
                    && !self.pending_reparse_paths.iter().any(|p| vnab_core::pe_audit::is_same_file_path(p, &path))
                {
                    self.pending_reparse_paths.push(path);
                }
                if should_refresh && !self.preview.as_ref().is_some_and(preview::has_unsaved) {
                    if self.active > 0 && self.active < self.columns.len() {
                        // 等激活栏刷新完再重载预览，确保读到刷新后的最新 Item / Loc 与内嵌文件。
                        self.pending_preview_reload = true;
                    } else {
                        self.reload_preview(cx);
                    }
                }
                // 任务输出可能改动了磁盘文件，刷新当前可见目录列表（同时触发 KrKr 增量重解析新增/改写 PE）。
                if should_refresh {
                    self.refresh_listings();
                } else {
                    // Exporting a copy can change the disk directory, not the
                    // read-only mount. Relisting it would lose the open session
                    // and ask for its password again after every Save.
                    for d in 1..self.columns.len() {
                        let column = &self.columns[d];
                        if column.loc.as_ref().is_some_and(crate::vfs::mounted) || column.items.first().is_some_and(|item| crate::vfs::mounted(&item.loc)) {
                            break;
                        }
                        self.relist(d);
                    }
                }
            }
            Event::MenuTools { req, tools, export_actions, import_actions, packer } => self.menu_tools(req, tools, export_actions, import_actions, packer),
            Event::GameTools { root, tools } => {
                self.tool_cache.insert(root.clone(), Some(tools.clone()));
                self.refresh_game_tool_menus(&root, &tools);
            }
            Event::Analyzed { root, meta, group } => {
                self.game_meta.insert(root, meta);
                if let Some(g) = group {
                    self.put(g);
                }
            }
            Event::Found { id, hits } => self.search_found(id, hits),
            Event::SearchEnded { id, error, cancelled } => self.search_ended(id, error, cancelled),
            Event::Joined { id, seq, task } => {
                self.joined.insert(seq);
                if let Some(c) = self.columns.iter_mut().find(|c| c.id == id && c.list_seq == seq) {
                    c.task = task;
                }
            }
            Event::Identified { id, seq, engine, root } => {
                if let Some(c) = self.columns.iter_mut().find(|c| c.id == id && c.list_seq == seq) {
                    c.shell = Some((engine, root));
                }
            }
            Event::Resolved { req, result } => self.address_resolved(req, result, cx),
            Event::Suggested { req, base, list } => self.address_suggested(req, base, list),
            Event::CacheStats(stats) => {
                self.cache_stats = Some(stats);
                self.cache_stats_loading = false;
            }
        }
    }

    /// End a console task: its row shows the result, the log gets the closing line (完成 / 已停止 / 失败 + 用时).
    fn end_task(&mut self, which: impl Fn(&Running) -> bool, result: Result<(), &str>, cancelled: bool, cancel_outcome: TaskOutcome) {
        let Some(t) = self.console.tasks.iter_mut().find(|t| t.ended.is_none() && which(t)) else { return };
        let secs = t.started.elapsed().as_secs_f64();
        let (outcome, level, text) = match (result, cancelled) {
            (_, true) => {
                let txt = match &cancel_outcome {
                    TaskOutcome::Cancelled => tr!("已取消", "Cancelled").to_owned(),
                    _ => tr!("已停止", "Stopped").to_owned(),
                };
                (cancel_outcome, Level::Warn, txt)
            }
            (Ok(()), _) => (TaskOutcome::Done, Level::Ok, tr!("完成", "Done").to_owned()),
            (Err(e), _) => (TaskOutcome::Failed(e.to_owned()), Level::Error, e.to_owned()),
        };
        t.ended = Some((outcome, secs));
        self.put(Line::new(level, Cat::Task, text).value(vnab_core::log::secs(secs)).total());
    }

    /// 耗时较长的列举（识别游戏、读封包索引、恢复文件名等）自动升级为带进度与停止按钮的控制台任务；快速列举不刷屏。
    fn promote_listings(&mut self) {
        const AFTER: Duration = Duration::from_millis(400);
        let due: Vec<usize> = (0..self.columns.len())
            .filter(|&d| {
                self.columns.get(d).is_some_and(|c| c.loading && c.job.is_none() && !self.joined.contains(&c.list_seq) && c.list_started.elapsed() >= AFTER)
            })
            .collect();
        for d in due {
            let id = self.next_id;
            self.next_id += 1;
            let Some(c) = self.columns.get_mut(d) else { continue };
            c.job = Some(id);
            let title = trf!("读取 {}", "Read {}", c.title);
            let running = Running {
                id,
                title: title.clone(),
                task: c.task.clone(),
                started: c.list_started,
                ended: None,
                listing: Some(c.list_seq),
                refresh_preview: false,
                written_path: None,
            };
            self.console.tasks.push(running);
            self.put(Line { level: Level::Heading, cat: Cat::Task.name().to_owned(), text: title, ..Line::default() });
        }
    }

    fn listed(&mut self, id: u64, seq: u64, result: Result<model::Listing, String>, cancelled: bool, cx: &mut Context<Self>) {
        // 无论分栏是否仍在等待结果，均结束对应的升级控制台任务。
        self.end_task(|t| t.listing == Some(seq), result.as_ref().map(|_| ()).map_err(String::as_str), cancelled, TaskOutcome::Cancelled);
        self.forget_listing(seq);
        let Some(d) = self.columns.iter().position(|c| c.id == id && c.list_seq == seq) else { return };
        let last = d + 1 == self.columns.len();
        let sort = self.columns.get(d).and_then(|c| c.loc.as_ref()).map(|l| self.settings.sort_for(&l.key())).unwrap_or_default();
        let Some(col) = self.columns.get_mut(d) else { return };
        col.loading = false;
        let had_job = col.job.take().is_some();
        if cancelled {
            // 这一栏回到能用的样子：写明取消了，刷新（F5）或重新点进来再读。
            col.error = Some(tr!("已取消 — 按 F5 刷新或重新点进来再读", "Cancelled — press F5 or open it again to read it").to_owned());
            col.cancelled = true;
            self.restore.clear();
            self.goto.clear();
            cx.notify();
            return;
        }
        col.cancelled = false;
        match result {
            Ok((game, mut items)) => {
                col.error = None;
                let fresh = game.as_ref().filter(|g| !self.analyzed.contains(g.root())).cloned();
                let need_meta = game.as_ref().filter(|g| self.analyzed.contains(g.root()) && !self.game_meta.contains_key(g.root())).cloned();
                col.game = game;
                col.sort = sort;
                nav::sort_items(&mut items, sort);
                let key = col.selected_key();
                let name = col.selected_name();
                col.items = items;
                col.deep = None;
                col.apply_filter_named(key, name);
                if self.settings.image_thumbs && col.has_images() && col.width < thumbs::THUMB_DEFAULT_COL_W {
                    col.saved_list_width = Some(col.width);
                    col.width = thumbs::THUMB_DEFAULT_COL_W;
                }
                let need_deep = !col.filter.is_empty() && col.has_groups();
                if need_deep {
                    self.start_deep(d);
                }
                if let Some(g) = fresh {
                    // BGI 的整游戏工具会探测所有 ARC；等用户打开菜单时再取，避免与图库首次加载争抢磁盘。
                    if g.engine().id() != "bgi" {
                        let _ = self.game_tools(&g);
                    }
                    self.analyzed.insert(g.root().to_path_buf());
                    let tx = self.tx.clone();
                    std::thread::spawn(move || {
                        let facts = g.analyze();
                        if !facts.is_empty() {
                            let (meta, group) = vnab_core::log::overview::parse(g.engine().name(), facts);
                            let _ = tx.send(Event::Analyzed { root: g.root().to_path_buf(), meta, group: Some(group) });
                        }
                    });
                } else if let Some(g) = need_meta {
                    // 切换界面语言后静默刷新顶栏引擎徽章与悬停卡片，不向控制台重复追加概览。
                    let tx = self.tx.clone();
                    std::thread::spawn(move || {
                        let facts = g.analyze();
                        if !facts.is_empty() {
                            let (meta, _) = vnab_core::log::overview::parse(g.engine().name(), facts);
                            let _ = tx.send(Event::Analyzed { root: g.root().to_path_buf(), meta, group: None });
                        }
                    });
                }
            }
            Err(e) => {
                col.error = Some(e.clone());
                self.restore.clear();
                self.goto.clear();
                // 显示成任务的那次，失败已经写在任务的结束行里。
                if !had_job {
                    self.put(Line::error(Cat::List, e));
                }
            }
        }
        // 打开之后游戏要在后台接着做的事（如恢复哈希名）：一个控制台任务。
        // 后台任务仍在运行前，不提前加载对应视图/子栏/预览，也不消耗 goto/restore（等任务结束后重新列出再定位）。
        let bg_running = self.columns.get(d).and_then(|c| c.game.clone()).is_some_and(|g| self.start_background(&g, cx));
        if bg_running {
            self.drop_columns(d + 1);
            self.clear_preview(cx);
            cx.notify();
            return;
        }
        if last && let Some(key) = self.goto.pop_front() {
            match self.columns.get(d).and_then(|c| c.row_of_key(&key)) {
                Some(row) => self.select_now(d, row, Some(ScrollStrategy::Center), cx),
                None => {
                    self.goto.clear();
                    self.put(Line::warn(
                        Cat::List,
                        tr!("地址栏：这一栏里已经没有要转到的那一项", "Address bar: the item to go to is no longer in this column"),
                    ));
                }
            }
        }
        if last && let Some(name) = self.restore.pop_front() {
            match self.columns.get(d).and_then(|c| c.row_of_name(&name)) {
                Some(row) => self.select_now(d, row, Some(ScrollStrategy::Center), cx),
                None => self.restore.clear(),
            }
        }
        // 另存为 / 脱壳 / 保存产生的新文件或改写文件落在本栏时，刷新后立即在后台触发一次重解析（预热 PE 检测与预览数据）。
        if !self.pending_reparse_paths.is_empty()
            && let Some(col) = self.columns.get(d)
            && let Some(Loc::Path(dir)) = &col.loc
        {
            let mut matched_names: Vec<String> = Vec::new();
            self.pending_reparse_paths.retain(|p| {
                if p.parent().is_some_and(|parent| vnab_core::pe_audit::is_same_file_path(parent, dir)) {
                    if let Some(n) = p.file_name().map(|s| s.to_string_lossy().into_owned()) {
                        matched_names.push(n);
                    }
                    false
                } else {
                    true
                }
            });
            if !matched_names.is_empty() {
                let settings = self.engine_settings(col.game.as_ref());
                let jobs: Vec<Job> = matched_names
                    .iter()
                    .filter_map(|name| col.items.iter().find(|it| it.name.eq_ignore_ascii_case(name) && !model::is_container(it)))
                    .map(|item| Job {
                        req: 0,
                        loc: item.loc.clone(),
                        item: Some(item.clone()),
                        game: col.game.clone(),
                        settings: settings.clone(),
                        scale: self.settings.spectrum_scale,
                        task: Task::silent(),
                    })
                    .collect();
                if !jobs.is_empty() {
                    self.decoder.prefetch(jobs);
                }
            }
        }
        // 若此前发起了刷新/保存/脱壳并等待激活栏重列完再重载预览，此时新 Item 与新 Game 已就位，立即重解当前预览。
        if d == self.active && self.pending_preview_reload && self.goto.is_empty() && self.restore.is_empty() {
            self.pending_preview_reload = false;
            if !self.preview.as_ref().is_some_and(preview::has_unsaved) {
                self.reload_preview(cx);
            }
        }
        cx.notify();
    }

    fn put_deferred(&mut self, r: impl Into<Record>) {
        let r = r.into();
        vnab_core::run_log::record(&r);
        let error = match &r {
            Record::Line(l) => l.level == Level::Error,
            Record::Group(g) => g.head.level == Level::Error,
            _ => false,
        };
        self.console.log.push_deferred(&r, &vnab_core::log::clock());
        if error {
            self.settings.console = true;
        }
    }

    /// 向控制台追加日志记录（尊重用户的上滚与选区状态，不强行跳底）。
    pub fn put(&mut self, r: impl Into<Record>) {
        let follow = self.console_at_bottom();
        self.put_deferred(r);
        self.console.log.refresh();
        if follow {
            let n = self.console.log.len();
            self.console.scroll.scroll_to_item(n.saturating_sub(1), ScrollStrategy::Bottom);
        }
    }

    /// 按纯文本多行输出帮助信息。
    pub fn put_help(&mut self, text: &str) {
        for l in text.lines() {
            self.put(Line::plain(l));
        }
    }

    /// 为日志行附加 `→ path` 尾注（优先相对当前游戏工作目录或游戏根目录缩写）。
    pub fn to_line(&self, line: Line, p: &Path) -> Line {
        let bases: Vec<PathBuf> = self.current_game().map(|g| vec![g.work().to_path_buf(), g.root().to_path_buf()]).unwrap_or_default();
        let refs: Vec<&Path> = bases.iter().map(PathBuf::as_path).collect();
        line.to(p, &refs)
    }

    /// 获取控制台日志文本：优先返回字符级选区内容，否则返回全部可见日志。
    pub fn console_text(&self, selection: bool) -> String {
        if selection && let Some(sel) = self.console.sel.filter(|s| !s.is_empty()) {
            return crate::console::selection_text(&self.console.log, sel);
        }
        self.console.log.text(None)
    }

    /// 执行 `clear`：清空日志并移除已结束任务。
    pub fn clear_console(&mut self) {
        self.console.log.clear();
        self.console.sel = None;
        self.clear_finished();
    }

    /// 从任务列表中清理已结束任务。
    pub fn clear_finished(&mut self) {
        self.console.tasks.retain(|t| t.ended.is_none());
    }

    /// 在折叠、筛选或搜索导致可见行变化后重置选区并校正滚动位置。
    pub fn console_changed(&mut self) {
        self.console.sel = None;
    }

    /// 全局设置“隐藏未引用的文件”：每一栏马上照新的设置重新筛。
    pub fn set_hide_unreferenced(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.hide_unreferenced = on;
        self.save_settings();
        for c in &mut self.columns {
            c.hide_unused = on;
            c.refilter();
        }
        cx.notify();
    }

    pub fn toggle_console(&mut self, cx: &mut Context<Self>) {
        self.settings.console = !self.settings.console;
        self.save_settings();
        cx.notify();
    }

    // ------------------------------------------------------------------ 分栏管理

    fn root_items(&self) -> Vec<Item> {
        self.settings.roots.iter().map(|p| root_item(p)).collect()
    }

    pub fn reset_roots(&mut self) {
        let mut c = Column::new(0, None, tr!("起始位置", "Places").to_owned(), None);
        c.items = self.root_items();
        c.refilter();
        self.columns = vec![c];
        self.active = 0;
        self.big = false;
        self.focus_preview = false;
    }

    pub(crate) fn refresh_listings(&mut self) {
        for d in 1..self.columns.len() {
            self.relist(d);
        }
    }

    /// 彻底刷新全部已打开分栏与当前预览：`forget_all_games` 为真时清除已缓存游戏实例与各栏旧 `col.game` 引用，
    /// 并在非磁盘目录层（封包 / 虚拟路径 / PE 内嵌目录）处回退重降，确保真正重新打开游戏、重解析新增/修改文件，
    /// 且等激活分栏重列完毕后再重载预览（彻底消除旧 `col.game` 旁路与预览竞态）。
    pub(super) fn reload_all(&mut self, forget_all_games: bool, cx: &mut Context<Self>) {
        if forget_all_games {
            model::forget_games();
            self.tool_cache.clear();
            self.game_meta.clear();
        }
        self.clear_cache();
        let cut = (1..self.columns.len()).find(|&d| !matches!(self.columns.get(d).and_then(|c| c.loc.as_ref()), Some(Loc::Path(p)) if p.is_dir()));
        match cut {
            Some(c) if c > 1 => {
                let mut names = VecDeque::new();
                for col in &self.columns[c - 1..] {
                    match col.selected_item() {
                        Some(it) if !col.deep_active() => names.push_back(it.name.clone()),
                        _ => break,
                    }
                }
                self.drop_columns(c);
                self.active = self.active.min(self.columns.len().saturating_sub(1));
                self.goto.clear();
                self.restore = names;
                self.pending_preview_reload = false;
                self.clear_preview(cx);
                if forget_all_games {
                    for col in self.columns.iter_mut().skip(1) {
                        col.game = None;
                    }
                }
                self.refresh_listings();
            }
            Some(_) => {
                let path = self.current_path();
                self.pending_preview_reload = false;
                self.clear_preview(cx);
                self.reset_roots();
                let _ = self.restore_path(path, cx);
            }
            None => {
                if forget_all_games {
                    for col in self.columns.iter_mut().skip(1) {
                        col.game = None;
                    }
                }
                if self.active > 0 && self.active < self.columns.len() {
                    self.pending_preview_reload = true;
                    self.refresh_listings();
                } else {
                    self.pending_preview_reload = false;
                    self.refresh_listings();
                    self.reload_preview(cx);
                }
            }
        }
    }

    fn relist(&mut self, d: usize) {
        // 上一次列出还在读：不停，留在后台读完（只有用户点停止才停；结果按编号认，不覆盖这一次的）。
        if let Some(c) = self.columns.get(d)
            && c.loading
            && c.list_seq != 0
            && !self.joined.contains(&c.list_seq)
        {
            let old = later::Detached { seq: c.list_seq, task: c.task.clone(), title: c.title.clone(), started: c.list_started, shown: c.job.is_some() };
            self.detached.push(old);
        }
        let Some(col) = self.columns.get_mut(d) else { return };
        let Some(loc) = col.loc.clone() else { return };
        // 记录进控制台；进度由界面轮询，读得久了这一次列出才在控制台里显示成任务（`promote_listings`）。
        col.task = Task::new(GuiSink::new(self.tx.clone()));
        col.loading = true;
        col.shell = None;
        col.job = None;
        col.list_started = Instant::now();
        let seq = self.next_id;
        self.next_id += 1;
        col.list_seq = seq;
        let questions = self.mount_questions.clone();
        let (id, game, task, tx, settings) = (col.id, col.game.clone(), col.task.clone(), self.tx.clone(), self.settings.clone());
        std::thread::spawn(move || {
            let noted = |g: &engine::Identified| {
                let _ = tx.send(Event::Identified { id, seq, engine: g.engine, root: g.root.clone() });
            };
            // 这个游戏已经有一份读取在做：这一栏改为显示、停止那一份。
            let joined = |t: &Task| {
                let _ = tx.send(Event::Joined { id, seq, task: t.clone() });
            };
            let hooks = model::Hooks { noted: &noted, joined: &joined };
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| model::list_noting(&loc, game, &settings, &task, hooks, Some((seq, &questions)))))
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("{}", tr!("列出内容时发生内部错误（panic）", "Internal error while listing (panic)"))));
            // 读完了才按的停止：结果照用。
            let cancelled = result.as_ref().err().is_some_and(|e| task.is_cancelled() || vnab_core::task::is_cancelled(e));
            let result = result.map_err(|e| format!("{e:#}"));
            let _ = tx.send(Event::Listed { id, seq, result, cancelled });
        });
    }

    /// 异步展开第 `d` 栏下的虚拟文件夹以支持跨层筛选。
    fn start_deep(&mut self, d: usize) {
        let Some(col) = self.columns.get_mut(d) else { return };
        if col.deep.is_some() || col.deep_loading {
            return;
        }
        col.deep_loading = true;
        let (id, items, game, task, tx, settings) = (col.id, col.items.clone(), col.game.clone(), col.task.clone(), self.tx.clone(), self.settings.clone());
        std::thread::spawn(move || {
            let result = model::deep(&items, game, &settings, &task).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Event::Deep { id, result });
        });
    }

    /// 在 `depth` 之后打开容器 `item` 作为新分栏；`preset` 为已知子项列表。
    fn open_column(&mut self, depth: usize, item: &Item, preset: Option<Vec<Item>>) {
        let game = self.columns.get(depth).and_then(|c| c.game.clone());
        // 同级切换替换右侧分栏时，保留该栏既有筛选词与宽度。
        let (filter, width) = self.columns.get(depth + 1).map_or((String::new(), COLUMN_W), |c| (c.filter.clone(), c.width));
        // 地址栏转过去的：不带筛选（筛掉了就选不到）。
        let filter = if self.goto.is_empty() { filter } else { String::new() };
        self.drop_columns(depth + 1);
        let id = self.next_id;
        self.next_id += 1;
        let mut col = Column::new(id, Some(item.loc.clone()), item.name.clone(), game);
        col.hide_unused = self.settings.hide_unreferenced;
        col.width = width;
        match preset {
            Some(items) => {
                col.sort = self.settings.sort_for(&item.loc.key());
                col.items = items;
                nav::sort_items(&mut col.items, col.sort);
                col.refilter();
                self.columns.push(col);
            }
            None => {
                col.filter = filter;
                self.columns.push(col);
                self.relist(self.columns.len() - 1);
            }
        }
    }

    /// 将第 `d` 栏设为当前激活分栏（接管键盘导航与筛选框）。
    fn set_active(&mut self, d: usize, cx: &mut Context<Self>) {
        if self.active == d {
            return;
        }
        self.active = d;
        let f = self.columns.get(d).map(|c| c.filter.clone()).unwrap_or_default();
        self.filter.update(cx, |input, cx| input.set_text(f, cx));
    }

    fn filter_changed(&mut self, text: String, cx: &mut Context<Self>) {
        let d = self.active;
        let Some(col) = self.columns.get_mut(d) else { return };
        if col.filter == text {
            return;
        }
        // 清空深度筛选词时还原虚拟目录层级，并定位保留原选中项。
        let reveal = if text.is_empty() && col.deep_active() {
            col.selected.and_then(|r| {
                let i = *col.view.get(r)?;
                let dv = col.deep.as_ref()?;
                Some((dv.chains.get(i)?.clone(), dv.items.get(i)?.clone(), dv.children.clone()))
            })
        } else {
            None
        };
        col.filter = text;
        if !col.filter.is_empty() && col.has_groups() {
            self.start_deep(d);
        }
        if let Some(col) = self.columns.get_mut(d) {
            col.refilter();
        }
        if let Some((chain, file, children)) = reveal {
            self.reveal(d, &chain, &file, &children);
        }
        cx.notify();
    }

    /// 按当前栏是列表模式还是缩略图网格模式，将第 `row` 项滚入可见区。
    fn scroll_col_to(col: &Column, row: usize, image_thumbs: bool, strategy: ScrollStrategy) {
        let target = if image_thumbs && col.has_images() { row / thumbs::grid_cols(col.width) } else { row };
        col.scroll.scroll_to_item(target, strategy);
    }

    /// 切换图片目录的列表 / 缩略图网格视图（全局记住，仅对含图片的栏生效，自动展开栏宽并在切回列表时还原）。
    pub fn toggle_image_thumbs(&mut self, cx: &mut Context<Self>) {
        self.settings.image_thumbs = !self.settings.image_thumbs;
        self.save_settings();
        let on = self.settings.image_thumbs;
        for col in &mut self.columns {
            if !col.has_images() {
                continue;
            }
            if on {
                if col.width < thumbs::THUMB_DEFAULT_COL_W {
                    col.saved_list_width = Some(col.width);
                    col.width = thumbs::THUMB_DEFAULT_COL_W;
                }
            } else if let Some(saved) = col.saved_list_width.take() {
                col.width = saved;
            }
            if let Some(sel) = col.selected {
                Self::scroll_col_to(col, sel, on, ScrollStrategy::Center);
            }
        }
        cx.notify();
    }

    /// 在第 `d` 栏下依次展开虚拟文件夹链 `chain`，并在末栏选中 `file`。
    fn reveal(&mut self, mut d: usize, chain: &[Item], file: &Item, children: &HashMap<String, Vec<Item>>) {
        let thumbs_on = self.settings.image_thumbs;
        for g in chain {
            let Some(row) = self.columns.get(d).and_then(|c| c.row_of_key(&g.loc.key())) else { return };
            if let Some(c) = self.columns.get_mut(d) {
                c.selected = Some(row);
                Self::scroll_col_to(c, row, thumbs_on, ScrollStrategy::Center);
            }
            self.open_column(d, g, Some(children.get(&g.loc.key()).cloned().unwrap_or_default()));
            d += 1;
        }
        if let Some(c) = self.columns.get_mut(d)
            && let Some(row) = c.row_of_key(&file.loc.key())
        {
            c.selected = Some(row);
            Self::scroll_col_to(c, row, thumbs_on, ScrollStrategy::Center);
        }
    }

    /// 若预览无未保存修改则立即执行 `f`，否则先弹出“未保存修改”确认框。
    pub(crate) fn guard(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Self, &mut Context<Self>) + 'static) {
        if self.preview.as_ref().is_some_and(preview::has_unsaved) {
            self.pending = Some(Box::new(f));
            cx.notify();
        } else {
            f(self, cx);
        }
    }

    /// 处理“未保存修改”对话框结果：`Some(true)` 保存、`Some(false)` 放弃、`None` 取消。
    pub fn resolve_pending(&mut self, save: Option<bool>, cx: &mut Context<Self>) {
        let Some(f) = self.pending.take() else { return };
        match save {
            None => {}
            Some(true) => {
                if self.save_text(cx) {
                    f(self, cx);
                }
            }
            Some(false) => {
                if let Some(p) = &mut self.preview {
                    p.dirty = false;
                    p.changed_lines = 0;
                    if let Some(ed) = p.editor.clone() {
                        ed.update(cx, |e, cx| e.reset_to_base(cx));
                    }
                }
                f(self, cx);
            }
        }
        cx.notify();
    }

    /// 将预览中编辑后的文本写回保存目标（写回前先同步 [`preview::editor::CodeEditor`] 的最新内容）。
    /// 对 PE 内嵌文件，保存直接触发引擎回写输出可执行文件到 `workplace/archive/out/`。
    pub(crate) fn save_text(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(p) = &mut self.preview else { return true };
        crate::preview::sync_editor_to_preview(p, cx);
        let Some(edit) = p.content.edit.clone() else { return true };
        if edit.is_embedded() {
            let text = match crate::preview::saved_text(p) {
                Ok(t) => t,
                Err(e) => {
                    self.put(Line::error(Cat::Save, format!("{e:#}")));
                    return false;
                }
            };
            let key = p.content.key.clone();
            let lines_rev = p.lines_rev;
            let Some(game) = p.game.clone() else { return false };
            self.spawn_rebuild_task(key, lines_rev, edit, text, game, true, cx);
            return true;
        }
        let written = crate::preview::saved_text(p).and_then(|text| {
            vnab_core::fsx::write(&edit.saved, text.as_bytes())?;
            Ok(text)
        });
        match written {
            Ok(text) => {
                crate::preview::mark_saved(p, &edit.saved, &text, cx);
                let line = self.to_line(Line::ok(Cat::Save, ""), &edit.saved);
                self.put(line);
                true
            }
            Err(e) => {
                self.put(Line::error(Cat::Save, format!("{e:#}")));
                false
            }
        }
    }

    pub fn select(&mut self, depth: usize, row: usize, cx: &mut Context<Self>) {
        self.select_with_scroll(depth, row, None, cx);
    }

    pub(crate) fn select_with_scroll(&mut self, depth: usize, row: usize, scroll: Option<ScrollStrategy>, cx: &mut Context<Self>) {
        self.guard(cx, move |this, cx| this.select_now(depth, row, scroll, cx));
    }

    /// 将可展开文件（如含内嵌资源的 `.exe`/`.dll`）作为容器在下一分栏打开。
    pub(crate) fn open_embedded_file(&mut self, depth: usize, row: Option<usize>, item: &Item, cx: &mut Context<Self>) {
        let item = item.clone();
        self.guard(cx, move |this, cx| {
            this.close_all_popups();
            if let Some(r) = row.or_else(|| this.columns.get(depth)?.row_of_key(&item.loc.key()))
                && let Some(c) = this.columns.get_mut(depth)
            {
                c.selected = Some(r);
                c.marks.clear();
            }
            this.set_active(depth, cx);
            this.open_column(depth, &item, None);
            this.clear_preview(cx);
            this.big = false;
            this.focus_preview = false;
            cx.notify();
        });
    }

    fn select_now(&mut self, depth: usize, row: usize, scroll: Option<ScrollStrategy>, cx: &mut Context<Self>) {
        self.close_all_popups();
        if self.columns.get(depth).is_some_and(|c| self.column_busy(c).is_some()) {
            return;
        }
        let Some(item) = self.columns.get(depth).and_then(|c| c.item(row)).cloned() else { return };
        let thumbs_on = self.settings.image_thumbs;
        if let Some(c) = self.columns.get_mut(depth) {
            c.selected = Some(row);
            if let Some(strategy) = scroll {
                Self::scroll_col_to(c, row, thumbs_on, strategy);
            }
        }
        self.set_active(depth, cx);
        let descending = !self.goto.is_empty() || !self.restore.is_empty();
        if model::is_container(&item) || model::disk_archive(&item) || (descending && (item.loc.engine_is_container() || model::media_path(&item))) {
            self.open_column(depth, &item, None);
            self.clear_preview(cx);
            self.big = false;
            self.focus_preview = false;
        } else {
            self.drop_columns(depth + 1);
            if let Loc::Path(path) = &item.loc
                && (item.tag.media == vnab_core::browse::Media::Video || model::generic_media(&item.name) == vnab_core::browse::Media::Video)
            {
                self.probe_media(depth, path.clone(), item, cx);
            } else {
                self.load_preview(depth, &item, cx);
            }
        }
        cx.notify();
    }

    /// Decide between a column and a player before starting the decoder. A probe
    /// owns the same cancellation token and sequence as an ordinary preview.
    fn probe_media(&mut self, depth: usize, path: PathBuf, item: Item, cx: &mut Context<Self>) {
        self.clear_preview(cx);
        self.preview_loading = true;
        self.preview_task = Task::silent();
        let task = self.preview_task.clone();
        let req = self.preview_req;
        let parent = self.columns[depth].id;
        let probe = cx.background_executor().spawn(async move { crate::vfs::media_items(&path, &task) });
        cx.spawn(async move |weak, cx| {
            let result = probe.await;
            let _ = weak.update(cx, |this, cx| {
                if this.preview_req != req || this.preview_task.is_cancelled() {
                    return;
                }
                this.preview_loading = false;
                cx.notify();
                if this.columns.len() != depth + 1
                    || !this
                        .columns
                        .get(depth)
                        .is_some_and(|col| col.id == parent && col.selected_item().is_some_and(|selected| selected.loc.key() == item.loc.key()))
                {
                    return;
                }
                match result {
                    Ok(items) if !items.is_empty() => {
                        this.open_column(depth, &item, Some(items));
                        // The children are host VFS locations, not game plugin locations.
                        this.columns[depth + 1].game = None;
                        this.big = false;
                        this.focus_preview = false;
                    }
                    other => {
                        if let Err(error) = other {
                            vnab_core::run_log::message(format!("Embedded media index: {error:#}"));
                        }
                        this.load_preview(depth, &item, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let d = self.active;
        if self.columns.get(d).is_some_and(|c| self.column_busy(c).is_some()) {
            return;
        }
        let Some(col) = self.columns.get_mut(d) else { return };
        let n = col.view.len();
        if n == 0 {
            return;
        }
        col.marks.clear();
        let cur = col.selected.map_or(-1, |s| isize::try_from(s).unwrap_or(0));
        let next = (cur + delta).clamp(0, isize::try_from(n).unwrap_or(1) - 1);
        let strategy = if delta >= 0 { ScrollStrategy::Bottom } else { ScrollStrategy::Top };
        self.select_with_scroll(d, usize::try_from(next).unwrap_or(0), Some(strategy), cx);
    }

    fn extend_step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let d = self.active;
        if self.columns.get(d).is_some_and(|c| self.column_busy(c).is_some()) {
            return;
        }
        let thumbs_on = self.settings.image_thumbs;
        let Some(col) = self.columns.get_mut(d) else { return };
        let n = col.view.len();
        if n == 0 {
            return;
        }
        let cur = col.selected.unwrap_or(0);
        let next = usize::try_from((isize::try_from(cur).unwrap_or(0) + delta).clamp(0, isize::try_from(n).unwrap_or(1) - 1)).unwrap_or(0);
        col.marks.click(next, false, true, Some(cur));
        col.selected = Some(next);
        let strategy = if delta >= 0 { ScrollStrategy::Bottom } else { ScrollStrategy::Top };
        Self::scroll_col_to(col, next, thumbs_on, strategy);
        cx.notify();
    }

    fn jump_edge(&mut self, end: bool, cx: &mut Context<Self>) {
        let d = self.active;
        if self.columns.get(d).is_some_and(|c| self.column_busy(c).is_some()) {
            return;
        }
        let Some(col) = self.columns.get_mut(d) else { return };
        let n = col.view.len();
        if n == 0 {
            return;
        }
        col.marks.clear();
        let target = if end { n - 1 } else { 0 };
        let strategy = if end { ScrollStrategy::Bottom } else { ScrollStrategy::Top };
        self.select_with_scroll(d, target, Some(strategy), cx);
    }

    /// 截断到第 `k` 栏并清空其选中项（供面包屑跳转与回到根目录使用）。
    pub fn go_to_depth(&mut self, k: usize, cx: &mut Context<Self>) {
        self.guard(cx, move |this, cx| {
            this.drop_columns((k + 1).min(this.columns.len()));
            if let Some(c) = this.columns.get_mut(k) {
                c.selected = None;
                c.marks.clear();
            }
            this.set_active(k.min(this.columns.len().saturating_sub(1)), cx);
            this.big = false;
            this.focus_preview = false;
            this.clear_preview(cx);
            cx.notify();
        });
    }

    /// `←` / `Backspace` / `‹`：处于全宽预览时先退出全宽，否则返回父栏。
    fn back(&mut self, cx: &mut Context<Self>) {
        if self.big {
            self.big = false;
            cx.notify();
            return;
        }
        let a = self.active;
        if a == 0 {
            return;
        }
        self.guard(cx, move |this, cx| {
            this.drop_columns((a + 1).min(this.columns.len()));
            if let Some(c) = this.columns.get_mut(a) {
                c.selected = None;
                c.marks.clear();
            }
            this.set_active(a - 1, cx);
            this.focus_preview = false;
            this.clear_preview(cx);
            cx.notify();
        });
    }

    // ------------------------------------------------------------------ 预览调度

    pub fn clear_preview(&mut self, cx: &mut Context<Self>) {
        self.preview_task.cancel();
        self.decoder.cancel_active();
        self.preview_req += 1;
        self.preview_loading = false;
        self.preview_error = None;
        self.dwell = None;
        if let Some(p) = self.preview.take() {
            p.release(cx);
        }
    }

    fn engine_settings(&self, game: Option<&Arc<dyn Game>>) -> EngineSettings {
        game.map_or_else(|| self.settings.global(), |g| self.settings.engine(g.engine().id()))
    }

    fn load_preview(&mut self, depth: usize, item: &Item, cx: &mut Context<Self>) {
        self.clear_preview(cx);
        // “缺失”的占位（程序要它、游戏里没有）不是错误：不去读、不记控制台，预览写明没有，依据放属性区（长的放悬停）。
        if let Some(o) = item.tag.origin.as_ref().filter(|o| o.missing) {
            let content = Content {
                key: item.loc.key(),
                name: item.name.clone(),
                bytes: Arc::new(Vec::new()),
                info: tr!("缺失", "Missing").to_owned(),
                notes: vec![vnab_core::browse::prop_hint(tr!("依据", "Basis"), &o.label, &o.detail)],
                body: Body::Info(vec![tr!("游戏里没有这个文件", "The game has no such file").to_owned()]),
                edit: None,
                merged: None,
                diff: None,
                inspect: None,
            };
            let game = self.columns.get(depth).and_then(|c| c.game.clone());
            self.show(
                Loaded {
                    loc: item.loc.clone(),
                    content: Arc::new(content),
                    game,
                    export_actions: Vec::new(),
                    import_actions: Vec::new(),
                    images: Vec::new(),
                    spectrogram: None,
                    waveform: None,
                    font: None,
                    pe: None,
                    json: None,
                    edit: None,
                    live2d: None,
                },
                cx,
            );
            return;
        }
        self.preview_loading = true;
        self.preview_task = Task::silent();
        let game = self.columns.get(depth).and_then(|c| c.game.clone());
        let settings = self.engine_settings(game.as_ref());
        let job = Job {
            req: self.preview_req,
            loc: item.loc.clone(),
            item: Some(item.clone()),
            game,
            settings,
            scale: self.settings.spectrum_scale,
            task: self.preview_task.clone(),
        };
        if let Some(l) = self.decoder.request(job) {
            self.preview_loading = false;
            self.show(l, cx);
        }
        self.dwell = Some(Instant::now());
    }

    /// 提前向后台解码池提交当前选中项邻近条目的预取任务。
    fn prefetch(&self) {
        let Some(col) = self.columns.get(self.active) else { return };
        if self.column_busy(col).is_some() {
            return;
        }
        let Some(sel) = col.selected else { return };
        let settings = self.engine_settings(col.game.as_ref());
        let mut jobs = Vec::new();
        for off in [1isize, -1, 2, -2, 3, -3, 4, -4] {
            let Some(row) = sel.checked_add_signed(off) else { continue };
            if let Some(item) = col.item(row).filter(|i| nav::prefetchable(i)) {
                jobs.push(Job {
                    req: 0,
                    loc: item.loc.clone(),
                    item: Some(item.clone()),
                    game: col.game.clone(),
                    settings: settings.clone(),
                    scale: self.settings.spectrum_scale,
                    task: Task::silent(),
                });
            }
        }
        self.decoder.prefetch(jobs);
    }

    /// 清空已解码预览缓存（用于设置、语言或文件变更时）。
    pub fn clear_cache(&mut self) {
        self.decoder.clear();
        self.thumbs.clear();
    }

    /// 重新解码加载当前激活分栏的选中文件。
    pub(crate) fn reload_preview(&mut self, cx: &mut Context<Self>) {
        let d = self.active;
        if let Some(item) = self.columns.get(d).and_then(Column::selected_item).filter(|i| !model::is_container(i)).cloned() {
            self.load_preview(d, &item, cx);
        }
    }

    fn show(&mut self, l: Loaded, cx: &mut Context<Self>) {
        let key = l.content.key.clone();
        // 预览的属性（所在封包、偏移、存储方式、名称来源……）显示在预览的属性区里，不写进控制台：点一个文件不刷日志。
        preview::show(self, l, cx);
        // 搜索结果点过来的：定位到命中的那一行 / 那个偏移。
        if let Some((k, at)) = self.locate.take() {
            if k == key {
                preview::locate(self, &at);
            } else {
                self.locate = Some((k, at));
            }
        }
    }

    /// 搜索结果：一路点进去选中那个文件，载入后在预览里定位。`chain` 的第一个是起始位置里的文件夹（不在里面就加进去）。
    pub fn jump_to(&mut self, chain: &[String], key: String, at: crate::search::Where, cx: &mut Context<Self>) {
        let Some((first, rest)) = chain.split_first() else { return };
        let root = PathBuf::from(first);
        if !self.settings.roots.contains(&root) {
            self.settings.add_root(root.clone());
            self.save_settings();
            self.reload_roots();
        }
        // 已经显示着这个文件：只定位。
        if self.preview.as_ref().is_some_and(|p| p.content.key == key) {
            preview::locate(self, &at);
            cx.notify();
            return;
        }
        let Some(row) = self.root_row(&root) else { return };
        if self.active == 0 && self.columns.first().is_some_and(|c| c.filter.is_empty()) {
            self.filter.update(cx, |f, cx| f.set_text("", cx));
        }
        let rest: VecDeque<String> = rest.iter().cloned().collect();
        self.guard(cx, move |this, cx| {
            this.locate = Some((key, at));
            this.restore = rest;
            this.select_now(0, row, Some(ScrollStrategy::Center), cx);
        });
    }

    /// 更新预览内搜索命中列表；`next` 为真时跳至下一命中。
    pub fn find(&mut self, next: bool, cx: &mut Context<Self>) {
        preview::find(self, isize::from(next), cx);
    }

    // ------------------------------------------------------------------ 后台任务

    /// 在工作线程中进程内执行引擎命令，并在控制台显示进度与停止按钮。
    pub fn run_tool(&mut self, game: &Arc<dyn Game>, tool: &Tool, cx: &mut Context<Self>) {
        let mut args = vec!["-g".to_owned(), game.root().display().to_string()];
        args.extend(tool.args.iter().cloned());
        let engine = game.engine();
        let title = tool.title.clone();
        self.spawn_task_with(title, tool.danger, cx, move |task| engine.run(&args, task));
    }

    pub fn spawn_task(&mut self, title: String, cx: &mut Context<Self>, f: impl FnOnce(&Task) -> anyhow::Result<()> + Send + 'static) {
        self.spawn_task_with(title, false, cx, f);
    }

    /// 运行会改动资源的后台任务（写入 / 导入 / 回封），成功后自动失效预览缓存并重载当前预览。
    pub fn spawn_mutating_task(&mut self, title: String, cx: &mut Context<Self>, f: impl FnOnce(&Task) -> anyhow::Result<()> + Send + 'static) -> u64 {
        self.spawn_task_with(title, true, cx, f)
    }

    fn spawn_task_with(
        &mut self, title: String, refresh_preview: bool, cx: &mut Context<Self>, f: impl FnOnce(&Task) -> anyhow::Result<()> + Send + 'static,
    ) -> u64 {
        self.spawn_task_opts(title, refresh_preview, None, cx, f)
    }

    pub(crate) fn spawn_task_opts(
        &mut self, title: String, refresh_preview: bool, written_path: Option<PathBuf>, cx: &mut Context<Self>,
        f: impl FnOnce(&Task) -> anyhow::Result<()> + Send + 'static,
    ) -> u64 {
        self.settings.console = true;
        let id = self.next_id;
        self.next_id += 1;
        let task = Task::new(GuiSink::new(self.tx.clone()));
        self.put(Line { level: Level::Heading, cat: Cat::Task.name().to_owned(), text: title.clone(), ..Line::default() });
        self.console.tasks.push(Running { id, title, task: task.clone(), started: Instant::now(), ended: None, listing: None, refresh_preview, written_path });
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            // 汇总并上报命令内部记录但未直接返回的失败条目（summary 仅消费一次）。
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&task)))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("{}", tr!("任务执行时发生内部错误（panic）", "Internal error in task (panic)"))));
            let r = match (r, task.summary()) {
                (Ok(()), s) => s,
                (Err(e), _) => Err(e),
            };
            let cancelled = r.as_ref().err().is_some_and(vnab_core::task::is_cancelled) || task.is_cancelled();
            let _ = tx.send(Event::TaskEnded { id, result: r.map_err(|e| format!("{e:#}")), cancelled });
        });
        cx.notify();
        id
    }

    /// 先校验后写盘的文本回封：直接将 `text` 传入 `Game::rebuild` 而不预先覆盖 `edit.saved`，
    /// 仅在后台回封任务无错完成后才提交预览区的已保存状态。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_rebuild_task(
        &mut self, key: String, lines_rev: u64, edit: vnab_core::browse::Edit, text: String, game: Arc<dyn Game>, refresh_preview: bool, cx: &mut Context<Self>,
    ) {
        let settings = self.settings.engine(game.engine().id());
        let name = edit.saved.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let title = if edit.is_embedded() {
            trf!("保存可执行文件 {}", "Save executable {}", name)
        } else {
            trf!("保存并回编 {}", "Save and rebuild {}", name)
        };
        let saved = edit.saved.clone();
        let text_for_pending = text.clone();
        let id = self.spawn_task_opts(title, refresh_preview, Some(saved.clone()), cx, move |task| {
            let summary = game.rebuild(&edit, &text, &settings, task)?;
            if !summary.is_empty() {
                task.put(Line::ok(Cat::Save, summary));
            }
            Ok(())
        });
        self.pending_rebuilds.insert(id, PendingRebuild { key, lines_rev, saved, text: text_for_pending });
    }

    /// 后台保存直接修改字节（Hex）后的 PE 文件：自动清理失效数字签名、重算非零 CheckSum、执行 PE 全项自动审查并输出规范化控制台报告。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn save_pe_bytes_audited(
        &mut self, orig_path: PathBuf, dest_path: PathBuf, base_bytes: Vec<u8>, mut new_bytes: Vec<u8>, base_label: String, bases: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let out_name = dest_path.file_name().map_or_else(|| dest_path.display().to_string(), |n| n.to_string_lossy().into_owned());
        let title = trf!("保存可执行文件 {}", "Save executable {}", out_name);
        let written = dest_path.clone();
        self.spawn_task_opts(title, true, Some(written), cx, move |task| {
            anyhow::ensure!(
                !vnab_core::pe_audit::is_same_file_path(&dest_path, &orig_path),
                "{}",
                tr!(
                    "拒绝覆盖原可执行文件，请保存到工作目录或其他文件名（如 xxx.crack.exe）",
                    "Refusing to overwrite original executable; save to work folder or another filename (e.g. xxx.crack.exe)"
                )
            );
            let stripped_sig = vnab_core::pe_audit::strip_stale_authenticode(&mut new_bytes);
            let csum_updated = vnab_core::pe_audit::recompute_checksum_if_nonzero(&mut new_bytes);
            let diff_bytes = base_bytes.iter().zip(new_bytes.iter()).filter(|(a, b)| a != b).count() + base_bytes.len().abs_diff(new_bytes.len());
            let mut audit = vnab_core::pe_audit::audit_pe(Some(&base_bytes), &new_bytes, &dest_path, &base_label, false, stripped_sig, csum_updated);
            audit.payload_note = Some(trf!("Hex 字节修改（改动 {} 字节）", "Hex byte edit ({} bytes changed)", diff_bytes));
            let base_refs: Vec<&Path> = bases.iter().map(PathBuf::as_path).collect();
            for rec in audit.to_log_records(&out_name, &base_refs) {
                task.put(rec);
            }
            if audit.has_errors() {
                anyhow::bail!("{}", audit.first_error().unwrap_or_else(|| tr!("PE 自动审查未通过", "PE auto-audit failed")));
            }
            vnab_core::pe_audit::write_pe_output(&dest_path, &orig_path, &new_bytes)?;
            Ok(())
        });
    }

    /// 执行单项导出动作（弹出目标文件或目录选择框）。
    pub fn run_export_action(&mut self, game: Arc<dyn Game>, loc: Loc, act: ExportAction, cx: &mut Context<Self>) {
        let start = self.export_dir.clone().unwrap_or_else(|| game.work());
        let suggested = if act.suggested_name.is_empty() {
            crate::preview::sanitize_file_name(&loc.file_name())
        } else {
            crate::preview::sanitize_file_name(&act.suggested_name)
        };
        if act.is_dir {
            let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some(act.label.clone().into()) });
            cx.spawn(async move |weak, cx| {
                if let Ok(Ok(Some(paths))) = rx.await
                    && let Some(dir) = paths.into_iter().next()
                {
                    let _ = weak.update(cx, |this, cx| {
                        this.export_dir = Some(dir.clone());
                        let dest = if suggested.is_empty() { dir } else { dir.join(&suggested) };
                        let settings = this.settings.engine(game.engine().id());
                        let title = format!("{} → {}", act.label, dest.display());
                        this.spawn_task(title, cx, move |task| {
                            let summary = game.export_item(&loc, &act.id, &dest, &settings, task)?;
                            let work = game.work();
                            task.total(Line::ok(Cat::Export, summary).to(&dest, &[&work, game.root()]));
                            Ok(())
                        });
                    });
                }
            })
            .detach();
        } else {
            let rx = cx.prompt_for_new_path(&existing_dir(&start), Some(&suggested));
            cx.spawn(async move |weak, cx| {
                if let Ok(Ok(Some(dest))) = rx.await {
                    let _ = weak.update(cx, |this, cx| {
                        this.export_dir = dest.parent().map(Path::to_path_buf);
                        let settings = this.settings.engine(game.engine().id());
                        let title = format!("{} → {}", act.label, dest.display());
                        this.spawn_task(title, cx, move |task| {
                            let summary = game.export_item(&loc, &act.id, &dest, &settings, task)?;
                            let work = game.work();
                            task.total(Line::ok(Cat::Export, summary).to(&dest, &[&work, game.root()]));
                            Ok(())
                        });
                    });
                }
            })
            .detach();
        }
    }

    /// 触发单项导入 / 替换动作（`needs_path` 时选择路径，无路径破坏性操作先二次确认）。
    pub fn run_import_action(&mut self, game: Arc<dyn Game>, loc: Loc, act: ImportAction, cx: &mut Context<Self>) {
        if !act.needs_path {
            let text = act.confirm.clone().unwrap_or_else(|| {
                if act.note.is_empty() {
                    trf!(
                        "确定要对 {} 执行“{}”吗？改动将写入工作目录。",
                        "Run \"{}\" on {}? Changes are written into the work folder.",
                        act.label,
                        loc.file_name()
                    )
                } else {
                    trf!("{}（{}）— 确定继续吗？", "{} ({}) — continue?", act.note, loc.file_name())
                }
            });
            self.confirm =
                Some(menu::Confirm { title: act.label.clone(), text, ok: act.label.clone(), then: menu::ConfirmAction::ImportNoPath { game, loc, act } });
            cx.notify();
            return;
        }
        let rx =
            cx.prompt_for_paths(PathPromptOptions { files: !act.is_dir, directories: act.is_dir, multiple: false, prompt: Some(act.label.clone().into()) });
        cx.spawn(async move |weak, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(src) = paths.into_iter().next()
            {
                let _ = weak.update(cx, |this, cx| {
                    this.exec_import_item(game, loc, act, Some(src), cx);
                });
            }
        })
        .detach();
    }

    /// 在变更型后台任务中执行 `Game::import_item`。
    pub fn exec_import_item(&mut self, game: Arc<dyn Game>, loc: Loc, act: ImportAction, source: Option<PathBuf>, cx: &mut Context<Self>) {
        let settings = self.settings.engine(game.engine().id());
        let title = match &source {
            Some(src) => format!("{} ← {}", act.label, src.display()),
            None => format!("{} — {}", act.label, loc.file_name()),
        };
        let _ = self.spawn_mutating_task(title, cx, move |task| {
            let summary = game.import_item(&loc, &act.id, source.as_deref(), &settings, task)?;
            if !summary.is_empty() {
                task.put(Line::ok(Cat::Save, summary));
            }
            Ok(())
        });
    }

    /// 在变更型后台任务中以内存载荷执行 `Game::write_item`。
    pub fn exec_write_item(&mut self, game: Arc<dyn Game>, loc: Loc, action_id: &'static str, title: String, payload: Vec<u8>, cx: &mut Context<Self>) {
        let settings = self.settings.engine(game.engine().id());
        let _ = self.spawn_mutating_task(title, cx, move |task| {
            let summary = game.write_item(&loc, action_id, &payload, &settings, task)?;
            if !summary.is_empty() {
                task.put(Line::ok(Cat::Save, summary));
            }
            Ok(())
        });
    }

    pub fn stop_task(&mut self, id: u64) {
        if let Some(t) = self.console.tasks.iter().find(|t| t.id == id) {
            t.task.cancel();
        }
    }

    /// 返回当前浏览路径上最内层的已打开游戏。
    pub fn current_game(&self) -> Option<Arc<dyn Game>> {
        self.columns.iter().rev().find_map(|c| c.game.clone())
    }

    /// 将当前游戏的移植数据包导出至 `<work>\port`。
    pub fn export_port(&mut self, cx: &mut Context<Self>) {
        if let Some(game) = self.current_game() {
            self.export_port_of(game, cx);
        }
    }

    /// 将指定 `game` 的移植数据包导出至 `<work>\port`。
    pub fn export_port_of(&mut self, game: Arc<dyn Game>, cx: &mut Context<Self>) {
        let settings = self.settings.engine(game.engine().id());
        let out = vnab_core::workplace::PORT.under(&game.work());
        let options = vnab_core::port::PortOptions {
            entry: (!self.settings.port_entry.trim().is_empty()).then(|| self.settings.port_entry.trim().to_owned()),
            language: (!self.settings.port_lang.trim().is_empty()).then(|| self.settings.port_lang.trim().to_owned()),
            ..Default::default()
        };
        let title = tr!("导出移植数据包", "Export the port package").to_owned();
        self.spawn_task(title, cx, move |task| {
            let summary = game.export_port(&out, &options, &settings, task)?;
            let work = game.work();
            task.total(Line::ok(Cat::Port, summary).to(&out, &[&work, game.root()]));
            Ok(())
        });
    }

    pub fn open_viewer(&mut self, cx: &mut Context<Self>) {
        if let Some(game) = self.current_game() {
            self.open_viewer_for(game, cx);
        }
    }

    /// 打开指定 `game` 的立绘查看器（同游戏仅保留一个窗口，已打开则激活）。
    pub fn open_viewer_for(&mut self, game: Arc<dyn Game>, cx: &mut Context<Self>) {
        let root = game.root().to_path_buf();
        if let Some(&h) = self.viewers.get(&root)
            && cx.windows().contains(&h)
        {
            self.put(Line::info(Cat::Viewer, tr!("已经打开，切到它的窗口", "Already open; switched to its window")));
            let _ = h.update(cx, |_, window, _| window.activate_window());
            return;
        }
        let settings = self.settings.engine(game.engine().id());
        let title = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        // 查看器窗口立即打开并在内部异步构建图库。
        let before: HashSet<AnyWindowHandle> = cx.windows().into_iter().collect();
        crate::viewer::open_game(game, settings, title, None, cx);
        match cx.windows().into_iter().find(|w| !before.contains(w)) {
            Some(h) => {
                self.viewers.insert(root, h);
            }
            None => {
                self.viewers.remove(&root);
                self.put(Line::error(Cat::Viewer, tr!("无法打开立绘查看器窗口", "Cannot open the character viewer window")));
            }
        }
    }

    // ------------------------------------------------------------------ 控制台命令

    pub fn submit_command(&mut self, cx: &mut Context<Self>) {
        let line = std::mem::take(&mut self.cmd_text);
        self.cmd.update(cx, |c, cx| c.set_text("", cx));
        self.console.history_pos = None;
        self.run_command(&line, cx);
    }

    fn run_command(&mut self, line: &str, cx: &mut Context<Self>) {
        use crate::console::Command;
        if line.trim().is_empty() {
            return;
        }
        self.settings.push_history(line);
        self.save_settings();
        let game = self.current_game();
        let root = game.as_ref().map(|g| g.root().display().to_string());
        let current = game.as_ref().zip(root.as_deref()).map(|(g, r)| (g.engine().id(), r));
        let title = format!("vnab {}", line.trim());
        match crate::console::parse_command(line, current, |id| engine::by_id(id).is_some()) {
            Err(e) => self.put(Line::warn(Cat::Command, e)),
            Ok(None) => {}
            Ok(Some(Command::Clear)) => self.clear_console(),
            Ok(Some(Command::Help)) => self.put_help(&vnab_cli::help()),
            Ok(Some(Command::Identify(dir))) => self.spawn_task(title, cx, move |task| {
                match engine::identify_folder(Path::new(&dir), task)? {
                    engine::Folder::Game(id) => task.put(id.record()),
                    engine::Folder::Games(games) => task.put(engine::Identified::games(Path::new(&dir), &games)),
                    engine::Folder::Unknown => task.put(engine::Identified::none(Path::new(&dir))),
                }
                Ok(())
            }),
            Ok(Some(Command::Pe(args))) => {
                let base = game.as_ref().map(|g| g.root().to_path_buf());
                self.spawn_task(title, cx, move |task| {
                    let Some(mut path) = vnab_cli::pe::parse_args(&args)? else {
                        task.put(Line::info(Cat::Note, vnab_cli::pe::usage()));
                        return Ok(());
                    };
                    if path.is_relative()
                        && let Some(root) = &base
                    {
                        path = root.join(&path);
                    }
                    anyhow::ensure!(path.is_file(), "{}", trf!("未找到文件：{}", "File not found: {}", path.display()));
                    let rep = vnab_core::unpack::pe_inspect::inspect_file(&path)?;
                    let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
                    for rec in rep.to_log_records(&name) {
                        task.put(rec);
                    }
                    Ok(())
                });
            }
            Ok(Some(Command::Unpack(args))) => {
                let base = game.as_ref().map(|g| g.root().to_path_buf());
                let _ = self.spawn_mutating_task(title, cx, move |task| {
                    let Some(mut parsed) = vnab_cli::unpack::parse_args(&args)? else {
                        task.put(Line::info(Cat::Note, vnab_cli::unpack::usage()));
                        return Ok(());
                    };
                    if parsed.exe.is_relative()
                        && let Some(root) = &base
                    {
                        parsed.exe = root.join(&parsed.exe);
                    }
                    if let Some(out) = &mut parsed.out
                        && out.is_relative()
                        && let Some(root) = &base
                    {
                        *out = root.join(&*out);
                    }
                    if parsed.info_only {
                        anyhow::ensure!(parsed.exe.is_file(), "{}", trf!("未找到文件：{}", "File not found: {}", parsed.exe.display()));
                        let rep = vnab_core::unpack::pe_inspect::inspect_file(&parsed.exe)?;
                        let name = parsed.exe.file_name().map_or_else(|| parsed.exe.display().to_string(), |n| n.to_string_lossy().into_owned());
                        for rec in rep.to_log_records(&name) {
                            task.put(rec);
                        }
                        return Ok(());
                    }
                    vnab_core::unpack::unpack_file(&parsed.exe, parsed.out.as_deref(), task)?;
                    Ok(())
                });
            }
            Ok(Some(Command::Run { engine: id, args })) => {
                let Some(e) = engine::by_id(&id) else { return };
                let has_game = args.iter().any(|a| a == "-g" || a == "--game");
                // 仅剩 `-g <dir>`（或无参数）时，展示该引擎支持的全部子命令帮助。
                let bare = args.len() <= if has_game { 2 } else { 0 };
                if bare || args.iter().any(|a| a == "-h" || a == "--help") {
                    self.put_help(&e.help());
                } else {
                    let _ = self.spawn_mutating_task(title, cx, move |task| e.run(&args, task));
                }
            }
            Ok(Some(Command::Detect { args })) => {
                let _ = self.spawn_mutating_task(title, cx, move |task| {
                    let dir = args.iter().position(|a| a == "-g" || a == "--game").and_then(|i| args.get(i + 1)).cloned().unwrap_or_default();
                    let Some(id) = engine::identify(Path::new(&dir), task)? else {
                        anyhow::bail!("{}", trf!("{dir} 不是已知的游戏目录", "{dir} is not a recognised game directory"));
                    };
                    id.engine.run(&args, task)
                });
            }
        }
        cx.notify();
    }

    /// 命令行中按 ↑↓ 翻阅历史命令。
    fn history_step(&mut self, delta: isize, cx: &mut Context<Self>) {
        let n = self.settings.history.len();
        if n == 0 {
            return;
        }
        let pos = match (self.console.history_pos, delta < 0) {
            (None, true) => Some(n - 1),
            (None, false) => None,
            (Some(p), true) => Some(p.saturating_sub(1)),
            (Some(p), false) => (p + 1 < n).then_some(p + 1),
        };
        self.console.history_pos = pos;
        let text = pos.and_then(|p| self.settings.history.get(p).cloned()).unwrap_or_default();
        self.cmd_text.clone_from(&text);
        self.cmd.update(cx, |c, cx| c.set_text(text, cx));
    }

    // ------------------------------------------------------------------ 导出与菜单

    fn ask_folder(&mut self, cx: &mut Context<Self>, then: impl FnOnce(&mut Self, PathBuf, &mut Context<Self>) + 'static) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr!("选择导出到的文件夹", "Choose the export folder").into()),
        });
        cx.spawn(async move |weak, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = weak.update(cx, |this, cx| {
                    this.export_dir = Some(dir.clone());
                    then(this, dir, cx);
                });
            }
        })
        .detach();
    }

    pub fn save_settings(&mut self) {
        if let Err(e) = self.settings.save() {
            self.put(Line::error(Cat::Settings, format!("{e:#}")));
        }
    }

    /// 添加起始目录并自动定位打开最后一个目录。
    pub fn add_roots(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let mut last = None;
        for p in paths {
            let dir = if p.is_dir() { p } else { p.parent().map(Path::to_path_buf).unwrap_or(p) };
            self.settings.add_root(dir.clone());
            last = Some(dir);
        }
        self.save_settings();
        self.reload_roots();
        if let Some(row) = last.as_deref().and_then(|l| self.root_row(l)) {
            if self.active == 0 && self.columns.first().is_some_and(|c| c.filter.is_empty()) {
                self.filter.update(cx, |f, cx| f.set_text("", cx));
            }
            self.select_with_scroll(0, row, Some(ScrollStrategy::Center), cx);
        }
    }

    /// 打开单个文件：将其所在目录加入起始位置并自动选中该文件。
    pub fn open_file(&mut self, file: PathBuf, cx: &mut Context<Self>) {
        let Some(dir) = file.parent().map(Path::to_path_buf) else { return };
        let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.settings.add_root(dir.clone());
        self.save_settings();
        self.reload_roots();
        if let Some(row) = self.root_row(&dir) {
            if self.active == 0 && self.columns.first().is_some_and(|c| c.filter.is_empty()) {
                self.filter.update(cx, |f, cx| f.set_text("", cx));
            }
            self.guard(cx, move |this, cx| {
                this.restore = VecDeque::from([name]);
                this.select_now(0, row, Some(ScrollStrategy::Center), cx);
            });
        }
    }

    /// 处理拖入路径：目录加入起始位置，单个文件则在其所在目录打开并选中。
    fn dropped(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let dirs: Vec<PathBuf> = paths.iter().filter(|p| p.is_dir()).cloned().collect();
        if !dirs.is_empty() {
            self.add_roots(dirs, cx);
        } else if let Some(f) = paths.into_iter().next() {
            self.open_file(f, cx);
        }
    }

    /// 处理直接拖放到预览区的路径：若单个文件/目录匹配当前项的 `import_actions` 则执行导入，
    /// 否则回退为常规打开目录/文件行为。
    pub(super) fn dropped_on_preview(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.len() == 1
            && let Some(path) = paths.first()
            && let Some((game, loc, act)) = self.preview.as_ref().and_then(|p| {
                let g = p.game.clone()?;
                let act = match_drop_import(&p.import_actions, path, path.is_dir())?.clone();
                Some((g, p.loc.clone(), act))
            })
        {
            self.exec_import_item(game, loc, act, Some(path.clone()), cx);
            return;
        }
        self.dropped(paths, cx);
    }

    fn reload_roots(&mut self) {
        let items = self.root_items();
        if let Some(c) = self.columns.get_mut(0) {
            let key = c.selected_key();
            c.items = items;
            c.apply_filter(key);
        }
    }

    fn pick(&mut self, files: bool, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files,
            directories: !files,
            multiple: !files,
            prompt: Some(if files { tr!("打开文件", "Open a file") } else { tr!("打开游戏文件夹", "Open game folders") }.into()),
        });
        cx.spawn(async move |weak, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = weak.update(cx, |this, cx| {
                    if files {
                        if let Some(f) = paths.into_iter().next() {
                            this.open_file(f, cx);
                        }
                    } else {
                        this.add_roots(paths, cx);
                    }
                });
            }
        })
        .detach();
    }

    // ------------------------------------------------------------------ 设置弹窗

    pub fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.close_all_popups();
        self.settings_scroll.set_offset(point(px(0.), px(0.)));
        self.show_settings = true;
        self.refresh_cache_stats();
        self.num_inputs.clear();
        self.num_subs.clear();
        let fps = format!("{}", self.settings.anim_fps.round());
        self.add_num_input("anim_fps".into(), fps, cx);
        let cache_mb = self.settings.cache_max_mb.to_string();
        self.add_num_input("cache_max_mb".into(), cache_mb, cx);
        let port_entry = self.settings.port_entry.clone();
        self.add_text_input("port_entry".into(), port_entry, tr!("自动（引擎默认）", "Auto (engine default)"), cx);
        let port_lang = self.settings.port_lang.clone();
        self.add_text_input("port_lang".into(), port_lang, tr!("自动（如 ja / zh-Hans）", "Auto (e.g. ja / zh-Hans)"), cx);
        for e in engine::engines() {
            let current = self.settings.engine(e.id());
            for f in e.settings() {
                if let vnab_core::browse::SettingKind::Number { default, .. } = f.kind {
                    let v = vnab_core::browse::setting_int(&current, f.key, default);
                    self.add_num_input(format!("{}.{}", e.id(), f.key), v.to_string(), cx);
                }
            }
        }
        cx.notify();
    }

    /// 在后台线程统计本地磁盘缓存池用量，并通过 [`Event::CacheStats`] 回传 UI。
    pub(crate) fn refresh_cache_stats(&mut self) {
        self.cache_stats_loading = true;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            if let Ok(stats) = vnab_core::cache::stats() {
                let _ = tx.send(Event::CacheStats(stats));
            }
        });
    }

    /// 在后台线程按 `limit` 字节上限裁剪磁盘缓存池（`> 0` 时生效）并刷新统计。
    pub(crate) fn prune_cache_async(&mut self, limit: u64) {
        self.cache_stats_loading = true;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            if limit > 0 {
                let _ = vnab_core::cache::prune(limit);
            }
            if let Ok(stats) = vnab_core::cache::stats() {
                let _ = tx.send(Event::CacheStats(stats));
            }
        });
    }

    /// 在后台清理源游戏目录已不存在的失效缓存，将结果写入控制台并刷新统计。
    pub(crate) fn prune_stale_cache_async(&mut self) {
        self.cache_stats_loading = true;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let line = match vnab_core::cache::prune_stale() {
                Ok(n) => {
                    let msg = trf!("已清理失效缓存（删除 {}）", "Pruned stale cache ({} removed)", vnab_core::log::items(n, "个文件", "files"));
                    Line::ok(Cat::Settings, msg)
                }
                Err(e) => Line::error(Cat::Settings, format!("{e:#}")),
            };
            let _ = tx.send(Event::Log(line.into()));
            if let Ok(stats) = vnab_core::cache::stats() {
                let _ = tx.send(Event::CacheStats(stats));
            }
        });
    }

    /// 在后台清空本地磁盘缓存池，向控制台汇报结果并刷新统计。
    pub(crate) fn clear_disk_cache_async(&mut self) {
        self.cache_stats_loading = true;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let line = match vnab_core::cache::clear() {
                Ok(n) => {
                    let msg = trf!("已清空本地缓存池（删除 {}）", "Cleared local cache pool ({} removed)", vnab_core::log::items(n, "个文件", "files"));
                    Line::ok(Cat::Settings, msg)
                }
                Err(e) => Line::error(Cat::Settings, format!("{e:#}")),
            };
            let _ = tx.send(Event::Log(line.into()));
            if let Ok(stats) = vnab_core::cache::stats() {
                let _ = tx.send(Event::CacheStats(stats));
            }
        });
    }

    /// 展开或收起读取编码（`write == false`）或写回编码选择器。
    pub fn toggle_enc_picker(&mut self, write: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.enc_picker.as_ref().is_some_and(|(w, _)| *w == write) {
            self.enc_picker = None;
            cx.notify();
            return;
        }
        self.enc_filter.clear();
        self.enc_scroll.set_offset(point(px(0.), px(0.)));
        let input = cx.new(|cx| TextInput::new(tr!("筛选：名字、语言或代码页号", "Filter: name, language or code page"), cx));
        let sub = cx.subscribe_in(&input, window, |this, inp, ev: &InputEvent, window, cx| match ev {
            InputEvent::Changed(t) => {
                this.enc_filter.clone_from(t);
                cx.notify();
            }
            InputEvent::Submitted(_) => {}
            InputEvent::Dismissed => {
                this.enc_picker = None;
                window.focus(&this.focus);
                cx.notify();
            }
            InputEvent::ContextMenu(pos) => this.open_text_input_menu(inp.clone(), *pos, cx),
        });
        self.num_subs.push(sub);
        window.focus(&input.read(cx).focus_handle(cx));
        self.enc_picker = Some((write, input));
        cx.notify();
    }

    fn add_num_input(&mut self, id: String, value: String, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            let mut t = TextInput::new("", cx);
            t.set_text(value, cx);
            t
        });
        let key = id.clone();
        let sub = cx.subscribe(&input, move |this, inp, ev: &InputEvent, cx| match ev {
            InputEvent::Changed(t) => crate::settings_view::number_typed(this, &key, t, false, cx),
            InputEvent::Submitted(t) => crate::settings_view::number_typed(this, &key, t, true, cx),
            InputEvent::Dismissed => this.close_settings(cx),
            InputEvent::ContextMenu(pos) => this.open_text_input_menu(inp.clone(), *pos, cx),
        });
        self.num_subs.push(sub);
        self.num_inputs.insert(id, input);
    }

    fn add_text_input(&mut self, id: String, value: String, placeholder: &str, cx: &mut Context<Self>) {
        let ph = placeholder.to_owned();
        let input = cx.new(|cx| {
            let mut t = TextInput::new(ph, cx);
            t.set_text(value, cx);
            t
        });
        let key = id.clone();
        let sub = cx.subscribe(&input, move |this, inp, ev: &InputEvent, cx| match ev {
            InputEvent::Changed(t) | InputEvent::Submitted(t) => crate::settings_view::text_typed(this, &key, t, cx),
            InputEvent::Dismissed => this.close_settings(cx),
            InputEvent::ContextMenu(pos) => this.open_text_input_menu(inp.clone(), *pos, cx),
        });
        self.num_subs.push(sub);
        self.num_inputs.insert(id, input);
    }

    pub fn close_settings(&mut self, cx: &mut Context<Self>) {
        if !self.show_settings {
            return;
        }
        self.show_settings = false;
        self.settings_engine = None;
        self.enc_picker = None;
        self.num_subs.clear();
        self.num_inputs.clear();
        if std::mem::take(&mut self.engine_dirty) {
            crate::settings_view::changed(self, cx);
        } else {
            self.save_settings();
        }
        cx.notify();
    }
}

/// 根据拖放路径的类型与扩展名，仅按 `ImportAction` 自身声明的 `needs_path` / `is_dir` / `extensions` 匹配动作（不含硬编码动作 ID）。
#[must_use]
pub(crate) fn match_drop_import<'a>(actions: &'a [ImportAction], path: &Path, is_dir: bool) -> Option<&'a ImportAction> {
    let candidates: Vec<&ImportAction> = actions.iter().filter(|a| a.needs_path && a.is_dir == is_dir).collect();
    if candidates.is_empty() {
        return None;
    }
    if is_dir {
        return candidates.into_iter().next();
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default();
    if !ext.is_empty()
        && let Some(a) = candidates.iter().copied().find(|a| a.extensions.iter().any(|x| x.trim_start_matches('.').eq_ignore_ascii_case(ext)))
    {
        return Some(a);
    }
    // 无扩展名精确匹配时，选用未限定扩展名的通配写回动作（如原文件替换）。
    candidates.into_iter().find(|a| a.extensions.is_empty())
}

/// 将引擎 `analyze()` 返回的列表组装为控制台概览组（委托给 [`vnab_core::log::overview::parse`]）。
#[cfg(test)]
pub(crate) fn overview_group(engine_name: &str, facts: Vec<(String, String)>) -> Group {
    vnab_core::log::overview::parse(engine_name, facts).1
}

#[cfg(test)]
mod tests {
    use super::{ImportAction, match_drop_import, overview_group};
    use std::path::Path;
    use vnab_core::log::Record;

    fn act(id: &str, is_dir: bool, needs_path: bool, extensions: &[&str]) -> ImportAction {
        let mut a = ImportAction::replace(id, id, "");
        if is_dir {
            a = a.dir();
        }
        a.needs_path(needs_path).extensions(extensions.iter().copied())
    }

    #[test]
    fn match_drop_import_routes_by_extension_and_kind() {
        let actions = vec![
            act("import_psd", false, true, &["psd"]),
            act("import_layers", true, true, &[]),
            act("replace_image", false, true, &["png", "bmp"]),
            act("import_audio", false, true, &["wav", "ogg"]),
            act("replace_raw", false, true, &[]),
            act("delete_member", false, false, &[]),
        ];
        assert_eq!(match_drop_import(&actions, Path::new("cg.PSD"), false).map(|a| a.id.as_str()), Some("import_psd"));
        assert_eq!(match_drop_import(&actions, Path::new("layers_dir"), true).map(|a| a.id.as_str()), Some("import_layers"));
        assert_eq!(match_drop_import(&actions, Path::new("pic.png"), false).map(|a| a.id.as_str()), Some("replace_image"));
        assert_eq!(match_drop_import(&actions, Path::new("bgm.ogg"), false).map(|a| a.id.as_str()), Some("import_audio"));
        assert_eq!(match_drop_import(&actions, Path::new("raw.bin"), false).map(|a| a.id.as_str()), Some("replace_raw"));
        // 仅有文件导入动作时，拖入目录应返回 `None`。
        let file_only = vec![act("replace_raw", false, true, &[])];
        assert!(match_drop_import(&file_only, Path::new("some_dir"), true).is_none());
    }

    #[test]
    fn overview_parses_tab_table_and_pairs() {
        let facts = vec![
            ("密钥".to_owned(), "过滤器 Hxv4，index ABCDEF".to_owned()),
            ("读取".to_owned(), "读取 2 个封包 · 10 个成员".to_owned()),
            (String::new(), "\t封包\t成员>\tupdate>\t大小>\t加密".to_owned()),
            (String::new(), "\tdata.xp3\t8\t1\t1.0 MB\tHxv4".to_owned()),
            (String::new(), "\tpatch@r671.xp3\t2\t\t200 KB\tHxv4".to_owned()),
        ];
        let g = overview_group("KiriKiri", facts);
        assert_eq!(g.shown, 0);
        assert_eq!(g.body.len(), 2);
        match &g.body[0] {
            Record::Pairs(p) => assert_eq!(p.rows.len(), 2),
            other => panic!("expected Pairs, got {other:?}"),
        }
        match &g.body[1] {
            Record::Table(t) => {
                assert_eq!(t.columns.len(), 5);
                assert!(t.columns[1].right);
                assert!(t.columns[2].right);
                assert!(t.columns[3].right);
                assert!(!t.columns[0].right);
                assert_eq!(t.rows.len(), 2);
                assert_eq!(t.rows[0][0], "data.xp3");
                assert_eq!(t.rows[1][0], "patch@r671.xp3");
            }
            other => panic!("expected Table, got {other:?}"),
        }
    }
}
