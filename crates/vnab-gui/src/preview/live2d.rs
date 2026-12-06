//! Live2D 骨架与视图分析页面（[`vnab_core::browse::Body::Live2d`]）。
//!
//! - 后台加载 `.l2d` 包、贴图（按合适 mip skip）、模型、信息流（[`Flow::of_package`]）、表情与动作，
//!   严格以模型自身参数默认值和动作自身 `motion.fps` 驱动（不硬编码默认数值与帧率）。
//! - 左侧交互画布：棋盘格底、缩放/平移/适应/1:1、实时像素取色，支持矢量叠加开关
//!   （骨骼连杆与枢轴、弯曲变形器控制网、网格三角线框与包围盒、命中区虚线框），并支持按绘制顺序重心坐标点击拾取网格。
//! - 右侧可调宽、可折叠四页签视图分析面板：骨架树（含部件显隐与详情卡）、参数滑块（按模型分组、标注默认刻度、合并后台渲染）、
//!   信息流（双向追溯上游驱动与下游目标，点击任意节点跳转高亮）与驱动（表情应用、动作按原帧率播放/拖动、物理组与姿势互斥组切换）。

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use anyhow::{Context as _, Result, ensure};
use gpui::{prelude::*, *};
use vnab_core::Task;
use vnab_core::browse::{Frame, Live2d};
use vnab_model::live2d::flow::Flow;
use vnab_model::live2d::motion::Motion;
use vnab_model::live2d::package::Package;
use vnab_model::live2d::{Conventions, Expression, Model, RigGeometry, RigMesh, RigRotation, RigWarp, View as ModelView};
use vnab_model::texture::{Image as ModelImage, Texture};

use super::image::{WHEEL_DIV, Zoom, fit_scale};
use super::{Drag, render_image, tip};
use crate::app::Browser;
use crate::input::{InputEvent, TextInput};
use crate::theme::*;

/// 交互预览画布长边像素上限。
const VIEW_MAX_SIDE: u32 = 2048;
/// 右侧分析面板宽度范围与默认值。
pub const PANEL_W: (f32, f32, f32) = (260., 680., 360.);

/// 承载 Live2D 舞台与右侧 5 页分析停靠栏的宿主接口（主窗口 [`Browser`] 与立绘查看器 [`crate::viewer::Viewer`] 共用）。
pub trait Live2dHost: Sized + 'static {
    fn live2d(&self) -> Option<&Live2dState>;
    fn live2d_mut(&mut self) -> Option<&mut Live2dState>;
    fn live2d_panel(&self) -> bool;
    fn set_live2d_panel(&mut self, open: bool);
    fn live2d_panel_w(&self) -> f32;
    fn set_live2d_panel_w(&mut self, w: f32);
    fn finish_live2d_resize(&mut self) {}
    fn live2d_dragging_pan(&self) -> bool;
    fn focus_live2d(&self, window: &mut Window);
    fn start_live2d_pan(&mut self, pos: Point<Pixels>);
    fn start_live2d_panel_resize(&mut self, x0: f32, w0: f32);
    fn start_live2d_param_drag(&mut self, index: usize);
    fn start_live2d_seek(&mut self);
    fn can_save_live2d(&self) -> bool {
        false
    }
    fn save_live2d_overrides(&mut self, _cx: &mut Context<Self>) {}
    fn open_live2d_input_menu(&mut self, input: Entity<TextInput>, pos: Point<Pixels>, cx: &mut Context<Self>);
    fn live2d_meta_panel(&self, b: &Bundle, cx: &mut Context<Self>) -> AnyElement;
    fn open_live2d_context_menu(&mut self, _pos: Point<Pixels>, _cx: &mut Context<Self>) {}
}

impl Live2dHost for Browser {
    fn live2d(&self) -> Option<&Live2dState> {
        self.preview.as_ref().and_then(|p| p.live2d.as_ref())
    }
    fn live2d_mut(&mut self) -> Option<&mut Live2dState> {
        self.preview.as_mut().and_then(|p| p.live2d.as_mut())
    }
    fn live2d_panel(&self) -> bool {
        self.settings.live2d_panel
    }
    fn set_live2d_panel(&mut self, open: bool) {
        self.settings.live2d_panel = open;
        self.save_settings();
    }
    fn live2d_panel_w(&self) -> f32 {
        self.settings.live2d_panel_w
    }
    fn set_live2d_panel_w(&mut self, w: f32) {
        self.settings.live2d_panel_w = w.clamp(PANEL_W.0, PANEL_W.1);
    }
    fn finish_live2d_resize(&mut self) {
        self.save_settings();
    }
    fn live2d_dragging_pan(&self) -> bool {
        matches!(self.preview.as_ref().and_then(|p| p.drag.as_ref()), Some(Drag::Live2dPan(_)))
    }
    fn focus_live2d(&self, window: &mut Window) {
        if let Some(p) = &self.preview {
            window.focus(&p.focus);
        }
    }
    fn start_live2d_pan(&mut self, pos: Point<Pixels>) {
        if let Some(p) = &mut self.preview {
            p.drag = Some(Drag::Live2dPan(pos));
        }
    }
    fn start_live2d_panel_resize(&mut self, x0: f32, w0: f32) {
        if let Some(p) = &mut self.preview {
            p.drag = Some(Drag::Live2dPanel { x0, w0 });
        }
    }
    fn start_live2d_param_drag(&mut self, index: usize) {
        if let Some(p) = &mut self.preview {
            p.drag = Some(Drag::Live2dParam { index });
        }
    }
    fn start_live2d_seek(&mut self) {
        if let Some(p) = &mut self.preview {
            p.drag = Some(Drag::Live2dSeek);
        }
    }
    fn can_save_live2d(&self) -> bool {
        self.preview.as_ref().is_some_and(|p| p.game.is_some())
    }
    fn save_live2d_overrides(&mut self, cx: &mut Context<Self>) {
        let payload = self.preview.as_ref().and_then(|p| {
            let game = p.game.clone()?;
            let s = p.live2d.as_ref()?;
            let b = s.bundle.as_ref()?;
            let patch = build_live2d_patch(&b.model.parameters().ids, &b.model.parts().ids, &s.param_overrides, &s.part_overrides);
            (!patch.is_empty()).then_some((game, p.loc.clone(), p.content.name.clone(), patch))
        });
        if let Some((game, loc, name, patch)) = payload {
            let title = trf!("保存参数到模型 — {}", "Save parameters to model — {}", name);
            self.exec_write_item(game, loc, vnab_core::browse::action_id::WRITE_LIVE2D, title, patch.into_bytes(), cx);
        }
    }
    fn open_live2d_input_menu(&mut self, input: Entity<TextInput>, pos: Point<Pixels>, cx: &mut Context<Self>) {
        self.open_text_input_menu(input, pos, cx);
    }
    fn live2d_meta_panel(&self, b: &Bundle, cx: &mut Context<Self>) -> AnyElement {
        let notes = self.preview.as_ref().map(|p| p.content.notes.as_slice()).unwrap_or_default();
        let scroll = self.preview.as_ref().map(|p| p.studio.bot_scroll.clone()).unwrap_or_default();
        let merged;
        let report = match self.preview.as_ref().and_then(|p| p.content.inspect.as_deref()) {
            Some(ext) => {
                let mut m = b.inspect.clone();
                m.merge(ext.clone());
                merged = m;
                &merged
            }
            None => &b.inspect,
        };
        super::studio::render_meta_panel(self, Some(report), notes, &scroll, "l2d-meta-scroll", None, cx)
    }
    fn open_live2d_context_menu(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        super::open_preview_menu(self, pos, cx);
    }
}

/// 骨架树 / 信息流虚拟列表行高。
const TREE_ROW_H: f32 = 26.;
/// 参数分组标题与滑块行高。
const PARAM_ROW_H: f32 = 44.;
/// 单个 PathBuilder 最多包含的线段数（远低于 GPUI 的 `u16` 顶点索引上限）。
const MAX_PATH_SEGMENTS: usize = 800;

/// 后台解码好的完整 Live2D 模型包，跨线程只读共享。
pub struct Bundle {
    pub model: Model,
    pub textures: Vec<Texture>,
    pub flow: Flow,
    pub view: ModelView,
    pub mosaic_cell: f32,
    /// `(名称, 相对路径, 解析后的表情或错误)`。
    pub expressions: Vec<(String, String, Result<Expression, String>)>,
    /// `(名称, 相对路径, 解析后的动作或错误)`。
    pub motions: Vec<(String, String, Result<Motion, String>)>,
    pub initial_params: Vec<f32>,
    pub initial_parts: Vec<f32>,
    pub initial_frame: Arc<Frame>,
    pub initial_image: Arc<RenderImage>,
    pub initial_rig: Arc<RigGeometry>,
    pub inspect: vnab_core::inspect::InspectReport,
}

fn decode_png(bytes: &[u8]) -> Result<ModelImage> {
    let img = ::image::load_from_memory(bytes)?.into_rgba8();
    Ok(ModelImage { width: img.width(), height: img.height(), rgba: img.into_raw() })
}

fn image_to_frame(img: ModelImage) -> Frame {
    Frame { width: img.width, height: img.height, channels: 4, pixels: img.rgba, delay_ms: 0 }
}

/// 在后台线程打开 `.l2d` 包，完成贴图并行解码、信息流分析与初始姿态渲染（随时响应取消）。
pub fn decode_bundle(l: &Live2d, task: &Task) -> Result<Bundle> {
    task.check()?;
    let pkg = Package::open_shared(l.bytes.clone()).context(tr!("Live2D 模型包", "Live2D package"))?;
    let model3_path = pkg.model3()?;
    let model3 = pkg.read(model3_path)?;
    let conv = Conventions { mosaic: l.mosaic_tag.clone(), premultiplied: l.premultiplied };
    let model = Model::open_fast(&model3, &|n| pkg.file(n), &conv)?;
    task.check()?;
    let view = model.view(VIEW_MAX_SIDE)?;
    let skip = if view.scale > 0.0 && view.scale <= 0.5 { (1.0 / view.scale).log2().floor() as usize } else { 0 };
    let textures = model.load_textures_par(&|n| pkg.read_texture(n), &decode_png, skip)?;
    task.check()?;
    let expressions: Vec<(String, String, Result<Expression, String>)> = if model.expressions.len() <= 1 {
        let mut out = Vec::with_capacity(model.expressions.len());
        for (name, file) in &model.expressions {
            task.check()?;
            let parsed = pkg.file(file).and_then(|b| Expression::parse(&b)).map_err(|e| format!("{e:#}"));
            out.push((name.clone(), file.clone(), parsed));
        }
        out
    } else {
        use std::sync::atomic::{AtomicUsize, Ordering};
        type ExprEntry = (String, String, Result<Expression, String>);
        let total = model.expressions.len();
        let workers = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(2, 8).min(total);
        let next = AtomicUsize::new(0);
        let expr_list = &model.expressions;
        let pkg_ref = &pkg;
        let parts: Vec<Vec<(usize, ExprEntry)>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    s.spawn(|| {
                        let mut local = Vec::new();
                        loop {
                            if task.is_cancelled() {
                                break;
                            }
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            if i >= total {
                                break;
                            }
                            let (name, file) = &expr_list[i];
                            let parsed = pkg_ref.file(file).and_then(|b| Expression::parse(&b)).map_err(|e| format!("{e:#}"));
                            local.push((i, (name.clone(), file.clone(), parsed)));
                        }
                        local
                    })
                })
                .collect();
            let mut out = Vec::with_capacity(handles.len());
            for h in handles {
                out.push(h.join().map_err(|_| anyhow::anyhow!("{}", tr!("Live2D 表情解析工作线程异常中止", "Live2D expression worker thread panicked")))?);
            }
            Ok::<_, anyhow::Error>(out)
        })?;
        task.check()?;
        let mut indexed: Vec<(usize, ExprEntry)> = parts.into_iter().flatten().collect();
        indexed.sort_by_key(|(i, _)| *i);
        indexed.into_iter().map(|(_, item)| item).collect()
    };
    // 直接复用 Model::open_fast 并行解析好的 Motion，避免重复解压与二次解析 motion3.json。
    let mut motions = Vec::with_capacity(model.motions.len());
    for (idx, (name, file)) in model.motions.iter().enumerate() {
        task.check()?;
        let parsed = match model.parsed_motions().get(idx).and_then(Option::as_ref) {
            Some(m) => Ok(m.clone()),
            None => pkg.file(file).and_then(|b| Motion::parse(&b)).map_err(|e| format!("{e:#}")),
        };
        motions.push((name.clone(), file.clone(), parsed));
    }
    task.check()?;
    let motion_refs: Vec<(&str, &Motion)> = motions.iter().filter_map(|(_, file, r)| r.as_ref().ok().map(|m| (file.as_str(), m))).collect();
    let expr_refs: Vec<(&str, &Expression)> = expressions.iter().filter_map(|(_, file, r)| r.as_ref().ok().map(|e| (file.as_str(), e))).collect();
    let flow = Flow::of_loaded_with_drivers(&pkg, model.moc(), &motion_refs, &expr_refs)?;
    task.check()?;
    let initial_pose = model.pose(None);
    let initial_params = initial_pose.parameters.clone();
    let initial_parts = initial_pose.part_opacity.clone();
    let (rendered, rig) = model.render_with_rig(&initial_pose, &textures, view, l.mosaic_cell)?;
    task.check()?;
    let initial_rig = Arc::new(rig);
    let initial_frame = Arc::new(image_to_frame(rendered));
    let initial_image = render_image(&initial_frame)?;
    ensure!(initial_frame.width > 0 && initial_frame.height > 0, "Live2D: empty render");
    let inspect = model.inspect_report();
    Ok(Bundle {
        model,
        textures,
        flow,
        view,
        mosaic_cell: l.mosaic_cell,
        expressions,
        motions,
        initial_params,
        initial_parts,
        initial_frame,
        initial_image,
        initial_rig,
        inspect,
    })
}

/// 右侧分析面板的五个页签。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Skeleton,
    Params,
    Flow,
    Drivers,
    Meta,
}

/// 画布与骨架树的选中对象。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    Part(usize),
    Deformer(usize),
    Mesh(usize),
}

/// 骨架树可折叠节点键。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TreeKey {
    Part(usize),
    Deformer(usize),
    Unassigned,
}

/// 骨架树虚拟列表的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkelRowKind {
    Part(usize),
    Unassigned,
    Deformer { index: usize, is_rotation: bool },
    Mesh(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkelRow {
    pub kind: SkelRowKind,
    pub depth: usize,
    pub label: String,
    pub expandable: bool,
    pub key: Option<TreeKey>,
}

/// 参数虚拟列表的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParamRow {
    Group { name: String, count: usize },
    Param { index: usize },
}

/// 信息流筛选种类。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FlowFilter {
    #[default]
    All,
    Param,
    Deformer,
    Mesh,
    Physics,
    Motion,
    Expression,
}

/// 信息流中的任意节点标识。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FlowNode {
    Param(String),
    Deformer(String),
    Mesh(String),
    Physics(String),
    Motion(String),
    Expression(String),
}

impl FlowNode {
    fn id(&self) -> &str {
        match self {
            Self::Param(s) | Self::Deformer(s) | Self::Mesh(s) | Self::Physics(s) | Self::Motion(s) | Self::Expression(s) => s,
        }
    }

    fn badge(&self) -> &'static str {
        match self {
            Self::Param(_) => tr!("参数", "Param"),
            Self::Deformer(_) => tr!("变形器", "Deformer"),
            Self::Mesh(_) => tr!("网格", "Mesh"),
            Self::Physics(_) => tr!("物理", "Physics"),
            Self::Motion(_) => tr!("动作", "Motion"),
            Self::Expression(_) => tr!("表情", "Expr"),
        }
    }

    fn matches_filter(&self, f: FlowFilter) -> bool {
        match f {
            FlowFilter::All => true,
            FlowFilter::Param => matches!(self, Self::Param(_)),
            FlowFilter::Deformer => matches!(self, Self::Deformer(_)),
            FlowFilter::Mesh => matches!(self, Self::Mesh(_)),
            FlowFilter::Physics => matches!(self, Self::Physics(_)),
            FlowFilter::Motion => matches!(self, Self::Motion(_)),
            FlowFilter::Expression => matches!(self, Self::Expression(_)),
        }
    }
}

/// 信息流详情（上游来源 + 下游目标 + 附加只读信息）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlowDetail {
    pub title: String,
    pub subtitle: String,
    pub upstream: Vec<(String, Vec<FlowNode>)>,
    pub downstream: Vec<(String, Vec<FlowNode>)>,
    pub tags: Vec<(String, Vec<String>)>,
}

struct RenderReq {
    params: Vec<f32>,
    parts: Vec<f32>,
}

type RenderOut = Result<(Arc<Frame>, Arc<RenderImage>, Arc<RigGeometry>), String>;

#[derive(Default)]
struct WorkerShared {
    latest: Option<RenderReq>,
    result: Option<RenderOut>,
    stop: bool,
}

/// 专职单线程合并渲染工作器：只保留最新一帧姿态请求，单次求值产出画面与骨架几何，退出自动回收线程。
struct RenderWorker {
    shared: Arc<(Mutex<WorkerShared>, Condvar)>,
}

impl RenderWorker {
    fn spawn(bundle: Arc<Bundle>) -> Self {
        let shared = Arc::new((Mutex::new(WorkerShared::default()), Condvar::new()));
        let bg = shared.clone();
        if let Err(err) = std::thread::Builder::new().name("vnab-l2d-render".to_owned()).spawn(move || {
            let (lock, cvar) = &*bg;
            loop {
                let req = {
                    let mut g = lock.lock().unwrap_or_else(PoisonError::into_inner);
                    while g.latest.is_none() && !g.stop {
                        g = cvar.wait(g).unwrap_or_else(PoisonError::into_inner);
                    }
                    if g.stop {
                        break;
                    }
                    g.latest.take()
                };
                let Some(req) = req else { continue };
                let pose = bundle.model.pose_with(&req.params, Some(&req.parts));
                let out: RenderOut = bundle
                    .model
                    .render_with_rig(&pose, &bundle.textures, bundle.view, bundle.mosaic_cell)
                    .and_then(|(img, rig)| {
                        let frame = Arc::new(image_to_frame(img));
                        let tex = render_image(&frame)?;
                        Ok((frame, tex, Arc::new(rig)))
                    })
                    .map_err(|e| trf!("渲染失败：{e:#}", "Render failed: {e:#}"));
                let mut g = lock.lock().unwrap_or_else(PoisonError::into_inner);
                if g.stop {
                    break;
                }
                g.result = Some(out);
            }
        }) {
            let mut g = shared.0.lock().unwrap_or_else(PoisonError::into_inner);
            g.result = Some(Err(trf!("无法启动 Live2D 渲染线程：{err}", "Failed to start Live2D render thread: {err}")));
        }
        Self { shared }
    }

    fn submit(&self, params: Vec<f32>, parts: Vec<f32>) {
        let (lock, cvar) = &*self.shared;
        let mut g = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if !g.stop {
            g.latest = Some(RenderReq { params, parts });
            cvar.notify_one();
        }
    }

    fn take_result(&self) -> Option<RenderOut> {
        let (lock, _) = &*self.shared;
        lock.lock().unwrap_or_else(PoisonError::into_inner).result.take()
    }

    fn stop(&self) {
        let (lock, cvar) = &*self.shared;
        lock.lock().unwrap_or_else(PoisonError::into_inner).stop = true;
        cvar.notify_all();
    }
}

impl Drop for RenderWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Live2D 分析页面的全部交互状态。
pub struct Live2dState {
    pub bundle: Option<Arc<Bundle>>,
    pub error: Option<String>,
    pub render_error: Option<String>,
    /// 当前帧像素、纹理与屏幕空间骨架几何。
    pub frame: Option<Arc<Frame>>,
    pub image: Option<Arc<RenderImage>>,
    pub rig: Option<Arc<RigGeometry>>,
    /// 当前可调参数值与部件不透明度。
    pub params: Vec<f32>,
    pub parts: Vec<f32>,
    /// 用户手动覆盖的参数与部件（在动作播放 / 表情切换期间持续叠加生效，双击单参数或复位姿态清除）。
    pub param_overrides: HashMap<usize, f32>,
    pub part_overrides: HashMap<usize, f32>,
    /// 画布视图缩放、坐标探针与悬停拾色。
    pub zoom: Zoom,
    pub stage: Rc<Cell<Bounds<Pixels>>>,
    pub hover_pixel: Option<(u32, u32, [u8; 4])>,
    pub click_down: Option<Point<Pixels>>,
    /// 矢量叠加层开关。
    pub show_skeleton: bool,
    pub show_warp: bool,
    pub show_mesh: bool,
    pub show_hit_areas: bool,
    /// 当前页签与选中对象。
    pub tab: Tab,
    pub selected: Option<Selection>,
    /// 骨架树折叠状态与搜索。
    pub collapsed: HashSet<TreeKey>,
    pub skel_query: String,
    pub skel_search: Entity<TextInput>,
    pub skel_scroll: UniformListScrollHandle,
    pub detail_scroll: ScrollHandle,
    skel_rev: u64,
    skel_cache: RefCell<Option<(u64, Arc<Vec<SkelRow>>)>>,
    /// 参数搜索与滑块轨道位置缓存。
    pub param_query: String,
    pub param_search: Entity<TextInput>,
    pub param_scroll: UniformListScrollHandle,
    param_tracks: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    param_rev: u64,
    param_cache: RefCell<Option<(u64, Arc<Vec<ParamRow>>)>>,
    /// 信息流筛选、搜索与当前查看节点。
    pub flow_filter: FlowFilter,
    pub flow_query: String,
    pub flow_search: Entity<TextInput>,
    pub flow_selected: Option<FlowNode>,
    pub flow_scroll: UniformListScrollHandle,
    pub flow_detail_scroll: ScrollHandle,
    flow_rev: u64,
    flow_cache: RefCell<Option<(u64, Arc<Vec<FlowNode>>)>>,
    /// 驱动页签状态（当前表情、动作播放与进度条）。
    pub active_expr: Option<usize>,
    pub active_motion: Option<usize>,
    pub motion_time: f32,
    pub motion_playing: bool,
    pub motion_loop: bool,
    motion_accum: f64,
    pub seek_track: Rc<Cell<Bounds<Pixels>>>,
    pub drivers_scroll: ScrollHandle,
    /// 专职后台合并渲染工作器与待提交标记。
    worker: Option<RenderWorker>,
    dirty_render: bool,
    _subs: Vec<Subscription>,
}

impl Live2dState {
    pub fn new<H: Live2dHost>(res: Result<Arc<Bundle>, String>, cx: &mut Context<H>) -> Self {
        let skel_search = cx.new(|cx| TextInput::new(tr!("搜索部件 / 变形器 / 网格…", "Search parts / deformers / meshes…"), cx).compact());
        let param_search = cx.new(|cx| TextInput::new(tr!("搜索参数 ID…", "Search parameter IDs…"), cx).compact());
        let flow_search = cx.new(|cx| TextInput::new(tr!("搜索节点名称…", "Search node IDs…"), cx).compact());
        let subs = vec![
            cx.subscribe(&skel_search, |this, inp, ev: &InputEvent, cx| match ev {
                InputEvent::Changed(t) => {
                    if let Some(s) = this.live2d_mut() {
                        s.skel_query = t.trim().to_lowercase();
                        s.bump_skel();
                    }
                    cx.notify();
                }
                InputEvent::Dismissed => {
                    if let Some(s) = this.live2d_mut() {
                        s.skel_query.clear();
                        s.bump_skel();
                        let input = s.skel_search.clone();
                        input.update(cx, |i, cx| i.set_text(String::new(), cx));
                    }
                    cx.notify();
                }
                InputEvent::Submitted(_) => {}
                InputEvent::ContextMenu(pos) => this.open_live2d_input_menu(inp.clone(), *pos, cx),
            }),
            cx.subscribe(&param_search, |this, inp, ev: &InputEvent, cx| match ev {
                InputEvent::Changed(t) => {
                    if let Some(s) = this.live2d_mut() {
                        s.param_query = t.trim().to_lowercase();
                        s.bump_params();
                    }
                    cx.notify();
                }
                InputEvent::Dismissed => {
                    if let Some(s) = this.live2d_mut() {
                        s.param_query.clear();
                        s.bump_params();
                        let input = s.param_search.clone();
                        input.update(cx, |i, cx| i.set_text(String::new(), cx));
                    }
                    cx.notify();
                }
                InputEvent::Submitted(_) => {}
                InputEvent::ContextMenu(pos) => this.open_live2d_input_menu(inp.clone(), *pos, cx),
            }),
            cx.subscribe(&flow_search, |this, inp, ev: &InputEvent, cx| match ev {
                InputEvent::Changed(t) => {
                    if let Some(s) = this.live2d_mut() {
                        s.flow_query = t.trim().to_lowercase();
                        s.bump_flow();
                    }
                    cx.notify();
                }
                InputEvent::Dismissed => {
                    if let Some(s) = this.live2d_mut() {
                        s.flow_query.clear();
                        s.bump_flow();
                        let input = s.flow_search.clone();
                        input.update(cx, |i, cx| i.set_text(String::new(), cx));
                    }
                    cx.notify();
                }
                InputEvent::Submitted(_) => {}
                InputEvent::ContextMenu(pos) => this.open_live2d_input_menu(inp.clone(), *pos, cx),
            }),
        ];
        match res {
            Ok(b) => {
                let flow_selected = b.flow.parameters.first().map(|p| FlowNode::Param(p.id.clone()));
                let selected = b
                    .initial_rig
                    .rotations
                    .first()
                    .map(|r| Selection::Deformer(r.index))
                    .or_else(|| b.initial_rig.meshes.first().map(|m| Selection::Mesh(m.index)));
                let worker = RenderWorker::spawn(b.clone());
                Self {
                    frame: Some(b.initial_frame.clone()),
                    image: Some(b.initial_image.clone()),
                    rig: Some(b.initial_rig.clone()),
                    params: b.initial_params.clone(),
                    parts: b.initial_parts.clone(),
                    param_overrides: HashMap::new(),
                    part_overrides: HashMap::new(),
                    bundle: Some(b),
                    error: None,
                    render_error: None,
                    zoom: Zoom::default(),
                    stage: Rc::new(Cell::new(Bounds::default())),
                    hover_pixel: None,
                    click_down: None,
                    show_skeleton: true,
                    show_warp: true,
                    show_mesh: false,
                    show_hit_areas: true,
                    tab: Tab::Skeleton,
                    selected,
                    collapsed: HashSet::new(),
                    skel_query: String::new(),
                    skel_search,
                    skel_scroll: UniformListScrollHandle::new(),
                    detail_scroll: ScrollHandle::new(),
                    skel_rev: 0,
                    skel_cache: RefCell::new(None),
                    param_query: String::new(),
                    param_search,
                    param_scroll: UniformListScrollHandle::new(),
                    param_tracks: Rc::new(RefCell::new(HashMap::new())),
                    param_rev: 0,
                    param_cache: RefCell::new(None),
                    flow_filter: FlowFilter::All,
                    flow_query: String::new(),
                    flow_search,
                    flow_selected,
                    flow_scroll: UniformListScrollHandle::new(),
                    flow_detail_scroll: ScrollHandle::new(),
                    flow_rev: 0,
                    flow_cache: RefCell::new(None),
                    active_expr: None,
                    active_motion: None,
                    motion_time: 0.0,
                    motion_playing: false,
                    motion_loop: true,
                    motion_accum: 0.0,
                    seek_track: Rc::new(Cell::new(Bounds::default())),
                    drivers_scroll: ScrollHandle::new(),
                    worker: Some(worker),
                    dirty_render: false,
                    _subs: subs,
                }
            }
            Err(e) => Self {
                bundle: None,
                error: Some(e),
                render_error: None,
                frame: None,
                image: None,
                rig: None,
                params: Vec::new(),
                parts: Vec::new(),
                param_overrides: HashMap::new(),
                part_overrides: HashMap::new(),
                zoom: Zoom::default(),
                stage: Rc::new(Cell::new(Bounds::default())),
                hover_pixel: None,
                click_down: None,
                show_skeleton: true,
                show_warp: true,
                show_mesh: false,
                show_hit_areas: true,
                tab: Tab::Skeleton,
                selected: None,
                collapsed: HashSet::new(),
                skel_query: String::new(),
                skel_search,
                skel_scroll: UniformListScrollHandle::new(),
                detail_scroll: ScrollHandle::new(),
                skel_rev: 0,
                skel_cache: RefCell::new(None),
                param_query: String::new(),
                param_search,
                param_scroll: UniformListScrollHandle::new(),
                param_tracks: Rc::new(RefCell::new(HashMap::new())),
                param_rev: 0,
                param_cache: RefCell::new(None),
                flow_filter: FlowFilter::All,
                flow_query: String::new(),
                flow_search,
                flow_selected: None,
                flow_scroll: UniformListScrollHandle::new(),
                flow_detail_scroll: ScrollHandle::new(),
                flow_rev: 0,
                flow_cache: RefCell::new(None),
                active_expr: None,
                active_motion: None,
                motion_time: 0.0,
                motion_playing: false,
                motion_loop: true,
                motion_accum: 0.0,
                seek_track: Rc::new(Cell::new(Bounds::default())),
                drivers_scroll: ScrollHandle::new(),
                worker: None,
                dirty_render: false,
                _subs: subs,
            },
        }
    }

    /// 当前姿态渲染出的 RGBA 帧（供导出当前画面 PNG 使用）。
    #[must_use]
    pub fn current_frame(&self) -> Option<Arc<Frame>> {
        self.frame.clone()
    }

    pub fn refresh_language(&mut self, cx: &mut App) {
        self.skel_search.update(cx, |t, cx| t.set_placeholder(tr!("搜索部件 / 变形器 / 网格…", "Search parts / deformers / meshes…"), cx));
        self.param_search.update(cx, |t, cx| t.set_placeholder(tr!("搜索参数 ID…", "Search parameter IDs…"), cx));
        self.flow_search.update(cx, |t, cx| t.set_placeholder(tr!("搜索节点名称…", "Search node IDs…"), cx));
        self.bump_skel();
        self.bump_params();
    }

    pub fn bump_skel(&mut self) {
        self.skel_rev = self.skel_rev.wrapping_add(1);
        *self.skel_cache.borrow_mut() = None;
    }

    pub fn bump_params(&mut self) {
        self.param_rev = self.param_rev.wrapping_add(1);
        *self.param_cache.borrow_mut() = None;
    }

    pub fn bump_flow(&mut self) {
        self.flow_rev = self.flow_rev.wrapping_add(1);
        *self.flow_cache.borrow_mut() = None;
    }

    fn skel_rows(&self, model: &Model) -> Arc<Vec<SkelRow>> {
        if let Some((rev, rows)) = self.skel_cache.borrow().as_ref()
            && *rev == self.skel_rev
        {
            return rows.clone();
        }
        let rows = Arc::new(build_skeleton_rows(model, &self.collapsed, &self.skel_query));
        *self.skel_cache.borrow_mut() = Some((self.skel_rev, rows.clone()));
        rows
    }

    fn param_rows(&self, model: &Model) -> Arc<Vec<ParamRow>> {
        if let Some((rev, rows)) = self.param_cache.borrow().as_ref()
            && *rev == self.param_rev
        {
            return rows.clone();
        }
        let rows = Arc::new(build_param_rows(model, &self.param_query));
        *self.param_cache.borrow_mut() = Some((self.param_rev, rows.clone()));
        rows
    }

    fn flow_nodes(&self, flow: &Flow) -> Arc<Vec<FlowNode>> {
        if let Some((rev, nodes)) = self.flow_cache.borrow().as_ref()
            && *rev == self.flow_rev
        {
            return nodes.clone();
        }
        let nodes = Arc::new(build_flow_nodes(flow, self.flow_filter, &self.flow_query));
        *self.flow_cache.borrow_mut() = Some((self.flow_rev, nodes.clone()));
        nodes
    }

    pub fn release(mut self, cx: &mut App) {
        if let Some(w) = self.worker.take() {
            w.stop();
        }
        if let Some(img) = self.image.take() {
            cx.drop_image(img, None);
        }
        self.bundle = None;
    }

    fn stage_fit(&self) -> f32 {
        let b = self.stage.get();
        let sz = self.frame.as_ref().map_or((0., 0.), |f| (f.width as f32, f.height as f32));
        fit_scale((f32::from(b.size.width), f32::from(b.size.height)), sz)
    }

    pub fn pan_by(&mut self, delta: (f32, f32)) {
        let fit = self.stage_fit();
        self.zoom.pan_by(delta, fit);
    }

    /// 播放 / 暂停动作；尚未选中动作时自动选中并播放第一条有效动作。
    pub fn toggle_play(&mut self) {
        if self.active_motion.is_some() {
            self.motion_playing = !self.motion_playing;
            self.motion_accum = 0.0;
            return;
        }
        let first = self.bundle.as_ref().and_then(|b| b.motions.iter().position(|(_, _, r)| r.is_ok()));
        if let Some(idx) = first {
            self.select_motion(idx);
        }
    }

    /// 切换到上一条 / 下一条有效动作（循环回绕）。
    pub fn step_motion(&mut self, delta: isize) {
        let Some(b) = self.bundle.clone() else { return };
        let valid: Vec<usize> = b.motions.iter().enumerate().filter_map(|(i, (_, _, r))| r.is_ok().then_some(i)).collect();
        if valid.is_empty() {
            return;
        }
        let next = match self.active_motion.and_then(|cur| valid.iter().position(|&i| i == cur)) {
            Some(pos) => {
                let len = valid.len() as isize;
                valid[((pos as isize + delta).rem_euclid(len)) as usize]
            }
            None => valid[0],
        };
        self.active_motion = None;
        self.select_motion(next);
    }

    /// 拖动参数滑块：记录手动覆盖并实时生效（不暂停当前动作播放，覆盖叠在动作之上）。
    pub fn drag_param(&mut self, index: usize, x: Pixels) {
        let Some(b) = &self.bundle else { return };
        let Some(&track) = self.param_tracks.borrow().get(&index) else { return };
        let w = f32::from(track.size.width);
        if w <= 0.0 {
            return;
        }
        let frac = ((f32::from(x) - f32::from(track.origin.x)) / w).clamp(0.0, 1.0);
        let p = b.model.parameters();
        if let (Some(&lo), Some(&hi), Some(slot)) = (p.min.get(index), p.max.get(index), self.params.get_mut(index)) {
            let v = value_from_frac(lo, hi, frac);
            let changed = (*slot - v).abs() > 1e-5 || self.param_overrides.get(&index).is_none_or(|&old| (old - v).abs() > 1e-5);
            if changed {
                *slot = v;
                self.param_overrides.insert(index, v);
                self.dirty_render = true;
            }
        }
    }

    /// 清除单个参数的手动覆盖，使其立即回归当前动作 / 表情或模型默认值。
    pub fn clear_param_override(&mut self, index: usize) {
        self.param_overrides.remove(&index);
        self.recompose_pose();
    }

    /// 切换部件显隐并记录为手动覆盖（播放动作期间保持有效）。
    pub fn toggle_part_visibility(&mut self, pi: usize) {
        if let Some(slot) = self.parts.get_mut(pi) {
            let v = if *slot > 0.001 { 0.0 } else { 1.0 };
            *slot = v;
            self.part_overrides.insert(pi, v);
            self.dirty_render = true;
        }
    }

    /// 拖动动作时间轴：定位到对应时间并立即采样参数与部件（保留用户手动覆盖）。
    pub fn seek_motion_at(&mut self, x: Pixels) {
        let track = self.seek_track.get();
        let w = f32::from(track.size.width);
        if w <= 0.0 {
            return;
        }
        let frac = ((f32::from(x) - f32::from(track.origin.x)) / w).clamp(0.0, 1.0);
        let Some(b) = self.bundle.clone() else { return };
        let Some(mi) = self.active_motion else { return };
        let Some((_, _, Ok(motion))) = b.motions.get(mi) else { return };
        self.motion_time = frac * motion.duration.max(0.0);
        self.motion_playing = false;
        self.motion_accum = 0.0;
        self.apply_motion_at(&b, motion);
    }

    fn apply_motion_at(&mut self, b: &Bundle, motion: &Motion) {
        self.params = b.initial_params.clone();
        self.parts = b.initial_parts.clone();
        b.model.evaluate_motion(motion, self.motion_time, &mut self.params, &mut self.parts);
        apply_overrides(&mut self.params, &mut self.parts, &self.param_overrides, &self.part_overrides);
        self.dirty_render = true;
    }

    /// 按“默认姿态 → 当前动作 / 表情 → 手动覆盖”顺序重新合成当前参数与部件。
    pub fn recompose_pose(&mut self) {
        let Some(b) = self.bundle.clone() else { return };
        self.params = b.initial_params.clone();
        self.parts = b.initial_parts.clone();
        if let Some(mi) = self.active_motion
            && let Some((_, _, Ok(motion))) = b.motions.get(mi)
        {
            b.model.evaluate_motion(motion, self.motion_time, &mut self.params, &mut self.parts);
        } else if let Some(ei) = self.active_expr
            && let Some((_, _, Ok(expr))) = b.expressions.get(ei)
        {
            b.model.apply_expression(expr, &mut self.params);
        }
        apply_overrides(&mut self.params, &mut self.parts, &self.param_overrides, &self.part_overrides);
        self.dirty_render = true;
    }

    /// 还原为模型初始默认参数与部件状态，清除活跃表情、动作与所有手动覆盖。
    pub fn reset_pose(&mut self) {
        let Some(b) = &self.bundle else { return };
        self.params = b.initial_params.clone();
        self.parts = b.initial_parts.clone();
        self.param_overrides.clear();
        self.part_overrides.clear();
        self.active_expr = None;
        self.active_motion = None;
        self.motion_time = 0.0;
        self.motion_playing = false;
        self.motion_accum = 0.0;
        self.dirty_render = true;
    }

    /// 清除当前表情（保留手动参数覆盖）。
    pub fn clear_expression(&mut self) {
        self.active_expr = None;
        self.recompose_pose();
    }

    /// 应用或取消选中某条表情：再次点击已选中的表情即取消选中。
    pub fn apply_expression(&mut self, idx: usize) {
        if self.active_expr == Some(idx) {
            self.active_expr = None;
            self.render_error = None;
            self.recompose_pose();
            return;
        }
        let Some(b) = self.bundle.clone() else { return };
        let Some((_, _, res)) = b.expressions.get(idx) else { return };
        match res {
            Ok(_) => {
                self.motion_playing = false;
                self.active_motion = None;
                self.active_expr = Some(idx);
                self.render_error = None;
                self.recompose_pose();
            }
            Err(e) => {
                self.render_error = Some(trf!("表情读取失败：{e}", "Cannot read expression: {e}"));
            }
        }
    }

    /// 选中或取消选中一条动作：再次点击已选中的动作即停止并取消选中。
    pub fn select_motion(&mut self, idx: usize) {
        if self.active_motion == Some(idx) {
            self.active_motion = None;
            self.motion_playing = false;
            self.motion_time = 0.0;
            self.motion_accum = 0.0;
            self.render_error = None;
            self.recompose_pose();
            return;
        }
        let Some(b) = self.bundle.clone() else { return };
        let Some((_, _, res)) = b.motions.get(idx) else { return };
        match res {
            Ok(motion) => {
                self.active_expr = None;
                self.active_motion = Some(idx);
                self.motion_time = 0.0;
                self.motion_loop = motion.looping;
                self.motion_playing = true;
                self.motion_accum = 0.0;
                self.render_error = None;
                self.apply_motion_at(&b, motion);
            }
            Err(e) => {
                self.render_error = Some(trf!("动作读取失败：{e}", "Cannot read motion: {e}"));
            }
        }
    }

    /// 切换 pose3 互斥组中的激活部件（同步切换其连带部件并记为覆盖）。
    /// 按动作文件名或显示名选择并开始播放指定动作（供立绘查看器直接切入目标动作差分）。
    pub fn select_motion_by_name(&mut self, target: &str) {
        let Some(b) = &self.bundle else { return };
        let idx = b.motions.iter().position(|(label, file, r)| {
            r.is_ok() && (file == target || label == target || file.eq_ignore_ascii_case(target) || label.eq_ignore_ascii_case(target))
        });
        if let Some(i) = idx {
            self.select_motion(i);
            self.submit_render();
        }
    }

    pub fn activate_pose_part(&mut self, group_idx: usize, choice_idx: usize) {
        let Some(b) = &self.bundle else { return };
        let Some(group) = b.model.pose_groups.get(group_idx) else { return };
        let part_ids = &b.model.parts().ids;
        for (i, (id, links)) in group.iter().enumerate() {
            let v = if i == choice_idx { 1.0 } else { 0.0 };
            for name in std::iter::once(id).chain(links) {
                if let Some(pi) = part_ids.iter().position(|x| x == name)
                    && let Some(slot) = self.parts.get_mut(pi)
                {
                    *slot = v;
                    self.part_overrides.insert(pi, v);
                }
            }
        }
        self.dirty_render = true;
    }

    /// 跳转到信息流页签并聚焦指定节点，同时在画布高亮对应变形器或网格。
    pub fn inspect_flow(&mut self, node: FlowNode) {
        if let Some(b) = &self.bundle {
            match &node {
                FlowNode::Deformer(id) => {
                    if let Some(i) = b.model.deformers().ids.iter().position(|x| x == id) {
                        self.selected = Some(Selection::Deformer(i));
                    }
                }
                FlowNode::Mesh(id) => {
                    if let Some(i) = b.model.meshes().ids.iter().position(|x| x == id) {
                        self.selected = Some(Selection::Mesh(i));
                    }
                }
                _ => {}
            }
        }
        self.flow_selected = Some(node);
        self.tab = Tab::Flow;
        self.flow_detail_scroll = ScrollHandle::new();
    }

    /// 接收后台专职线程产出的最新帧（如有），推进动作播放并提交待渲染姿态。
    pub fn tick(&mut self, dt: f64, cx: &mut App) -> bool {
        let mut redraw = self.drain_render(cx);
        if self.motion_playing
            && let Some(b) = self.bundle.clone()
            && let Some(mi) = self.active_motion
            && let Some((_, _, Ok(motion))) = b.motions.get(mi)
        {
            let step_sec = 1.0 / f64::from(motion.fps.max(1.0));
            self.motion_accum += dt.clamp(0.0, 0.25);
            if self.motion_accum >= step_sec {
                let advance = self.motion_accum;
                self.motion_accum = 0.0;
                let (next_t, still_playing) = step_motion_time(self.motion_time, advance, motion.duration, self.motion_loop);
                self.motion_time = next_t;
                self.motion_playing = still_playing;
                self.apply_motion_at(&b, motion);
                redraw = true;
            }
        }
        if self.dirty_render {
            self.submit_render();
        }
        redraw
    }

    fn drain_render(&mut self, cx: &mut App) -> bool {
        let Some(res) = self.worker.as_ref().and_then(RenderWorker::take_result) else {
            return false;
        };
        match res {
            Ok((frame, tex, rig)) => {
                self.frame = Some(frame);
                if let Some(old) = self.image.replace(tex) {
                    let is_init = self.bundle.as_ref().is_some_and(|b| Arc::ptr_eq(&b.initial_image, &old));
                    if !is_init {
                        cx.drop_image(old, None);
                    }
                }
                self.rig = Some(rig);
                self.render_error = None;
            }
            Err(e) => {
                self.render_error = Some(e);
            }
        }
        true
    }

    fn submit_render(&mut self) {
        if !self.dirty_render {
            return;
        }
        if let Some(w) = &self.worker {
            self.dirty_render = false;
            w.submit(self.params.clone(), self.parts.clone());
        }
    }
}

/// 立即把挂起的 Live2D 渲染需求提交给后台工作线程（供拖拽与点击事件调用）。
pub fn flush_render<H: Live2dHost>(this: &mut H, _cx: &mut Context<H>) {
    if let Some(s) = this.live2d_mut() {
        s.submit_render();
    }
}

/// 将用户的手动参数 / 部件覆盖层叠写到当前姿态上（保持索引越界安全）。
pub fn apply_overrides(params: &mut [f32], parts: &mut [f32], param_overrides: &HashMap<usize, f32>, part_overrides: &HashMap<usize, f32>) {
    for (&i, &v) in param_overrides {
        if let Some(slot) = params.get_mut(i) {
            *slot = v;
        }
    }
    for (&i, &v) in part_overrides {
        if let Some(slot) = parts.get_mut(i) {
            *slot = v;
        }
    }
}

/// 点击列表项时的选中切换：点击当前已选中项即取消选中，点击其他项则切换选中。
#[must_use]
pub fn toggle_selected<T: PartialEq>(current: Option<T>, clicked: T) -> Option<T> {
    if current.as_ref() == Some(&clicked) { None } else { Some(clicked) }
}

// ---------------------------------------------------------------------- 纯逻辑函数（均带单元测试）

/// 按范围 `[min, max]` 夹紧参数值并计算滑块归一化比例。
#[must_use]
pub fn param_frac(min: f32, max: f32, v: f32) -> f32 {
    let span = max - min;
    if !span.is_finite() || span.abs() < 1e-6 {
        return 0.0;
    }
    ((v - min) / span).clamp(0.0, 1.0)
}

#[must_use]
pub fn value_from_frac(min: f32, max: f32, frac: f32) -> f32 {
    if !min.is_finite() || !max.is_finite() {
        return 0.0;
    }
    (min + (max - min) * frac.clamp(0.0, 1.0)).clamp(min.min(max), min.max(max))
}

/// 推进动作时间轴：返回 `(新时间, 是否仍在播放)`。
#[must_use]
pub fn step_motion_time(time: f32, dt: f64, duration: f32, looping: bool) -> (f32, bool) {
    if !duration.is_finite() || duration <= 0.0 {
        return (0.0, false);
    }
    let next = time + dt as f32;
    if next >= duration { if looping { (next % duration, true) } else { (duration, false) } } else { (next.max(0.0), true) }
}

/// 2D 三角形重心坐标点含测试（兼容顺/逆时针绕序）。
#[must_use]
pub fn point_in_triangle(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let cross = |o: [f32; 2], u: [f32; 2], v: [f32; 2]| (u[0] - o[0]) * (v[1] - o[1]) - (u[1] - o[1]) * (v[0] - o[0]);
    let d1 = cross(p, a, b);
    let d2 = cross(p, b, c);
    let d3 = cross(p, c, a);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos) && (d1.abs() + d2.abs() + d3.abs() > 0.0)
}

/// 按 `draw_order` 从前向后拾取 `(x, y)` 命中的最顶层可见 ArtMesh 下标。
#[must_use]
pub fn pick_mesh(rig: &RigGeometry, x: f32, y: f32) -> Option<usize> {
    let mut candidates: Vec<&RigMesh> = rig
        .meshes
        .iter()
        .filter(|m| m.shown && !m.triangles.is_empty() && m.bounds.is_some_and(|[x0, y0, x1, y1]| x >= x0 && x <= x1 && y >= y0 && y <= y1))
        .collect();
    candidates.sort_by(|a, b| b.draw_order.total_cmp(&a.draw_order).then_with(|| b.index.cmp(&a.index)));
    for m in candidates {
        for &[i0, i1, i2] in &m.triangles {
            let (Some(&a), Some(&b), Some(&c)) = (m.vertices.get(i0 as usize), m.vertices.get(i1 as usize), m.vertices.get(i2 as usize)) else {
                continue;
            };
            if point_in_triangle([x, y], a, b, c) {
                return Some(m.index);
            }
        }
    }
    None
}

/// 构造 `Parts → Deformers → ArtMeshes` 可折叠层级骨架树。
#[must_use]
pub fn build_skeleton_rows(model: &Model, collapsed: &HashSet<TreeKey>, query: &str) -> Vec<SkelRow> {
    let parts = model.parts();
    let defs = model.deformers();
    let meshes = model.meshes();
    let searching = !query.is_empty();

    let mut def_children: Vec<Vec<usize>> = vec![Vec::new(); defs.ids.len()];
    let mut def_meshes: Vec<Vec<usize>> = vec![Vec::new(); defs.ids.len()];
    let mut part_root_defs: Vec<Vec<usize>> = vec![Vec::new(); parts.ids.len()];
    let mut part_root_meshes: Vec<Vec<usize>> = vec![Vec::new(); parts.ids.len()];
    let mut orphan_defs: Vec<usize> = Vec::new();
    let mut orphan_meshes: Vec<usize> = Vec::new();

    for d in 0..defs.ids.len() {
        let parent = usize::try_from(defs.parent[d]).ok().filter(|&p| p < defs.ids.len());
        let part = usize::try_from(defs.part[d]).ok().filter(|&p| p < parts.ids.len());
        if let Some(p) = parent {
            def_children[p].push(d);
        } else if let Some(pi) = part {
            part_root_defs[pi].push(d);
        } else {
            orphan_defs.push(d);
        }
    }
    for m in 0..meshes.ids.len() {
        let def = usize::try_from(meshes.deformer[m]).ok().filter(|&d| d < defs.ids.len());
        let part = usize::try_from(meshes.part[m]).ok().filter(|&p| p < parts.ids.len());
        if let Some(di) = def {
            def_meshes[di].push(m);
        } else if let Some(pi) = part {
            part_root_meshes[pi].push(m);
        } else {
            orphan_meshes.push(m);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_deformer(
        d: usize, depth: usize, defs: &vnab_model::live2d::moc3::Deformers, meshes: &vnab_model::live2d::moc3::Meshes, def_children: &[Vec<usize>],
        def_meshes: &[Vec<usize>], collapsed: &HashSet<TreeKey>, query: &str, searching: bool, out: &mut Vec<SkelRow>, visited: &mut HashSet<usize>,
    ) -> bool {
        if !visited.insert(d) {
            return false;
        }
        let id = &defs.ids[d];
        let is_rotation = defs.kind.get(d).copied() == Some(1);
        let has_kids = !def_children[d].is_empty() || !def_meshes[d].is_empty();
        let key = TreeKey::Deformer(d);
        let self_hit = !searching || id.to_lowercase().contains(query);
        let mut sub = Vec::new();
        let open = searching || !collapsed.contains(&key);
        if open {
            for &c in &def_children[d] {
                push_deformer(c, depth + 1, defs, meshes, def_children, def_meshes, collapsed, query, searching, &mut sub, visited);
            }
            for &m in &def_meshes[d] {
                let mid = &meshes.ids[m];
                if !searching || mid.to_lowercase().contains(query) {
                    sub.push(SkelRow { kind: SkelRowKind::Mesh(m), depth: depth + 1, label: mid.clone(), expandable: false, key: None });
                }
            }
        }
        let keep = self_hit || !sub.is_empty();
        if keep {
            out.push(SkelRow { kind: SkelRowKind::Deformer { index: d, is_rotation }, depth, label: id.clone(), expandable: has_kids, key: Some(key) });
            out.extend(sub);
        }
        keep
    }

    let mut out = Vec::new();
    let mut visited = HashSet::new();
    for pi in 0..parts.ids.len() {
        let pid = &parts.ids[pi];
        let has_kids = !part_root_defs[pi].is_empty() || !part_root_meshes[pi].is_empty();
        let key = TreeKey::Part(pi);
        let self_hit = !searching || pid.to_lowercase().contains(query);
        let mut sub = Vec::new();
        let open = searching || !collapsed.contains(&key);
        if open {
            for &d in &part_root_defs[pi] {
                push_deformer(d, 1, defs, meshes, &def_children, &def_meshes, collapsed, query, searching, &mut sub, &mut visited);
            }
            for &m in &part_root_meshes[pi] {
                let mid = &meshes.ids[m];
                if !searching || mid.to_lowercase().contains(query) {
                    sub.push(SkelRow { kind: SkelRowKind::Mesh(m), depth: 1, label: mid.clone(), expandable: false, key: None });
                }
            }
        }
        if self_hit || !sub.is_empty() {
            out.push(SkelRow { kind: SkelRowKind::Part(pi), depth: 0, label: pid.clone(), expandable: has_kids, key: Some(key) });
            out.extend(sub);
        }
    }
    if !orphan_defs.is_empty() || !orphan_meshes.is_empty() {
        let key = TreeKey::Unassigned;
        let mut sub = Vec::new();
        let open = searching || !collapsed.contains(&key);
        if open {
            for &d in &orphan_defs {
                push_deformer(d, 1, defs, meshes, &def_children, &def_meshes, collapsed, query, searching, &mut sub, &mut visited);
            }
            for &m in &orphan_meshes {
                let mid = &meshes.ids[m];
                if !searching || mid.to_lowercase().contains(query) {
                    sub.push(SkelRow { kind: SkelRowKind::Mesh(m), depth: 1, label: mid.clone(), expandable: false, key: None });
                }
            }
        }
        if !searching || !sub.is_empty() {
            out.push(SkelRow {
                kind: SkelRowKind::Unassigned, depth: 0, label: tr!("未归属部件", "Unassigned").to_owned(), expandable: true, key: Some(key)
            });
            out.extend(sub);
        }
    }
    out
}

/// 按 `model3` 参数分组构造参数滑块列表（附“未分组”）。
#[must_use]
pub fn build_param_rows(model: &Model, query: &str) -> Vec<ParamRow> {
    let ids = &model.parameters().ids;
    let index: HashMap<&str, usize> = ids.iter().enumerate().map(|(i, s)| (s.as_str(), i)).collect();
    let mut grouped = vec![false; ids.len()];
    let mut rows = Vec::new();
    for (gname, gids) in &model.groups {
        let mut items = Vec::new();
        for id in gids {
            if let Some(&idx) = index.get(id.as_str()) {
                grouped[idx] = true;
                if query.is_empty() || id.to_lowercase().contains(query) || gname.to_lowercase().contains(query) {
                    items.push(idx);
                }
            }
        }
        if !items.is_empty() {
            rows.push(ParamRow::Group { name: gname.clone(), count: items.len() });
            rows.extend(items.into_iter().map(|index| ParamRow::Param { index }));
        }
    }
    let ungrouped: Vec<usize> = (0..ids.len()).filter(|&i| !grouped[i] && (query.is_empty() || ids[i].to_lowercase().contains(query))).collect();
    if !ungrouped.is_empty() {
        rows.push(ParamRow::Group { name: tr!("未分组", "Ungrouped").to_owned(), count: ungrouped.len() });
        rows.extend(ungrouped.into_iter().map(|index| ParamRow::Param { index }));
    }
    rows
}

/// 列出符合筛选与搜索条件的全部信息流节点。
#[must_use]
pub fn build_flow_nodes(flow: &Flow, filter: FlowFilter, query: &str) -> Vec<FlowNode> {
    let mut out = Vec::new();
    let mut push_if = |node: FlowNode| {
        if node.matches_filter(filter) && (query.is_empty() || node.id().to_lowercase().contains(query)) {
            out.push(node);
        }
    };
    for p in &flow.parameters {
        push_if(FlowNode::Param(p.id.clone()));
    }
    for d in &flow.deformers {
        push_if(FlowNode::Deformer(d.id.clone()));
    }
    for m in &flow.art_meshes {
        push_if(FlowNode::Mesh(m.id.clone()));
    }
    for ph in &flow.physics {
        push_if(FlowNode::Physics(ph.id.clone()));
    }
    for mo in &flow.motions {
        push_if(FlowNode::Motion(mo.file.clone()));
    }
    for ex in &flow.expressions {
        push_if(FlowNode::Expression(ex.file.clone()));
    }
    out
}

/// 生成信息流中任一节点的双向影响（上游来源 + 下游目标）。
#[must_use]
pub fn describe_flow_node(flow: &Flow, node: &FlowNode) -> FlowDetail {
    let mut detail = FlowDetail { title: node.id().to_owned(), subtitle: node.badge().to_owned(), ..FlowDetail::default() };
    let push_nodes = |target: &mut Vec<(String, Vec<FlowNode>)>, label: &str, nodes: Vec<FlowNode>| {
        if !nodes.is_empty() {
            target.push((label.to_owned(), nodes));
        }
    };
    let push_tags = |target: &mut Vec<(String, Vec<String>)>, label: &str, items: &[String]| {
        if !items.is_empty() {
            target.push((label.to_owned(), items.to_vec()));
        }
    };
    match node {
        FlowNode::Param(id) => {
            if let Some(p) = flow.parameters.iter().find(|x| &x.id == id) {
                detail.subtitle = format!(
                    "{} · [{:.2}, {:.2}, {:.2}]{}",
                    node.badge(),
                    p.min,
                    p.default,
                    p.max,
                    if p.blend_shape { tr!(" · 融合形状", " · BlendShape") } else { "" }
                );
                push_nodes(&mut detail.upstream, tr!("物理输出写入", "Physics outputs"), p.physics_out.iter().cloned().map(FlowNode::Physics).collect());
                push_nodes(&mut detail.upstream, tr!("动作驱动", "Motions"), p.motions.iter().cloned().map(FlowNode::Motion).collect());
                push_nodes(&mut detail.upstream, tr!("表情驱动", "Expressions"), p.expressions.iter().cloned().map(FlowNode::Expression).collect());
                push_tags(&mut detail.tags, tr!("所属参数组", "Parameter groups"), &p.groups);
                push_nodes(&mut detail.downstream, tr!("直接驱动变形器", "Deformers"), p.deformers.iter().cloned().map(FlowNode::Deformer).collect());
                push_nodes(&mut detail.downstream, tr!("直接驱动网格", "ArtMeshes"), p.art_meshes.iter().cloned().map(FlowNode::Mesh).collect());
                push_nodes(
                    &mut detail.downstream,
                    tr!("经变形器影响网格", "ArtMeshes via deformers"),
                    p.art_meshes_through.iter().cloned().map(FlowNode::Mesh).collect(),
                );
                push_nodes(
                    &mut detail.downstream,
                    tr!("融合形状弯曲变形器", "BlendShape warps"),
                    p.blend_warps.iter().cloned().map(FlowNode::Deformer).collect(),
                );
                push_nodes(&mut detail.downstream, tr!("融合形状网格", "BlendShape meshes"), p.blend_meshes.iter().cloned().map(FlowNode::Mesh).collect());
                push_nodes(&mut detail.downstream, tr!("输入到物理组", "Physics inputs"), p.physics_in.iter().cloned().map(FlowNode::Physics).collect());
                push_tags(&mut detail.tags, tr!("驱动部件", "Driven parts"), &p.parts);
                push_tags(&mut detail.tags, tr!("驱动胶合", "Driven glues"), &p.glues);
                push_tags(&mut detail.tags, tr!("融合约束目标", "Blend constraints"), &p.blend_constraints);
            }
        }
        FlowNode::Deformer(id) => {
            if let Some(d) = flow.deformers.iter().find(|x| &x.id == id) {
                detail.subtitle = format!("{} · {}", node.badge(), d.kind);
                if let Some(p) = &d.parent {
                    push_nodes(&mut detail.upstream, tr!("父变形器", "Parent deformer"), vec![FlowNode::Deformer(p.clone())]);
                }
                push_nodes(&mut detail.upstream, tr!("直接驱动参数", "Driving parameters"), d.parameters.iter().cloned().map(FlowNode::Param).collect());
                push_nodes(&mut detail.downstream, tr!("子变形器", "Child deformers"), d.children.iter().cloned().map(FlowNode::Deformer).collect());
                push_nodes(&mut detail.downstream, tr!("归属网格", "Owned meshes"), d.art_meshes.iter().cloned().map(FlowNode::Mesh).collect());
                if let Some(part) = &d.part {
                    push_tags(&mut detail.tags, tr!("所属部件", "Part"), std::slice::from_ref(part));
                }
            }
        }
        FlowNode::Mesh(id) => {
            if let Some(m) = flow.art_meshes.iter().find(|x| &x.id == id) {
                detail.subtitle = format!("{} · {} {}", node.badge(), tr!("贴图", "Tex"), m.texture);
                push_nodes(&mut detail.upstream, tr!("直接驱动参数", "Direct parameters"), m.parameters.iter().cloned().map(FlowNode::Param).collect());
                push_nodes(
                    &mut detail.upstream,
                    tr!("经父变形器参数", "Via deformer parameters"),
                    m.parameters_through.iter().cloned().map(FlowNode::Param).collect(),
                );
                push_nodes(&mut detail.upstream, tr!("父变形器链", "Deformer chain"), m.deformers.iter().cloned().map(FlowNode::Deformer).collect());
                push_nodes(&mut detail.upstream, tr!("裁剪遮罩网格", "Clipping masks"), m.masks.iter().cloned().map(FlowNode::Mesh).collect());
                let hits: Vec<String> = flow.hit_areas.iter().filter(|(_, mid)| mid == id).map(|(n, _)| n.clone()).collect();
                push_tags(&mut detail.tags, tr!("关联命中区", "Hit areas"), &hits);
                let udata: Vec<String> = flow.user_data.iter().filter(|(_, mid, _)| mid == id).map(|(_, _, v)| v.clone()).collect();
                push_tags(&mut detail.tags, tr!("用户数据", "UserData"), &udata);
                if let Some(part) = &m.part {
                    push_tags(&mut detail.tags, tr!("所属部件", "Part"), std::slice::from_ref(part));
                }
            }
        }
        FlowNode::Physics(id) => {
            if let Some(ph) = flow.physics.iter().find(|x| &x.id == id) {
                push_nodes(&mut detail.upstream, tr!("输入参数", "Input parameters"), ph.inputs.iter().cloned().map(FlowNode::Param).collect());
                push_nodes(&mut detail.downstream, tr!("输出参数", "Output parameters"), ph.outputs.iter().cloned().map(FlowNode::Param).collect());
            }
        }
        FlowNode::Motion(file) => {
            if let Some(mo) = flow.motions.iter().find(|x| &x.file == file) {
                push_nodes(&mut detail.downstream, tr!("驱动参数", "Target parameters"), mo.parameters.iter().cloned().map(FlowNode::Param).collect());
                push_tags(&mut detail.tags, tr!("驱动部件", "Target parts"), &mo.parts);
                push_tags(&mut detail.tags, tr!("模型整体目标", "Model targets"), &mo.model);
                push_tags(&mut detail.tags, tr!("模型中缺失目标", "Missing targets"), &mo.missing);
            }
        }
        FlowNode::Expression(file) => {
            if let Some(ex) = flow.expressions.iter().find(|x| &x.file == file) {
                push_nodes(&mut detail.downstream, tr!("修改参数", "Target parameters"), ex.parameters.iter().cloned().map(FlowNode::Param).collect());
                push_tags(&mut detail.tags, tr!("模型中缺失目标", "Missing targets"), &ex.missing);
            }
        }
    }
    detail
}

// ---------------------------------------------------------------------- 矢量绘制（骨骼 / 弯曲笼 / 线框 / 命中区）

struct OverlayPaint {
    image: Option<Arc<RenderImage>>,
    frame_size: (f32, f32),
    rig: Option<Arc<RigGeometry>>,
    zoom: Zoom,
    show_skeleton: bool,
    show_warp: bool,
    show_mesh: bool,
    show_hit_areas: bool,
    selected: Option<Selection>,
    border_col: u32,
    accent_col: u32,
}

/// 分批绘制线段，确保单个 `PathBuilder` 顶点数绝不溢出 `u16` 索引。
fn stroke_segments(window: &mut Window, segments: &[(Point<Pixels>, Point<Pixels>)], width: f32, color: Rgba) {
    if segments.is_empty() {
        return;
    }
    for chunk in segments.chunks(MAX_PATH_SEGMENTS) {
        let mut pb = PathBuilder::stroke(px(width));
        for &(a, b) in chunk {
            pb.move_to(a);
            pb.line_to(b);
        }
        if let Ok(path) = pb.build() {
            window.paint_path(path, color);
        }
    }
}

/// 绘制实心圆点（八边形近似，简洁零分配开销）。
fn fill_dot(window: &mut Window, center: Point<Pixels>, r: f32, color: Rgba) {
    let mut pb = PathBuilder::fill();
    for k in 0..8 {
        let ang = std::f32::consts::TAU * (k as f32) / 8.0;
        let pt = point(center.x + px(ang.cos() * r), center.y + px(ang.sin() * r));
        if k == 0 {
            pb.move_to(pt);
        } else {
            pb.line_to(pt);
        }
    }
    pb.close();
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
}

/// 绘制锥形骨骼连杆（父枢轴 → 子枢轴，带方向宽头窄尾）。
fn paint_bone(window: &mut Window, a: Point<Pixels>, b: Point<Pixels>, selected: bool, accent_col: u32) {
    let dx = f32::from(b.x - a.x);
    let dy = f32::from(b.y - a.y);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 2.0 {
        return;
    }
    let ux = dx / len;
    let uy = dy / len;
    let nx = -uy;
    let ny = ux;
    let half_w = (len * 0.08).clamp(3.0, 7.0);
    let neck = (len * 0.18).min(14.0);
    let p1 = point(a.x + px(ux * neck + nx * half_w), a.y + px(uy * neck + ny * half_w));
    let p2 = point(a.x + px(ux * neck - nx * half_w), a.y + px(uy * neck - ny * half_w));
    let fill_col = if selected { rgba((accent_col << 8) | 0x55) } else { rgba(0xffb70338) };
    let stroke_col = if selected { rgba((accent_col << 8) | 0xf0) } else { rgba(0xffb703cc) };
    let mut pb = PathBuilder::fill();
    pb.move_to(a);
    pb.line_to(p1);
    pb.line_to(b);
    pb.line_to(p2);
    pb.close();
    if let Ok(path) = pb.build() {
        window.paint_path(path, fill_col);
    }
    let mut sp = PathBuilder::stroke(px(if selected { 1.8 } else { 1.1 }));
    sp.move_to(a);
    sp.line_to(p1);
    sp.line_to(b);
    sp.line_to(p2);
    sp.close();
    if let Ok(path) = sp.build() {
        window.paint_path(path, stroke_col);
    }
}

fn paint_warp(window: &mut Window, w: &RigWarp, to_screen: &impl Fn([f32; 2]) -> Point<Pixels>, selected: bool, accent_col: u32) {
    if !w.shown || w.rows == 0 || w.cols == 0 {
        return;
    }
    let gr = w.rows + 1;
    let gc = w.cols + 1;
    if w.points.len() < gr * gc {
        return;
    }
    let mut segs = Vec::with_capacity(gr * w.cols + gc * w.rows);
    for r in 0..gr {
        for c in 0..gc {
            let p = to_screen(w.points[r * gc + c]);
            if c + 1 < gc {
                segs.push((p, to_screen(w.points[r * gc + c + 1])));
            }
            if r + 1 < gr {
                segs.push((p, to_screen(w.points[(r + 1) * gc + c])));
            }
        }
    }
    let col = if selected { rgba((accent_col << 8) | 0xdd) } else { rgba(0x38bdf866) };
    stroke_segments(window, &segs, if selected { 1.5 } else { 0.9 }, col);
    if selected {
        for pt in &w.points[..gr * gc] {
            let s = to_screen(*pt);
            window.paint_quad(fill(Bounds::new(point(s.x - px(2.5), s.y - px(2.5)), size(px(5.), px(5.))), rgb(accent_col)));
        }
    }
}

fn paint_mesh_wire(window: &mut Window, m: &RigMesh, to_screen: &impl Fn([f32; 2]) -> Point<Pixels>, selected: bool, accent_col: u32) {
    if !m.shown || m.triangles.is_empty() {
        return;
    }
    let mut segs = Vec::with_capacity(m.triangles.len() * 3);
    for &[i0, i1, i2] in &m.triangles {
        let (Some(&a), Some(&b), Some(&c)) = (m.vertices.get(i0 as usize), m.vertices.get(i1 as usize), m.vertices.get(i2 as usize)) else {
            continue;
        };
        let (pa, pb, pc) = (to_screen(a), to_screen(b), to_screen(c));
        segs.push((pa, pb));
        segs.push((pb, pc));
        segs.push((pc, pa));
    }
    let col = if selected { rgba((accent_col << 8) | 0xcc) } else { rgba(0x34d39944) };
    stroke_segments(window, &segs, if selected { 1.1 } else { 0.6 }, col);
    if selected && let Some([x0, y0, x1, y1]) = m.bounds {
        let tl = to_screen([x0, y0]);
        let br = to_screen([x1, y1]);
        let r = Bounds::new(tl, size(br.x - tl.x, br.y - tl.y));
        window.paint_quad(outline(r, rgb(accent_col), BorderStyle::Solid));
    }
}

impl OverlayPaint {
    fn paint(self, bounds: Bounds<Pixels>, window: &mut Window) {
        let fit = fit_scale((f32::from(bounds.size.width), f32::from(bounds.size.height)), self.frame_size);
        let s = self.zoom.scale(fit);
        let (dx, dy) = self.zoom.offset();
        let (w, h) = (self.frame_size.0 * s, self.frame_size.1 * s);
        let c = bounds.center();
        let rect = Bounds::new(point(c.x + px(dx - w / 2.0), c.y + px(dy - h / 2.0)), size(px(w), px(h)));
        let to_screen = |p: [f32; 2]| point(rect.origin.x + px(p[0] * s), rect.origin.y + px(p[1] * s));
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            paint_checker(window, rect, false);
            if let Some(img) = self.image {
                let _ = window.paint_image(rect, Corners::default(), img, 0, false);
            }
            window.paint_quad(outline(rect, rgb(self.border_col), BorderStyle::Solid));
            let Some(rig) = &self.rig else { return };

            // 1. 命中区虚线框
            if self.show_hit_areas {
                for ha in &rig.hit_areas {
                    if let Some([x0, y0, x1, y1]) = ha.bounds {
                        let tl = to_screen([x0, y0]);
                        let br = to_screen([x1, y1]);
                        let mut pb = PathBuilder::stroke(px(1.5)).dash_array(&[px(6.), px(4.)]);
                        pb.move_to(tl);
                        pb.line_to(point(br.x, tl.y));
                        pb.line_to(br);
                        pb.line_to(point(tl.x, br.y));
                        pb.close();
                        if let Ok(path) = pb.build() {
                            window.paint_path(path, rgba(0xf472b6dd));
                        }
                    }
                }
            }

            // 2. 网格线框（全量开关或当前选中的网格/部件）
            let sel_mesh = match self.selected {
                Some(Selection::Mesh(i)) => Some(i),
                _ => None,
            };
            let sel_part = match self.selected {
                Some(Selection::Part(p)) => Some(p),
                _ => None,
            };
            if self.show_mesh {
                for m in &rig.meshes {
                    if sel_mesh != Some(m.index) {
                        paint_mesh_wire(window, m, &to_screen, false, self.accent_col);
                    }
                }
            }
            if let Some(pi) = sel_part {
                for m in rig.meshes.iter().filter(|m| m.part == Some(pi)) {
                    paint_mesh_wire(window, m, &to_screen, true, self.accent_col);
                }
            }
            if let Some(mi) = sel_mesh
                && let Some(m) = rig.meshes.get(mi)
            {
                paint_mesh_wire(window, m, &to_screen, true, self.accent_col);
            }

            // 3. 弯曲变形器控制网
            let sel_def = match self.selected {
                Some(Selection::Deformer(d)) => Some(d),
                Some(Selection::Mesh(mi)) => rig.meshes.get(mi).and_then(|m| m.deformer),
                _ => None,
            };
            if self.show_warp {
                for warp in &rig.warps {
                    let is_sel = sel_def == Some(warp.index) || sel_part.is_some() && warp.part == sel_part;
                    if is_sel || sel_def.is_none() {
                        paint_warp(window, warp, &to_screen, is_sel, self.accent_col);
                    }
                }
            } else if let Some(di) = sel_def
                && let Some(warp) = rig.warps.iter().find(|w| w.index == di)
            {
                paint_warp(window, warp, &to_screen, true, self.accent_col);
            }

            // 4. 旋转变形器骨骼（父→子锥形连杆 + 枢轴点 + 角度朝向短线）
            if self.show_skeleton || matches!(self.selected, Some(Selection::Deformer(_))) {
                let rot_map: HashMap<usize, &RigRotation> = rig.rotations.iter().map(|r| (r.index, r)).collect();
                let warp_parent: HashMap<usize, Option<usize>> = rig.warps.iter().map(|w| (w.index, w.parent)).collect();
                // 跳过中间 Warp 节点找到最近可见祖先 RotationDeformer。
                let nearest_rot_parent = |mut cur: Option<usize>| -> Option<&RigRotation> {
                    let mut steps = 0;
                    while let Some(p) = cur {
                        if steps > 64 {
                            break;
                        }
                        if let Some(&r) = rot_map.get(&p) {
                            if r.shown {
                                return Some(r);
                            }
                            cur = r.parent;
                        } else if let Some(&wp) = warp_parent.get(&p) {
                            cur = wp;
                        } else {
                            break;
                        }
                        steps += 1;
                    }
                    None
                };
                for r in &rig.rotations {
                    if !r.shown {
                        continue;
                    }
                    let is_sel = sel_def == Some(r.index) || sel_part.is_some() && r.part == sel_part;
                    if !self.show_skeleton && !is_sel {
                        continue;
                    }
                    let pos = to_screen(r.origin);
                    if let Some(parent) = nearest_rot_parent(r.parent) {
                        paint_bone(window, to_screen(parent.origin), pos, is_sel, self.accent_col);
                    }
                    // 角度朝向指示短线
                    let rad = (r.angle_deg - 90.0).to_radians();
                    let tip_pt = point(pos.x + px(rad.cos() * 14.0), pos.y + px(rad.sin() * 14.0));
                    let tick_col = if is_sel { rgba((self.accent_col << 8) | 0xff) } else { rgba(0xffd166dd) };
                    stroke_segments(window, &[(pos, tip_pt)], if is_sel { 2.0 } else { 1.3 }, tick_col);
                    fill_dot(window, pos, if is_sel { 5.0 } else { 3.5 }, tick_col);
                    fill_dot(window, pos, if is_sel { 2.2 } else { 1.5 }, rgba(0x111111ee));
                }
            }
        });
    }
}

// ---------------------------------------------------------------------- 坐标换算与视图渲染

fn pointer_to_model(s: &Live2dState, pos: Point<Pixels>) -> Option<(f32, f32)> {
    let b = s.stage.get();
    let f = s.frame.as_ref()?;
    let sz = (f.width as f32, f.height as f32);
    if f32::from(b.size.width) <= 0. || f32::from(b.size.height) <= 0. || sz.0 <= 0. || sz.1 <= 0. {
        return None;
    }
    let fit = fit_scale((f32::from(b.size.width), f32::from(b.size.height)), sz);
    let scale = s.zoom.scale(fit);
    let (dx, dy) = s.zoom.offset();
    let (w, h) = (sz.0 * scale, sz.1 * scale);
    let c = b.center();
    let mx = (f32::from(pos.x - c.x) - (dx - w / 2.0)) / scale;
    let my = (f32::from(pos.y - c.y) - (dy - h / 2.0)) / scale;
    (mx >= 0.0 && my >= 0.0 && mx < sz.0 && my < sz.1).then_some((mx, my))
}

fn muted(text: impl Into<SharedString>) -> Div {
    div().text_size(px(11.5)).text_color(rgb(secondary())).child(text.into())
}

#[derive(serde::Serialize)]
struct Live2dPatch {
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    params: std::collections::BTreeMap<String, f64>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    parts: std::collections::BTreeMap<String, f64>,
}

/// 序列化手动覆盖的参数与部件不透明度为 `"save_live2d"` 约定的 TOML 负载。
#[must_use]
pub fn build_live2d_patch(param_ids: &[String], part_ids: &[String], param_overrides: &HashMap<usize, f32>, part_overrides: &HashMap<usize, f32>) -> String {
    let params = param_overrides.iter().filter_map(|(&i, &v)| param_ids.get(i).map(|id| (id.clone(), f64::from(v)))).collect();
    let parts = part_overrides.iter().filter_map(|(&i, &v)| part_ids.get(i).map(|id| (id.clone(), f64::from(v)))).collect();
    let patch = Live2dPatch { params, parts };
    if patch.params.is_empty() && patch.parts.is_empty() {
        return String::new();
    }
    toml::to_string_pretty(&patch).unwrap_or_default()
}

fn canvas_pane<H: Live2dHost>(this: &H, s: &Live2dState, cx: &mut Context<H>) -> AnyElement {
    let frame_size = s.frame.as_ref().map_or((0., 0.), |f| (f.width as f32, f.height as f32));
    let fit = s.stage_fit();
    let pct = format!("{:.0}%", s.zoom.scale(fit) * 100.0);
    let dragging = this.live2d_dragging_pan();
    let cell = s.stage.clone();
    let paint = OverlayPaint {
        image: s.image.clone(),
        frame_size,
        rig: s.rig.clone(),
        zoom: s.zoom,
        show_skeleton: s.show_skeleton,
        show_warp: s.show_warp,
        show_mesh: s.show_mesh,
        show_hit_areas: s.show_hit_areas,
        selected: s.selected,
        border_col: border(),
        accent_col: accent(),
    };
    let overlay_chip = |id: &'static str, label: &'static str, on: bool, f: fn(&mut Live2dState)| {
        chip(id, label, on).h(px(22.)).px(px(7.)).text_size(px(11.5)).on_click(cx.listener(move |this, _, _, cx| {
            if let Some(l2d) = this.live2d_mut() {
                f(l2d);
            }
            cx.notify();
        }))
    };
    let valid_motions = s.bundle.as_ref().map_or(0, |b| b.motions.iter().filter(|(_, _, r)| r.is_ok()).count());
    let motion_label = s.active_motion.and_then(|mi| s.bundle.as_ref()?.motions.get(mi)).map(|(name, _, _)| name.clone());
    let mut top_tools = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(5.))
        .px(px(8.))
        .py(px(5.))
        .border_b_1()
        .border_color(rgb(border()))
        .bg(rgb(panel()))
        .child(overlay_chip("l2d-ov-skel", tr!("骨骼", "Skeleton"), s.show_skeleton, |x| x.show_skeleton = !x.show_skeleton))
        .child(overlay_chip("l2d-ov-warp", tr!("弯曲笼", "Warp"), s.show_warp, |x| x.show_warp = !x.show_warp))
        .child(overlay_chip("l2d-ov-mesh", tr!("网格线框", "Mesh"), s.show_mesh, |x| x.show_mesh = !x.show_mesh))
        .child(overlay_chip("l2d-ov-hit", tr!("命中区", "HitArea"), s.show_hit_areas, |x| x.show_hit_areas = !x.show_hit_areas));
    if valid_motions > 0 {
        top_tools = top_tools.child(div().w(px(1.)).h(px(14.)).mx(px(2.)).bg(rgb(border()))).child(
            button("l2d-tb-play", if s.motion_playing { tr!("暂停", "Pause") } else { tr!("播放", "Play") }, s.motion_playing, true)
                .h(px(22.))
                .px(px(8.))
                .text_size(px(11.5))
                .tooltip(tip(tr!("播放 / 暂停动作（空格键）", "Play / pause motion (Space)")))
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(l2d) = this.live2d_mut() {
                        l2d.toggle_play();
                    }
                    flush_render(this, cx);
                    cx.notify();
                })),
        );
        if valid_motions > 1 {
            top_tools = top_tools
                .child(chip("l2d-tb-prev", "‹", false).h(px(22.)).px(px(6.)).tooltip(tip(tr!("上一个动作", "Previous motion"))).on_click(cx.listener(
                    |this, _, _, cx| {
                        if let Some(l2d) = this.live2d_mut() {
                            l2d.step_motion(-1);
                        }
                        flush_render(this, cx);
                        cx.notify();
                    },
                )))
                .child(chip("l2d-tb-next", "›", false).h(px(22.)).px(px(6.)).tooltip(tip(tr!("下一个动作", "Next motion"))).on_click(cx.listener(
                    |this, _, _, cx| {
                        if let Some(l2d) = this.live2d_mut() {
                            l2d.step_motion(1);
                        }
                        flush_render(this, cx);
                        cx.notify();
                    },
                )));
        }
        let pill_text = motion_label.unwrap_or_else(|| tr!("驱动动作", "Motions").to_owned());
        top_tools = top_tools.child(
            div()
                .id("l2d-tb-mot")
                .max_w(px(180.))
                .px(px(6.))
                .h(px(22.))
                .rounded(px(4.))
                .flex()
                .items_center()
                .cursor_pointer()
                .hover(|st| st.bg(rgba(hover())))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .font_family(MONO_FONT)
                .text_size(px(11.))
                .text_color(rgb(if s.active_motion.is_some() { accent_text() } else { secondary() }))
                .tooltip(tip(tr!("转到“驱动”页签选择动作", "Open Drivers tab to choose motions")))
                .child(pill_text)
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(l2d) = this.live2d_mut() {
                        l2d.tab = Tab::Drivers;
                    }
                    cx.notify();
                })),
        );
    }
    let has_overrides = !s.param_overrides.is_empty() || !s.part_overrides.is_empty();
    let has_game = this.can_save_live2d();
    let mut top_tools = top_tools.child(div().flex_1());
    if has_game && has_overrides {
        top_tools = top_tools.child(
            button("l2d-save-params", tr!("保存参数到模型", "Save parameters to model"), true, true)
                .h(px(22.))
                .px(px(8.))
                .text_size(px(11.5))
                .tooltip(tip(tr!(
                    "将当前手动调整的参数与部件不透明度直接写回模型（写入工作目录）",
                    "Write current manual parameter and part overrides back to the model (into the work folder)"
                )))
                .on_click(cx.listener(|this, _, _, cx| this.save_live2d_overrides(cx))),
        );
    }
    let top_tools = top_tools.child(button("l2d-reset-pose", tr!("复位姿态", "Reset pose"), false, true).h(px(22.)).px(px(8.)).text_size(px(11.5)).on_click(
        cx.listener(|this, _, _, cx| {
            if let Some(l2d) = this.live2d_mut() {
                l2d.reset_pose();
            }
            flush_render(this, cx);
            cx.notify();
        }),
    ));
    let zoom_btn = |id: &'static str, label: &'static str, on: bool| chip(id, label, on).h(px(22.)).px(px(7.));
    let zoom_bar = div()
        .absolute()
        .top(px(6.))
        .right(px(6.))
        .flex()
        .items_center()
        .gap_1()
        .p(px(3.))
        .rounded(px(6.))
        .bg(rgba((panel() << 8) | 0xd8))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(zoom_btn("l2d-z-fit", tr!("适应", "Fit"), s.zoom.fit).on_click(cx.listener(|this, _, _, cx| {
            if let Some(l2d) = this.live2d_mut() {
                l2d.zoom.reset();
            }
            cx.notify();
        })))
        .child(zoom_btn("l2d-z-in", "＋", false).on_click(cx.listener(|this, _, _, cx| {
            if let Some(l2d) = this.live2d_mut() {
                let fit = l2d.stage_fit();
                l2d.zoom.zoom_by(1.25, fit);
            }
            cx.notify();
        })))
        .child(div().min_w(px(44.)).flex().justify_center().text_size(px(11.5)).text_color(rgb(secondary())).child(pct))
        .child(zoom_btn("l2d-z-out", "－", false).on_click(cx.listener(|this, _, _, cx| {
            if let Some(l2d) = this.live2d_mut() {
                let fit = l2d.stage_fit();
                l2d.zoom.zoom_by(1.0 / 1.25, fit);
            }
            cx.notify();
        })))
        .child(zoom_btn("l2d-z-1", "1:1", !s.zoom.fit && (s.zoom.zoom - 1.0).abs() < 0.005).on_click(cx.listener(|this, _, _, cx| {
            if let Some(l2d) = this.live2d_mut() {
                l2d.zoom.actual();
            }
            cx.notify();
        })));
    // 命中区文字标签浮层
    let mut hit_labels: Vec<AnyElement> = Vec::new();
    if s.show_hit_areas
        && let Some(rig) = &s.rig
    {
        let b = s.stage.get();
        let sc = s.zoom.scale(fit);
        let (dx, dy) = s.zoom.offset();
        let (w, h) = (frame_size.0 * sc, frame_size.1 * sc);
        let ox = f32::from(b.size.width) / 2.0 + dx - w / 2.0;
        let oy = f32::from(b.size.height) / 2.0 + dy - h / 2.0;
        for ha in &rig.hit_areas {
            if let Some([x0, y0, _, _]) = ha.bounds {
                let lx = ox + x0 * sc;
                let ly = oy + y0 * sc;
                if lx >= -40. && ly >= -20. && lx < f32::from(b.size.width) && ly < f32::from(b.size.height) {
                    hit_labels.push(
                        div()
                            .absolute()
                            .left(px(lx + 3.))
                            .top(px(ly + 3.))
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(px(3.))
                            .bg(rgba(0xf472b6cc))
                            .text_size(px(10.))
                            .text_color(rgb(0xffffff))
                            .child(ha.name.clone())
                            .into_any_element(),
                    );
                }
            }
        }
    }
    let pixel_badge = s.hover_pixel.map(|(x, y, [r, g, b, a])| {
        let swatch = (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
        div()
            .absolute()
            .left(px(6.))
            .bottom(px(6.))
            .px(px(7.))
            .py(px(3.))
            .rounded(px(5.))
            .bg(rgba((panel() << 8) | 0xd8))
            .border_1()
            .border_color(rgb(border()))
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(px(11.))
            .font_family(MONO_FONT)
            .text_color(rgb(secondary()))
            .child(div().size(px(11.)).rounded(px(2.)).border_1().border_color(rgb(border())).bg(rgb(swatch)))
            .child(format!("{x}, {y} · #{r:02X}{g:02X}{b:02X} · A {a}"))
    });
    let sel_badge = s.selected.and_then(|sel| {
        let b = s.bundle.as_ref()?;
        let label = match sel {
            Selection::Part(i) => format!("{}: {}", tr!("部件", "Part"), b.model.parts().ids.get(i)?),
            Selection::Deformer(i) => format!("{}: {}", tr!("变形器", "Deformer"), b.model.deformers().ids.get(i)?),
            Selection::Mesh(i) => format!("{}: {}", tr!("网格", "Mesh"), b.model.meshes().ids.get(i)?),
        };
        Some(
            div()
                .absolute()
                .right(px(6.))
                .bottom(px(6.))
                .max_w(px(320.))
                .px(px(7.))
                .py(px(3.))
                .rounded(px(5.))
                .bg(rgba((panel() << 8) | 0xd8))
                .border_1()
                .border_color(rgb(border()))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .font_family(MONO_FONT)
                .text_size(px(11.))
                .text_color(rgb(accent_text()))
                .child(label),
        )
    });
    let stage = div()
        .id("l2d-stage")
        .relative()
        .flex_1()
        .min_h_0()
        .m(px(8.))
        .rounded(px(6.))
        .bg(rgb(stage()))
        .overflow_hidden()
        .cursor(if dragging { CursorStyle::ClosedHand } else { CursorStyle::OpenHand })
        .child(
            canvas(
                move |b, window, _| {
                    cell.set(b);
                    crate::touch::no_pan(window, b);
                },
                move |b, (), window, _| paint.paint(b, window),
            )
            .size_full(),
        )
        .children(hit_labels)
        .child(zoom_bar)
        .children(pixel_badge)
        .children(sel_badge)
        .when_some(s.render_error.clone(), |d, e| {
            d.child(
                div()
                    .absolute()
                    .left(px(8.))
                    .top(px(8.))
                    .max_w(px(360.))
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(px(5.))
                    .bg(rgba(0x000000cc))
                    .text_size(px(11.5))
                    .text_color(rgb(danger()))
                    .child(e),
            )
        })
        .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
            let Some(l2d) = this.live2d_mut() else { return };
            let dy = f32::from(ev.delta.pixel_delta(px(20.)).y);
            if dy.abs() < 0.01 {
                return;
            }
            let fit = l2d.stage_fit();
            let c = l2d.stage.get().center();
            let rel = (f32::from(ev.position.x - c.x), f32::from(ev.position.y - c.y));
            l2d.zoom.zoom_at((dy / WHEEL_DIV).exp(), rel, fit);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
            let Some(l2d) = this.live2d_mut() else { return };
            let next = pointer_to_model(l2d, ev.position).and_then(|(mx, my)| {
                let (x, y) = (mx as u32, my as u32);
                l2d.frame.as_ref()?.pixel_rgba(x, y).map(|rgba| (x, y, rgba))
            });
            if l2d.hover_pixel != next {
                l2d.hover_pixel = next;
                cx.notify();
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                this.focus_live2d(window);
                let Some(l2d) = this.live2d_mut() else { return };
                if ev.click_count >= 2 {
                    l2d.zoom.toggle_fit_actual();
                    l2d.click_down = None;
                } else {
                    l2d.click_down = Some(ev.position);
                    this.start_live2d_pan(ev.position);
                }
                cx.notify();
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                let Some(l2d) = this.live2d_mut() else { return };
                if let Some(down) = l2d.click_down.take() {
                    let dx = f32::from(ev.position.x - down.x);
                    let dy = f32::from(ev.position.y - down.y);
                    if dx * dx + dy * dy <= 16.0
                        && let Some((mx, my)) = pointer_to_model(l2d, ev.position)
                        && let Some(rig) = l2d.rig.clone()
                        && let Some(mesh_idx) = pick_mesh(&rig, mx, my)
                    {
                        l2d.selected = Some(Selection::Mesh(mesh_idx));
                        if let Some(b) = &l2d.bundle
                            && let Some(mid) = b.model.meshes().ids.get(mesh_idx)
                        {
                            l2d.flow_selected = Some(FlowNode::Mesh(mid.clone()));
                        }
                        cx.notify();
                    }
                }
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.open_live2d_context_menu(ev.position, cx);
            }),
        );
    div().flex_1().min_w_0().h_full().flex().flex_col().child(top_tools).child(stage).into_any_element()
}

/// 页签 1：骨架树（部件 → 变形器 → 网格）+ 底部选中对象详情卡。
fn tab_skeleton<H: Live2dHost>(b: &Bundle, s: &Live2dState, cx: &mut Context<H>) -> AnyElement {
    let rows = s.skel_rows(&b.model);
    let rows_len = rows.len();
    let rows_for_list = rows.clone();
    let list = crate::scrollbar::list(
        "l2d-skel-list",
        rows_len,
        &s.skel_scroll,
        cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
            let Some(l2d) = this.live2d() else { return Vec::new() };
            range
                .filter_map(|ri| {
                    let row = rows_for_list.get(ri)?;
                    let sel = match (&row.kind, l2d.selected) {
                        (SkelRowKind::Part(i), Some(Selection::Part(j))) => i == &j,
                        (SkelRowKind::Deformer { index, .. }, Some(Selection::Deformer(j))) => index == &j,
                        (SkelRowKind::Mesh(i), Some(Selection::Mesh(j))) => i == &j,
                        _ => false,
                    };
                    let fg = if sel { on_accent() } else { text() };
                    let fg_sub = if sel { on_accent_muted() } else { secondary() };
                    let open = row.key.is_none_or(|k| !l2d.collapsed.contains(&k));
                    let caret: AnyElement = if row.expandable
                        && let Some(key) = row.key
                    {
                        div()
                            .id(("l2d-sk-fold", ri))
                            .flex_none()
                            .w(px(16.))
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .text_size(px(10.))
                            .text_color(rgb(fg_sub))
                            .child(if open { "▾" } else { "▸" })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(l2d) = this.live2d_mut() {
                                        if !l2d.collapsed.remove(&key) {
                                            l2d.collapsed.insert(key);
                                        }
                                        l2d.bump_skel();
                                    }
                                    cx.notify();
                                }),
                            )
                            .into_any_element()
                    } else {
                        div().flex_none().w(px(16.)).into_any_element()
                    };
                    let eye: AnyElement = match row.kind {
                        SkelRowKind::Part(pi) => {
                            let vis = l2d.parts.get(pi).copied().unwrap_or(1.0) > 0.001;
                            div()
                                .id(("l2d-sk-eye", pi))
                                .relative()
                                .flex_none()
                                .w(px(22.))
                                .h_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .child(crate::touch::no_pan_overlay())
                                .when(vis, |d| d.child(icon(ICON_EYE, 13., fg)))
                                .when(!vis, |d| d.text_size(px(10.)).text_color(rgb(fg_sub)).child("·"))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if let Some(l2d) = this.live2d_mut() {
                                            l2d.toggle_part_visibility(pi);
                                        }
                                        flush_render(this, cx);
                                        cx.notify();
                                    }),
                                )
                                .into_any_element()
                        }
                        _ => div().flex_none().w(px(22.)).into_any_element(),
                    };
                    let kind_tag = match row.kind {
                        SkelRowKind::Part(_) => ("P", if sel { on_accent_muted() } else { accent_text() }),
                        SkelRowKind::Unassigned => ("—", fg_sub),
                        SkelRowKind::Deformer { is_rotation: true, .. } => ("R", if sel { on_accent_muted() } else { warning() }),
                        SkelRowKind::Deformer { is_rotation: false, .. } => ("W", if sel { on_accent_muted() } else { success() }),
                        SkelRowKind::Mesh(_) => ("M", fg_sub),
                    };
                    let click_sel = match row.kind {
                        SkelRowKind::Part(i) => Some(Selection::Part(i)),
                        SkelRowKind::Deformer { index, .. } => Some(Selection::Deformer(index)),
                        SkelRowKind::Mesh(i) => Some(Selection::Mesh(i)),
                        SkelRowKind::Unassigned => None,
                    };
                    Some(
                        div()
                            .id(("l2d-sk-row", ri))
                            .w_full()
                            .h(px(TREE_ROW_H))
                            .pr(px(crate::scrollbar::GUTTER))
                            .flex()
                            .items_center()
                            .gap(px(3.))
                            .cursor_pointer()
                            .bg(rgb(if sel { selected() } else { panel() }))
                            .hover(move |st| if sel { st } else { st.bg(rgba(hover())) })
                            .child(eye)
                            .child(div().flex_none().w(px((row.depth.min(8) as f32) * 12.)))
                            .child(caret)
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(16.))
                                    .text_center()
                                    .font_family(MONO_FONT)
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(kind_tag.1))
                                    .child(kind_tag.0),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .font_family(MONO_FONT)
                                    .text_size(px(11.5))
                                    .text_color(rgb(fg))
                                    .child(row.label.clone()),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    if let Some(l2d) = this.live2d_mut()
                                        && let Some(sel) = click_sel
                                    {
                                        l2d.selected = toggle_selected(l2d.selected, sel);
                                    }
                                    cx.notify();
                                }),
                            )
                            .into_any_element(),
                    )
                })
                .collect()
        }),
    )
    .flex_1()
    .min_h_0();

    // 底部选中详情卡
    let detail_card = skeleton_detail_card(b, s, cx);
    let top_bar = div()
        .flex()
        .items_center()
        .gap(px(5.))
        .px(px(8.))
        .py(px(6.))
        .border_b_1()
        .border_color(rgb(border()))
        .child(div().flex_1().min_w_0().child(s.skel_search.clone()))
        .child(
            div()
                .id("l2d-sk-exp")
                .px(px(5.))
                .h(px(20.))
                .flex()
                .items_center()
                .rounded(px(4.))
                .cursor_pointer()
                .text_size(px(11.))
                .text_color(rgb(secondary()))
                .hover(|st| st.bg(rgb(control_hover())).text_color(rgb(text())))
                .tooltip(tip(tr!("全部展开", "Expand all")))
                .child("⊞")
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(l2d) = this.live2d_mut() {
                        l2d.collapsed.clear();
                        l2d.bump_skel();
                    }
                    cx.notify();
                })),
        )
        .child(
            div()
                .id("l2d-sk-col")
                .px(px(5.))
                .h(px(20.))
                .flex()
                .items_center()
                .rounded(px(4.))
                .cursor_pointer()
                .text_size(px(11.))
                .text_color(rgb(secondary()))
                .hover(|st| st.bg(rgb(control_hover())).text_color(rgb(text())))
                .tooltip(tip(tr!("全部折叠", "Collapse all")))
                .child("⊟")
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(l2d) = this.live2d_mut()
                        && let Some(b) = &l2d.bundle
                    {
                        l2d.collapsed.clear();
                        for i in 0..b.model.parts().ids.len() {
                            l2d.collapsed.insert(TreeKey::Part(i));
                        }
                        for i in 0..b.model.deformers().ids.len() {
                            l2d.collapsed.insert(TreeKey::Deformer(i));
                        }
                        l2d.collapsed.insert(TreeKey::Unassigned);
                        l2d.bump_skel();
                    }
                    cx.notify();
                })),
        );
    div().flex_1().min_h_0().flex().flex_col().child(top_bar).child(list).child(detail_card).into_any_element()
}

fn skeleton_detail_card<H: Live2dHost>(b: &Bundle, s: &Live2dState, cx: &mut Context<H>) -> AnyElement {
    let Some(sel) = s.selected else {
        return div()
            .flex_none()
            .px(px(8.))
            .py(px(8.))
            .border_t_1()
            .border_color(rgb(border()))
            .child(muted(tr!("点击画布或骨架树选中对象查看详情", "Click canvas or tree to inspect a node")))
            .into_any_element();
    };
    let mut lines: Vec<(String, String)> = Vec::new();
    let (title, jump): (String, Option<FlowNode>) = match sel {
        Selection::Part(i) => {
            let id = b.model.parts().ids.get(i).cloned().unwrap_or_default();
            let op = s.parts.get(i).copied().unwrap_or(1.0);
            lines.push((tr!("不透明度", "Opacity").to_owned(), format!("{:.0}%", op * 100.0)));
            let mc = b.model.meshes().part.iter().filter(|&&p| p == i as i32).count();
            let dc = b.model.deformers().part.iter().filter(|&&p| p == i as i32).count();
            lines.push((tr!("包含", "Contains").to_owned(), trf!("{dc} 变形器 · {mc} 网格", "{dc} deformers · {mc} meshes")));
            (trf!("部件 · {id}", "Part · {id}"), None)
        }
        Selection::Deformer(i) => {
            let id = b.model.deformers().ids.get(i).cloned().unwrap_or_default();
            if let Some(fd) = b.flow.deformers.iter().find(|x| x.id == id) {
                lines.push((tr!("类型", "Type").to_owned(), fd.kind.clone()));
                if let Some(p) = &fd.parent {
                    lines.push((tr!("父变形器", "Parent").to_owned(), p.clone()));
                }
                if !fd.parameters.is_empty() {
                    lines.push((tr!("直接参数", "Parameters").to_owned(), fd.parameters.join(", ")));
                }
            }
            if let Some(rig) = &s.rig {
                if let Some(r) = rig.rotations.iter().find(|r| r.index == i) {
                    lines.push((
                        tr!("枢轴与角度", "Pivot & angle").to_owned(),
                        format!("({:.1}, {:.1}) · {:.1}° · {:.2}×", r.origin[0], r.origin[1], r.angle_deg, r.scale[0]),
                    ));
                } else if let Some(w) = rig.warps.iter().find(|w| w.index == i) {
                    lines.push((tr!("控制网格", "Warp grid").to_owned(), format!("{} × {} ({} pts)", w.rows, w.cols, w.points.len())));
                }
            }
            (trf!("变形器 · {id}", "Deformer · {id}"), Some(FlowNode::Deformer(id)))
        }
        Selection::Mesh(i) => {
            let id = b.model.meshes().ids.get(i).cloned().unwrap_or_default();
            if let Some(fm) = b.flow.art_meshes.iter().find(|x| x.id == id) {
                lines.push((tr!("贴图号", "Texture").to_owned(), fm.texture.to_string()));
                if !fm.deformers.is_empty() {
                    lines.push((tr!("父变形器链", "Deformers").to_owned(), fm.deformers.join(" → ")));
                }
                if !fm.parameters.is_empty() {
                    lines.push((tr!("直接参数", "Parameters").to_owned(), fm.parameters.join(", ")));
                }
            }
            if let Some(rm) = s.rig.as_ref().and_then(|r| r.meshes.get(i)) {
                lines.push((
                    tr!("几何", "Geometry").to_owned(),
                    trf!("{} 顶点 · {} 三角 · 绘制序 {:.0}", "{} vertices · {} triangles · order {:.0}", rm.vertices.len(), rm.triangles.len(), rm.draw_order),
                ));
            }
            (trf!("网格 · {id}", "ArtMesh · {id}"), Some(FlowNode::Mesh(id)))
        }
    };
    let mut body =
        crate::scrollbar::area_with("l2d-skel-detail", &s.detail_scroll).flex().flex_col().gap(px(3.)).max_h(px(140.)).pr(px(crate::scrollbar::GUTTER));
    for (k, v) in lines {
        body = body.child(
            div()
                .flex()
                .items_start()
                .gap(px(6.))
                .text_size(px(11.))
                .child(div().flex_none().text_color(rgb(secondary())).child(k))
                .child(div().flex_1().min_w_0().font_family(MONO_FONT).text_color(rgb(text())).child(v)),
        );
    }
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(5.))
        .px(px(8.))
        .py(px(7.))
        .border_t_1()
        .border_color(rgb(border()))
        .bg(rgba(card_bg()))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(accent_text()))
                        .child(title),
                )
                .when_some(jump, |d, node| {
                    d.child(chip("l2d-sk-flow", tr!("查看信息流", "Inspect flow"), false).h(px(20.)).px(px(6.)).text_size(px(11.)).on_click(cx.listener(
                        move |this, _, _, cx| {
                            if let Some(l2d) = this.live2d_mut() {
                                l2d.inspect_flow(node.clone());
                            }
                            cx.notify();
                        },
                    )))
                }),
        )
        .child(body)
        .into_any_element()
}

/// 页签 2：参数滑块列表（按 `model3` 分组 + 未分组，支持实时拖动与双击还原默认值）。
fn tab_params<H: Live2dHost>(has_game: bool, b: &Bundle, s: &Live2dState, cx: &mut Context<H>) -> AnyElement {
    let rows = s.param_rows(&b.model);
    let rows_len = rows.len();
    let rows_for_list = rows.clone();
    let list = crate::scrollbar::list(
        "l2d-param-list",
        rows_len,
        &s.param_scroll,
        cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
            let Some(l2d) = this.live2d() else { return Vec::new() };
            let Some(b) = &l2d.bundle else { return Vec::new() };
            let ps = b.model.parameters();
            range
                .filter_map(|ri| match rows_for_list.get(ri)? {
                    ParamRow::Group { name, count } => Some(
                        div()
                            .id(("l2d-pg", ri))
                            .w_full()
                            .h(px(PARAM_ROW_H))
                            .px(px(8.))
                            .pr(px(crate::scrollbar::GUTTER))
                            .flex()
                            .items_end()
                            .pb(px(5.))
                            .border_b_1()
                            .border_color(rgb(border()))
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(accent_text()))
                                    .child(format!("{name} ({count})")),
                            )
                            .into_any_element(),
                    ),
                    ParamRow::Param { index } => {
                        let idx = *index;
                        let id = ps.ids.get(idx)?.clone();
                        let min = ps.min.get(idx).copied().unwrap_or(0.0);
                        let max = ps.max.get(idx).copied().unwrap_or(1.0);
                        let def = ps.default.get(idx).copied().unwrap_or(0.0);
                        let is_bs = ps.kind.get(idx).copied() == Some(1);
                        let cur = l2d.params.get(idx).copied().unwrap_or(def);
                        let overridden = l2d.param_overrides.contains_key(&idx);
                        let frac = param_frac(min, max, cur);
                        let def_frac = param_frac(min, max, def);
                        let tracks = l2d.param_tracks.clone();
                        let id_for_flow = id.clone();
                        Some(
                            div()
                                .id(("l2d-p", idx))
                                .w_full()
                                .h(px(PARAM_ROW_H))
                                .px(px(8.))
                                .pr(px(crate::scrollbar::GUTTER + 4.))
                                .flex()
                                .flex_col()
                                .justify_center()
                                .gap(px(3.))
                                .border_b_1()
                                .border_color(rgba(hover()))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.))
                                        .child(
                                            div()
                                                .id(("l2d-pid", idx))
                                                .flex_1()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .font_family(MONO_FONT)
                                                .text_size(px(11.))
                                                .text_color(rgb(text()))
                                                .cursor_pointer()
                                                .hover(|st| st.text_color(rgb(accent_text())))
                                                .tooltip(tip(trf!(
                                                    "{id} [{min:.2} .. {max:.2}]，默认 {def:.2}（点击查看信息流）",
                                                    "{id} [{min:.2} .. {max:.2}], default {def:.2} (click for flow)"
                                                )))
                                                .child(id)
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if let Some(l2d) = this.live2d_mut() {
                                                        l2d.inspect_flow(FlowNode::Param(id_for_flow.clone()));
                                                    }
                                                    cx.notify();
                                                })),
                                        )
                                        .when(is_bs, |d| {
                                            d.child(
                                                div()
                                                    .flex_none()
                                                    .px(px(4.))
                                                    .rounded(px(3.))
                                                    .bg(rgb(control()))
                                                    .text_size(px(9.5))
                                                    .text_color(rgb(accent_text()))
                                                    .child("BS"),
                                            )
                                        })
                                        .when(overridden, |d| {
                                            d.child(
                                                div()
                                                    .id(("l2d-pov", idx))
                                                    .flex_none()
                                                    .px(px(4.))
                                                    .rounded(px(3.))
                                                    .bg(rgb(accent()))
                                                    .text_size(px(9.5))
                                                    .text_color(rgb(on_accent()))
                                                    .tooltip(tip(tr!(
                                                        "手动覆盖中（播放动作时保持该值，双击滑块取消覆盖）",
                                                        "Manual override active (kept during motion; double-click slider to clear)"
                                                    )))
                                                    .child(tr!("改", "M")),
                                            )
                                        })
                                        .child(
                                            div()
                                                .flex_none()
                                                .font_family(MONO_FONT)
                                                .text_size(px(10.5))
                                                .text_color(rgb(if overridden || (cur - def).abs() > 1e-3 { accent_text() } else { secondary() }))
                                                .child(format!("{cur:.2}")),
                                        ),
                                )
                                .child(
                                    div()
                                        .id(("l2d-ptrack", idx))
                                        .relative()
                                        .w_full()
                                        .h(px(16.))
                                        .flex()
                                        .items_center()
                                        .cursor_pointer()
                                        .child(
                                            canvas(
                                                move |bounds, window, _| {
                                                    tracks.borrow_mut().insert(idx, bounds);
                                                    crate::touch::no_pan(window, bounds);
                                                },
                                                |_, (), _, _| {},
                                            )
                                            .absolute()
                                            .inset_0(),
                                        )
                                        .child(
                                            div()
                                                .relative()
                                                .w_full()
                                                .h(px(4.))
                                                .rounded(px(2.))
                                                .bg(rgb(control()))
                                                .child(div().h_full().w(relative(frac)).rounded(px(2.)).bg(rgb(accent())))
                                                // 默认值刻度线
                                                .child(div().absolute().left(relative(def_frac)).top(px(-2.)).w(px(1.5)).h(px(8.)).bg(rgb(secondary()))),
                                        )
                                        .child(
                                            div()
                                                .absolute()
                                                .left(relative(frac))
                                                .ml(px(-5.))
                                                .size(px(10.))
                                                .rounded(px(5.))
                                                .bg(rgb(text()))
                                                .border_2()
                                                .border_color(rgb(accent())),
                                        )
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                                cx.stop_propagation();
                                                if let Some(l2d) = this.live2d_mut() {
                                                    if ev.click_count >= 2 {
                                                        l2d.clear_param_override(idx);
                                                    } else {
                                                        l2d.drag_param(idx, ev.position.x);
                                                        this.start_live2d_param_drag(idx);
                                                    }
                                                }
                                                flush_render(this, cx);
                                                cx.notify();
                                            }),
                                        ),
                                )
                                .into_any_element(),
                        )
                    }
                })
                .collect()
        }),
    )
    .flex_1()
    .min_h_0();

    let can_save = has_game && (!s.param_overrides.is_empty() || !s.part_overrides.is_empty());
    let bar = div()
        .flex()
        .items_center()
        .gap(px(6.))
        .px(px(8.))
        .py(px(6.))
        .border_b_1()
        .border_color(rgb(border()))
        .child(div().flex_1().min_w_0().child(s.param_search.clone()))
        .when(can_save, |d| {
            d.child(
                button("l2d-param-save", tr!("保存参数", "Save"), true, true)
                    .h(px(22.))
                    .px(px(7.))
                    .text_size(px(11.))
                    .on_click(cx.listener(|this, _, _, cx| this.save_live2d_overrides(cx))),
            )
        })
        .child(button("l2d-param-reset", tr!("全部还原", "Reset all"), false, true).h(px(22.)).px(px(7.)).text_size(px(11.)).on_click(cx.listener(
            |this, _, _, cx| {
                if let Some(l2d) = this.live2d_mut() {
                    l2d.reset_pose();
                }
                flush_render(this, cx);
                cx.notify();
            },
        )));
    div().flex_1().min_h_0().flex().flex_col().child(bar).child(list).into_any_element()
}

/// 页签 3：交互式信息流双向浏览器（上游驱动来源 ↔ 下游影响目标，点击跳转）。
fn tab_flow<H: Live2dHost>(b: &Bundle, s: &Live2dState, cx: &mut Context<H>) -> AnyElement {
    let nodes = s.flow_nodes(&b.flow);
    let nodes_len = nodes.len();
    let nodes_for_list = nodes.clone();
    let list = crate::scrollbar::list(
        "l2d-flow-list",
        nodes_len,
        &s.flow_scroll,
        cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
            let Some(l2d) = this.live2d() else { return Vec::new() };
            range
                .filter_map(|ri| {
                    let node = nodes_for_list.get(ri)?.clone();
                    let sel = l2d.flow_selected.as_ref() == Some(&node);
                    let fg = if sel { on_accent() } else { text() };
                    let fg_sub = if sel { on_accent_muted() } else { secondary() };
                    Some(
                        div()
                            .id(("l2d-fn", ri))
                            .w_full()
                            .h(px(TREE_ROW_H))
                            .px(px(8.))
                            .pr(px(crate::scrollbar::GUTTER))
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .cursor_pointer()
                            .bg(rgb(if sel { selected() } else { panel() }))
                            .hover(move |st| if sel { st } else { st.bg(rgba(hover())) })
                            .child(
                                div()
                                    .flex_none()
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(if sel { rgba(0xffffff22) } else { rgb(control()) })
                                    .text_size(px(10.))
                                    .text_color(rgb(fg_sub))
                                    .child(node.badge()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .font_family(MONO_FONT)
                                    .text_size(px(11.5))
                                    .text_color(rgb(fg))
                                    .child(node.id().to_owned()),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    if let Some(l2d) = this.live2d_mut() {
                                        if l2d.flow_selected.as_ref() == Some(&node) {
                                            l2d.flow_selected = None;
                                        } else {
                                            l2d.inspect_flow(node.clone());
                                        }
                                    }
                                    cx.notify();
                                }),
                            )
                            .into_any_element(),
                    )
                })
                .collect()
        }),
    )
    .h(px(210.))
    .flex_none();

    let fchip = |id: &'static str, label: &'static str, f: FlowFilter| {
        chip(id, label, s.flow_filter == f).h(px(20.)).px(px(6.)).text_size(px(10.5)).on_click(cx.listener(move |this, _, _, cx| {
            if let Some(l2d) = this.live2d_mut() {
                l2d.flow_filter = f;
                l2d.bump_flow();
            }
            cx.notify();
        }))
    };
    let filters = div().flex().flex_col().gap(px(5.)).px(px(8.)).py(px(6.)).border_b_1().border_color(rgb(border())).child(s.flow_search.clone()).child(
        div()
            .flex()
            .flex_wrap()
            .gap(px(4.))
            .child(fchip("ff-all", tr!("全部", "All"), FlowFilter::All))
            .child(fchip("ff-p", tr!("参数", "Param"), FlowFilter::Param))
            .child(fchip("ff-d", tr!("变形器", "Deformer"), FlowFilter::Deformer))
            .child(fchip("ff-m", tr!("网格", "Mesh"), FlowFilter::Mesh))
            .child(fchip("ff-ph", tr!("物理", "Physics"), FlowFilter::Physics))
            .child(fchip("ff-mo", tr!("动作", "Motion"), FlowFilter::Motion))
            .child(fchip("ff-ex", tr!("表情", "Expr"), FlowFilter::Expression)),
    );

    let mut detail_area = crate::scrollbar::area_with("l2d-flow-detail", &s.flow_detail_scroll)
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .gap(px(8.))
        .p(px(8.))
        .pr(px(crate::scrollbar::GUTTER + 4.));
    if let Some(node) = &s.flow_selected {
        let info = describe_flow_node(&b.flow, node);
        detail_area = detail_area.child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().font_family(MONO_FONT).text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(accent_text())).child(info.title))
                .child(muted(info.subtitle)),
        );
        let section = |heading: &'static str, groups: Vec<(String, Vec<FlowNode>)>, prefix: usize, cx: &mut Context<H>| {
            let mut box_el = div().flex().flex_col().gap(px(5.)).p(px(7.)).rounded(px(6.)).bg(rgba(card_bg())).border_1().border_color(rgb(border()));
            box_el = box_el.child(div().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(text())).child(heading));
            if groups.is_empty() {
                box_el = box_el.child(muted(tr!("无", "None")));
            }
            for (gi, (label, targets)) in groups.into_iter().enumerate() {
                let mut chips = div().flex().flex_wrap().gap(px(4.));
                for (ti, target) in targets.into_iter().enumerate() {
                    let cid = prefix * 100_000 + gi * 1000 + ti;
                    let text_lbl = format!("{} · {}", target.badge(), target.id());
                    chips = chips.child(chip(("l2d-fj", cid), text_lbl, false).h(px(20.)).px(px(6.)).text_size(px(10.5)).on_click(cx.listener(
                        move |this, _, _, cx| {
                            if let Some(l2d) = this.live2d_mut() {
                                l2d.inspect_flow(target.clone());
                            }
                            cx.notify();
                        },
                    )));
                }
                box_el = box_el.child(div().flex().flex_col().gap(px(3.)).child(muted(label)).child(chips));
            }
            box_el
        };
        detail_area = detail_area.child(section(tr!("上游驱动来源", "Upstream drivers"), info.upstream, 1, cx)).child(section(
            tr!("下游影响目标", "Downstream targets"),
            info.downstream,
            2,
            cx,
        ));
        for (label, vals) in info.tags {
            detail_area = detail_area.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .px(px(6.))
                    .py(px(4.))
                    .rounded(px(5.))
                    .bg(rgba(card_bg()))
                    .child(muted(label))
                    .child(div().font_family(MONO_FONT).text_size(px(11.)).text_color(rgb(text())).child(vals.join(", "))),
            );
        }
    } else {
        detail_area = detail_area.child(muted(tr!("选择上方任意节点查看上游与下游影响", "Select a node above to inspect its flow")));
    }
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(filters)
        .child(div().border_b_1().border_color(rgb(border())).child(list))
        .child(detail_area)
        .into_any_element()
}

/// 页签 4：驱动（表情、动作播放、物理组、姿势互斥组）。
fn tab_drivers<H: Live2dHost>(b: &Bundle, s: &Live2dState, cx: &mut Context<H>) -> AnyElement {
    let mut area = crate::scrollbar::area_with("l2d-drivers", &s.drivers_scroll)
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .gap(px(10.))
        .p(px(8.))
        .pr(px(crate::scrollbar::GUTTER + 4.));

    // 1. 表情（exp3）
    let mut expr_box = div().flex().flex_col().gap(px(6.)).p(px(8.)).rounded(px(6.)).bg(rgba(card_bg())).border_1().border_color(rgb(border()));
    expr_box = expr_box.child(
        div().flex().items_center().gap(px(6.)).child(div().flex_1().child(caption(trf!("表情（{}）", "Expressions ({})", b.expressions.len())))).when(
            s.active_expr.is_some(),
            |d| {
                d.child(chip("l2d-expr-clr", tr!("清除表情", "Clear"), false).h(px(20.)).px(px(6.)).text_size(px(11.)).on_click(cx.listener(
                    |this, _, _, cx| {
                        if let Some(l2d) = this.live2d_mut() {
                            l2d.clear_expression();
                        }
                        flush_render(this, cx);
                        cx.notify();
                    },
                )))
            },
        ),
    );
    if b.expressions.is_empty() {
        expr_box = expr_box.child(muted(tr!("此模型没有定义表情（exp3）", "No expressions defined in this model")));
    } else {
        let mut wrap = div().flex().flex_wrap().gap(px(4.));
        for (i, (name, _, res)) in b.expressions.iter().enumerate() {
            let on = s.active_expr == Some(i);
            let label = if res.is_ok() { name.clone() } else { format!("{name} !") };
            wrap = wrap.child(chip(("l2d-ex", i), label, on).h(px(22.)).px(px(7.)).text_size(px(11.5)).on_click(cx.listener(move |this, _, _, cx| {
                if let Some(l2d) = this.live2d_mut() {
                    l2d.apply_expression(i);
                }
                flush_render(this, cx);
                cx.notify();
            })));
        }
        expr_box = expr_box.child(wrap);
    }
    area = area.child(expr_box);

    // 2. 动作（motion3）
    let mut mot_box = div().flex().flex_col().gap(px(6.)).p(px(8.)).rounded(px(6.)).bg(rgba(card_bg())).border_1().border_color(rgb(border()));
    mot_box = mot_box.child(caption(trf!("动作（{}）", "Motions ({})", b.motions.len())));
    if let Some(mi) = s.active_motion
        && let Some((mname, _, Ok(motion))) = b.motions.get(mi)
    {
        let dur = motion.duration.max(1e-4);
        let frac = (s.motion_time / dur).clamp(0.0, 1.0);
        let cell = s.seek_track.clone();
        mot_box = mot_box.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .p(px(6.))
                .rounded(px(5.))
                .bg(rgb(panel()))
                .border_1()
                .border_color(rgb(border()))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(5.))
                        .child(
                            button("l2d-m-play", if s.motion_playing { tr!("暂停", "Pause") } else { tr!("播放", "Play") }, true, true)
                                .h(px(22.))
                                .px(px(8.))
                                .text_size(px(11.5))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(l2d) = this.live2d_mut() {
                                        l2d.toggle_play();
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(chip("l2d-m-loop", tr!("循环", "Loop"), s.motion_loop).h(px(22.)).px(px(7.)).text_size(px(11.5)).on_click(cx.listener(
                            |this, _, _, cx| {
                                if let Some(l2d) = this.live2d_mut() {
                                    l2d.motion_loop = !l2d.motion_loop;
                                }
                                cx.notify();
                            },
                        )))
                        .child(muted(format!("{:.2} / {:.2} s · {:.0} fps", s.motion_time, motion.duration, motion.fps))),
                )
                .child(div().font_family(MONO_FONT).text_size(px(10.5)).text_color(rgb(secondary())).child(mname.clone()))
                .child(
                    div()
                        .id("l2d-m-seek")
                        .relative()
                        .w_full()
                        .h(px(18.))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .child(
                            canvas(
                                move |bounds, window, _| {
                                    cell.set(bounds);
                                    crate::touch::no_pan(window, bounds);
                                },
                                |_, (), _, _| {},
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(4.))
                                .rounded(px(2.))
                                .bg(rgb(control()))
                                .child(div().h_full().w(relative(frac)).rounded(px(2.)).bg(rgb(accent()))),
                        )
                        .child(
                            div()
                                .absolute()
                                .left(relative(frac))
                                .ml(px(-5.))
                                .size(px(10.))
                                .rounded(px(5.))
                                .bg(rgb(text()))
                                .border_2()
                                .border_color(rgb(accent())),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if let Some(l2d) = this.live2d_mut() {
                                    l2d.seek_motion_at(ev.position.x);
                                }
                                this.start_live2d_seek();
                                flush_render(this, cx);
                                cx.notify();
                            }),
                        ),
                ),
        );
    }
    if b.motions.is_empty() {
        mot_box = mot_box.child(muted(tr!("此模型没有定义动作（motion3）", "No motions defined in this model")));
    } else {
        let mut list = div().flex().flex_col().gap(px(2.));
        for (i, (name, _, res)) in b.motions.iter().enumerate() {
            let on = s.active_motion == Some(i);
            let meta = match res {
                Ok(m) => format!("{:.2}s · {:.0}fps", m.duration, m.fps),
                Err(_) => tr!("错误", "Error").to_owned(),
            };
            list = list.child(
                div()
                    .id(("l2d-mo", i))
                    .h(px(24.))
                    .px(px(6.))
                    .rounded(px(4.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .bg(if on { rgb(selected()).into() } else { gpui::transparent_black() })
                    .hover(move |st| if on { st } else { st.bg(rgba(hover())) })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .font_family(MONO_FONT)
                            .text_size(px(11.5))
                            .text_color(rgb(if on { on_accent() } else { text() }))
                            .child(name.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(MONO_FONT)
                            .text_size(px(10.5))
                            .text_color(rgb(if on { on_accent_muted() } else { secondary() }))
                            .child(meta),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(l2d) = this.live2d_mut() {
                            l2d.select_motion(i);
                        }
                        flush_render(this, cx);
                        cx.notify();
                    })),
            );
        }
        mot_box = mot_box.child(list);
    }
    area = area.child(mot_box);

    // 3. 物理（physics3）
    let mut phy_box = div().flex().flex_col().gap(px(5.)).p(px(8.)).rounded(px(6.)).bg(rgba(card_bg())).border_1().border_color(rgb(border()));
    phy_box = phy_box.child(caption(trf!("物理组（{}）", "Physics ({})", b.flow.physics.len())));
    if b.flow.physics.is_empty() {
        phy_box = phy_box.child(muted(tr!("无物理配置", "No physics settings")));
    } else {
        for (i, ph) in b.flow.physics.iter().enumerate() {
            let pid = ph.id.clone();
            let line = format!("{} → {}", ph.inputs.join(", "), ph.outputs.join(", "));
            phy_box = phy_box.child(
                div()
                    .id(("l2d-ph", i))
                    .px(px(6.))
                    .py(px(4.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(|st| st.bg(rgba(hover())))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().font_family(MONO_FONT).text_size(px(11.5)).text_color(rgb(accent_text())).child(ph.id.clone()))
                    .child(div().font_family(MONO_FONT).text_size(px(10.5)).text_color(rgb(secondary())).child(line))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(l2d) = this.live2d_mut() {
                            l2d.inspect_flow(FlowNode::Physics(pid.clone()));
                        }
                        cx.notify();
                    })),
            );
        }
    }
    area = area.child(phy_box);

    // 4. 姿势互斥组（pose3）
    let mut pose_box = div().flex().flex_col().gap(px(6.)).p(px(8.)).rounded(px(6.)).bg(rgba(card_bg())).border_1().border_color(rgb(border()));
    pose_box = pose_box.child(caption(trf!("姿势互斥组（{}）", "Pose groups ({})", b.model.pose_groups.len())));
    if b.model.pose_groups.is_empty() {
        pose_box = pose_box.child(muted(tr!("无姿势互斥组", "No pose groups")));
    } else {
        let part_ids = &b.model.parts().ids;
        for (gi, grp) in b.model.pose_groups.iter().enumerate() {
            let mut row = div().flex().flex_wrap().items_center().gap(px(4.)).child(muted(trf!("组 {}", "Group {}", gi + 1)));
            for (ci, (id, _)) in grp.iter().enumerate() {
                let on = part_ids.iter().position(|x| x == id).and_then(|pi| s.parts.get(pi)).is_some_and(|&v| v > 0.001);
                row = row.child(chip(("l2d-pose", gi * 100 + ci), id.clone(), on).h(px(20.)).px(px(6.)).text_size(px(10.5)).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(l2d) = this.live2d_mut() {
                            l2d.activate_pose_part(gi, ci);
                        }
                        flush_render(this, cx);
                        cx.notify();
                    },
                )));
            }
            pose_box = pose_box.child(row);
        }
    }
    area = area.child(pose_box);
    area.into_any_element()
}

/// 右侧可调宽、可折叠 4 页签分析面板。
fn side_panel<H: Live2dHost>(this: &H, b: &Bundle, s: &Live2dState, cx: &mut Context<H>) -> AnyElement {
    let st = crate::theme::studio();
    if !this.live2d_panel() {
        let weak = cx.entity().downgrade();
        return vnab_studio::render_dock_collapsed_rail(
            "l2d-panel-show",
            "Live2D",
            tr!("展开 Live2D 分析面板", "Open Live2D inspector panel"),
            st,
            move |_, _, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.set_live2d_panel(true);
                    cx.notify();
                });
            },
        );
    }
    let width = this.live2d_panel_w().clamp(PANEL_W.0, PANEL_W.1);
    let active = match s.tab {
        Tab::Skeleton => 0,
        Tab::Params => 1,
        Tab::Flow => 2,
        Tab::Drivers => 3,
        Tab::Meta => 4,
    };
    let tabs = vec![
        vnab_studio::DockTab::new("l2d-tab-skel", tr!("骨骼", "Skeleton")),
        vnab_studio::DockTab::new("l2d-tab-params", tr!("参数", "Params")),
        vnab_studio::DockTab::new("l2d-tab-flow", tr!("流向", "Flow")),
        vnab_studio::DockTab::new("l2d-tab-drivers", tr!("驱动", "Drivers")),
        vnab_studio::DockTab::new("l2d-tab-meta", tr!("元数据", "Meta")),
    ];
    let group = vnab_studio::DockGroup::new("l2d-dock", tabs, active, false);
    let hide_btn = div()
        .id("l2d-panel-hide")
        .flex_none()
        .px(px(5.))
        .py(px(1.))
        .rounded(px(3.))
        .cursor_pointer()
        .text_size(px(11.5))
        .text_color(rgb(secondary()))
        .hover(|el| el.bg(rgba(hover())).text_color(rgb(text())))
        .child("»")
        .tooltip(tip(tr!("收起 Live2D 面板", "Hide Live2D panel")))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|this, _, _, cx| {
            this.set_live2d_panel(false);
            cx.notify();
        }))
        .into_any_element();
    let weak_tab = cx.entity().downgrade();
    let header = vnab_studio::render_dock_group_header(
        &group,
        st,
        Some(hide_btn),
        move |idx, _, cx| {
            let _ = weak_tab.update(cx, |this, cx| {
                if let Some(l2d) = this.live2d_mut() {
                    l2d.tab = match idx {
                        0 => Tab::Skeleton,
                        1 => Tab::Params,
                        2 => Tab::Flow,
                        3 => Tab::Drivers,
                        _ => Tab::Meta,
                    };
                }
                cx.notify();
            });
        },
        None,
    );
    let has_game = this.can_save_live2d();
    let body = match s.tab {
        Tab::Skeleton => tab_skeleton(b, s, cx),
        Tab::Params => tab_params(has_game, b, s, cx),
        Tab::Flow => tab_flow(b, s, cx),
        Tab::Drivers => tab_drivers(b, s, cx),
        Tab::Meta => this.live2d_meta_panel(b, cx),
    };
    let handle = div()
        .id("l2d-panel-resize")
        .absolute()
        .left(px(-3.))
        .top_0()
        .bottom_0()
        .w(px(6.))
        .cursor(CursorStyle::ResizeLeftRight)
        .child(crate::touch::no_pan_overlay())
        .tooltip(tip(tr!("拖动调宽，双击还原", "Drag to resize; double-click to restore")))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                if ev.click_count >= 2 {
                    this.set_live2d_panel_w(PANEL_W.2);
                    this.finish_live2d_resize();
                } else {
                    this.start_live2d_panel_resize(f32::from(ev.position.x), width);
                }
                cx.notify();
            }),
        );
    vnab_studio::render_dock_shell("l2d-studio-dock", width, st)
        .relative()
        .child(header)
        .child(div().flex_1().min_h_0().w_full().flex().flex_col().child(body))
        .child(handle)
        .into_any_element()
}

/// Live2D 预览与骨架分析页面入口。
pub fn view<H: Live2dHost>(this: &H, _window: &mut Window, cx: &mut Context<H>) -> AnyElement {
    let Some(s) = this.live2d() else {
        return div().p_4().text_color(rgb(secondary())).child(tr!("正在加载 Live2D 模型…", "Loading Live2D model…")).into_any_element();
    };
    if let Some(err) = &s.error {
        return div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .p_4()
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(danger()))
                    .child(tr!("Live2D 模型读取失败", "Failed to load Live2D model")),
            )
            .child(div().max_w(px(560.)).text_size(px(12.)).text_color(rgb(secondary())).child(err.clone()))
            .into_any_element();
    }
    let Some(b) = &s.bundle else { return div().into_any_element() };
    div().size_full().flex().flex_row().child(canvas_pane(this, s, cx)).child(side_panel(this, b, s, cx)).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{FlowFilter, FlowNode, RigGeometry, RigMesh, build_flow_nodes, describe_flow_node, param_frac, pick_mesh, step_motion_time, value_from_frac};
    use vnab_model::live2d::flow::{ArtMesh as FlowMesh, Deformer as FlowDef, Driver, Flow, Parameter as FlowParam, Physics};

    fn sample_rig() -> RigGeometry {
        RigGeometry {
            width: 100,
            height: 100,
            rotations: Vec::new(),
            warps: Vec::new(),
            meshes: vec![
                RigMesh {
                    index: 0,
                    id: "Back".into(),
                    part: Some(0),
                    deformer: None,
                    shown: true,
                    opacity: 1.0,
                    draw_order: 100.0,
                    vertices: vec![[0.0, 0.0], [50.0, 0.0], [50.0, 50.0], [0.0, 50.0]],
                    triangles: vec![[0, 1, 2], [0, 2, 3]],
                    bounds: Some([0.0, 0.0, 50.0, 50.0]),
                },
                RigMesh {
                    index: 1,
                    id: "Front".into(),
                    part: Some(0),
                    deformer: None,
                    shown: true,
                    opacity: 1.0,
                    draw_order: 500.0,
                    vertices: vec![[10.0, 10.0], [40.0, 10.0], [25.0, 40.0]],
                    triangles: vec![[0, 1, 2]],
                    bounds: Some([10.0, 10.0, 40.0, 40.0]),
                },
                RigMesh {
                    index: 2,
                    id: "Hidden".into(),
                    part: Some(0),
                    deformer: None,
                    shown: false,
                    opacity: 0.0,
                    draw_order: 999.0,
                    vertices: vec![[0.0, 0.0], [60.0, 0.0], [30.0, 60.0]],
                    triangles: vec![[0, 1, 2]],
                    bounds: Some([0.0, 0.0, 60.0, 60.0]),
                },
            ],
            hit_areas: Vec::new(),
        }
    }

    #[test]
    fn barycentric_picking_respects_draw_order_and_visibility() {
        let rig = sample_rig();
        // 重叠区域优先命中 draw_order 更高的 Front（忽略隐藏的 Hidden）。
        assert_eq!(pick_mesh(&rig, 25.0, 20.0), Some(1));
        // 仅 Back 覆盖的区域命中 Back。
        assert_eq!(pick_mesh(&rig, 5.0, 5.0), Some(0));
        // 外部空白区域不命中。
        assert_eq!(pick_mesh(&rig, 80.0, 80.0), None);
    }

    #[test]
    fn parameter_mapping_and_motion_stepping() {
        assert!((param_frac(-30.0, 30.0, 0.0) - 0.5).abs() < 1e-6);
        assert!((value_from_frac(-30.0, 30.0, 0.75) - 15.0).abs() < 1e-6);
        assert!((value_from_frac(0.0, 1.0, 2.0) - 1.0).abs() < 1e-6);
        // 循环播放回绕，单次播放停在终点。
        let (t1, play1) = step_motion_time(0.9, 0.2, 1.0, true);
        assert!(play1 && (t1 - 0.1).abs() < 1e-5);
        let (t2, play2) = step_motion_time(0.9, 0.2, 1.0, false);
        assert!(!play2 && (t2 - 1.0).abs() < 1e-5);
    }

    #[test]
    fn flow_filter_and_bidirectional_lookup() {
        let flow = Flow {
            parameters: vec![FlowParam {
                id: "ParamAngleX".into(),
                min: -30.0,
                default: 0.0,
                max: 30.0,
                deformers: vec!["RotHead".into()],
                art_meshes_through: vec!["MeshFace".into()],
                physics_in: vec!["PhysHair".into()],
                motions: vec!["idle.motion3.json".into()],
                ..FlowParam::default()
            }],
            deformers: vec![FlowDef {
                id: "RotHead".into(),
                kind: "Rotation".into(),
                parameters: vec!["ParamAngleX".into()],
                art_meshes: vec!["MeshFace".into()],
                ..FlowDef::default()
            }],
            art_meshes: vec![FlowMesh {
                id: "MeshFace".into(),
                deformers: vec!["RotHead".into()],
                parameters_through: vec!["ParamAngleX".into()],
                texture: 0,
                ..FlowMesh::default()
            }],
            physics: vec![Physics { id: "PhysHair".into(), inputs: vec!["ParamAngleX".into()], outputs: vec!["ParamHairFront".into()] }],
            motions: vec![Driver { file: "idle.motion3.json".into(), parameters: vec!["ParamAngleX".into()], ..Driver::default() }],
            ..Flow::default()
        };
        assert_eq!(build_flow_nodes(&flow, FlowFilter::All, "head"), vec![FlowNode::Deformer("RotHead".into())]);
        let d = describe_flow_node(&flow, &FlowNode::Param("ParamAngleX".into()));
        assert!(d.upstream.iter().any(|(_, v)| v.contains(&FlowNode::Motion("idle.motion3.json".into()))));
        assert!(d.downstream.iter().any(|(_, v)| v.contains(&FlowNode::Deformer("RotHead".into()))));
        assert!(d.downstream.iter().any(|(_, v)| v.contains(&FlowNode::Physics("PhysHair".into()))));
    }

    #[test]
    fn overrides_and_reclick_toggle_selection() {
        use super::{Selection, apply_overrides, toggle_selected};
        use std::collections::HashMap;

        // 点击选中，再点击取消选中。
        assert_eq!(toggle_selected(None, Selection::Mesh(2)), Some(Selection::Mesh(2)));
        assert_eq!(toggle_selected(Some(Selection::Mesh(2)), Selection::Mesh(2)), None);
        assert_eq!(toggle_selected(Some(Selection::Mesh(2)), Selection::Part(1)), Some(Selection::Part(1)));

        // 手动参数与部件覆盖叠写到动作/默认姿态上，越界下标安全忽略。
        let mut params = vec![0.1, 0.2, 0.3];
        let mut parts = vec![1.0, 1.0];
        let mut po = HashMap::new();
        po.insert(1, 0.9);
        po.insert(99, 5.0);
        let mut part_o = HashMap::new();
        part_o.insert(0, 0.0);
        part_o.insert(99, 0.0);
        apply_overrides(&mut params, &mut parts, &po, &part_o);
        assert_eq!(params, vec![0.1, 0.9, 0.3]);
        assert_eq!(parts, vec![0.0, 1.0]);

        let patch = super::build_live2d_patch(&["ParamA".into(), "ParamAngleX".into()], &["PartBody".into(), "PartHead".into()], &po, &part_o);
        let parsed: toml::Table = toml::from_str(&patch).expect("valid TOML");
        let p_tbl = parsed["params"].as_table().expect("params table");
        assert!((p_tbl["ParamAngleX"].as_float().expect("float") - 0.9).abs() < 1e-4);
        assert_eq!(p_tbl.len(), 1);
        let part_tbl = parsed["parts"].as_table().expect("parts table");
        assert!((part_tbl["PartBody"].as_float().expect("float") - 0.0).abs() < 1e-4);
        assert_eq!(part_tbl.len(), 1);
    }
}
