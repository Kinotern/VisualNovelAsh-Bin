//! 右侧预览面板：图像与动画（缩放、平移、帧条、动画程序播放）、音频（频谱/波形、电平表、进度跳转）、
//! 视频（含外挂配乐选择）以及阅读 / 表格 / 树状 / 编辑 / 十六进制文本视图（含字符级选区、复制与搜索）。
//!
//! 浏览主视图（`crate::app`）负责调度加载；本模块负责 [`Preview`] 就绪后的全部展示与交互：
//! [`show`] 构建状态，[`tick`] 推进播放，[`view`] 渲染，[`find`] 搜索，[`Preview::release`] 释放 GPU 纹理；
//! 菜单导出项由 [`export::export_items`] 提供。

pub mod anim;
mod audio;
pub mod editor;
mod export;
pub mod font;
pub mod image;
pub mod json;
pub(crate) mod layers;
pub(crate) mod live2d;
pub mod markup;
mod mesh;
mod password_presets;
pub mod pe;
pub mod structure;
pub mod studio;
pub mod syntax;
pub mod tabs;
mod text;
mod video;
mod video_files;
pub(crate) use video_files::{PasswordPrompt, listen_for_mounts, start_unpack, unpack_dialog};
pub mod wrap;

use std::cell::Cell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui::{prelude::*, *};
use vnab_core::browse::{Body, Content, ExportAction, Frame, ImportAction, Loc};
use vnab_core::engine::Game;

pub use audio::{AudioState, WaveformPeaks, clock};
use export::export_items;
pub(crate) use export::write_png;
pub use export::{ExportKind, ask_and_export, layer_png_name, sanitize_file_name};
use text::HexEditState;
pub use text::{EditInit, Pos, Sel, cell_span, copy_text, find, mark_saved, save_hex_edit, saved_text, selection_text, step_hex_edit, sync_editor_to_preview};
pub use video::VideoState;

use crate::app::Browser;
use crate::input::TextInput;
use crate::settings::Settings;
use crate::theme::*;

actions!(preview, [SelectAll, FindPrevious]);

/// 注册预览区快捷键（由 `app::bind_keys` 调用）。
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("ctrl-a", SelectAll, Some("Preview")), KeyBinding::new("shift-enter", FindPrevious, Some("PreviewSearch"))]);
    editor::bind_keys(cx);
    video_files::bind_keys(cx);
}

/// 文本与辅助预览子模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Read,
    Table,
    Tree,
    Edit,
    /// 文本定义文件（如 `.dref`）附带的合成图片预览。
    Compose,
    /// 分层图（如 `.pimg`）附带的原始结构文本（PSB 文本视图）。
    Source,
    Hex,
}

/// 编辑模式文本行的来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// 工作目录中已保存的编辑副本（此前已编辑过）。
    WorkCopy(PathBuf),
    /// 原始文件；保存时写入工作目录副本。
    Original,
    /// 原文件直接就地编辑。
    InPlace,
}

/// 预览区进行中的鼠标拖拽状态（全窗口追踪直至松键）。
#[derive(Debug, Clone, Copy)]
pub enum Drag {
    /// 图像平移：记录上一次指针位置。
    Pan(Point<Pixels>),
    Mesh {
        last: Point<Pixels>,
        pan: bool,
    },
    /// 文本拖选：起点、是否移动、最新指针与连击次数。
    Text {
        down: Point<Pixels>,
        moved: bool,
        last: Point<Pixels>,
        clicks: usize,
    },
    /// 表格/树列宽拖拽：列索引、起始指针 x 与起始宽度。
    Column {
        col: usize,
        x: f32,
        width: f32,
    },
    /// 数值框横向拖拽：字段、起始指针 x 与起始值。
    Value {
        field: Field,
        x: f32,
        value: f64,
    },
    /// 纵向数值滑块拖拽。
    Slider(Field),
    /// 音频频谱/波形进度条拖拽跳转。
    SeekAudio,
    /// 视频进度条拖拽跳转。
    SeekVideo,
    SeekAnimation(Bounds<Pixels>),
    /// 视频音量滑块拖拽。
    VideoVolume,
    /// 右侧 Studio 检视面板宽度拖拽。
    StudioDock {
        x0: f32,
        w0: f32,
    },
    /// Live2D 画布平移：记录上一次指针位置。
    Live2dPan(Point<Pixels>),
    /// Live2D 右侧分析面板宽度拖拽：起始指针 x 与起始宽度。
    Live2dPanel {
        x0: f32,
        w0: f32,
    },
    /// Live2D 参数滑块拖拽（参数索引）。
    Live2dParam {
        index: usize,
    },
    /// Live2D 动作时间轴拖拽跳转。
    Live2dSeek,
}

/// 动画数值控制字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Speed,
    Fps,
}

/// 已加载预览及其全部视图交互状态。
pub struct Preview {
    pub loc: Loc,
    pub content: Arc<Content>,
    pub game: Option<Arc<dyn Game>>,
    pub export_actions: Vec<ExportAction>,
    pub import_actions: Vec<ImportAction>,
    pub images: Vec<Arc<RenderImage>>,
    pub clock: anim::Clock,
    pub zoom: image::Zoom,
    /// 最近一次绘制的图像舞台边界。
    pub stage: Rc<Cell<Bounds<Pixels>>>,
    pub strip: ScrollHandle,
    pub audio: Option<AudioState>,
    pub video: Option<VideoState>,
    /// 编辑模式下的当前文本行副本。
    pub lines: Vec<String>,
    /// 加载进入编辑模式时的基线行（用于计算变更数与放弃修改）。
    pub base: Vec<String>,
    /// 每行对应的原始基线行号（`None` 表示新增行）。
    pub origin: Vec<Option<usize>>,
    pub source: Source,
    /// 就地编辑模式加载时记录的原文件逐行换行符。
    pub breaks: Vec<String>,
    /// 原加载文本是否以换行符结尾。
    pub trailing_nl: bool,
    /// 原加载文本是否以 UTF-8 BOM 开头。
    pub has_bom: bool,
    /// 拒绝编辑的原因（如工作副本不可读），此时同时禁止保存。
    pub edit_error: Option<String>,
    /// 自由多行代码编辑器实体（首次进入 `Mode::Edit` 时惰性创建）。
    pub editor: Option<Entity<editor::CodeEditor>>,
    pub editor_sub: Vec<Subscription>,
    /// 缓存的已变更行数（供 `edit_bar` O(1) 读取，避免逐帧分配）。
    pub changed_lines: usize,
    pub dirty: bool,
    /// 在 `Preview::new` 一次性缓存的 Hex 可写标志（避免逐帧触发 `fsx::check_writable` 系统调用）。
    pub can_edit_hex: bool,
    /// Hex 视图直接改字节状态。
    pub hex_edit: Option<HexEditState>,
    /// 当前模式下的字符级选区。
    pub sel: Option<Sel>,
    pub tree_open: HashSet<usize>,
    /// 树节点折展修订号（用于软换行视觉行缓存失效）。
    pub tree_open_rev: u64,
    /// 当前模式下的搜索命中行列表（树状模式下为节点索引）。
    pub hits: Vec<usize>,
    pub hit: usize,
    pub hits_rev: u64,
    /// `hits` 对应的缓存键：`(小写搜索词, 模式, 行版本号, JSON 开关, 差异开关, 差异版本号)`。
    pub hits_key: Option<(String, Mode, u64, bool, bool, u64)>,
    pub scroll: UniformListScrollHandle,
    /// 属性区实例级状态（滚动与自由字符选区，不跨文件 / 跨窗口串滚）。
    pub props: crate::props::PropsState,
    /// 表格/树状视图的各列宽度。
    pub table_w: Vec<f32>,
    pub tree_w: Vec<f32>,
    pub focus: FocusHandle,
    pub drag: Option<Drag>,
    /// 双击拖拽数值框后打开的内联输入状态。
    pub value_edit: Option<(Field, Entity<TextInput>)>,
    /// 动画速度 / 帧率下拉按钮的屏幕边界（供竖向滑块锚定）。
    pub slider_anchors: [Rc<Cell<Bounds<Pixels>>>; 2],
    pub slider_track: Rc<Cell<Bounds<Pixels>>>,
    pub last_tick: Instant,
    /// 图片 / 分层图悬停处的像素坐标与 RGBA。
    pub hover_pixel: Option<(u32, u32, [u8; 4])>,
    /// 分层图的图层面板。
    pub layers: Option<layers::LayerState>,
    /// Live2D 骨架与视图分析状态。
    pub live2d: Option<live2d::Live2dState>,
    mesh: mesh::State,
    /// 按扩展名识别的 JSON 文件格式化结果或解析错误；非 JSON 文件为 `None`。
    pub json: Option<Result<Arc<json::Pretty>, json::Error>>,
    /// 阅读模式下是否展示格式化 JSON（含缩进辅助线）而非原始文本。
    pub json_on: bool,
    /// 字体（按内容认出来的）：阅读页是字体展示页（[`font`]）。
    pub font: Option<font::FontView>,
    /// PE 可执行文件 / DLL（按 `MZ` + `PE\0\0` 识别）：阅读页是 PE 检测页（[`pe`]）。
    pub pe: Option<pe::PeView>,
    /// 阅读视图里折叠着的块（块开头的行；结构化文本，[`structure`]）。
    pub folded: HashSet<usize>,
    pub folded_rev: u64,
    /// 单调递增文本修订号，确保编辑/增删行后结构与最长行缓存立即失效。
    pub lines_rev: u64,
    /// 显示着的那些行的结构。
    pub structure: std::cell::RefCell<Option<StructureCache>>,
    /// 最长文本行显示宽缓存（用于 `UniformList::with_width_from_item`）。
    pub widest_cache: std::cell::RefCell<Option<WidestCache>>,
    /// 树视图可见节点平铺缓存（按 `tree_open_rev` 失效，消除每帧整树重扫）。
    pub tree_vis_cache: std::cell::RefCell<Option<(u64, Arc<Vec<usize>>)>>,
    /// 折叠阅读视图可见行与最长可见行缓存（按 `(mode, json_on, lines_rev, folded_rev)` 失效）。
    pub fold_vis_cache: std::cell::RefCell<Option<FoldVisCache>>,
    /// 滚动条刻度缓存（避免每帧遍历百万行 Hex 或上万行文本）。
    pub marks_cache: std::cell::RefCell<Option<(text::MarksKey, Rc<Vec<crate::scrollbar::Mark>>)>>,
    /// 文本 / 脚本 update 差异块显示开关（红绿块）。
    pub diff_on: bool,
    /// 已折叠的差异块下标（0-based，对应 `TextDiff::hunks`）。
    pub diff_folded: HashSet<usize>,
    /// 差异视图修订号（折叠 / 展开差异块时递增，令缓存失效）。
    pub diff_rev: u64,
    /// 当前导航到的差异块下标（用于 `‹` / `›` 跳转）。
    pub diff_hunk: usize,
    /// 差异视图平铺行缓存。
    pub diff_cache: std::cell::RefCell<Option<(u64, Arc<text::DiffView>)>>,
    /// 软换行视觉行映射缓存（仅在启用自动换行时填充）。
    pub wrap_cache: std::cell::RefCell<Option<text::WrapCache>>,
    /// 类 Adobe 统一检视工作区状态（通道隔离、停靠页签、元数据筛选与折叠）。
    pub studio: studio::StudioState,
}

/// [`Preview::structure`]：`(是否编辑态, 是否格式化JSON, lines_rev)` → 结构。
pub type StructureCache = ((bool, bool, u64), Option<Arc<structure::Structure>>);
/// [`Preview::widest_cache`]：`(是否编辑态, 是否格式化JSON, lines_rev)` → `(各行显示列宽, 最长行下标)`。
pub type WidestCache = ((bool, bool, u64), Vec<u32>, usize);
/// [`Preview::fold_vis_cache`]：`(视图模式, 是否格式化JSON, lines_rev, folded_rev)` → `(可见行列表, 最长可见行下标)`。
pub type FoldVisCache = ((Mode, bool, u64, u64), Arc<Vec<usize>>, Option<usize>);

/// 后台解码线程预读编辑模式行数据，避免在界面线程阻塞读盘。
pub fn decode_edit_lines(c: &Content, loc: &Loc) -> crate::app::DecodedEdit {
    text::edit_lines(c, Some(loc)).map_err(|e| format!("{e:#}"))
}

/// 预览是否存在未保存修改。
#[must_use]
pub fn has_unsaved(p: &Preview) -> bool {
    p.dirty
}

/// 切换界面语言后刷新预览内子输入框占位符与缓存文案。
pub fn refresh_language(p: &mut Preview, cx: &mut App) {
    font::refresh_language(p, cx);
    pe::refresh_language(p);
    p.studio.refresh_language(cx);
    if let Some(l) = &mut p.layers {
        l.refresh_language(cx);
    }
    if let Some(l2d) = &mut p.live2d {
        l2d.refresh_language(cx);
    }
}

impl Preview {
    pub fn bump_lines_rev(&mut self) {
        self.lines_rev = self.lines_rev.wrapping_add(1);
        *self.structure.borrow_mut() = None;
        *self.widest_cache.borrow_mut() = None;
        *self.fold_vis_cache.borrow_mut() = None;
        *self.wrap_cache.borrow_mut() = None;
        self.hits_key = None;
    }

    #[must_use]
    pub fn new(loaded: crate::app::Loaded, settings: &Settings, cx: &mut Context<Browser>) -> Self {
        let crate::app::Loaded { loc, content, game, export_actions, import_actions, images, spectrogram, waveform, json, edit, pe, .. } = loaded;
        let n = images.len();
        let clock = anim::Clock::new(&content.body, n, settings.anim_autoplay, f64::from(settings.anim_fps), settings.anim_loop);
        let (lines, source, breaks, trailing_nl, has_bom, edit_error) = match edit.as_deref() {
            Some(Ok(init)) => (init.lines.clone(), init.source.clone(), init.breaks.clone(), init.trailing_nl, init.has_bom, None),
            Some(Err(e)) => (text::edit_lines_plain(&content), Source::Original, Vec::new(), true, false, Some(e.clone())),
            None => (text::edit_lines_plain(&content), Source::Original, Vec::new(), true, false, None),
        };
        let mut tree_open = HashSet::new();
        let (table_w, tree_w) = match &content.body {
            Body::Text { table, tree, .. } => {
                if let Some(t) = tree {
                    text::default_open(t, &mut tree_open);
                }
                (table.as_ref().map(text::table_widths).unwrap_or_default(), tree.as_ref().map(|t| text::tree_widths(t)).unwrap_or_default())
            }
            Body::Layered(_) => match content.merged.as_deref().map(|m| &m.body) {
                Some(Body::Text { tree: Some(t), .. }) => {
                    text::default_open(t, &mut tree_open);
                    (Vec::new(), text::tree_widths(t))
                }
                _ => (Vec::new(), Vec::new()),
            },
            _ => (Vec::new(), Vec::new()),
        };
        let audio = match &content.body {
            Body::Audio(a) => Some(AudioState::new(a.clone(), spectrogram, waveform, settings)),
            _ => None,
        };
        let video = match &content.body {
            Body::Video(src) => Some(VideoState::open(src, settings)),
            _ => None,
        };
        let diff_on = settings.show_update_diff && content.diff.as_ref().is_some_and(|d| !d.is_empty());
        let origin = (0..lines.len()).map(Some).collect();
        let can_edit_hex = text::compute_can_edit_hex(game.as_ref(), &import_actions, &loc, &content.name, pe.is_some());
        Self {
            loc,
            game,
            export_actions,
            import_actions,
            images,
            clock,
            zoom: image::Zoom::default(),
            stage: Rc::new(Cell::new(Bounds::default())),
            strip: ScrollHandle::new(),
            audio,
            video,
            base: lines.clone(),
            lines,
            origin,
            source,
            breaks,
            trailing_nl,
            has_bom,
            edit_error,
            editor: None,
            editor_sub: Vec::new(),
            changed_lines: 0,
            dirty: false,
            can_edit_hex,
            hex_edit: None,
            sel: None,
            tree_open,
            tree_open_rev: 0,
            hits: Vec::new(),
            hit: 0,
            hits_rev: 0,
            hits_key: None,
            scroll: UniformListScrollHandle::new(),
            props: crate::props::PropsState::new(),
            table_w,
            tree_w,
            focus: cx.focus_handle(),
            drag: None,
            value_edit: None,
            slider_anchors: [Rc::new(Cell::new(Bounds::default())), Rc::new(Cell::new(Bounds::default()))],
            slider_track: Rc::new(Cell::new(Bounds::default())),
            last_tick: Instant::now(),
            hover_pixel: None,
            layers: None,
            live2d: None,
            mesh: Default::default(),
            json,
            json_on: false,
            font: None,
            pe: None,
            folded: HashSet::new(),
            folded_rev: 0,
            lines_rev: 0,
            structure: std::cell::RefCell::new(None),
            widest_cache: std::cell::RefCell::new(None),
            tree_vis_cache: std::cell::RefCell::new(None),
            fold_vis_cache: std::cell::RefCell::new(None),
            marks_cache: std::cell::RefCell::new(None),
            diff_on,
            diff_folded: HashSet::new(),
            diff_rev: 0,
            diff_hunk: 0,
            diff_cache: std::cell::RefCell::new(None),
            wrap_cache: std::cell::RefCell::new(None),
            studio: studio::StudioState::new(cx),
            content,
        }
    }

    /// 释放预览持有的全部 GPU 纹理（在替换或关闭预览时调用）。
    pub fn release(self, cx: &mut App) {
        let audio = self.audio.into_iter().flat_map(AudioState::into_images);
        let video = self.video.into_iter().flat_map(VideoState::into_images);
        for img in self.images.into_iter().chain(audio).chain(video) {
            cx.drop_image(img, None);
        }
        self.studio.release(cx);
        self.mesh.release(cx);
        if let Some(l) = self.layers {
            l.release(cx);
        }
        if let Some(l2d) = self.live2d {
            l2d.release(cx);
        }
    }
}

// ---------------------------------------------------------------------- 纹理与数据准备

/// 将 RGBA 帧转换为 GPUI 纹理（BGRA 布局）。
pub fn render_image(f: &Frame) -> anyhow::Result<Arc<RenderImage>> {
    render_rgba_owned(f.width, f.height, f.to_rgba()?)
}

/// 零克隆就地将已持有的 RGBA 像素缓冲转换为 GPUI 纹理（BGRA 布局），避免视频高帧率播放时每帧重复拷贝整幅画面。
pub fn render_rgba_owned(width: u32, height: u32, mut px: Vec<u8>) -> anyhow::Result<Arc<RenderImage>> {
    for p in px.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    let img = ::image::RgbaImage::from_raw(width, height, px)
        .ok_or_else(|| anyhow::anyhow!("{}", trf!("无效的帧尺寸 {width}×{height}", "Invalid frame size {width}×{height}")))?;
    Ok(Arc::new(RenderImage::new([::image::Frame::new(img)])))
}

/// 并行将多帧 RGBA 转换为 GPUI 纹理（保持帧序并响应任务取消）。
pub fn render_images(frames: &[Frame], task: Option<&vnab_core::Task>) -> anyhow::Result<Vec<Arc<RenderImage>>> {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    match frames {
        [] => return Ok(Vec::new()),
        [only] => {
            if let Some(t) = task {
                t.check()?;
            }
            return Ok(vec![render_image(only)?]);
        }
        _ => {}
    }
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(2, 8).min(frames.len());
    let next = AtomicUsize::new(0);
    let abort = AtomicBool::new(false);
    type RenderPart = Vec<(usize, anyhow::Result<Arc<RenderImage>>)>;
    let parts: Vec<std::thread::Result<RenderPart>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                let next = &next;
                let abort = &abort;
                s.spawn(move || {
                    let mut local = Vec::new();
                    loop {
                        if abort.load(Ordering::Relaxed) {
                            break;
                        }
                        if let Some(t) = task
                            && let Err(e) = t.check()
                        {
                            abort.store(true, Ordering::Relaxed);
                            local.push((usize::MAX, Err(anyhow::Error::new(e))));
                            break;
                        }
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        let Some(frame) = frames.get(idx) else { break };
                        match render_image(frame) {
                            Ok(img) => local.push((idx, Ok(img))),
                            Err(e) => {
                                abort.store(true, Ordering::Relaxed);
                                local.push((idx, Err(e)));
                                break;
                            }
                        }
                    }
                    local
                })
            })
            .collect();
        handles.into_iter().map(std::thread::ScopedJoinHandle::join).collect()
    });
    let mut slots: Vec<Option<Arc<RenderImage>>> = vec![None; frames.len()];
    let mut first_err: Option<(usize, anyhow::Error)> = None;
    for joined in parts {
        let part = joined.map_err(|_| anyhow::anyhow!("{}", tr!("帧渲染工作线程异常中止", "Frame render worker crashed")))?;
        for (idx, res) in part {
            match res {
                Ok(img) => {
                    if let Some(slot) = slots.get_mut(idx) {
                        *slot = Some(img);
                    }
                }
                Err(e) => {
                    if first_err.as_ref().is_none_or(|(prev, _)| idx < *prev) {
                        first_err = Some((idx, e));
                    }
                }
            }
        }
    }
    if let Some(t) = task {
        t.check()?;
    }
    if let Some((_, err)) = first_err {
        return Err(err);
    }
    slots.into_iter().map(|s| s.ok_or_else(|| anyhow::anyhow!("{}", tr!("并行帧渲染结果不完整", "Incomplete parallel frame render")))).collect()
}

/// 在工作线程生成音频频谱图纹理。
pub fn spectrogram(a: &vnab_core::browse::Audio, scale: vnab_media::audio::Scale) -> anyhow::Result<Arc<RenderImage>> {
    audio::spectrogram_image(a, scale)
}

/// 在工作线程预计算音频波形峰值包络。
#[must_use]
pub fn waveform_peaks(a: &vnab_core::browse::Audio) -> Arc<WaveformPeaks> {
    audio::waveform_peaks(a)
}

/// 为新内容选择初始展示模式；若当前模式仍然适用则沿用。
#[must_use]
pub fn initial_mode(content: &Content, current: Mode) -> Mode {
    match (&content.body, current) {
        (Body::Text { table: Some(_), .. }, Mode::Table) => Mode::Table,
        (Body::Text { tree: Some(_), .. }, Mode::Tree) => Mode::Tree,
        (Body::Text { .. }, Mode::Edit) if content.edit.is_some() => Mode::Edit,
        (Body::Text { .. }, Mode::Compose) if text::has_composed_image(content) => Mode::Compose,
        (Body::Text { .. }, _) => Mode::Read,
        (Body::Layered(_), Mode::Tree) if text::tree_of(content).is_some() => Mode::Tree,
        (Body::Layered(_), Mode::Source) if text::aux_lines_of(content).is_some() => Mode::Source,
        (Body::Info(_), _) if !content.bytes.is_empty() => Mode::Hex,
        _ => Mode::Read,
    }
}

/// 挂载并展示新解码完成的预览内容（由主浏览器在解码到达时调用）。
pub fn show(this: &mut Browser, loaded: crate::app::Loaded, cx: &mut Context<Browser>) {
    let font_analysis = loaded.font.clone();
    let pe_analysis = loaded.pe.clone();
    let l2d_bundle = loaded.live2d.clone();
    let content = loaded.content.clone();
    let mut p = Preview::new(loaded, &this.settings, cx);
    if let Body::Layered(l) = &content.body {
        p.layers = Some(layers::LayerState::new(l, this.settings.layer_frame, cx));
    }
    if let Some(res) = l2d_bundle {
        p.live2d = Some(live2d::Live2dState::new(res, cx));
    }
    let font_error = font_analysis.and_then(|a| font::attach(&mut p, a, cx));
    if let Some(a) = pe_analysis {
        pe::attach(&mut p, a);
    }
    // 读不了的 JSON：开关的悬停写出哪一行哪一列（点选不往控制台写；用户自己点开关时才写）。
    // 若存在非空 update 红绿差异且“显示差异”开启，优先显示红绿差异视图，不被格式化 JSON 遮盖。
    p.json_on = this.json_pretty && matches!(p.json, Some(Ok(_))) && !p.diff_on;
    // 同文件重载且处于 Hex 模式时保持在 Hex（如写回字节后即时刷新）。
    let keep_hex = this.mode == Mode::Hex && !p.content.bytes.is_empty() && this.preview.as_ref().is_some_and(|old| old.loc.key() == p.loc.key());
    // 动画程序故障、不能修改的原因显示在预览的属性区（警告色），不写进控制台。
    this.mode = if keep_hex {
        Mode::Hex
    } else if p.font.is_some() || p.pe.is_some() {
        Mode::Read
    } else {
        initial_mode(&content, this.mode)
    };
    if let Some(old) = this.preview.replace(p) {
        old.release(cx);
    }
    if matches!(content.body, Body::Mesh(_)) {
        mesh::refresh(this, cx);
    }
    if this.mode == Mode::Edit {
        let _ = text::ensure_editor(this, cx);
    }
    if let Some(l) = font_error {
        this.put(l);
    }
    find(this, 0, cx);
    auto_next_arrived(this, cx);
    cx.notify();
}

// ---------------------------------------------------------------------- 播放与自动连播

/// 自动连播搜索的目标媒体类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Playable {
    Audio,
    Movie,
}

/// 进行中的自动连播跳转状态：分栏深度、目标行、期望媒体类型与已跳过步数。
#[derive(Debug, Clone, Copy)]
struct Hop {
    depth: usize,
    row: usize,
    want: Playable,
    hops: usize,
}

thread_local! {
    static HOP: Cell<Option<Hop>> = const { Cell::new(None) };
}

/// 在当前激活分栏中选择下一个文件（跳过文件夹）以推进自动连播。
fn hop_next(this: &mut Browser, want: Playable, hops: usize, cx: &mut Context<Browser>) {
    HOP.set(None);
    if hops > 2000 {
        return;
    }
    let depth = this.active;
    let Some(col) = this.columns.get(depth) else { return };
    let Some(cur) = col.selected else { return };
    let next = (cur + 1..col.view.len()).find(|&r| col.item(r).is_some_and(|it| !crate::model::is_container(it)));
    if let Some(row) = next {
        HOP.set(Some(Hop { depth, row, want, hops }));
        this.select(depth, row, cx);
    }
}

/// 预览加载到达后检查是否命中自动连播目标类型，不匹配则继续跳过。
fn auto_next_arrived(this: &mut Browser, cx: &mut Context<Browser>) {
    let Some(h) = HOP.take() else { return };
    if this.active != h.depth || this.columns.get(h.depth).and_then(|c| c.selected) != Some(h.row) {
        return;
    }
    let kind = this.preview.as_ref().map(|p| match p.content.body {
        Body::Audio(_) => Some(Playable::Audio),
        Body::Video(_) => Some(Playable::Movie),
        _ => None,
    });
    if kind == Some(Some(h.want)) {
        // 已命中目标媒体：即使未开启默认自动播放也立即起播。
        if let Some(p) = &mut this.preview {
            if let Some(a) = &mut p.audio {
                a.set_playing(true);
            }
            if let Some(v) = &mut p.video {
                v.set_playing(true);
            }
        }
    } else {
        hop_next(this, h.want, h.hops + 1, cx);
    }
}

/// 周期推进预览状态：动画步进、音视频进度与播完检测、自动连播及拖选边缘滚动；返回是否需要重绘。
pub fn tick(this: &mut Browser, cx: &mut Context<Browser>) -> bool {
    let settings = this.settings.clone();
    let Some(p) = &mut this.preview else { return false };
    let now = Instant::now();
    let dt = now.duration_since(p.last_tick).as_secs_f64();
    p.last_tick = now;
    p.clock.fps = f64::from(settings.anim_fps);
    p.clock.loop_all = settings.anim_loop;
    let mut redraw = false;
    let before = p.clock.frame;
    if p.clock.advance(dt) {
        redraw = true;
        if p.clock.frame != before && p.clock.playing {
            p.strip.scroll_to_item(p.clock.frame);
        }
    }
    if p.studio.channel != vnab_studio::ChannelView::Rgba {
        studio::sync_channel_texture(p, cx);
    }
    let mut next = None;
    if let Some(a) = &mut p.audio {
        let (r, ended) = a.tick(&settings, cx);
        redraw |= r;
        if ended && settings.auto_next && !settings.looping {
            next = Some(Playable::Audio);
        }
    }
    if let Some(v) = &mut p.video {
        let (r, ended) = v.tick(&settings, cx);
        redraw |= r;
        if ended && settings.auto_next && !settings.looping {
            next = Some(Playable::Movie);
        }
    }
    redraw |= text::autoscroll(p, this.mode, true);
    if this.mode == Mode::Edit
        && let Some(ed) = p.editor.clone()
    {
        redraw |= ed.update(cx, |e, cx| e.autoscroll(cx));
    }
    if let Some(l2d) = &mut p.live2d {
        redraw |= l2d.tick(dt, cx);
    }
    if let Some(want) = next {
        hop_next(this, want, 0, cx);
        redraw = true;
    }
    redraw
}

/// `Space`：切换当前媒体（动画 / 音频 / 视频）的播放或暂停。
pub fn toggle_play(p: &mut Preview) {
    if let Some(l2d) = &mut p.live2d {
        l2d.toggle_play();
    } else if let Some(a) = &mut p.audio {
        a.toggle_play();
    } else if let Some(v) = &mut p.video {
        let on = !v.playing();
        v.set_playing(on);
    } else {
        p.clock.toggle();
    }
}

// ---------------------------------------------------------------------- 共享视图部件

/// 预览的属性区（位于信息行下方，[`crate::props`]）：汇总引擎上报的属性（[`Content::notes`]，含标签、值与悬停说明）
/// 及预览自身告警（动画程序异常、只读原因等，以警告色展示），支持折叠且全局记忆状态。
fn properties(this: &Browser, p: &Preview, cx: &mut Context<Browser>) -> Div {
    let mut props = crate::props::from_notes(&p.content.notes);
    props.extend(p.clock.problem.iter().chain(&p.edit_error).map(crate::props::Prop::warn));
    let on_right: crate::props::RightClickFn = {
        let weak = cx.entity().downgrade();
        Box::new(move |pos, _, cx| {
            let _ = weak.update(cx, |this, cx| this.open_props_menu(pos, cx));
        })
    };
    let on_activate = {
        let weak = cx.entity().downgrade();
        move |window: &mut Window, cx: &mut App| {
            let _ = weak.update(cx, |this, cx| {
                this.copy_target = crate::app::CopyTarget::Props;
                if this.has_popups() {
                    this.close_all_popups();
                }
                if let Some(p) = &mut this.preview {
                    p.sel = None;
                }
                window.focus(&this.focus);
                cx.notify();
            });
        }
    };
    crate::props::panel(
        "preview-props",
        p.content.info.clone(),
        &props,
        this.settings.props_folded,
        &p.props,
        Some(crate::props::DEFAULT_MAX_H),
        cx.listener(|this, _, _, cx| {
            this.toggle_props(cx);
        }),
        on_activate,
        Some(on_right),
    )
}
/// 构造供 `.tooltip(…)` 使用的纯文本提示闭包。
pub fn tip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_, cx| crate::theme::tip(text.clone(), cx)
}

pub fn img_el(img: Arc<RenderImage>) -> Img {
    gpui::img(ImageSource::Render(img))
}

pub fn small(text: impl Into<SharedString>) -> Div {
    div().text_size(px(12.)).text_color(rgb(secondary())).child(text.into())
}

/// 全窗口追踪鼠标拖拽（移动与释放均可能发生在发起元素区域之外）。
fn drag_tracker(cx: &mut Context<Browser>) -> impl IntoElement {
    let weak = cx.entity().downgrade();
    canvas(
        |_, _, _| {},
        move |_, (), window, _| {
            let w = weak.clone();
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    let _ = w.update(cx, |this, cx| {
                        if ev.pressed_button == Some(MouseButton::Left) {
                            drag_move(this, ev.position, window, cx);
                        } else {
                            drag_end(this, ev.position, window, cx);
                        }
                    });
                }
            });
            let w = weak.clone();
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture && ev.button == MouseButton::Left {
                    let _ = w.update(cx, |this, cx| drag_end(this, ev.position, window, cx));
                }
            });
        },
    )
    .absolute()
    .size_0()
}

fn drag_move(this: &mut Browser, pos: Point<Pixels>, window: &mut Window, cx: &mut Context<Browser>) {
    let mode = this.mode;
    let fit = image::stage_fit(this);
    let Some(p) = &mut this.preview else { return };
    let Some(d) = p.drag else { return };
    match d {
        Drag::Mesh { last, pan } => {
            p.drag = Some(Drag::Mesh { last: pos, pan });
            let size = p.stage.get().size;
            let dx = f32::from(pos.x - last.x);
            let dy = f32::from(pos.y - last.y);
            if pan {
                p.mesh.pan(dx, dy, f32::from(size.width).min(f32::from(size.height)));
            } else {
                p.mesh.orbit(dx, dy);
            }
            mesh::refresh(this, cx);
        }
        Drag::Pan(last) => {
            p.zoom.pan_by((f32::from(pos.x - last.x), f32::from(pos.y - last.y)), fit);
            p.drag = Some(Drag::Pan(pos));
        }
        Drag::Text { .. } => text::drag_to(p, mode, true, pos, window),
        Drag::Column { col, x, width } => {
            let w = (width + f32::from(pos.x) - x).clamp(24., 3000.);
            let ws = if mode == Mode::Tree { &mut p.tree_w } else { &mut p.table_w };
            if let Some(c) = ws.get_mut(col) {
                *c = w;
            }
        }
        Drag::Value { field, x, value } => {
            let dx = f64::from(f32::from(pos.x) - x);
            let v = match field {
                Field::Speed => value * (dx / 120.0).exp(),
                Field::Fps => value + dx / 6.0,
            };
            image::set_value(this, field, v);
        }
        Drag::Slider(field) => image::slide_to(this, field, pos),
        Drag::SeekAudio => audio::seek_at(p, pos),
        Drag::SeekVideo => video::seek_at(p, pos),
        Drag::SeekAnimation(bounds) => image::seek_timed(p, pos, bounds, cx),
        Drag::VideoVolume => video::volume_at(p, pos),
        Drag::StudioDock { x0, w0 } => {
            this.settings.studio_dock_w = (w0 - (f32::from(pos.x) - x0)).clamp(layers::PANEL_W.0, layers::PANEL_W.1);
        }
        Drag::Live2dPan(last) => {
            if let Some(l2d) = &mut p.live2d {
                l2d.pan_by((f32::from(pos.x - last.x), f32::from(pos.y - last.y)));
            }
            p.drag = Some(Drag::Live2dPan(pos));
        }
        Drag::Live2dPanel { x0, w0 } => {
            this.settings.live2d_panel_w = (w0 - (f32::from(pos.x) - x0)).clamp(260., 680.);
        }
        Drag::Live2dParam { index } => {
            if let Some(l2d) = &mut p.live2d {
                l2d.drag_param(index, pos.x);
            }
            live2d::flush_render(this, cx);
        }
        Drag::Live2dSeek => {
            if let Some(l2d) = &mut p.live2d {
                l2d.seek_motion_at(pos.x);
            }
            live2d::flush_render(this, cx);
        }
    }
    cx.notify();
}

fn drag_end(this: &mut Browser, pos: Point<Pixels>, window: &mut Window, cx: &mut Context<Browser>) {
    let Some(d) = this.preview.as_mut().and_then(|p| p.drag.take()) else { return };
    match d {
        Drag::Mesh { .. } => mesh::refresh(this, cx),
        Drag::Text { moved, clicks, .. } => text::drag_done(this, pos, moved, clicks, window, cx),
        Drag::Value { field: Field::Fps, .. } | Drag::Slider(Field::Fps) | Drag::Live2dPanel { .. } | Drag::StudioDock { .. } => this.save_settings(),
        _ => {}
    }
    cx.notify();
}

/// 构造当前预览的统一菜单上下文（共享给 Header / Image / Audio / Video / Live2D / Text / Editor / PE / Font）。
#[must_use]
pub fn menu_ctx(p: &Preview) -> crate::menu::PreviewMenuCtx {
    let packer = p.pe.as_ref().and_then(|pv| pv.report.as_ref().as_ref().ok()).and_then(|rep| {
        let path = rep.path.clone()?;
        let pk = rep.unpackable.as_ref()?;
        Some(crate::menu::PeMenuInfo { path, packer_name: pk.name.clone() })
    });
    crate::menu::PreviewMenuCtx {
        name: p.content.name.clone(),
        loc: p.loc.clone(),
        game: p.game.clone(),
        export_actions: p.export_actions.clone(),
        import_actions: p.import_actions.clone(),
        preview_exports: export_items(p),
        packer,
    }
}

/// 打开通用预览区右键菜单（Header / Image / Audio / Live2D 共用，走宿主统一菜单壳）。
pub(super) fn open_preview_menu(this: &mut Browser, pos: Point<Pixels>, cx: &mut Context<Browser>) {
    let Some(p) = &this.preview else { return };
    let model = crate::menu::registry::build_preview_menu(&menu_ctx(p));
    this.open_context_menu("preview-menu", crate::menu::MenuAnchor::Cursor(pos), model, cx);
}

pub fn text_select_all(this: &mut Browser) {
    text::select_all(this);
}

pub fn text_toggle_node(this: &mut Browser, i: usize) {
    text::toggle_node(this, i);
}

pub fn text_expand_all(this: &mut Browser, open: bool) {
    text::expand_all(this, open);
}

pub fn text_set_json(this: &mut Browser, on: bool, cx: &mut Context<Browser>) {
    text::set_json(this, on, cx);
}

/// 搜索结果点过来：定位到命中的那一行（可读表示，自动展开折叠块）或那个偏移（十六进制）。名字的命中不用定位。
pub fn locate(this: &mut Browser, at: &crate::search::Where) {
    use crate::search::Where;
    let Some(p) = &mut this.preview else { return };
    let (mode, row, idx) = match at {
        Where::Name => return,
        Where::Line { line, .. } => match &p.content.body {
            Body::Text { .. } => {
                // 行号是原文的：格式化的 JSON 先切回原样，折叠块自动展开并换算到可见行。
                p.json_on = false;
                let vis_row = text::locate_line(p, Mode::Read, *line);
                (Mode::Read, vis_row, 0)
            }
            _ => return,
        },
        Where::Offset { offset, .. } if !p.content.bytes.is_empty() => (Mode::Hex, usize::try_from(*offset / 16).unwrap_or(0), 0),
        Where::Offset { .. } => return,
    };
    this.mode = mode;
    let fallback_w = f32::from(this.preview_bounds.get().size.width);
    p.sel = Some(text::Sel::at(text::Pos { row, cell: 0, idx }));
    let vrow = text::visual_row_of(p, mode, true, fallback_w, row);
    p.scroll.scroll_to_item(vrow, ScrollStrategy::Center);
}

/// 已解码为 E-mote 动作模型的 PSB 才显示交互动作入口。
fn is_emote_content(content: &Content) -> bool {
    content.inspect.as_deref().is_some_and(|report| report.sections.iter().any(|section| section.id == "emote_header"))
}

/// 渲染整个右侧预览面板。
pub fn view(this: &Browser, window: &mut Window, cx: &mut Context<Browser>) -> AnyElement {
    let Some(p) = &this.preview else {
        if !this.preview_loading
            && this.preview_error.is_none()
            && let Some(actions) = video_files::actions(this, cx)
        {
            return actions;
        }
        let msg = if this.preview_loading {
            tr!("读取中…", "Loading…").to_owned()
        } else if let Some(e) = &this.preview_error {
            e.clone()
        } else if let Some((busy, _)) = this.columns.last().and_then(|c| this.column_busy(c)) {
            let snap = busy.snapshot();
            if snap.reported() {
                trf!("正在读取，完成后加载视图：{}", "Reading; view will load when done: {}", snap.text())
            } else {
                tr!("正在读取，完成后加载视图…", "Reading; view will load when done…").to_owned()
            }
        } else {
            tr!("选中文件即可预览", "Select a file to preview").to_owned()
        };
        let color = if this.preview_error.is_some() { danger() } else { secondary() };
        // 文字限在预览区里、自动换行（长的报错不会横穿窗口盖住列表）。
        return div()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .text_color(rgb(color))
            .child(div().w_full().min_w_0().text_center().child(msg))
            .into_any_element();
    };
    let sidebar_toggle = chip("sidebar-toggle", if this.big { tr!("» 展开列表", "» Show list") } else { tr!("« 折叠列表", "« Hide list") }, this.big)
        .h(px(20.))
        .px(px(7.))
        .text_size(px(11.))
        .tooltip(tip(if this.big {
            tr!("展开侧边文件列表（Esc / F11）", "Show file list sidebar (Esc / F11)")
        } else {
            tr!("折叠侧边文件列表以最大化预览区（F11）", "Hide file list sidebar to maximize preview (F11)")
        }))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|this, _, _, cx| {
            this.big = !this.big;
            cx.notify();
        }));
    let focus_badge = this.focus_preview.then(|| {
        chip("focus-exit", tr!("展开全部栏", "All columns"), false)
            .h(px(20.))
            .px(px(7.))
            .text_size(px(11.))
            .tooltip(tip(tr!("退出聚焦预览，恢复全部导航栏", "Exit focus preview and restore all columns")))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, _, cx| {
                this.focus_preview = false;
                this.big = false;
                cx.notify();
            }))
    });
    // 双击标题行切换聚焦预览模式；属性区与信息行保持自由拖选与复制，不被双击聚焦劫持。
    let title_row = div()
        .id("preview-title")
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .tooltip(tip(if this.focus_preview {
            tr!("双击退出聚焦预览，恢复全部导航栏", "Double-click to exit focus preview and restore all columns")
        } else {
            tr!("双击进入聚焦预览（仅保留最内层文件列表栏）", "Double-click to enter focus preview (keep only the innermost column)")
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                if ev.click_count >= 2 {
                    this.big = false;
                    this.focus_preview = !this.focus_preview;
                    cx.notify();
                }
            }),
        )
        .child(sidebar_toggle)
        .children(focus_badge)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .font_weight(FontWeight::SEMIBOLD)
                .child(vnab_core::text::truncate(&p.content.name, 90)),
        );
    let actions_row = div()
        .flex()
        .items_center()
        .gap_2()
        .flex_wrap()
        .child(text::mode_tabs(this, cx))
        .when(p.game.is_some() && is_emote_content(&p.content), |row| {
            row.child(chip("emote-viewer", tr!("动作查看器", "Motion viewer"), false).on_click(cx.listener(|this, _, _, cx| {
                let Some(preview) = this.preview.as_ref().filter(|p| is_emote_content(&p.content)) else { return };
                let Some(game) = preview.game.clone() else { return };
                let member = preview.content.name.rsplit(['/', '\\']).next().unwrap_or(&preview.content.name).to_owned();
                let root = game.root();
                let title = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let settings = this.settings.engine(game.engine().id());
                crate::viewer::open_game_focused(game, settings, title, None, member, cx);
            })))
        })
        .child(div().flex_1())
        .child(text::search_bar(this, cx));
    let header = div()
        .id("preview-header")
        .flex()
        .flex_col()
        .gap_1()
        .px(px(12.))
        .py(px(8.))
        .border_b_1()
        .border_color(rgb(border()))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                open_preview_menu(this, ev.position, cx);
            }),
        )
        .child(title_row)
        .child(properties(this, p, cx))
        .child(actions_row);
    let compose_banner = |is_compose: bool, cx: &mut Context<Browser>| -> Div {
        let (msg, btn_id, btn_label, target_mode) = if is_compose {
            (
                tr!(
                    "合成预览 · 此文件是叠图定义文本（非独立图片文件），画面由底图与差分实时叠合而成",
                    "Composed preview · This is a text definition file (not an image); the picture is stacked from base + diff"
                ),
                "dref-to-read",
                tr!("查看原文", "View text"),
                Mode::Read,
            )
        } else {
            (
                tr!(
                    "叠图定义文本（非独立图片文件）· 记录底图与差分图的引用路径",
                    "Stacked picture definition text (not an image) · lists base and diff references"
                ),
                "dref-to-compose",
                tr!("合成预览", "Composed"),
                Mode::Compose,
            )
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .px(px(12.))
            .py(px(5.))
            .bg(rgb(panel()))
            .border_b_1()
            .border_color(rgb(border()))
            .child(div().flex_1().min_w_0().text_size(px(11.5)).text_color(rgb(secondary())).child(msg))
            .child(chip(btn_id, btn_label, false).h(px(20.)).px(px(7.)).text_size(px(11.)).on_click(cx.listener(move |this, _, _, cx| {
                this.mode = target_mode;
                if let Some(p) = &mut this.preview {
                    p.sel = None;
                    p.scroll = UniformListScrollHandle::new();
                }
                this.find(false, cx);
                cx.notify();
            })))
    };
    let body = match (&p.content.body, this.mode) {
        (_, Mode::Hex) => text::view(this, window, cx),
        _ if p.font.is_some() => font::view(this, cx),
        _ if p.pe.is_some() => pe::view(this, cx),
        (Body::Layered(_) | Body::Mesh(_) | Body::Animation { .. }, Mode::Tree | Mode::Source) => text::view(this, window, cx),
        (Body::Mesh(_), _) => mesh::view(p, cx),
        (Body::Layered(_), _) => layers::view(this, window, cx),
        (Body::Live2d(_), _) => live2d::view(this, window, cx),
        (Body::Image(_) | Body::Animation { .. }, _) => image::view(this, cx),
        (Body::Audio(_), _) => audio::view(this, cx),
        (Body::Video(_), _) => video::view(this, cx),
        (Body::Text { .. }, Mode::Compose) if text::has_composed_image(&p.content) => div()
            .size_full()
            .flex()
            .flex_col()
            .child(compose_banner(true, cx))
            .child(div().flex_1().min_h_0().flex().flex_col().child(image::view(this, cx)))
            .into_any_element(),
        (Body::Text { .. }, Mode::Read) if text::has_composed_image(&p.content) => div()
            .size_full()
            .flex()
            .flex_col()
            .child(compose_banner(false, cx))
            .child(div().flex_1().min_h_0().flex().flex_col().child(text::view(this, window, cx)))
            .into_any_element(),
        (Body::Text { .. } | Body::Info(_), _) => text::view(this, window, cx),
    };
    div()
        .relative()
        .size_full()
        .flex()
        .flex_col()
        .child(header)
        .child(div().flex_1().min_h_0().flex().flex_col().child(body))
        .child(drag_tracker(cx))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use vnab_core::Task;
    use vnab_core::browse::Frame;

    use super::render_images;

    #[test]
    fn render_images_parallel_handles_multi_frame_and_cancellation() {
        let frames: Vec<Frame> =
            (1u32..=8).map(|w| Frame { width: w, height: 1, channels: 4, pixels: [10, 20, 30, 255].repeat(w as usize), delay_ms: 16 }).collect();

        let empty = render_images(&[], None);
        assert!(empty.as_ref().is_ok_and(Vec::is_empty));

        let single = render_images(&frames[..1], Some(&Task::silent()));
        assert!(single.as_ref().is_ok_and(|v| v.len() == 1));

        let many = render_images(&frames, Some(&Task::silent()));
        assert!(many.as_ref().is_ok_and(|v| v.len() == 8));

        let cancelled = Task::silent();
        cancelled.cancel();
        let res = render_images(&frames, Some(&cancelled));
        assert!(res.err().is_some_and(|e| vnab_core::task::is_cancelled(&e)));
    }
}
