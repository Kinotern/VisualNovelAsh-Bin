//! 分层图（[`Body::Layered`]）的图层面板：主窗口的预览和立绘查看器共用这一份（[`LayerHost`]），界面与交互参照 Photoshop 图层面板。
//!
//! - 顶上属性条：当前选中层名 + 只读混合模式胶囊徽标（[`LayerInfo::blend_title`]）+ 可视化不透明度进度条与百分比，
//!   下方固定高度显示位置与尺寸（X、Y、W、H；未选中图层时显示画布尺寸，切换不抖动）。
//! - 搜索与筛选栏：按层名搜索、`全部 / 仅可见 / 有像素` 三态筛选、一键全部展开 / 全部折叠层组。
//! - 虚拟化图层列表（[`crate::scrollbar::list`]）：支持数百层流畅滚动；每行含眼睛格（单击显隐、按住拖过连续切换、
//!   Alt+点独显、自动退出“只看这一层”）、棋盘格底纹与盒式面积平均缩略图、层名与互斥链接图标。
//! - 单击保持选中、双击进出“只看这一层”、支持键盘 `↑`/`↓` 切换选中层与 `Space` 切换显隐；右键菜单带非穿透背景遮罩，
//!   菜单打开时自动屏蔽行 Tooltip。
//! - 后台线程执行合成、取单层与缩略图生成（带取消令牌，切图/关闭立即中止）；合成与单层保留原始 [`Frame`] 供精确拾色。

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use gpui::{prelude::*, *};
use vnab_core::browse::{Body, ExportAction, Frame, ImportAction, LayerInfo, LayerSource, LayerTree, Layered};

use super::{Preview, render_image};
use crate::input::{InputEvent, TextInput};
use crate::theme::*;

/// 面板宽度：最小、最大、默认。
pub const PANEL_W: (f32, f32, f32) = (240., 560., 304.);
/// 一行的固定高度（供虚拟滚动与触屏点击使用）。
const ROW: f32 = 34.;
/// 缩略图的边长。
const THUMB: f32 = 26.;
/// 缩略图按多大取（像素，长边）。
const THUMB_PX: u32 = 52;
/// 每级缩进。
const INDENT: f32 = 14.;

/// 图层筛选模式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LayerFilter {
    #[default]
    All,
    Visible,
    Pixels,
    Placeholder,
}

/// 判断一个图层是否为纯定位 / 占位矩形层。
#[must_use]
pub fn is_placeholder_layer(x: &LayerInfo) -> bool {
    x.placeholder || (!x.group && !x.pixels)
}

/// 面板要宿主做的导出。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerExport {
    /// 这一层自己的像素。
    Layer(usize),
    /// 按现在的显示状态合成的整图。
    Shown,
    /// 全部有像素的图层（导出为一个文件夹）。
    AllLayers,
}

/// 舞台上要画的：只看一层时的那一层（图、在画布上的位置和大小），和选中的层的框。
pub struct Overlay {
    pub single: Option<(Arc<RenderImage>, [f32; 4])>,
    pub frame: Option<[f32; 4]>,
}

/// 预计算的可见列表行（含缩进深度与父组隐藏标志）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerRow {
    pub index: usize,
    pub depth: usize,
    pub hidden_above: bool,
}

/// 图层面板的状态（每张分层图一份）。
pub struct LayerState {
    /// 各层自己的显示状态。
    pub own: Vec<bool>,
    /// 折起来的层组。
    pub closed: HashSet<usize>,
    pub selected: Option<usize>,
    /// 只看选中的这一层。
    pub only: bool,
    /// 在画布上显示选中图层的虚线边框。
    pub show_frame: bool,
    /// Alt 点眼睛之前的显示状态（点的是哪一层）。
    pub before_solo: Option<(usize, Vec<bool>)>,
    /// 按 `own` 重新合成的图及其像素帧（还没改过显隐时用宿主自己的合成图）。
    pub composite: Option<(Arc<RenderImage>, Arc<Frame>)>,
    /// 合成的代号、是不是在合成。
    pub round: u64,
    pub busy: bool,
    /// 后台合成取消代号（拖不透明度 / 连点眼睛时递增，立即放弃过时的合成任务）。
    recompose_gen: Arc<AtomicU64>,
    /// 已解码的单层原始像素帧缓存（供就地编辑实时合成复用，避免每次拖动重跨 FFI 取层）。
    cached_frames: HashMap<usize, Arc<Frame>>,
    /// 取到的单层（下标 → 图与原始像素帧）。
    pub singles: HashMap<usize, (Arc<RenderImage>, Arc<Frame>)>,
    /// 正在取的单层。
    pub fetching: Option<usize>,
    /// 合成、取单层出的错（显示在面板里）。
    pub error: Option<String>,
    /// 各层的缩略图（有像素的层）；第一次画面板时在后台取。
    thumbs: HashMap<usize, Arc<RenderImage>>,
    thumbs_asked: bool,
    /// 游戏差分的合成缩略图；按批后台生成，避免阻塞初次预览。
    variant_thumbs: HashMap<usize, Arc<RenderImage>>,
    variant_next: usize,
    variant_busy: bool,
    /// 后台缩略图任务取消令牌（换图或释放时置 true）。
    cancel: Arc<AtomicBool>,
    /// 按住眼睛格拖动时要改成的状态。
    eye_drag: Option<bool>,
    /// 拖动面板左边的分隔条：起点的 x、起点的宽度。
    resize: Option<(f32, f32)>,
    /// 就地编辑：图层不透明度覆盖（0–255）。
    pub opacity_overrides: HashMap<usize, u8>,
    /// 就地编辑：图层偏移覆盖 `(left, top)`。
    pub offset_overrides: HashMap<usize, (i64, i64)>,
    /// 就地编辑：单层替换后的 PNG 原始字节（保存时以 `png_hex` 写回引擎）。
    pub replaced_pngs: HashMap<usize, Vec<u8>>,
    /// 单层替换后解码出的 RGBA 帧（供本地即时合成与拾色）。
    pub replaced_frames: HashMap<usize, Arc<Frame>>,
    /// 顶栏不透明度轨道屏幕区域（供拖动调值）。
    opacity_track: Rc<Cell<Bounds<Pixels>>>,
    /// 正在拖动不透明度条的图层下标。
    opacity_drag: Option<usize>,
    /// 筛选模式与搜索关键字（小写）。
    pub filter: LayerFilter,
    pub query: String,
    pub search: Entity<TextInput>,
    /// 图层面板键盘焦点（支持 ↑ / ↓ / Space）。
    pub focus: FocusHandle,
    refocus: Cell<bool>,
    /// 虚拟化列表滚动句柄。
    pub list_scroll: UniformListScrollHandle,
    /// 可见行缓存版本号与预计算结果。
    rows_rev: u64,
    rows_cache: RefCell<Option<(u64, Arc<Vec<LayerRow>>)>>,
    _sub: Subscription,
}

impl Drop for LayerState {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.recompose_gen.fetch_add(1, Ordering::SeqCst);
    }
}

/// 初始默认选中的层：优先选第一个可见像素层，其次第一个可见层，最后回退到第 0 层。
#[must_use]
pub fn default_selection(layers: &[LayerInfo], own: &[bool]) -> Option<usize> {
    if layers.is_empty() {
        return None;
    }
    let hidden = hidden_above_map(layers, own);
    let shown = |i: usize| own.get(i).copied().unwrap_or(false) && !hidden.get(i).copied().unwrap_or(false);
    layers
        .iter()
        .enumerate()
        .find(|(i, x)| x.pixels && !x.group && shown(*i))
        .or_else(|| layers.iter().enumerate().find(|(i, _)| shown(*i)))
        .map(|(i, _)| i)
        .or(Some(0))
}

/// 判断第 `idx` 层当前是否实际显示在画布上（处于“只看这一层”时恒显；否则需自身与所有祖先层组均未关闭眼睛，O(depth) 零分配）。
#[must_use]
pub fn layer_shown_now(layers: &[LayerInfo], own: &[bool], idx: usize, only: bool) -> bool {
    if only {
        return true;
    }
    let Some(l) = layers.get(idx) else { return false };
    if !own.get(idx).copied().unwrap_or(l.visible) {
        return false;
    }
    let n = layers.len();
    let mut cur = l.parent;
    let mut steps = 0;
    while let Some(p) = cur {
        if steps >= n || p >= n {
            break;
        }
        if own.get(p) == Some(&false) {
            return false;
        }
        cur = layers[p].parent;
        steps += 1;
    }
    true
}

/// 沿父链带记忆化求每层是否存在满足 `pred(parent)` 的祖先（严格 O(N)，带环保护）。
fn ancestor_flag_map(layers: &[LayerInfo], pred: impl Fn(usize) -> bool) -> Vec<bool> {
    let n = layers.len();
    // 0 = 未访问，1 = 访问中（环保护），2 = 否，3 = 是。
    let mut state = vec![0u8; n];
    let mut path = Vec::new();
    for i in 0..n {
        if state[i] >= 2 {
            continue;
        }
        path.clear();
        let mut cur = i;
        let mut result = false;
        loop {
            state[cur] = 1;
            path.push(cur);
            let Some(p) = layers[cur].parent else {
                break;
            };
            if p >= n || state[p] == 1 {
                break;
            }
            if pred(p) {
                result = true;
                break;
            }
            match state[p] {
                3 => {
                    result = true;
                    break;
                }
                2 => break,
                _ => cur = p,
            }
        }
        let val = if result { 3u8 } else { 2u8 };
        for &node in &path {
            state[node] = val;
        }
    }
    state.into_iter().map(|s| s == 3).collect()
}

/// 计算每层是否位于已隐藏的祖先层组内（记忆化 O(N)，带环保护）。
fn hidden_above_map(layers: &[LayerInfo], own: &[bool]) -> Vec<bool> {
    ancestor_flag_map(layers, |p| own.get(p) == Some(&false))
}

/// 计算每层是否位于已折叠的祖先层组内（记忆化 O(N)，带环保护）。
fn closed_above_map(layers: &[LayerInfo], closed: &HashSet<usize>) -> Vec<bool> {
    if closed.is_empty() {
        return vec![false; layers.len()];
    }
    ancestor_flag_map(layers, |p| closed.contains(&p))
}

/// 按折叠状态、关键字和筛选模式构造当前可见的图层行列表。
/// 在非关键字搜索状态（全部 / 仅可见 / 有像素）下均严格遵循层组折叠状态；输入搜索词时自动穿透折叠组展示命中项及其祖先。
#[must_use]
pub fn build_rows(layers: &[LayerInfo], own: &[bool], closed: &HashSet<usize>, query: &str, filter: LayerFilter) -> Vec<LayerRow> {
    let tree = LayerTree(layers);
    let all = tree.rows();
    let hidden = hidden_above_map(layers, own);
    let closed_above = if query.is_empty() { closed_above_map(layers, closed) } else { vec![false; layers.len()] };
    if query.is_empty() && filter == LayerFilter::All {
        return all
            .into_iter()
            .filter(|(i, _)| !closed_above.get(*i).copied().unwrap_or(false))
            .map(|(index, depth)| LayerRow { index, depth, hidden_above: hidden.get(index).copied().unwrap_or(false) })
            .collect();
    }

    let n = layers.len();
    let mut keep = vec![false; n];
    for (i, x) in layers.iter().enumerate() {
        let pass_filter = match filter {
            LayerFilter::All => true,
            LayerFilter::Visible => own.get(i).copied().unwrap_or(false) && !hidden.get(i).copied().unwrap_or(false),
            LayerFilter::Pixels => x.pixels,
            LayerFilter::Placeholder => is_placeholder_layer(x),
        };
        if !pass_filter {
            continue;
        }
        let pass_query = query.is_empty() || x.name.to_lowercase().contains(query) || x.label.as_deref().is_some_and(|l| l.to_lowercase().contains(query));
        if !pass_query {
            continue;
        }
        keep[i] = true;
        // 保留命中项的祖先层组，便于分辨层级归属。
        let mut cur = x.parent;
        let mut steps = 0;
        while let Some(p) = cur {
            if steps >= n || p >= n {
                break;
            }
            keep[p] = true;
            cur = layers[p].parent;
            steps += 1;
        }
    }
    all.into_iter()
        .filter(|(i, _)| keep.get(*i).copied().unwrap_or(false) && !closed_above.get(*i).copied().unwrap_or(false))
        .map(|(index, depth)| LayerRow { index, depth, hidden_above: hidden.get(index).copied().unwrap_or(false) })
        .collect()
}

/// 精确拾取当前画布显示内容在 `(x, y)` 处的 RGBA 像素（零整帧拷贝）。
#[must_use]
pub fn sample_layer_pixel(only_layer: Option<(&Frame, (i64, i64))>, composite: Option<&Frame>, base: &Frame, pos: (u32, u32)) -> Option<[u8; 4]> {
    let (x, y) = pos;
    if let Some((frame, (left, top))) = only_layer {
        let lx = i64::from(x) - left;
        let ly = i64::from(y) - top;
        if lx < 0 || ly < 0 || lx >= i64::from(frame.width) || ly >= i64::from(frame.height) {
            return Some([0, 0, 0, 0]);
        }
        return frame.pixel_rgba(lx as u32, ly as u32);
    }
    composite.unwrap_or(base).pixel_rgba(x, y)
}

/// 将已修改的图层属性序列化为 `"save_layers"` 约定的 TOML 补丁。
#[must_use]
pub fn build_layers_patch(
    layers: &[LayerInfo], own: &[bool], opacity_overrides: &HashMap<usize, u8>, offset_overrides: &HashMap<usize, (i64, i64)>,
    replaced_pngs: &HashMap<usize, Vec<u8>>,
) -> String {
    let mut out = String::new();
    for (i, info) in layers.iter().enumerate() {
        let vis = own.get(i).copied().unwrap_or(info.visible);
        let op = opacity_overrides.get(&i).copied().unwrap_or(info.opacity);
        let (left, top) = offset_overrides.get(&i).copied().unwrap_or((info.left, info.top));
        let png = replaced_pngs.get(&i);
        if vis == info.visible && op == info.opacity && (left, top) == (info.left, info.top) && png.is_none() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        let _ = writeln!(out, "[[layer]]");
        let _ = writeln!(out, "index = {i}");
        let _ = writeln!(out, "visible = {vis}");
        let _ = writeln!(out, "opacity = {op}");
        let _ = writeln!(out, "left = {left}");
        let _ = writeln!(out, "top = {top}");
        if let Some(bytes) = png {
            let mut hex = String::with_capacity(bytes.len() * 2);
            for b in bytes {
                let _ = write!(hex, "{b:02x}");
            }
            let _ = writeln!(out, "png_hex = \"{hex}\"");
        }
    }
    out
}

type ComposedLayers = Option<(Frame, Vec<(usize, Arc<Frame>)>)>;

/// 当存在就地编辑（不透明度 / 偏移 / 替换 PNG）时，在本地按从底到顶顺序合成预览图（供实时预览）。
/// 优先复用已缓存的单层原始像素帧，并在每层开始前检查 `recompose_gen` / `cancel`，被新任务取代时立即中止。
#[allow(clippy::too_many_arguments)]
fn compose_with_overrides(
    canvas: (u32, u32), layers: &[LayerInfo], own: &[bool], opacity_overrides: &HashMap<usize, u8>, offset_overrides: &HashMap<usize, (i64, i64)>,
    replaced_frames: &HashMap<usize, Arc<Frame>>, known_frames: &HashMap<usize, Arc<Frame>>, source: &dyn LayerSource, recompose_gen: &AtomicU64, my_gen: u64,
    cancel: &AtomicBool,
) -> anyhow::Result<ComposedLayers> {
    let (width, height) = canvas;
    let cw = width as usize;
    let ch = height as usize;
    let mut dst = vec![0u8; cw.saturating_mul(ch).saturating_mul(4)];
    let hidden = hidden_above_map(layers, own);
    let tree = LayerTree(layers);
    let order = tree.rows();
    let mut newly_fetched = Vec::new();
    for (i, _) in order.into_iter().rev() {
        if recompose_gen.load(Ordering::SeqCst) != my_gen || cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let Some(info) = layers.get(i) else { continue };
        if info.group || !info.pixels || !own.get(i).copied().unwrap_or(false) || hidden.get(i).copied().unwrap_or(false) {
            continue;
        }
        let mut eff_op = f32::from(opacity_overrides.get(&i).copied().unwrap_or(info.opacity)) / 255.0;
        for anc in tree.ancestors(i) {
            if let Some(a) = layers.get(anc) {
                eff_op *= f32::from(opacity_overrides.get(&anc).copied().unwrap_or(a.opacity)) / 255.0;
            }
        }
        if eff_op <= 0.0001 {
            continue;
        }
        let frame_arc: Arc<Frame> = if let Some(f) = replaced_frames.get(&i) {
            f.clone()
        } else if let Some(f) = known_frames.get(&i) {
            f.clone()
        } else {
            let f = Arc::new(source.layer(i)?);
            newly_fetched.push((i, f.clone()));
            f
        };
        let frame: &Frame = frame_arc.as_ref();
        let rgba = frame.to_rgba()?;
        let (left, top) = offset_overrides.get(&i).copied().unwrap_or((info.left, info.top));
        let fw = frame.width as i64;
        let fh = frame.height as i64;
        let x0 = left.max(0);
        let y0 = top.max(0);
        let x1 = (left + fw).min(i64::from(width));
        let y1 = (top + fh).min(i64::from(height));
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        for cy in y0..y1 {
            let sy = (cy - top) as usize;
            let dy = cy as usize;
            for cx in x0..x1 {
                let sx = (cx - left) as usize;
                let dx = cx as usize;
                let s_at = (sy * frame.width as usize + sx) * 4;
                let d_at = (dy * cw + dx) * 4;
                let (Some(sp), Some(dp)) = (rgba.get(s_at..s_at + 4), dst.get_mut(d_at..d_at + 4)) else { continue };
                let sa = (f32::from(sp[3]) / 255.0) * eff_op;
                if sa <= 0.0 {
                    continue;
                }
                let da = f32::from(dp[3]) / 255.0;
                let out_a = sa + da * (1.0 - sa);
                if out_a <= 0.0 {
                    dp.copy_from_slice(&[0, 0, 0, 0]);
                } else {
                    for c in 0..3 {
                        let sc = f32::from(sp[c]);
                        let dc = f32::from(dp[c]);
                        let out_c = (sc * sa + dc * da * (1.0 - sa)) / out_a;
                        dp[c] = out_c.round().clamp(0.0, 255.0) as u8;
                    }
                    dp[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    Ok(Some((Frame { width, height, channels: 4, pixels: dst, delay_ms: 0 }, newly_fetched)))
}

impl LayerState {
    #[must_use]
    pub fn new<H: LayerHost>(l: &Layered, show_frame: bool, cx: &mut Context<H>) -> Self {
        let own = l.own();
        let selected = default_selection(&l.layers, &own);
        let search = cx.new(|cx| TextInput::new(tr!("筛选图层…", "Filter layers…"), cx).compact());
        let sub = cx.subscribe(&search, |this: &mut H, inp, ev: &InputEvent, cx| match ev {
            InputEvent::Changed(t) => {
                if let Some((_, s)) = this.layers_mut() {
                    s.query = t.trim().to_lowercase();
                    s.bump_rows();
                }
                cx.notify();
            }
            InputEvent::Submitted(_) => {
                if let Some((_, s)) = this.layers_mut() {
                    s.refocus.set(true);
                }
                cx.notify();
            }
            InputEvent::Dismissed => {
                let clear = this.layers_mut().and_then(|(_, s)| {
                    s.refocus.set(true);
                    if !s.query.is_empty() {
                        s.query.clear();
                        s.bump_rows();
                        Some(s.search.clone())
                    } else {
                        None
                    }
                });
                if let Some(input) = clear {
                    input.update(cx, |t, cx| t.set_text(String::new(), cx));
                }
                cx.notify();
            }
            InputEvent::ContextMenu(pos) => this.open_input_menu(inp.clone(), *pos, cx),
        });
        Self {
            own,
            closed: HashSet::new(),
            selected,
            only: false,
            show_frame,
            before_solo: None,
            composite: None,
            round: 0,
            busy: false,
            recompose_gen: Arc::new(AtomicU64::new(0)),
            cached_frames: HashMap::new(),
            singles: HashMap::new(),
            fetching: None,
            error: None,
            thumbs: HashMap::new(),
            thumbs_asked: false,
            variant_thumbs: HashMap::new(),
            variant_next: 0,
            variant_busy: false,
            cancel: Arc::new(AtomicBool::new(false)),
            eye_drag: None,
            resize: None,
            opacity_overrides: HashMap::new(),
            offset_overrides: HashMap::new(),
            replaced_pngs: HashMap::new(),
            replaced_frames: HashMap::new(),
            opacity_track: Rc::new(Cell::new(Bounds::default())),
            opacity_drag: None,
            filter: LayerFilter::All,
            query: String::new(),
            search,
            focus: cx.focus_handle(),
            refocus: Cell::new(false),
            list_scroll: UniformListScrollHandle::new(),
            rows_rev: 0,
            rows_cache: RefCell::new(None),
            _sub: sub,
        }
    }

    pub fn bump_rows(&mut self) {
        self.rows_rev = self.rows_rev.wrapping_add(1);
        *self.rows_cache.borrow_mut() = None;
    }

    /// 结束所有活跃拖拽（窗外松手保护）。
    pub fn drag_end(&mut self) {
        self.eye_drag = None;
        self.resize = None;
        self.opacity_drag = None;
    }

    /// 有效不透明度（有就地覆盖时优先取覆盖值）。
    #[must_use]
    pub fn effective_opacity(&self, l: &Layered, i: usize) -> u8 {
        self.opacity_overrides.get(&i).copied().unwrap_or_else(|| l.layers.get(i).map_or(255, |x| x.opacity))
    }

    /// 有效位置 `(left, top)`（有就地覆盖时优先取覆盖值）。
    #[must_use]
    pub fn effective_offset(&self, l: &Layered, i: usize) -> (i64, i64) {
        self.offset_overrides.get(&i).copied().unwrap_or_else(|| l.layers.get(i).map_or((0, 0), |x| (x.left, x.top)))
    }

    /// 有效尺寸 `(width, height)`（替换 PNG 后按新图尺寸显示）。
    #[must_use]
    pub fn effective_size(&self, l: &Layered, i: usize) -> (i64, i64) {
        self.replaced_frames
            .get(&i)
            .map(|f| (i64::from(f.width), i64::from(f.height)))
            .unwrap_or_else(|| l.layers.get(i).map_or((0, 0), |x| (x.width, x.height)))
    }

    /// 单个图层是否有尚未写回的就地编辑。
    #[must_use]
    pub fn layer_modified(&self, l: &Layered, i: usize) -> bool {
        let Some(info) = l.layers.get(i) else { return false };
        self.own.get(i).copied().unwrap_or(info.visible) != info.visible
            || self.opacity_overrides.contains_key(&i)
            || self.offset_overrides.contains_key(&i)
            || self.replaced_pngs.contains_key(&i)
    }

    /// 任意图层是否有尚未写回的修改（显隐、不透明度、偏移、替换 PNG）。
    #[must_use]
    pub fn has_edits(&self, l: &Layered) -> bool {
        (0..l.layers.len()).any(|i| self.layer_modified(l, i))
    }

    /// 语言切换后刷新搜索框占位符。
    pub fn refresh_language(&mut self, cx: &mut App) {
        self.search.update(cx, |t, cx| t.set_placeholder(tr!("筛选图层…", "Filter layers…"), cx));
    }

    /// 舞台上画的合成图：重新合成过的，否则是宿主自己的。
    #[must_use]
    pub fn picture(&self, images: &[Arc<RenderImage>]) -> Option<Arc<RenderImage>> {
        self.composite.as_ref().map(|x| x.0.clone()).or_else(|| images.first().cloned())
    }

    /// 精确读取当前显示图在画布坐标 `(x, y)` 的 RGBA 颜色（支持改显隐后与“只看这一层”）。
    #[must_use]
    pub fn pixel_rgba(&self, l: &Layered, x: u32, y: u32) -> Option<[u8; 4]> {
        let only_layer = if self.only {
            let i = self.selected?;
            let frame = self.singles.get(&i)?.1.as_ref();
            Some((frame, self.effective_offset(l, i)))
        } else {
            None
        };
        let comp = self.composite.as_ref().map(|x| x.1.as_ref());
        sample_layer_pixel(only_layer, comp, &l.composite, (x, y))
    }

    /// 舞台上另画的东西（画布上的坐标）：选中层被隐藏（自身或祖先层组关闭眼睛）且未处于“只看这一层”时，不画虚线边框。
    #[must_use]
    pub fn overlay(&self, layers: &[LayerInfo]) -> Overlay {
        let Some(idx) = self.selected else { return Overlay { single: None, frame: None } };
        let Some(l) = layers.get(idx) else { return Overlay { single: None, frame: None } };
        let (left, top) = self.offset_overrides.get(&idx).copied().unwrap_or((l.left, l.top));
        let (w, h) = self.replaced_frames.get(&idx).map(|f| (i64::from(f.width), i64::from(f.height))).unwrap_or((l.width, l.height));
        let rect = |rw: f32, rh: f32| [left as f32, top as f32, rw, rh];
        let single = self.only.then(|| self.singles.get(&idx)).flatten().map(|(t, f)| (t.clone(), rect(f.width as f32, f.height as f32)));
        let shown_now = layer_shown_now(layers, &self.own, idx, self.only);
        let frame = (self.show_frame && shown_now && w > 0 && h > 0).then(|| rect(w as f32, h as f32));
        Overlay { single, frame }
    }

    /// 放掉全部图并取消后台缩略图与合成任务（换图时）。
    pub fn release(mut self, cx: &mut App) {
        self.cancel.store(true, Ordering::Relaxed);
        self.recompose_gen.fetch_add(1, Ordering::SeqCst);
        self.cached_frames.clear();
        for t in self
            .composite
            .take()
            .into_iter()
            .map(|x| x.0)
            .chain(self.singles.drain().map(|(_, x)| x.0))
            .chain(self.thumbs.drain().map(|(_, t)| t))
            .chain(self.variant_thumbs.drain().map(|(_, t)| t))
        {
            cx.drop_image(t, None);
        }
    }

    /// 获取预计算并缓存的可见行列表。
    pub fn visible_rows(&self, layers: &[LayerInfo]) -> Arc<Vec<LayerRow>> {
        if let Some((rev, rows)) = self.rows_cache.borrow().as_ref()
            && *rev == self.rows_rev
        {
            return rows.clone();
        }
        let built = Arc::new(build_rows(layers, &self.own, &self.closed, &self.query, self.filter));
        *self.rows_cache.borrow_mut() = Some((self.rows_rev, built.clone()));
        built
    }
}

/// 用图层面板的一方：主窗口的预览（[`crate::app::Browser`]）、立绘查看器。面板的状态放在宿主里，面板只经这几个方法拿。
pub trait LayerHost: Sized + 'static {
    /// 显示着的分层图和它的面板状态。
    fn layers(&self) -> Option<(&Layered, &LayerState)>;
    fn layers_mut(&mut self) -> Option<(&Layered, &mut LayerState)>;
    /// 显示着的是哪一张（后台的结果回来时已经换了图的不要）。
    fn layers_key(&self) -> Option<String>;
    /// 导出（另存为、写文件由宿主做）。
    fn export_layers(&mut self, what: LayerExport, cx: &mut Context<Self>);
    /// 面板的宽度（宿主记住）。
    fn layers_width(&self) -> f32;
    fn set_layers_width(&mut self, w: f32);
    /// 面板宽度拖拽或双击重置结束后持久化配置（拖拽中不写盘）。
    fn finish_layers_resize(&mut self) {}
    /// 切换画布上选中图层虚线边框显示后持久化配置。
    fn set_layer_frame(&mut self, _on: bool) {}
    /// 是否嵌入在查看器右栏中（嵌入时隐藏重复的左侧分隔条、左边框与右标题留白）。
    fn embedded(&self) -> bool {
        false
    }
    /// 是否支持就地编辑并经 `"save_layers"` 写回。
    fn can_save_layers(&self) -> bool {
        false
    }
    /// 将序列化好的 `"save_layers"` TOML 补丁交由宿主写回引擎。
    fn save_layers_patch(&mut self, _patch: Vec<u8>, _cx: &mut Context<Self>) {}
    /// 引擎提供的单项导出动作（如导出可编辑文件夹 / 导出 PSD）。
    fn layer_export_actions(&self) -> Vec<ExportAction> {
        Vec::new()
    }
    /// 引擎提供的单项导入 / 替换动作（如导入图层文件夹 / 导入 PSD）。
    fn layer_import_actions(&self) -> Vec<ImportAction> {
        Vec::new()
    }
    /// 从图层面板触发一项引擎导出动作。
    fn run_layer_export_action(&mut self, _act: ExportAction, _cx: &mut Context<Self>) {}
    /// 从图层面板触发一项引擎导入动作。
    fn run_layer_import_action(&mut self, _act: ImportAction, _cx: &mut Context<Self>) {}
    /// 宿主当前是否有浮层打开（用于屏蔽图层行 Tooltip）。
    fn has_layer_menu(&self) -> bool {
        false
    }
    /// 在宿主唯一菜单壳上打开第 `layer_idx` 层的右键菜单。
    fn open_layer_menu(&mut self, pos: Point<Pixels>, layer_idx: usize, cx: &mut Context<Self>);
    /// 在宿主唯一菜单壳上打开图层搜索框的右键菜单。
    fn open_input_menu(&mut self, input: Entity<TextInput>, pos: Point<Pixels>, cx: &mut Context<Self>);
}

/// 统一派发来自宿主菜单壳的图层右键动作（主窗口与立绘查看器共用）。
pub fn dispatch_menu_action<H: LayerHost>(this: &mut H, act: crate::menu::LayerMenuAction, cx: &mut Context<H>) {
    match act {
        crate::menu::LayerMenuAction::Solo(i) => toggle_eye(this, i, true, cx),
        crate::menu::LayerMenuAction::OnlyPixels(i) => set_only(this, Some(i), true, cx),
        crate::menu::LayerMenuAction::ExportLayer(i) => this.export_layers(LayerExport::Layer(i), cx),
        crate::menu::LayerMenuAction::ExportShown => this.export_layers(LayerExport::Shown, cx),
        crate::menu::LayerMenuAction::ExportAllLayers => this.export_layers(LayerExport::AllLayers, cx),
        crate::menu::LayerMenuAction::EngineExport(a) => this.run_layer_export_action(a, cx),
        crate::menu::LayerMenuAction::CopyName(name) => cx.write_to_clipboard(ClipboardItem::new_string(name)),
        crate::menu::LayerMenuAction::ReplacePng(i) => replace_layer_png(this, i, cx),
        crate::menu::LayerMenuAction::EngineImport(a) => this.run_layer_import_action(a, cx),
    }
}

/// 按当前图层与宿主能力构造统一的图层行菜单模型。
pub fn build_layer_menu_model<H: LayerHost, A>(
    this: &H, layer_idx: usize, wrap: impl Fn(crate::menu::LayerMenuAction) -> A,
) -> Option<crate::menu::MenuModel<A>> {
    let (l, _) = this.layers()?;
    let info = l.layers.get(layer_idx)?;
    let any_pixels = l.layers.iter().any(|x| x.pixels);
    let editable = this.can_save_layers();
    let ex = this.layer_export_actions();
    let im = this.layer_import_actions();
    Some(crate::menu::registry::build_layer_row_menu(layer_idx, &info.name, info.pixels, any_pixels, editable, &ex, &im, wrap))
}

/// 按现在的显示状态与就地编辑覆盖在后台重新合成（保留原始 Frame 供画布实时拾色）。
/// 每次触发递增 `recompose_gen`，被取代的旧合成任务在开始前或逐层循环中立刻退出，防止滑块/眼睛触发重叠风暴。
fn recompose<H: LayerHost>(this: &mut H, cx: &mut Context<H>) {
    let key = this.layers_key();
    let Some((l, s)) = this.layers_mut() else { return };
    let my_gen = s.recompose_gen.fetch_add(1, Ordering::SeqCst) + 1;
    s.round = my_gen;
    s.busy = true;
    s.error = None;
    let (own, source) = (s.own.clone(), l.source.clone());
    let has_local_overrides = !s.opacity_overrides.is_empty() || !s.offset_overrides.is_empty() || !s.replaced_frames.is_empty();
    let (width, height, layers) = (l.width, l.height, l.layers.clone());
    let opacity_overrides = s.opacity_overrides.clone();
    let offset_overrides = s.offset_overrides.clone();
    let replaced_frames = s.replaced_frames.clone();
    let mut known_frames = s.cached_frames.clone();
    for (&i, (_, f)) in &s.singles {
        known_frames.entry(i).or_insert_with(|| f.clone());
    }
    let recompose_gen = s.recompose_gen.clone();
    let cancel = s.cancel.clone();
    let job = cx.background_executor().spawn(async move {
        if recompose_gen.load(Ordering::SeqCst) != my_gen || cancel.load(Ordering::Relaxed) {
            return Ok::<_, anyhow::Error>(None);
        }
        let (f, fetched) = if has_local_overrides {
            let Some(res) = compose_with_overrides(
                (width, height),
                &layers,
                &own,
                &opacity_overrides,
                &offset_overrides,
                &replaced_frames,
                &known_frames,
                source.as_ref(),
                &recompose_gen,
                my_gen,
                &cancel,
            )?
            else {
                return Ok(None);
            };
            res
        } else {
            (source.compose(&own)?, Vec::new())
        };
        if recompose_gen.load(Ordering::SeqCst) != my_gen || cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let img = render_image(&f)?;
        Ok(Some((img, Arc::new(f), fetched)))
    });
    cx.spawn(async move |weak, cx| {
        let r = job.await;
        let _ = weak.update(cx, |this, cx| {
            let same = this.layers_key() == key;
            match r {
                Ok(None) => {}
                Ok(Some((img, frame, fetched))) => {
                    if let Some((_, s)) = this.layers_mut().filter(|_| same) {
                        for (i, f) in fetched {
                            s.cached_frames.entry(i).or_insert(f);
                        }
                        if s.round == my_gen {
                            s.busy = false;
                            if let Some((old, _)) = s.composite.replace((img, frame)) {
                                cx.drop_image(old, None);
                            }
                            cx.notify();
                        } else {
                            cx.drop_image(img, None);
                        }
                    } else {
                        cx.drop_image(img, None);
                    }
                }
                Err(e) => {
                    if let Some((_, s)) = this.layers_mut().filter(|(_, s)| same && s.round == my_gen) {
                        s.busy = false;
                        s.error = Some(trf!("合成失败：{e:#}", "Composing failed: {e:#}"));
                        cx.notify();
                    }
                }
            }
        });
    })
    .detach();
}

/// 在后台取一层自己的像素（已经有的不再取，同时缓存原始 Frame）。
fn fetch_single<H: LayerHost>(this: &mut H, i: usize, cx: &mut Context<H>) {
    let key = this.layers_key();
    let Some((l, s)) = this.layers_mut() else { return };
    if s.singles.contains_key(&i) || s.fetching == Some(i) || !l.layers.get(i).is_some_and(|x| x.pixels) {
        return;
    }
    s.fetching = Some(i);
    let source: Arc<dyn LayerSource> = l.source.clone();
    let job = cx.background_executor().spawn(async move {
        let f = source.layer(i)?;
        let img = render_image(&f)?;
        Ok::<_, anyhow::Error>((img, Arc::new(f)))
    });
    cx.spawn(async move |weak, cx| {
        let r = job.await;
        let _ = weak.update(cx, |this, cx| {
            let same = this.layers_key() == key;
            let current = this.layers_mut().map(|x| x.1).filter(|_| same);
            match (current, r) {
                (Some(s), Ok(got)) => {
                    if s.fetching == Some(i) {
                        s.fetching = None;
                    }
                    if let Some((old, _)) = s.singles.insert(i, got) {
                        cx.drop_image(old, None);
                    }
                }
                (Some(s), Err(e)) => {
                    if s.fetching == Some(i) {
                        s.fetching = None;
                    }
                    s.error = Some(trf!("无法获取该图层图像：{e:#}", "Cannot get the layer image: {e:#}"));
                }
                (None, Ok((t, _))) => cx.drop_image(t, None),
                (None, Err(_)) => {}
            }
            cx.notify();
        });
    })
    .detach();
}

/// 缩小成缩略图（长边 [`THUMB_PX`]，Alpha 加权盒式面积平均，消除锯齿与透明暗边，保持原图宽高比）。
pub(crate) fn shrink(f: &Frame) -> anyhow::Result<Frame> {
    shrink_to(f, THUMB_PX)
}

fn shrink_to(f: &Frame, max: u32) -> anyhow::Result<Frame> {
    let rgba = f.to_rgba()?;
    let (w, h) = (f.width as usize, f.height as usize);
    if w == 0 || h == 0 {
        return Ok(Frame { width: 1, height: 1, channels: 4, pixels: vec![0; 4], delay_ms: 0 });
    }
    let k = (f64::from(max) / w.max(h) as f64).min(1.0);
    let tw = ((w as f64 * k).round() as usize).max(1);
    let th = ((h as f64 * k).round() as usize).max(1);
    let sx_step = w as f64 / tw as f64;
    let sy_step = h as f64 / th as f64;
    let mut out = vec![0u8; tw * th * 4];
    for ty in 0..th {
        let y0 = (ty as f64 * sy_step) as usize;
        let y1 = (((ty + 1) as f64 * sy_step).ceil() as usize).min(h).max(y0 + 1);
        for tx in 0..tw {
            let x0 = (tx as f64 * sx_step) as usize;
            let x1 = (((tx + 1) as f64 * sx_step).ceil() as usize).min(w).max(x0 + 1);
            let (mut acc, mut n) = ([0u64; 4], 0u64);
            for y in y0..y1 {
                let row = y * w;
                for x in x0..x1 {
                    let at = (row + x) * 4;
                    let Some(p) = rgba.get(at..at + 4) else { continue };
                    let a = u64::from(p[3]);
                    acc[0] += u64::from(p[0]) * a;
                    acc[1] += u64::from(p[1]) * a;
                    acc[2] += u64::from(p[2]) * a;
                    acc[3] += a;
                    n += 1;
                }
            }
            let dst = &mut out[(ty * tw + tx) * 4..(ty * tw + tx) * 4 + 4];
            let half = acc[3] / 2;
            for c in 0..3 {
                dst[c] = (acc[c] + half).checked_div(acc[3]).unwrap_or(0).min(255) as u8;
            }
            dst[3] = ((acc[3] + n / 2) / n.max(1)).min(255) as u8;
        }
    }
    Ok(Frame { width: tw as u32, height: th as u32, channels: 4, pixels: out, delay_ms: 0 })
}

/// 差分缩略图聚焦脸部补丁；底图项沿用同组第一张补丁的位置。
fn variant_crop(l: &Layered, index: usize) -> (usize, usize, usize, usize) {
    let full = (0, 0, l.width as usize, l.height as usize);
    let Some(info) = l.layers.get(index) else { return full };
    let group = info.name.chars().next();
    let focus = if info.width >= i64::from(l.width) && info.height >= i64::from(l.height) {
        l.source
            .variants()
            .iter()
            .filter(|v| v.index != index && v.label.chars().next() == group)
            .filter_map(|v| l.layers.get(v.index))
            .find(|x| x.width > 0 && x.height > 0 && (x.width < i64::from(l.width) || x.height < i64::from(l.height)))
            .unwrap_or(info)
    } else {
        info
    };
    if focus.width <= 0 || focus.height <= 0 || l.width == 0 || l.height == 0 {
        return full;
    }
    let margin = (focus.width.max(focus.height) / 8).clamp(12, 160);
    let x0 = (focus.left - margin).clamp(0, i64::from(l.width) - 1) as usize;
    let y0 = (focus.top - margin).clamp(0, i64::from(l.height) - 1) as usize;
    let x1 = (focus.left.saturating_add(focus.width).saturating_add(margin)).clamp(x0 as i64 + 1, i64::from(l.width)) as usize;
    let y1 = (focus.top.saturating_add(focus.height).saturating_add(margin)).clamp(y0 as i64 + 1, i64::from(l.height)) as usize;
    (x0, y0, x1 - x0, y1 - y0)
}

/// 每批生成少量完整差分缩略图；切换文件后取消并丢弃旧结果。
fn fetch_variant_thumbs<H: LayerHost>(this: &mut H, cx: &mut Context<H>) {
    let key = this.layers_key();
    let Some((l, s)) = this.layers_mut() else { return };
    let all = l.source.variants();
    if s.variant_busy || s.variant_next >= all.len() {
        return;
    }
    let start = s.variant_next;
    let end = (start + 6).min(all.len());
    let batch: Vec<(usize, (usize, usize, usize, usize))> = all[start..end].iter().map(|v| (v.index, variant_crop(l, v.index))).collect();
    s.variant_busy = true;
    let source = l.source.clone();
    let own = l.own();
    let cancel = s.cancel.clone();
    let job = cx.background_executor().spawn(async move {
        let mut out = Vec::new();
        for (index, (x, y, w, h)) in batch {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let Some(variant_own) = source.select(&own, index, true) else { continue };
            if let Ok(thumb) = source.compose(&variant_own).and_then(|f| render_image(&shrink_to(&crate::viewer::logic::crop_frame(&f, x, y, w, h), 96)?)) {
                out.push((index, thumb));
            }
        }
        out
    });
    cx.spawn(async move |weak, cx| {
        let got = job.await;
        let _ = weak.update(cx, |this, cx| {
            let same = this.layers_key() == key;
            match this.layers_mut().map(|x| x.1).filter(|_| same) {
                Some(s) => {
                    s.variant_next = end;
                    s.variant_busy = false;
                    for (index, thumb) in got {
                        if let Some(old) = s.variant_thumbs.insert(index, thumb) {
                            cx.drop_image(old, None);
                        }
                    }
                }
                None => got.into_iter().for_each(|(_, thumb)| cx.drop_image(thumb, None)),
            }
            cx.notify();
        });
    })
    .detach();
}

/// 第一次画面板时，在后台取各层的缩略图（支持取消令牌，切图立即停止解码）。
fn fetch_thumbs<H: LayerHost>(this: &mut H, cx: &mut Context<H>) {
    let key = this.layers_key();
    let Some((l, s)) = this.layers_mut() else { return };
    if s.thumbs_asked {
        return;
    }
    s.thumbs_asked = true;
    let wanted: Vec<usize> = l.layers.iter().enumerate().filter(|(_, x)| x.pixels).map(|(i, _)| i).collect();
    let source = l.source.clone();
    let cancel = s.cancel.clone();
    let job = cx.background_executor().spawn(async move {
        let mut out = Vec::with_capacity(wanted.len());
        for i in wanted {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            if let Ok(t) = source.layer(i).and_then(|f| render_image(&shrink(&f)?)) {
                out.push((i, t));
            }
        }
        out
    });
    cx.spawn(async move |weak, cx| {
        let got = job.await;
        let _ = weak.update(cx, |this, cx| {
            let same = this.layers_key() == key;
            match this.layers_mut().map(|x| x.1).filter(|_| same) {
                Some(s) => {
                    for (i, t) in got {
                        if let Some(old) = s.thumbs.insert(i, t) {
                            cx.drop_image(old, None);
                        }
                    }
                }
                None => got.into_iter().for_each(|(_, t)| cx.drop_image(t, None)),
            }
            cx.notify();
        });
    })
    .detach();
}

/// 点眼睛：翻转这一层（互斥组里点亮一层，同组别的熄灭）；`alt` 是只显示这一层（再 Alt 点同一层恢复）。
/// 改显隐时自动退出“只看这一层”，使画布即时反馈。
pub fn toggle_eye<H: LayerHost>(this: &mut H, i: usize, alt: bool, cx: &mut Context<H>) {
    let Some((l, s)) = this.layers_mut() else { return };
    if i >= s.own.len() {
        return;
    }
    s.only = false;
    if alt {
        match s.before_solo.take() {
            Some((at, before)) if at == i => s.own = before,
            _ => {
                let before = s.own.clone();
                s.own = l.tree().solo(&before, i);
                s.before_solo = Some((i, before));
            }
        }
    } else {
        let on = !s.own[i];
        s.own = l.source.select(&s.own, i, on).unwrap_or_else(|| l.tree().show(&s.own, i, on));
        s.before_solo = None;
        s.eye_drag = Some(on);
    }
    s.bump_rows();
    recompose(this, cx);
}

/// 按住眼睛格拖过这一层：改成拖动开始时的状态。
fn drag_eye<H: LayerHost>(this: &mut H, i: usize, cx: &mut Context<H>) {
    let Some((l, s)) = this.layers_mut() else { return };
    let Some(on) = s.eye_drag else { return };
    if s.own.get(i) == Some(&on) {
        return;
    }
    s.only = false;
    s.own = l.source.select(&s.own, i, on).unwrap_or_else(|| l.tree().show(&s.own, i, on));
    s.before_solo = None;
    s.bump_rows();
    recompose(this, cx);
}

fn choose_variant<H: LayerHost>(this: &mut H, index: usize, cx: &mut Context<H>) {
    let Some((l, s)) = this.layers_mut() else { return };
    let Some(own) = l.source.select(&s.own, index, true) else { return };
    s.own = own;
    s.selected = Some(index);
    s.only = false;
    s.before_solo = None;
    s.bump_rows();
    recompose(this, cx);
}

/// 画布下方的游戏差分胶片条：缩略图是完整底图加目标差分的合成。
pub(super) fn variant_strip(this: &crate::app::Browser, cx: &mut Context<crate::app::Browser>) -> Option<AnyElement> {
    let (l, s) = this.layers()?;
    let variants = l.source.variants();
    if variants.is_empty() {
        return None;
    }
    let scroll = &this.preview.as_ref()?.strip;
    let mut cards = crate::scrollbar::area_x_with("pimg-variant-strip", scroll).flex().gap_2().px(px(8.)).pb(px(crate::scrollbar::GUTTER));
    for (pos, variant) in variants.iter().enumerate() {
        let index = variant.index;
        let selected = l.source.select(&s.own, index, true).as_ref() == Some(&s.own);
        let mut image_box = div().relative().w_full().flex_1().min_h_0().rounded(px(3.)).overflow_hidden().bg(rgb(control()));
        if let Some(thumb) = s.variant_thumbs.get(&index) {
            image_box = image_box
                .child(canvas(|_, _, _| {}, |b, (), window, _| paint_checker(window, b, true)).absolute().size_full())
                .child(img(ImageSource::Render(thumb.clone())).relative().size_full().object_fit(ObjectFit::Contain));
        } else {
            image_box = image_box.flex().items_center().justify_center().child(icon(ICON_PICTURE, 18., tertiary()));
        }
        cards = cards.child(
            div()
                .id(("pimg-variant", pos))
                .flex_none()
                .w(px(112.))
                .h(px(92.))
                .p(px(4.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .rounded(px(6.))
                .border_2()
                .border_color(if selected { rgb(accent()) } else { rgb(border()) })
                .cursor_pointer()
                .hover(|st| st.bg(rgba(hover())))
                .tooltip(hint(variant.key.clone()))
                .child(image_box)
                .child(div().text_size(px(10.5)).text_color(if selected { rgb(on_accent()) } else { rgb(secondary()) }).child(variant.label.clone()))
                .on_click(cx.listener(move |this, _, _, cx| choose_variant(this, index, cx))),
        );
    }
    Some(
        div()
            .flex_none()
            .border_t_1()
            .border_color(rgb(border()))
            .child(div().px(px(9.)).py(px(3.)).text_size(px(11.)).text_color(rgb(secondary())).child(trf!("差分 · {}", "Variants · {}", variants.len())))
            .child(cards)
            .into_any_element(),
    )
}

/// 全部显示（`true`），或者恢复游戏默认的显示状态并清除就地编辑覆盖（`false`）。
pub fn reset<H: LayerHost>(this: &mut H, all: bool, cx: &mut Context<H>) {
    let Some((l, s)) = this.layers_mut() else { return };
    s.only = false;
    // 游戏登记的互斥差分不能「全部显示」：那会把几十张表情叠成一张。
    let all = all && l.source.variants().is_empty();
    s.own = if all { vec![true; l.layers.len()] } else { l.own() };
    s.before_solo = None;
    if !all {
        s.opacity_overrides.clear();
        s.offset_overrides.clear();
        let had_replaced = !s.replaced_pngs.is_empty();
        s.replaced_pngs.clear();
        s.replaced_frames.clear();
        if had_replaced {
            for (_, (t, _)) in s.singles.drain() {
                cx.drop_image(t, None);
            }
            for (_, t) in s.thumbs.drain() {
                cx.drop_image(t, None);
            }
            s.thumbs_asked = false;
        }
    }
    s.bump_rows();
    recompose(this, cx);
}

/// 设置图层不透明度覆盖（与原始值一致时移除覆盖）。
fn set_opacity<H: LayerHost>(this: &mut H, i: usize, opacity: u8, cx: &mut Context<H>) {
    let changed = {
        let Some((l, s)) = this.layers_mut() else { return };
        let Some(info) = l.layers.get(i) else { return };
        let before = s.effective_opacity(l, i);
        if opacity == info.opacity {
            s.opacity_overrides.remove(&i);
        } else {
            s.opacity_overrides.insert(i, opacity);
        }
        before != opacity
    };
    if changed {
        recompose(this, cx);
    }
}

/// 根据鼠标横坐标沿不透明度进度条更新图层不透明度。
fn drag_opacity_at<H: LayerHost>(this: &mut H, i: usize, x: Pixels, cx: &mut Context<H>) {
    let track = match this.layers() {
        Some((_, s)) => s.opacity_track.get(),
        None => return,
    };
    let w = f32::from(track.size.width);
    if w <= 0.0 {
        return;
    }
    let frac = ((f32::from(x) - f32::from(track.origin.x)) / w).clamp(0.0, 1.0);
    let op = (frac * 255.0).round().clamp(0.0, 255.0) as u8;
    set_opacity(this, i, op, cx);
}

/// 微调单个图层的 `(left, top)` 偏移（与原始值一致时移除覆盖）。
fn nudge_offset<H: LayerHost>(this: &mut H, i: usize, dx: i64, dy: i64, cx: &mut Context<H>) {
    let changed = {
        let Some((l, s)) = this.layers_mut() else { return };
        let Some(info) = l.layers.get(i) else { return };
        let (x, y) = s.effective_offset(l, i);
        let (nx, ny) = (x.saturating_add(dx), y.saturating_add(dy));
        if (nx, ny) == (info.left, info.top) {
            s.offset_overrides.remove(&i);
        } else {
            s.offset_overrides.insert(i, (nx, ny));
        }
        (nx, ny) != (x, y)
    };
    if changed {
        recompose(this, cx);
    }
}

/// 选择本地 PNG 文件替换指定像素层并立即刷新缩略图与合成预览。
fn replace_layer_png<H: LayerHost>(this: &mut H, i: usize, cx: &mut Context<H>) {
    let key = this.layers_key();
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(tr!("选择替换这一层的 PNG 图片", "Choose a PNG image to replace this layer").into()),
    });
    cx.spawn(async move |weak, cx| {
        let Some(path) = rx.await.ok().and_then(Result::ok).flatten().and_then(|v| v.into_iter().next()) else { return };
        let decoded = cx
            .background_executor()
            .spawn(async move {
                let raw = std::fs::read(&path)?;
                let img = ::image::load_from_memory(&raw)?.to_rgba8();
                let (w, h) = (img.width(), img.height());
                let png_bytes = if raw.starts_with(b"\x89PNG\r\n\x1a\n") {
                    raw
                } else {
                    let mut buf = std::io::Cursor::new(Vec::new());
                    img.write_to(&mut buf, ::image::ImageFormat::Png)?;
                    buf.into_inner()
                };
                let frame = Frame { width: w, height: h, channels: 4, pixels: img.into_raw(), delay_ms: 0 };
                let tex = render_image(&frame)?;
                let thumb = render_image(&shrink(&frame)?)?;
                Ok::<_, anyhow::Error>((png_bytes, Arc::new(frame), tex, thumb))
            })
            .await;
        let _ = weak.update(cx, |this, cx| {
            let same = this.layers_key() == key;
            if !same {
                if let Ok((_, _, tex, thumb)) = decoded {
                    cx.drop_image(tex, None);
                    cx.drop_image(thumb, None);
                }
                return;
            }
            match decoded {
                Ok((png_bytes, frame, tex, thumb)) => {
                    if let Some((_, s)) = this.layers_mut() {
                        s.error = None;
                        s.replaced_pngs.insert(i, png_bytes);
                        s.replaced_frames.insert(i, frame.clone());
                        if let Some((old, _)) = s.singles.insert(i, (tex, frame)) {
                            cx.drop_image(old, None);
                        }
                        if let Some(old) = s.thumbs.insert(i, thumb) {
                            cx.drop_image(old, None);
                        }
                    }
                    recompose(this, cx);
                }
                Err(e) => {
                    if let Some((_, s)) = this.layers_mut() {
                        s.error = Some(trf!("读取替换图片失败：{e:#}", "Failed to load replacement image: {e:#}"));
                    }
                }
            }
            cx.notify();
        });
    })
    .detach();
}

/// 选中一层（保持选中，不再二次点击取消）。
pub fn select<H: LayerHost>(this: &mut H, i: usize, cx: &mut Context<H>) {
    let Some((_, s)) = this.layers_mut() else { return };
    s.selected = Some(i);
    let fetch = s.only.then_some(i);
    if let Some(i) = fetch {
        fetch_single(this, i, cx);
    }
    cx.notify();
}

/// 键盘 `↑` / `↓` 在当前可见图层行中步进选中项。
pub fn step_selected<H: LayerHost>(this: &mut H, delta: isize, cx: &mut Context<H>) {
    let next = {
        let Some((l, s)) = this.layers() else { return };
        let rows = s.visible_rows(&l.layers);
        if rows.is_empty() {
            return;
        }
        let cur = s.selected.and_then(|sel| rows.iter().position(|r| r.index == sel));
        let pos = match cur {
            Some(p) => (p as isize + delta).clamp(0, rows.len().saturating_sub(1) as isize) as usize,
            None if delta >= 0 => 0,
            None => rows.len().saturating_sub(1),
        };
        (pos, rows[pos].index)
    };
    if let Some((_, s)) = this.layers_mut() {
        s.selected = Some(next.1);
        s.list_scroll.scroll_to_item(next.0, if delta < 0 { ScrollStrategy::Top } else { ScrollStrategy::Bottom });
        if s.only {
            fetch_single(this, next.1, cx);
        }
    }
    cx.notify();
}

/// 键盘 `Space` 切换当前选中图层的显隐状态。
pub fn toggle_selected_eye<H: LayerHost>(this: &mut H, cx: &mut Context<H>) {
    let Some(sel) = this.layers().and_then(|(_, s)| s.selected) else { return };
    toggle_eye(this, sel, false, cx);
    if let Some((_, s)) = this.layers_mut() {
        s.eye_drag = None;
    }
    cx.notify();
}

/// 只看选中的这一层（开 / 关）；`at` 给了就先选中它。
pub fn set_only<H: LayerHost>(this: &mut H, at: Option<usize>, on: bool, cx: &mut Context<H>) {
    let Some((_, s)) = this.layers_mut() else { return };
    if at.is_some() {
        s.selected = at;
    }
    s.only = on;
    let fetch = s.selected.filter(|_| on);
    if let Some(i) = fetch {
        fetch_single(this, i, cx);
    }
    cx.notify();
}

/// 折起 / 展开单个层组。
fn toggle_fold<H: LayerHost>(this: &mut H, i: usize) {
    if let Some((_, s)) = this.layers_mut() {
        if !s.closed.remove(&i) {
            s.closed.insert(i);
        }
        s.bump_rows();
    }
}

/// 全部展开（`true`）或全部折叠（`false`）层组。
fn fold_all<H: LayerHost>(this: &mut H, expand: bool) {
    if let Some((l, s)) = this.layers_mut() {
        if expand {
            s.closed.clear();
        } else {
            s.closed = l.layers.iter().enumerate().filter(|(_, x)| x.group).map(|(i, _)| i).collect();
        }
        s.bump_rows();
    }
}

fn hint(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text = text.into();
    move |_, cx| tip(text.clone(), cx)
}

/// 选中的层的位置、大小，照 Photoshop 属性面板的写法。
fn geometry(x: &LayerInfo) -> String {
    trf!("X {}  Y {}  W {}  H {} 像素", "X {}  Y {}  W {}  H {} px", x.left, x.top, x.width, x.height)
}

fn percent(opacity: u8) -> u32 {
    (u32::from(opacity) * 100 + 127) / 255
}

/// 一层的悬停说明：完整的名字、种类、混合、不透明度、位置大小；没有像素的层写明是什么。
fn row_hint(x: &LayerInfo) -> String {
    let kind = if x.group {
        tr!("层组", "Group")
    } else if x.pixels {
        tr!("图层", "Layer")
    } else {
        tr!("占位图层（没有像素）", "Placeholder layer (no pixels)")
    };
    let mut out = format!("{}\n{kind} · {} · {} {}%\n{}", x.name, x.blend_title, tr!("不透明度", "Opacity"), percent(x.opacity), geometry(x));
    if x.exclusive {
        out.push('\n');
        out.push_str(tr!(
            "组里的层互相替换，一次只显示一层（游戏的数据这样定）",
            "The layers in this group replace each other; one is shown at a time (as the game's data says)"
        ));
    }
    if let Some(n) = &x.note {
        out.push('\n');
        out.push_str(n);
    }
    for line in props(x) {
        out.push('\n');
        out.push_str(&line);
    }
    out
}

/// 引擎读出的别的属性，一行一个（`名称：值`）。
fn props(x: &LayerInfo) -> Vec<String> {
    x.props.iter().map(|(k, v)| format!("{k}{}{v}", tr!("：", ": "))).collect()
}

/// 虚拟化列表中的单行视图。
fn row<H: LayerHost>(l: &Layered, s: &LayerState, lr: LayerRow, has_menu: bool, cx: &mut Context<H>) -> AnyElement {
    let i = lr.index;
    let Some(x) = l.layers.get(i) else { return div().into_any_element() };
    let on = s.own.get(i).copied().unwrap_or(false);
    let sel = s.selected == Some(i);
    let dim = lr.hidden_above;
    let fg_main = if sel {
        if on && !dim { on_accent() } else { on_accent_muted() }
    } else if on && !dim {
        text()
    } else {
        secondary()
    };
    let fg_sub = if sel { on_accent_muted() } else { secondary() };
    let fg_dim = if sel { on_accent_muted() } else { tertiary() };
    let eye_color = if sel {
        if dim { on_accent_muted() } else { on_accent() }
    } else if dim {
        tertiary()
    } else {
        text()
    };
    let eye = div()
        .id(("layer-eye", i))
        .relative()
        .flex_none()
        .w(px(28.))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .border_r_1()
        .border_color(if sel { rgba(0xffffff26) } else { rgb(border()) })
        .cursor_pointer()
        .hover(move |st| st.bg(if sel { rgba(0xffffff1a) } else { rgb(control_hover()) }))
        .child(crate::touch::no_pan_overlay())
        .when(on, |d| d.child(icon(ICON_EYE, 15., eye_color)))
        .when(!has_menu, |d| {
            d.tooltip(hint(tr!(
                "显示 / 隐藏（按住拖过别的层连着改）；Alt + 点：只显示这一层（再点恢复）",
                "Show / hide (drag over other layers to change them too); Alt + click: show only this layer (again to restore)"
            )))
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                if let Some((_, s)) = this.layers_mut() {
                    window.focus(&s.focus);
                }
                toggle_eye(this, i, ev.modifiers.alt, cx);
                cx.notify();
            }),
        )
        .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
            if ev.pressed_button == Some(MouseButton::Left) {
                drag_eye(this, i, cx);
                cx.notify();
            }
        }));
    let open = !s.closed.contains(&i) || !s.query.is_empty();
    let is_group = x.group;
    let caret = if is_group {
        div()
            .id(("layer-fold", i))
            .flex_none()
            .size(px(16.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .child(icon(if open { ICON_CARET_DOWN } else { ICON_CARET_RIGHT }, 11., fg_sub))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    if let Some((_, s)) = this.layers_mut() {
                        window.focus(&s.focus);
                    }
                    toggle_fold(this, i);
                    cx.notify();
                }),
            )
            .into_any_element()
    } else {
        div().flex_none().w(px(16.)).into_any_element()
    };
    let framed = || {
        div()
            .relative()
            .flex_none()
            .size(px(THUMB))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(2.))
            .border_1()
            .border_color(if sel { rgba(0xffffff55) } else { rgb(border()) })
            .overflow_hidden()
    };
    let plain = || div().flex_none().size(px(THUMB)).flex().items_center().justify_center();
    let thumb = if x.group {
        plain().child(icon(if open { ICON_FOLDER_OPEN } else { ICON_FOLDER }, 17., fg_sub))
    } else if x.pixels {
        match s.thumbs.get(&i) {
            Some(t) => framed()
                .child(canvas(|_, _, _| {}, |b, (), window, _| paint_checker(window, b, true)).absolute().size_full())
                .child(img(ImageSource::Render(t.clone())).relative().size_full().object_fit(ObjectFit::Contain)),
            None => framed().bg(rgb(control())).child(icon(ICON_PICTURE, 14., tertiary())),
        }
    } else {
        let ph_col = if sel { on_accent() } else { crate::theme::studio().guide_placeholder };
        div()
            .flex_none()
            .size(px(THUMB))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(2.))
            .border_1()
            .border_dashed()
            .border_color(rgb(ph_col))
            .bg(rgba(vnab_studio::StudioTheme::with_alpha(ph_col, 0x1a)))
            .child(icon(ICON_PLACEHOLDER, 16., ph_col))
    };
    let shown_name = x.label.clone().unwrap_or_else(|| x.name.clone());
    let modified = s.layer_modified(l, i);
    let mut item = div()
        .id(("layer-row", i))
        .w_full()
        .h(px(ROW))
        .flex()
        .items_center()
        .gap_1()
        .pr(px(crate::scrollbar::GUTTER))
        .border_b_1()
        .border_color(rgb(border()))
        .bg(rgb(if sel { selected() } else { panel() }))
        .hover(move |st| if sel { st } else { st.bg(rgba(hover())) })
        .cursor_pointer()
        .child(eye)
        .child(div().flex_none().w(px(INDENT * lr.depth as f32)))
        .child(caret)
        .child(thumb)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(12.5))
                .text_color(rgb(fg_main))
                .when(!x.pixels && !x.group, |d| d.italic())
                .child(shown_name),
        )
        .when(modified, |d| d.child(div().flex_none().size(px(6.)).rounded(px(3.)).bg(rgb(if sel { on_accent() } else { accent() }))))
        .when(x.exclusive, |d| d.child(icon(ICON_LINK, 12., fg_dim)));
    if !has_menu {
        item = item.tooltip(hint(row_hint(x)));
    }
    item.on_mouse_down(
        MouseButton::Left,
        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
            if let Some((_, s)) = this.layers_mut() {
                window.focus(&s.focus);
            }
            if ev.click_count >= 2 {
                if is_group {
                    toggle_fold(this, i);
                    cx.notify();
                } else {
                    let next_only = !(this.layers().is_some_and(|(_, s)| s.only && s.selected == Some(i)));
                    set_only(this, Some(i), next_only, cx);
                }
            } else {
                select(this, i, cx);
            }
        }),
    )
    .on_mouse_down(
        MouseButton::Right,
        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            if let Some((_, s)) = this.layers_mut() {
                window.focus(&s.focus);
                s.selected = Some(i);
            }
            this.open_layer_menu(ev.position, i, cx);
        }),
    )
    .into_any_element()
}

/// 顶上属性条：当前层名 + 混合模式徽标 + 不透明度进度条（支持就地编辑时可点击/拖动调值）+ 几何与 X/Y 偏移微调。
fn head_bar<H: LayerHost>(l: &Layered, s: &LayerState, selected: Option<(usize, &LayerInfo)>, editable: bool, cx: &mut Context<H>) -> Div {
    let tip_text = if editable {
        tr!(
            "拖动或点击不透明度条可就地修改当前层；双击百分比还原默认值；下方可微调 X / Y 位置",
            "Click or drag the opacity bar to edit in place; double-click % to restore default; nudge X / Y below"
        )
    } else {
        tr!(
            "按文件里记录的只读属性显示：引擎按游戏数据合成，不改动原文件的混合模式与不透明度",
            "Read-only layer properties from the file: the engine composes by the game's data without altering blend mode or opacity"
        )
    };
    let (name, blend, pct, frac, geom, op_edited, off_edited) = match selected {
        Some((i, info)) => {
            let shown = info.label.clone().unwrap_or_else(|| info.name.clone());
            let op = s.effective_opacity(l, i);
            let pct = percent(op);
            let frac = f32::from(op) / 255.0;
            let (left, top) = s.effective_offset(l, i);
            let (w, h) = s.effective_size(l, i);
            let geom = if info.group && w == 0 && h == 0 {
                trf!("层组 · 画布 {} × {} 像素", "Group · Canvas {} × {} px", l.width, l.height)
            } else {
                trf!("X {}  Y {}  W {}  H {} 像素", "X {}  Y {}  W {}  H {} px", left, top, w, h)
            };
            (shown, info.blend_title.clone(), format!("{pct}%"), frac, geom, s.opacity_overrides.contains_key(&i), s.offset_overrides.contains_key(&i))
        }
        None => (
            tr!("画布", "Canvas").to_owned(),
            "—".to_owned(),
            "—".to_owned(),
            0.0,
            trf!("画布 W {}  H {} 像素", "Canvas W {}  H {} px", l.width, l.height),
            false,
            false,
        ),
    };
    let op_track_cell = s.opacity_track.clone();
    let sel_idx = selected.map(|(i, _)| i);
    let mut op_bar = div()
        .id("layers-opacity-track")
        .relative()
        .w(px(if editable { 54. } else { 36. }))
        .h(px(14.))
        .flex()
        .items_center()
        .child(
            canvas(
                move |b, window, _| {
                    op_track_cell.set(b);
                    crate::touch::no_pan(window, b);
                },
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .child(
            div()
                .w_full()
                .h(px(5.))
                .rounded(px(3.))
                .bg(rgb(control()))
                .overflow_hidden()
                .child(div().h_full().w(relative(frac.clamp(0.0, 1.0))).rounded(px(3.)).bg(rgb(accent()))),
        );
    if editable && let Some(i) = sel_idx {
        op_bar = op_bar.cursor_pointer().on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                if let Some((_, st)) = this.layers_mut() {
                    st.opacity_drag = Some(i);
                }
                drag_opacity_at(this, i, ev.position.x, cx);
                cx.notify();
            }),
        );
    }
    let mut pct_el = div()
        .id("layers-opacity-pct")
        .w(px(34.))
        .text_right()
        .font_family(MONO_FONT)
        .text_size(px(11.))
        .text_color(rgb(if op_edited { accent_text() } else { secondary() }))
        .child(pct);
    if editable && let Some((i, info)) = selected {
        let orig_op = info.opacity;
        pct_el = pct_el.cursor_pointer().on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                if ev.click_count >= 2 {
                    cx.stop_propagation();
                    set_opacity(this, i, orig_op, cx);
                    cx.notify();
                }
            }),
        );
    }
    let row1 = div()
        .id("layers-props-head")
        .h(px(24.))
        .flex()
        .items_center()
        .gap(px(6.))
        .tooltip(hint(tip_text))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(text()))
                .child(name),
        )
        .child(
            div()
                .flex_none()
                .px(px(7.))
                .py(px(1.))
                .rounded(px(10.))
                .bg(rgb(control()))
                .border_1()
                .border_color(rgb(border()))
                .text_size(px(11.))
                .text_color(rgb(secondary()))
                .child(blend),
        )
        .child(div().flex_none().flex().items_center().gap(px(4.)).child(op_bar).child(pct_el));
    let row2 = div()
        .h(px(16.))
        .flex()
        .items_center()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .font_family(MONO_FONT)
        .text_size(px(10.5))
        .text_color(rgb(if off_edited { accent_text() } else { secondary() }))
        .child(geom);
    let nudge_row = if editable
        && let Some((i, info)) = selected
        && !info.group
    {
        let mk_nudge = |id: &'static str, label: &'static str, dx: i64, dy: i64, cx: &mut Context<H>| {
            div()
                .id(id)
                .px(px(4.))
                .h(px(18.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(3.))
                .bg(rgb(control()))
                .border_1()
                .border_color(rgb(border()))
                .font_family(MONO_FONT)
                .text_size(px(10.))
                .text_color(rgb(text()))
                .cursor_pointer()
                .hover(|st| st.bg(rgb(control_hover())))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    nudge_offset(this, i, dx, dy, cx);
                    cx.notify();
                }))
        };
        let mut r = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(3.))
            .child(div().font_family(MONO_FONT).text_size(px(10.)).text_color(rgb(secondary())).child("X"))
            .child(mk_nudge("ln-xm10", "-10", -10, 0, cx))
            .child(mk_nudge("ln-xm1", "-1", -1, 0, cx))
            .child(mk_nudge("ln-xp1", "+1", 1, 0, cx))
            .child(mk_nudge("ln-xp10", "+10", 10, 0, cx))
            .child(div().pl(px(4.)).font_family(MONO_FONT).text_size(px(10.)).text_color(rgb(secondary())).child("Y"))
            .child(mk_nudge("ln-ym10", "-10", 0, -10, cx))
            .child(mk_nudge("ln-ym1", "-1", 0, -1, cx))
            .child(mk_nudge("ln-yp1", "+1", 0, 1, cx))
            .child(mk_nudge("ln-yp10", "+10", 0, 10, cx));
        if off_edited {
            r = r.child(
                div()
                    .id("ln-off-reset")
                    .px(px(5.))
                    .h(px(18.))
                    .flex()
                    .items_center()
                    .rounded(px(3.))
                    .cursor_pointer()
                    .text_size(px(10.))
                    .text_color(rgb(accent_text()))
                    .hover(|st| st.bg(rgba(hover())))
                    .tooltip(hint(tr!("还原原始位置", "Restore original offset")))
                    .child("↺")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some((_, st)) = this.layers_mut() {
                            st.offset_overrides.remove(&i);
                        }
                        recompose(this, cx);
                        cx.notify();
                    })),
            );
        }
        Some(r)
    } else {
        None
    };
    div().flex().flex_col().gap(px(3.)).px(px(8.)).py(px(6.)).border_b_1().border_color(rgb(border())).child(row1).child(row2).children(nudge_row).when_some(
        selected.map(|x| x.1),
        |d, x| {
            d.children(props(x).into_iter().enumerate().map(|(idx, line)| {
                div()
                    .id(("layer-prop", idx))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(10.5))
                    .text_color(rgb(secondary()))
                    .tooltip(hint(line.clone()))
                    .child(line)
            }))
        },
    )
}

/// 搜索框 + 三态筛选（全部 / 可见 / 有像素）+ 展开/折叠全部层组。
fn filter_bar<H: LayerHost>(l: &Layered, s: &LayerState, shown: usize, cx: &mut Context<H>) -> Div {
    let has_groups = l.layers.iter().any(|x| x.group);
    let fchip = |id: &'static str, label: &'static str, f: LayerFilter, cx: &mut Context<H>| {
        chip(id, label, s.filter == f).h(px(20.)).px(px(6.)).text_size(px(11.)).on_click(cx.listener(move |this, _, _, cx| {
            if let Some((_, st)) = this.layers_mut() {
                st.filter = f;
                st.bump_rows();
            }
            cx.notify();
        }))
    };
    let fold_btn = |id: &'static str, label: &'static str, tip_text: &'static str, expand: bool, cx: &mut Context<H>| {
        div()
            .id(id)
            .flex_none()
            .h(px(20.))
            .px(px(5.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .text_size(px(11.))
            .text_color(rgb(if has_groups { secondary() } else { tertiary() }))
            .when(has_groups, |d| {
                d.cursor_pointer().hover(|st| st.bg(rgb(control_hover())).text_color(rgb(text()))).on_click(cx.listener(move |this, _, _, cx| {
                    fold_all(this, expand);
                    cx.notify();
                }))
            })
            .tooltip(hint(tip_text))
            .child(label)
    };
    let count_label = if shown == l.layers.len() { format!("{shown}") } else { format!("{shown}/{}", l.layers.len()) };
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(5.))
        .px(px(8.))
        .py(px(6.))
        .border_b_1()
        .border_color(rgb(border()))
        .child(div().w_full().min_w_0().child(s.search.clone()))
        .child(
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(3.))
                .child(fchip("lf-all", tr!("全部", "All"), LayerFilter::All, cx))
                .child(fchip("lf-px", tr!("有像素", "Pixels"), LayerFilter::Pixels, cx))
                .child(fchip("lf-ph", tr!("占位", "Box"), LayerFilter::Placeholder, cx))
                .child(fchip("lf-vis", tr!("仅可见", "Visible"), LayerFilter::Visible, cx))
                .child(div().flex_1())
                .child(fold_btn("lf-exp", "⊞", tr!("全部展开层组", "Expand all groups"), true, cx))
                .child(fold_btn("lf-col", "⊟", tr!("全部折叠层组", "Collapse all groups"), false, cx))
                .child(div().flex_none().font_family(MONO_FONT).text_size(px(10.5)).text_color(rgb(secondary())).child(count_label)),
        )
}

/// 底部图标栏的一个按钮。
fn bar_button<H: LayerHost>(
    id: &'static str, path: &'static str, tip_text: &'static str, enabled: bool, cx: &mut Context<H>, act: impl Fn(&mut H, &mut Context<H>) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .flex_none()
        .size(px(26.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .when(enabled, |d| d.cursor_pointer().hover(|st| st.bg(rgb(control_hover()))).active(|st| st.bg(rgb(control_active()))))
        .child(icon(path, 16., if enabled { text() } else { tertiary() }))
        .tooltip(hint(tip_text))
        .when(enabled, |d| {
            d.on_click(cx.listener(move |this, _, _, cx| {
                act(this, cx);
                cx.notify();
            }))
        })
        .into_any_element()
}

/// 拖动的时候跟着整个窗口的鼠标（移出面板也算），松开结束：眼睛格的连续切换、面板宽度。
fn tracker<H: LayerHost>(cx: &mut Context<H>) -> impl IntoElement {
    let weak = cx.entity().downgrade();
    canvas(
        |_, _, _| {},
        move |_, (), window, _| {
            let w = weak.clone();
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let _ = w.update(cx, |this, cx| {
                    let pressed = ev.pressed_button == Some(MouseButton::Left);
                    let (resize, op_drag) = match this.layers_mut() {
                        Some((_, s)) => {
                            if !pressed {
                                let resized = s.resize.is_some();
                                s.eye_drag = None;
                                s.resize = None;
                                s.opacity_drag = None;
                                if resized {
                                    this.finish_layers_resize();
                                }
                                return;
                            }
                            (s.resize, s.opacity_drag)
                        }
                        None => return,
                    };
                    if let Some((x0, w0)) = resize {
                        let width = (w0 - (f32::from(ev.position.x) - x0)).clamp(PANEL_W.0, PANEL_W.1);
                        this.set_layers_width(width);
                        cx.notify();
                    } else if let Some(idx) = op_drag {
                        drag_opacity_at(this, idx, ev.position.x, cx);
                        cx.notify();
                    }
                });
            });
            let w = weak.clone();
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble && ev.button == MouseButton::Left {
                    let _ = w.update(cx, |this, _| {
                        let resized = this.layers_mut().is_some_and(|(_, s)| {
                            let r = s.resize.is_some();
                            s.eye_drag = None;
                            s.resize = None;
                            s.opacity_drag = None;
                            r
                        });
                        if resized {
                            this.finish_layers_resize();
                        }
                    });
                }
            });
        },
    )
    .absolute()
    .size_0()
}

/// 图层面板（宿主放在舞台右边或嵌入查看器右栏）。第一次画时在后台取缩略图。
pub fn layer_panel<H: LayerHost>(this: &H, window: &mut Window, cx: &mut Context<H>) -> AnyElement {
    if this.layers().is_some_and(|(_, s)| !s.thumbs_asked) {
        cx.spawn(async move |weak, cx| weak.update(cx, fetch_thumbs)).detach();
    }
    let width = this.layers_width();
    let embedded = this.embedded();
    let Some((l, s)) = this.layers() else { return div().into_any_element() };
    if s.refocus.replace(false) {
        window.focus(&s.focus);
    }
    let rows = s.visible_rows(&l.layers);
    let shown = rows.len();
    let selected = s.selected.and_then(|i| l.layers.get(i).map(|x| (i, x)));
    let status = if s.busy {
        Some((tr!("合成中…", "Composing…").to_owned(), secondary()))
    } else if s.fetching.is_some() {
        Some((tr!("取这一层的图…", "Getting the layer image…").to_owned(), secondary()))
    } else {
        s.error.clone().map(|e| (e, danger()))
    };
    let title = div()
        .flex()
        .items_center()
        .gap_1()
        .pl(px(8.))
        .pr(px(if embedded { 8. } else { 28. }))
        .h(px(28.))
        .border_b_1()
        .border_color(rgb(border()))
        .child(
            div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).child(trf!(
                "图层（{}）",
                "Layers ({})",
                l.layers.len()
            )),
        )
        .child(
            chip("layer-frame", tr!("层框", "Bounds"), s.show_frame)
                .flex_none()
                .h(px(22.))
                .px(px(6.))
                .tooltip(hint(tr!("在画布上显示 / 隐藏选中图层的虚线边框", "Show or hide the dashed bounds of the selected layer on the canvas")))
                .on_click(cx.listener(|this, _, _, cx| {
                    let on = !this.layers().is_some_and(|(_, s)| s.show_frame);
                    if let Some((_, s)) = this.layers_mut() {
                        s.show_frame = on;
                    }
                    this.set_layer_frame(on);
                    cx.notify();
                })),
        )
        .child(
            chip("layer-only", tr!("只看这一层", "This layer only"), s.only)
                .flex_none()
                .h(px(22.))
                .px(px(7.))
                .tooltip(hint(tr!(
                    "只显示选中的层自己的像素，按它的位置放在画布上（双击一行亦可切换）",
                    "Show only the selected layer's own pixels, placed on the canvas (or double-click a row)"
                )))
                .on_click(cx.listener(|this, _, _, cx| {
                    let on = !this.layers().is_some_and(|(_, s)| s.only);
                    set_only(this, None, on, cx);
                })),
        );
    let has_menu = this.has_layer_menu();
    let list = crate::scrollbar::list(
        "layer-list",
        shown,
        &s.list_scroll,
        cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
            let Some((l, s)) = this.layers() else { return Vec::new() };
            let rows = s.visible_rows(&l.layers);
            range.filter_map(|idx| rows.get(idx).copied().map(|lr| row(l, s, lr, has_menu, cx))).collect()
        }),
    )
    .flex_1()
    .min_h_0();
    let editable = this.can_save_layers();
    let has_edits = s.has_edits(l);
    let pixels = selected.is_some_and(|(_, x)| x.pixels);
    let any_pixels = l.layers.iter().any(|x| x.pixels);
    let sel = selected.map(|(i, _)| i);
    let dragging = s.resize.is_some() || s.eye_drag.is_some() || s.opacity_drag.is_some();
    let head = head_bar(l, s, selected, editable, cx);
    let filters = filter_bar(l, s, shown, cx);
    // 仅在存在未保存的就地图层编辑时显示保存条；导出 / 导入动作一律注册在右键菜单，不占用图层列表空间。
    let edit_bar = (editable && has_edits).then(|| {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(4.))
            .px(px(6.))
            .py(px(5.))
            .border_t_1()
            .border_color(rgb(border()))
            .child(button("layers-save-edits", tr!("保存图层修改", "Save layer edits"), true, true).h(px(22.)).px(px(8.)).text_size(px(11.)).on_click(
                cx.listener(|this, _, _, cx| {
                    let patch = this.layers().map(|(l, s)| build_layers_patch(&l.layers, &s.own, &s.opacity_overrides, &s.offset_overrides, &s.replaced_pngs));
                    if let Some(patch) = patch
                        && !patch.is_empty()
                    {
                        this.save_layers_patch(patch.into_bytes(), cx);
                    }
                }),
            ))
            .child(
                button("layers-discard-edits", tr!("放弃修改", "Discard"), false, true)
                    .h(px(22.))
                    .px(px(8.))
                    .text_size(px(11.))
                    .on_click(cx.listener(|this, _, _, cx| reset(this, false, cx))),
            )
    });
    let bottom = div()
        .flex()
        .items_center()
        .justify_end()
        .gap_1()
        .px(px(6.))
        .h(px(32.))
        .border_t_1()
        .border_color(rgb(border()))
        .child(bar_button(
            "layers-export-one",
            ICON_EXPORT_LAYER,
            tr!("导出选中的这一层 PNG…", "Export the selected layer as PNG…"),
            pixels,
            cx,
            move |this, cx| {
                if let Some(i) = sel {
                    this.export_layers(LayerExport::Layer(i), cx);
                }
            },
        ))
        .child(bar_button(
            "layers-export-all",
            ICON_FOLDER,
            tr!("导出全部图层 PNG（文件夹）…", "Export all layers as PNG (folder)…"),
            any_pixels,
            cx,
            |this, cx| this.export_layers(LayerExport::AllLayers, cx),
        ))
        .child(bar_button(
            "layers-export-shown",
            ICON_EXPORT_IMAGE,
            tr!("导出当前显示的整图 PNG…", "Export the picture as shown as PNG…"),
            true,
            cx,
            |this, cx| this.export_layers(LayerExport::Shown, cx),
        ))
        .child(div().w(px(1.)).h(px(18.)).bg(rgb(border())))
        .when(l.source.variants().is_empty(), |bar| {
            bar.child(bar_button(
                "layers-all",
                ICON_LAYERS_ALL,
                tr!("全部显示：每一层、每个层组", "Show all: every layer and group"),
                true,
                cx,
                |this, cx| reset(this, true, cx),
            ))
        })
        .child(bar_button(
            "layers-reset",
            ICON_RESET,
            if l.source.variants().is_empty() {
                tr!(
                    "还原为游戏默认显示状态（依据文件、立绘定义与界面数据）",
                    "Restore the game's default visibility (from file, sprite definition, and UI data)"
                )
            } else {
                tr!("只显示默认底图，关闭其他表情差分", "Show only the default base image and hide other face variants")
            },
            true,
            cx,
            |this, cx| reset(this, false, cx),
        ));
    let mut col = div()
        .id("layers-panel")
        .track_focus(&s.focus)
        .relative()
        .h_full()
        .flex()
        .flex_col()
        .bg(rgb(panel()))
        .when(embedded, |d| d.flex_1().min_h_0().w_full())
        .when(!embedded, |d| d.flex_none().w(px(width)).border_l_1().border_color(rgb(border())))
        .child(title)
        .child(head)
        .child(filters);
    if let Some((msg, color)) = status {
        col = col.child(div().px(px(8.)).py(px(4.)).text_size(px(11.5)).text_color(rgb(color)).child(msg));
    }
    col = col.child(list).children(edit_bar).child(bottom);
    if !embedded {
        let handle = div()
            .id("layers-resize")
            .absolute()
            .left(px(-3.))
            .top_0()
            .bottom_0()
            .w(px(6.))
            .cursor(CursorStyle::ResizeLeftRight)
            .child(crate::touch::no_pan_overlay())
            .tooltip(hint(tr!("拖动调宽，双击还原", "Drag to resize; double-click to restore")))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if ev.click_count >= 2 {
                        this.set_layers_width(PANEL_W.2);
                        this.finish_layers_resize();
                    } else if let Some((_, s)) = this.layers_mut() {
                        s.resize = Some((f32::from(ev.position.x), width));
                    }
                    cx.notify();
                }),
            );
        col = col.child(handle);
    }
    if dragging {
        col = col.child(tracker(cx));
    }
    col.into_any_element()
}

/// 舞台上画选中的层的选框：Photoshop 的选框（黑白相间的虚线）。
pub fn paint_marquee(r: Bounds<Pixels>, window: &mut Window) {
    window.paint_quad(outline(r, rgb(0xffffff), BorderStyle::Solid));
    window.paint_quad(outline(r, rgb(0x000000), BorderStyle::Dashed));
}

// ---------------------------------------------------------------------- 主窗口的预览

impl LayerHost for crate::app::Browser {
    fn layers(&self) -> Option<(&Layered, &LayerState)> {
        let p = self.preview.as_ref()?;
        match (&p.content.body, p.layers.as_ref()) {
            (Body::Layered(l), Some(s)) => Some((l, s)),
            _ => None,
        }
    }

    fn layers_mut(&mut self) -> Option<(&Layered, &mut LayerState)> {
        let p: &mut Preview = self.preview.as_mut()?;
        match (&p.content.body, p.layers.as_mut()) {
            (Body::Layered(l), Some(s)) => Some((l, s)),
            _ => None,
        }
    }

    fn layers_key(&self) -> Option<String> {
        self.preview.as_ref().map(|p| p.content.key.clone())
    }

    fn export_layers(&mut self, what: LayerExport, cx: &mut Context<Self>) {
        let kind = match what {
            LayerExport::Layer(i) => super::ExportKind::Layer(i),
            LayerExport::Shown => super::ExportKind::Shown,
            LayerExport::AllLayers => super::ExportKind::AllLayers,
        };
        super::export::ask_and_export(self, kind, cx);
    }

    fn layers_width(&self) -> f32 {
        self.settings.layer_panel_w
    }

    fn set_layers_width(&mut self, w: f32) {
        self.settings.layer_panel_w = w;
    }

    fn finish_layers_resize(&mut self) {
        self.save_settings();
    }

    fn set_layer_frame(&mut self, on: bool) {
        self.settings.layer_frame = on;
        self.save_settings();
    }

    fn can_save_layers(&self) -> bool {
        self.preview.as_ref().is_some_and(|p| p.game.is_some() && matches!(p.content.body, Body::Layered(_)))
    }

    fn save_layers_patch(&mut self, patch: Vec<u8>, cx: &mut Context<Self>) {
        let Some((game, loc, name)) = self.preview.as_ref().and_then(|p| Some((p.game.clone()?, p.loc.clone(), p.content.name.clone()))) else {
            return;
        };
        let title = trf!("保存图层修改 — {}", "Save layer edits — {}", name);
        self.exec_write_item(game, loc, vnab_core::browse::action_id::WRITE_LAYERS, title, patch, cx);
    }

    fn layer_export_actions(&self) -> Vec<ExportAction> {
        self.preview.as_ref().map(|p| p.export_actions.clone()).unwrap_or_default()
    }

    fn layer_import_actions(&self) -> Vec<ImportAction> {
        self.preview.as_ref().map(|p| p.import_actions.clone()).unwrap_or_default()
    }

    fn run_layer_export_action(&mut self, act: ExportAction, cx: &mut Context<Self>) {
        let Some((game, loc)) = self.preview.as_ref().and_then(|p| Some((p.game.clone()?, p.loc.clone()))) else {
            return;
        };
        self.run_export_action(game, loc, act, cx);
    }

    fn run_layer_import_action(&mut self, act: ImportAction, cx: &mut Context<Self>) {
        let Some((game, loc)) = self.preview.as_ref().and_then(|p| Some((p.game.clone()?, p.loc.clone()))) else {
            return;
        };
        self.run_import_action(game, loc, act, cx);
    }

    fn has_layer_menu(&self) -> bool {
        self.has_popups()
    }

    fn open_layer_menu(&mut self, pos: Point<Pixels>, layer_idx: usize, cx: &mut Context<Self>) {
        if let Some(model) = build_layer_menu_model(self, layer_idx, crate::menu::BrowserAction::Layer) {
            self.open_context_menu("layers-menu", crate::menu::MenuAnchor::Cursor(pos), model, cx);
        }
    }

    fn open_input_menu(&mut self, input: Entity<TextInput>, pos: Point<Pixels>, cx: &mut Context<Self>) {
        self.open_text_input_menu(input, pos, cx);
    }
}

/// 紧凑 Photoshop 风格混合模式 + 不透明度单行栏（供双组停靠面板顶部图层页使用）。
fn blend_opacity_bar<H: LayerHost>(l: &Layered, s: &LayerState, selected: Option<(usize, &LayerInfo)>, editable: bool, cx: &mut Context<H>) -> Div {
    let (blend, pct, frac, op_edited) = match selected {
        Some((i, info)) => {
            let op = s.effective_opacity(l, i);
            (info.blend_title.clone(), format!("{}%", percent(op)), f32::from(op) / 255.0, s.opacity_overrides.contains_key(&i))
        }
        None => ("—".to_owned(), "—".to_owned(), 0.0, false),
    };
    let op_track_cell = s.opacity_track.clone();
    let sel_idx = selected.map(|(i, _)| i);
    let mut op_bar = div()
        .id("layers-dock-opacity-track")
        .relative()
        .w(px(if editable { 68. } else { 44. }))
        .h(px(16.))
        .flex()
        .items_center()
        .child(
            canvas(
                move |b, window, _| {
                    op_track_cell.set(b);
                    crate::touch::no_pan(window, b);
                },
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .child(
            div()
                .w_full()
                .h(px(5.))
                .rounded(px(3.))
                .bg(rgb(control()))
                .overflow_hidden()
                .child(div().h_full().w(relative(frac.clamp(0.0, 1.0))).rounded(px(3.)).bg(rgb(accent()))),
        );
    if editable && let Some(i) = sel_idx {
        op_bar = op_bar.cursor_pointer().on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                if let Some((_, st)) = this.layers_mut() {
                    st.opacity_drag = Some(i);
                }
                drag_opacity_at(this, i, ev.position.x, cx);
                cx.notify();
            }),
        );
    }
    let mut pct_el = div()
        .id("layers-dock-opacity-pct")
        .w(px(34.))
        .text_right()
        .font_family(MONO_FONT)
        .text_size(px(11.))
        .text_color(rgb(if op_edited { accent_text() } else { secondary() }))
        .child(pct);
    if editable && let Some((i, info)) = selected {
        let orig_op = info.opacity;
        pct_el = pct_el.cursor_pointer().on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                if ev.click_count >= 2 {
                    cx.stop_propagation();
                    set_opacity(this, i, orig_op, cx);
                    cx.notify();
                }
            }),
        );
    }
    div()
        .flex_none()
        .h(px(28.))
        .px(px(8.))
        .border_b_1()
        .border_color(rgb(border()))
        .flex()
        .items_center()
        .gap(px(6.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h(px(20.))
                .px(px(7.))
                .rounded(px(4.))
                .bg(rgb(control()))
                .border_1()
                .border_color(rgb(border()))
                .flex()
                .items_center()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(11.))
                .text_color(rgb(text()))
                .child(blend),
        )
        .child(div().flex_none().text_size(px(10.5)).text_color(rgb(tertiary())).child(tr!("不透明度", "Opacity")))
        .child(op_bar)
        .child(pct_el)
}

/// Photoshop 风格变换（Transform）2×2 网格 + 当前层元数据与引擎 `LayerInfo::props`。
fn layer_properties_tab(this: &crate::app::Browser, cx: &mut Context<crate::app::Browser>) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    let Some((l, s)) = this.layers() else { return div().into_any_element() };
    let selected = s.selected.and_then(|i| l.layers.get(i).map(|x| (i, x)));
    let editable = this.can_save_layers();
    let st = crate::theme::studio();

    let mut body = crate::scrollbar::area_with("layer-props-scroll", &p.studio.bot_scroll)
        .flex_1()
        .min_h_0()
        .w_full()
        .pr(px(crate::scrollbar::GUTTER))
        .p(px(8.))
        .flex()
        .flex_col()
        .gap(px(7.));

    let (title_text, kind_badge, w_val, h_val, x_val, y_val, off_edited) = match selected {
        Some((i, info)) => {
            let (left, top) = s.effective_offset(l, i);
            let (w, h) = s.effective_size(l, i);
            let kind = if info.group {
                tr!("层组", "Group")
            } else if info.pixels {
                tr!("像素层", "Pixel Layer")
            } else {
                tr!("占位定位框", "Placeholder Box")
            };
            (info.label.clone().unwrap_or_else(|| info.name.clone()), kind, w, h, left, top, s.offset_overrides.contains_key(&i))
        }
        None => (tr!("画布", "Canvas").to_owned(), tr!("文档", "Document"), i64::from(l.width), i64::from(l.height), 0, 0, false),
    };

    body = body.child(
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
                    .text_color(rgb(text()))
                    .child(title_text),
            )
            .child(
                div().flex_none().px(px(5.)).py(px(1.)).rounded(px(3.)).bg(rgb(control())).text_size(px(10.)).text_color(rgb(secondary())).child(kind_badge),
            ),
    );

    // 2×2 变换参数网格（W、H、X、Y）。
    let tf_cell = |axis: &'static str, val: i64, highlighted: bool| {
        div()
            .flex_1()
            .min_w_0()
            .h(px(24.))
            .px(px(6.))
            .rounded(px(4.))
            .bg(rgb(st.panel_alt))
            .border_1()
            .border_color(rgb(if highlighted { accent() } else { border() }))
            .flex()
            .items_center()
            .justify_between()
            .child(div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(tertiary())).child(axis))
            .child(div().font_family(MONO_FONT).text_size(px(11.)).text_color(rgb(if highlighted { accent_text() } else { text() })).child(format!("{val} px")))
    };
    body = body.child(
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(secondary())).child(tr!("变换", "Transform")))
            .child(div().flex().gap(px(4.)).child(tf_cell("W", w_val, false)).child(tf_cell("H", h_val, false)))
            .child(div().flex().gap(px(4.)).child(tf_cell("X", x_val, off_edited)).child(tf_cell("Y", y_val, off_edited))),
    );

    // 非编组图层可编辑时展示偏移微调按钮。
    if editable
        && let Some((i, info)) = selected
        && !info.group
    {
        let mk_nudge = |id: &'static str, label: &'static str, dx: i64, dy: i64, cx: &mut Context<crate::app::Browser>| {
            div()
                .id(id)
                .px(px(4.))
                .h(px(18.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(3.))
                .bg(rgb(control()))
                .border_1()
                .border_color(rgb(border()))
                .font_family(MONO_FONT)
                .text_size(px(10.))
                .text_color(rgb(text()))
                .cursor_pointer()
                .hover(|st| st.bg(rgb(control_hover())))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    nudge_offset(this, i, dx, dy, cx);
                    cx.notify();
                }))
        };
        let mut nr = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(3.))
            .child(div().font_family(MONO_FONT).text_size(px(10.)).text_color(rgb(secondary())).child("X"))
            .child(mk_nudge("ld-xm10", "-10", -10, 0, cx))
            .child(mk_nudge("ld-xm1", "-1", -1, 0, cx))
            .child(mk_nudge("ld-xp1", "+1", 1, 0, cx))
            .child(mk_nudge("ld-xp10", "+10", 10, 0, cx))
            .child(div().pl(px(4.)).font_family(MONO_FONT).text_size(px(10.)).text_color(rgb(secondary())).child("Y"))
            .child(mk_nudge("ld-ym10", "-10", 0, -10, cx))
            .child(mk_nudge("ld-ym1", "-1", 0, -1, cx))
            .child(mk_nudge("ld-yp1", "+1", 0, 1, cx))
            .child(mk_nudge("ld-yp10", "+10", 0, 10, cx));
        if off_edited {
            nr = nr.child(
                div()
                    .id("ld-off-reset")
                    .px(px(5.))
                    .h(px(18.))
                    .flex()
                    .items_center()
                    .rounded(px(3.))
                    .cursor_pointer()
                    .text_size(px(10.))
                    .text_color(rgb(accent_text()))
                    .hover(|st| st.bg(rgba(hover())))
                    .tooltip(hint(tr!("还原原始位置", "Restore original offset")))
                    .child("↺")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some((_, st)) = this.layers_mut() {
                            st.offset_overrides.remove(&i);
                        }
                        recompose(this, cx);
                        cx.notify();
                    })),
            );
        }
        body = body.child(nr);
    }

    // 引擎上报的 `LayerInfo::props` 属性与说明。
    if let Some((_, info)) = selected {
        if let Some(note) = &info.note {
            body = body.child(div().text_size(px(11.)).text_color(rgb(secondary())).child(note.clone()));
        }
        if !info.props.is_empty() {
            body = body.child(div().my(px(2.)).h(px(1.)).bg(rgb(border())));
            for (k, v) in &info.props {
                body = body.child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(6.))
                        .child(div().flex_none().w(px(92.)).text_size(px(11.)).text_color(rgb(tertiary())).child(k.clone()))
                        .child(div().flex_1().min_w_0().font_family(MONO_FONT).text_size(px(11.)).text_color(rgb(text())).child(v.clone())),
                );
            }
        }
    }
    body.into_any_element()
}

/// 分层图的预览：Photoshop 风格标尺/画布/状态栏 + 右侧双组停靠面板（上组：图层 | 通道；下组：属性 | 元数据 | 直方图）。
pub fn view(this: &crate::app::Browser, window: &mut Window, cx: &mut Context<crate::app::Browser>) -> AnyElement {
    if this.layers().is_some_and(|(_, s)| !s.thumbs_asked) {
        cx.spawn(async move |weak, cx| weak.update(cx, fetch_thumbs)).detach();
    }
    if this.layers().is_some_and(|(l, s)| !s.variant_busy && s.variant_next < l.source.variants().len()) {
        cx.spawn(async move |weak, cx| weak.update(cx, fetch_variant_thumbs)).detach();
    }
    let st = crate::theme::studio();
    let side = if this.settings.layer_panel
        && let Some(p) = &this.preview
        && let Some((l, s)) = this.layers()
    {
        if s.refocus.replace(false) {
            window.focus(&s.focus);
        }
        let width = this.layers_width();
        let rows = s.visible_rows(&l.layers);
        let shown = rows.len();
        let selected = s.selected.and_then(|i| l.layers.get(i).map(|x| (i, x)));
        let editable = this.can_save_layers();
        let has_edits = s.has_edits(l);
        let pixels = selected.is_some_and(|(_, x)| x.pixels);
        let any_pixels = l.layers.iter().any(|x| x.pixels);
        let sel = selected.map(|(i, _)| i);
        let dragging = s.resize.is_some() || s.eye_drag.is_some() || s.opacity_drag.is_some();
        let has_menu = this.has_layer_menu();
        let stats = super::studio::active_stats(p);
        let has_alpha = stats.as_ref().is_some_and(|x| x.has_alpha);
        let rep = p.content.inspect.as_deref();

        // 上组标题栏：图层 (N) | 通道，右侧附边界框 / 独显 / 折叠按钮。
        let top_tabs = vec![
            vnab_studio::DockTab::new("ld-layers", tr!("图层", "Layers")).with_badge(l.layers.len().to_string()),
            vnab_studio::DockTab::new("ld-channels", tr!("通道", "Channels")),
        ];
        let top_active = p.studio.layer_top_tab.min(1);
        let top_group = vnab_studio::DockGroup::new("layer-dock-top", top_tabs, top_active, p.studio.top_collapsed);
        let trailing = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(3.))
            .child(
                chip("layer-frame", tr!("层框", "Bounds"), s.show_frame)
                    .h(px(20.))
                    .px(px(5.))
                    .text_size(px(10.5))
                    .tooltip(hint(tr!("在画布上显示 / 隐藏选中图层的虚线边框", "Show or hide the dashed bounds of the selected layer on the canvas")))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, _, cx| {
                        let on = !this.layers().is_some_and(|(_, s)| s.show_frame);
                        if let Some((_, s)) = this.layers_mut() {
                            s.show_frame = on;
                        }
                        this.set_layer_frame(on);
                        cx.notify();
                    })),
            )
            .child(
                chip("layer-only", tr!("只看", "Solo"), s.only)
                    .h(px(20.))
                    .px(px(5.))
                    .text_size(px(10.5))
                    .tooltip(hint(tr!(
                        "只显示选中的层自己的像素，按它的位置放在画布上（双击一行亦可切换）",
                        "Show only the selected layer's own pixels, placed on the canvas (or double-click a row)"
                    )))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, _, cx| {
                        let on = !this.layers().is_some_and(|(_, s)| s.only);
                        set_only(this, None, on, cx);
                    })),
            )
            .child(
                div()
                    .id("layers-hide")
                    .px(px(5.))
                    .py(px(1.))
                    .rounded(px(3.))
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .text_color(rgb(secondary()))
                    .hover(|st| st.bg(rgba(hover())).text_color(rgb(text())))
                    .child("»")
                    .tooltip(hint(tr!("收起图层面板", "Hide the layer panel")))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.settings.layer_panel = false;
                        this.save_settings();
                        cx.notify();
                    })),
            )
            .into_any_element();

        let weak_t = cx.entity().downgrade();
        let weak_tc = cx.entity().downgrade();
        let top_header = vnab_studio::render_dock_group_header(
            &top_group,
            st,
            Some(trailing),
            move |idx, _, cx| {
                let _ = weak_t.update(cx, |this, cx| {
                    if let Some(p) = &mut this.preview {
                        p.studio.layer_top_tab = idx;
                        p.studio.top_collapsed = false;
                    }
                    cx.notify();
                });
            },
            Some(Box::new(move |_, _, cx| {
                let _ = weak_tc.update(cx, |this, cx| {
                    if let Some(p) = &mut this.preview {
                        p.studio.top_collapsed = !p.studio.top_collapsed;
                    }
                    cx.notify();
                });
            })),
        );

        let top_body: Option<AnyElement> = (!p.studio.top_collapsed).then(|| match top_active {
            0 => {
                let status = if s.busy {
                    Some((tr!("合成中…", "Composing…").to_owned(), secondary()))
                } else if s.fetching.is_some() {
                    Some((tr!("取这一层的图…", "Getting the layer image…").to_owned(), secondary()))
                } else {
                    s.error.clone().map(|e| (e, danger()))
                };
                let list = crate::scrollbar::list(
                    "layer-list",
                    shown,
                    &s.list_scroll,
                    cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
                        let Some((l, s)) = this.layers() else { return Vec::new() };
                        let rows = s.visible_rows(&l.layers);
                        range.filter_map(|idx| rows.get(idx).copied().map(|lr| row(l, s, lr, has_menu, cx))).collect()
                    }),
                )
                .flex_1()
                .min_h_0();
                let edit_bar = (editable && has_edits).then(|| {
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(4.))
                        .px(px(6.))
                        .py(px(5.))
                        .border_t_1()
                        .border_color(rgb(border()))
                        .child(
                            button("layers-save-edits", tr!("保存图层修改", "Save layer edits"), true, true).h(px(22.)).px(px(8.)).text_size(px(11.)).on_click(
                                cx.listener(|this, _, _, cx| {
                                    let patch = this
                                        .layers()
                                        .map(|(l, s)| build_layers_patch(&l.layers, &s.own, &s.opacity_overrides, &s.offset_overrides, &s.replaced_pngs));
                                    if let Some(patch) = patch
                                        && !patch.is_empty()
                                    {
                                        this.save_layers_patch(patch.into_bytes(), cx);
                                    }
                                }),
                            ),
                        )
                        .child(
                            button("layers-discard-edits", tr!("放弃修改", "Discard"), false, true)
                                .h(px(22.))
                                .px(px(8.))
                                .text_size(px(11.))
                                .on_click(cx.listener(|this, _, _, cx| reset(this, false, cx))),
                        )
                });
                let bottom_bar = div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_1()
                    .px(px(6.))
                    .h(px(30.))
                    .border_t_1()
                    .border_color(rgb(border()))
                    .child(bar_button(
                        "layers-export-one",
                        ICON_EXPORT_LAYER,
                        tr!("导出选中的这一层 PNG…", "Export the selected layer as PNG…"),
                        pixels,
                        cx,
                        move |this, cx| {
                            if let Some(i) = sel {
                                this.export_layers(LayerExport::Layer(i), cx);
                            }
                        },
                    ))
                    .child(bar_button(
                        "layers-export-all",
                        ICON_FOLDER,
                        tr!("导出全部图层 PNG（文件夹）…", "Export all layers as PNG (folder)…"),
                        any_pixels,
                        cx,
                        |this, cx| this.export_layers(LayerExport::AllLayers, cx),
                    ))
                    .child(bar_button(
                        "layers-export-shown",
                        ICON_EXPORT_IMAGE,
                        tr!("导出当前显示的整图 PNG…", "Export the picture as shown as PNG…"),
                        true,
                        cx,
                        |this, cx| this.export_layers(LayerExport::Shown, cx),
                    ))
                    .child(div().w(px(1.)).h(px(16.)).bg(rgb(border())))
                    .when(l.source.variants().is_empty(), |bar| {
                        bar.child(bar_button(
                            "layers-all",
                            ICON_LAYERS_ALL,
                            tr!("全部显示：每一层、每个层组", "Show all: every layer and group"),
                            true,
                            cx,
                            |this, cx| reset(this, true, cx),
                        ))
                    })
                    .child(bar_button(
                        "layers-reset",
                        ICON_RESET,
                        if l.source.variants().is_empty() {
                            tr!(
                                "还原为游戏默认显示状态（依据文件、立绘定义与界面数据）",
                                "Back to the game's default visibility (file, sprite definition, UI data)"
                            )
                        } else {
                            tr!("只显示默认底图，关闭其他表情差分", "Show only the default base image and hide other face variants")
                        },
                        true,
                        cx,
                        |this, cx| reset(this, false, cx),
                    ));
                let mut inner = div().size_full().flex().flex_col().child(blend_opacity_bar(l, s, selected, editable, cx)).child(filter_bar(l, s, shown, cx));
                if let Some((msg, color)) = status {
                    inner = inner.child(div().px(px(8.)).py(px(3.)).text_size(px(11.)).text_color(rgb(color)).child(msg));
                }
                inner.child(list).children(edit_bar).child(bottom_bar).into_any_element()
            }
            _ => {
                let weak_ch = cx.entity().downgrade();
                vnab_studio::render_channels_panel(p.studio.channel, has_alpha, stats.as_ref(), st, move |ch, _, cx| {
                    let _ = weak_ch.update(cx, |this, cx| super::studio::set_channel(this, ch, cx));
                })
            }
        });

        // 下组标签：属性 | 元数据 | 直方图。
        let meta_count: usize = rep.map_or(0, |r| r.sections.iter().map(|sec| sec.rows.len()).sum());
        let mut meta_tab = vnab_studio::DockTab::new("ld-meta", tr!("元数据", "Metadata"));
        if meta_count > 0 {
            meta_tab = meta_tab.with_badge(meta_count.to_string());
        }
        let bot_tabs =
            vec![vnab_studio::DockTab::new("ld-props", tr!("属性", "Properties")), meta_tab, vnab_studio::DockTab::new("ld-hist", tr!("直方图", "Histogram"))];
        let bot_active = p.studio.layer_bot_tab.min(2);
        let bot_group = vnab_studio::DockGroup::new("layer-dock-bot", bot_tabs, bot_active, p.studio.bot_collapsed);
        let weak_b = cx.entity().downgrade();
        let weak_bc = cx.entity().downgrade();
        let bot_header = vnab_studio::render_dock_group_header(
            &bot_group,
            st,
            None,
            move |idx, _, cx| {
                let _ = weak_b.update(cx, |this, cx| {
                    if let Some(p) = &mut this.preview {
                        p.studio.layer_bot_tab = idx;
                        p.studio.bot_collapsed = false;
                    }
                    cx.notify();
                });
            },
            Some(Box::new(move |_, _, cx| {
                let _ = weak_bc.update(cx, |this, cx| {
                    if let Some(p) = &mut this.preview {
                        p.studio.bot_collapsed = !p.studio.bot_collapsed;
                    }
                    cx.notify();
                });
            })),
        );

        let bot_body: Option<AnyElement> = (!p.studio.bot_collapsed).then(|| match bot_active {
            0 => layer_properties_tab(this, cx),
            1 => super::studio::render_meta_panel(this, rep, &p.content.notes, &p.studio.bot_scroll, "layer-meta-scroll", None, cx),
            _ => match &stats {
                Some(x) => vnab_studio::render_histogram(x, p.studio.channel, st),
                None => div().p(px(10.)).text_size(px(11.5)).text_color(rgb(tertiary())).child(tr!("无像素数据", "No pixel data")).into_any_element(),
            },
        });

        let mut dock = vnab_studio::render_dock_shell("layers-panel", width, st).track_focus(&s.focus).relative().child(top_header);
        if let Some(tb) = top_body {
            let mut slot = div().w_full().min_h_0().flex().flex_col().overflow_hidden().border_b_1().border_color(rgb(border())).child(tb);
            slot = if top_active == 0 { slot.flex_1() } else { slot.flex_none() };
            dock = dock.child(slot);
        }
        dock = dock.child(bot_header);
        if let Some(bb) = bot_body {
            let mut slot = div().w_full().min_h_0().flex().flex_col().child(bb);
            // 属性等内容自身可滚动；与图层列表共同收缩，避免固定高度挤掉图层行。
            slot = if p.studio.top_collapsed || top_active != 0 { slot.flex_1() } else { slot.flex_1().max_h(px(140.)) };
            dock = dock.child(slot);
        }
        let handle = div()
            .id("layers-resize")
            .absolute()
            .left(px(-3.))
            .top_0()
            .bottom_0()
            .w(px(6.))
            .cursor(CursorStyle::ResizeLeftRight)
            .child(crate::touch::no_pan_overlay())
            .tooltip(hint(tr!("拖动调宽，双击还原", "Drag to resize; double-click to restore")))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if ev.click_count >= 2 {
                        this.set_layers_width(PANEL_W.2);
                        this.finish_layers_resize();
                    } else if let Some((_, s)) = this.layers_mut() {
                        s.resize = Some((f32::from(ev.position.x), width));
                    }
                    cx.notify();
                }),
            );
        dock = dock.child(handle);
        if dragging {
            dock = dock.child(tracker(cx));
        }
        dock.into_any_element()
    } else {
        let weak = cx.entity().downgrade();
        vnab_studio::render_dock_collapsed_rail(
            "layers-show",
            tr!("图层", "Layers"),
            tr!("打开图层面板", "Open the layer panel"),
            st,
            move |_, _, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.settings.layer_panel = true;
                    this.save_settings();
                    cx.notify();
                });
            },
        )
    };
    div()
        .size_full()
        .flex()
        .flex_row()
        .child(div().flex_1().min_w_0().h_full().flex().flex_col().child(super::image::workspace(this, cx)))
        .child(side)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{LayerFilter, LayerInfo, LayerRow, build_rows, default_selection, sample_layer_pixel, shrink};
    use vnab_core::browse::Frame;

    fn info(name: &str, parent: Option<usize>, group: bool, pixels: bool, visible: bool, at: (i64, i64, i64, i64)) -> LayerInfo {
        LayerInfo {
            name: name.into(),
            parent,
            group,
            left: at.0,
            top: at.1,
            width: at.2,
            height: at.3,
            opacity: 255,
            visible,
            blend: "ps_normal".into(),
            blend_title: "正常".into(),
            pixels,
            note: None,
            label: None,
            exclusive: false,
            props: Vec::new(),
            placeholder: false,
        }
    }

    #[test]
    fn default_selection_prefers_first_visible_pixel_layer() {
        let layers = vec![
            info("组", None, true, false, true, (0, 0, 0, 0)),
            info("hidden", Some(0), false, true, false, (0, 0, 4, 4)),
            info("face", Some(0), false, true, true, (3, 4, 5, 6)),
        ];
        let own = vec![true, false, true];
        assert_eq!(default_selection(&layers, &own), Some(2));
        // 全隐藏时回退到第 0 层。
        assert_eq!(default_selection(&layers, &[false, false, false]), Some(0));
        assert_eq!(default_selection(&[], &[]), None);
    }

    #[test]
    fn folding_filtering_and_hidden_above() {
        let layers = vec![
            info("组", None, true, false, true, (0, 0, 0, 0)),
            info("face_smile", Some(0), false, true, true, (3, 4, 5, 6)),
            info("placeholder", Some(0), false, false, true, (0, 0, 0, 0)),
            info("bg", None, false, true, false, (0, 0, 2, 2)),
        ];
        let mut own = vec![true, true, true, false];
        let mut closed = HashSet::new();
        assert_eq!(
            build_rows(&layers, &own, &closed, "", LayerFilter::All),
            vec![
                LayerRow { index: 0, depth: 0, hidden_above: false },
                LayerRow { index: 1, depth: 1, hidden_above: false },
                LayerRow { index: 2, depth: 1, hidden_above: false },
                LayerRow { index: 3, depth: 0, hidden_above: false },
            ]
        );
        // 折起层组：里面的不列。
        closed.insert(0);
        assert_eq!(
            build_rows(&layers, &own, &closed, "", LayerFilter::All),
            vec![LayerRow { index: 0, depth: 0, hidden_above: false }, LayerRow { index: 3, depth: 0, hidden_above: false }]
        );
        // 搜索命中折叠组内图层时自动保留祖先层组以便辨识归属。
        let searched = build_rows(&layers, &own, &closed, "smile", LayerFilter::All);
        assert_eq!(searched.iter().map(|r| r.index).collect::<Vec<_>>(), vec![0, 1]);
        // 仅可见过滤排除 bg；在仅可见 / 有像素筛选模式下，折起层组也必须生效且可重新展开。
        let vis = build_rows(&layers, &own, &HashSet::new(), "", LayerFilter::Visible);
        assert_eq!(vis.iter().map(|r| r.index).collect::<Vec<_>>(), vec![0, 1, 2]);
        let vis_folded = build_rows(&layers, &own, &closed, "", LayerFilter::Visible);
        assert_eq!(vis_folded.iter().map(|r| r.index).collect::<Vec<_>>(), vec![0]);
        // 有像素过滤排除 placeholder（祖先层组 0 自动保留）；折起层组 0 后子层 1 被隐藏。
        let px = build_rows(&layers, &own, &HashSet::new(), "", LayerFilter::Pixels);
        assert_eq!(px.iter().map(|r| r.index).collect::<Vec<_>>(), vec![0, 1, 3]);
        let px_folded = build_rows(&layers, &own, &closed, "", LayerFilter::Pixels);
        assert_eq!(px_folded.iter().map(|r| r.index).collect::<Vec<_>>(), vec![0, 3]);
        // 占位筛选只保留占位定位层及其祖先层组。
        let ph = build_rows(&layers, &own, &HashSet::new(), "", LayerFilter::Placeholder);
        assert_eq!(ph.iter().map(|r| r.index).collect::<Vec<_>>(), vec![0, 2]);
        // 虚框可见性：自身或祖先层组隐藏时不画虚框，开启“只看这一层”时恢复显示。
        assert!(super::layer_shown_now(&layers, &own, 1, false));
        assert!(!super::layer_shown_now(&layers, &own, 3, false));
        assert!(super::layer_shown_now(&layers, &own, 3, true));
        // 祖先层组隐藏：组内图层 hidden_above 为 true，且虚框隐藏。
        own[0] = false;
        let dim = build_rows(&layers, &own, &HashSet::new(), "", LayerFilter::All);
        assert!(dim[1].hidden_above && !dim[3].hidden_above);
        assert!(!super::layer_shown_now(&layers, &own, 1, false));
        assert!(super::layer_shown_now(&layers, &own, 1, true));
    }

    #[test]
    fn pixel_sampling_handles_composite_and_single_only() {
        let base = Frame { width: 8, height: 8, channels: 4, pixels: vec![10; 8 * 8 * 4], delay_ms: 0 };
        let comp = Frame { width: 8, height: 8, channels: 4, pixels: vec![20; 8 * 8 * 4], delay_ms: 0 };
        let single = Frame { width: 2, height: 2, channels: 4, pixels: [200, 100, 50, 255].repeat(4), delay_ms: 0 };
        assert_eq!(sample_layer_pixel(None, None, &base, (2, 3)), Some([10, 10, 10, 10]));
        assert_eq!(sample_layer_pixel(None, Some(&comp), &base, (2, 3)), Some([20, 20, 20, 20]));
        assert_eq!(sample_layer_pixel(Some((&single, (2, 3))), Some(&comp), &base, (2, 3)), Some([200, 100, 50, 255]));
        assert_eq!(sample_layer_pixel(Some((&single, (4, 5))), Some(&comp), &base, (4, 5)), Some([200, 100, 50, 255]));
        // 只看单层时，单层范围外的坐标返回全透明。
        assert_eq!(sample_layer_pixel(Some((&single, (2, 3))), Some(&comp), &base, (0, 0)), Some([0, 0, 0, 0]));
    }

    #[test]
    fn build_layers_patch_matches_toml_contract_and_overrides_compose() {
        use super::{LayerSource, build_layers_patch, compose_with_overrides};
        use std::collections::HashMap;
        use std::sync::Arc;

        let layers = vec![info("top", None, false, true, true, (0, 0, 2, 2)), info("base", None, false, true, true, (0, 0, 2, 2))];
        let own = vec![false, true];
        let mut op = HashMap::new();
        op.insert(0, 128);
        let mut off = HashMap::new();
        off.insert(0, (10, -4));
        let mut pngs = HashMap::new();
        pngs.insert(0, vec![0x89, 0x50, 0x4e, 0x47]);

        let patch = build_layers_patch(&layers, &own, &op, &off, &pngs);
        let parsed: toml::Table = toml::from_str(&patch).expect("valid TOML");
        let arr = parsed["layer"].as_array().expect("layer array");
        assert_eq!(arr.len(), 1);
        let entry = arr[0].as_table().expect("layer table");
        assert_eq!(entry["index"].as_integer(), Some(0));
        assert_eq!(entry["visible"].as_bool(), Some(false));
        assert_eq!(entry["opacity"].as_integer(), Some(128));
        assert_eq!(entry["left"].as_integer(), Some(10));
        assert_eq!(entry["top"].as_integer(), Some(-4));
        assert_eq!(entry["png_hex"].as_str(), Some("89504e47"));

        // 本地覆写合成按自底向上顺序叠加偏移、不透明度与替换帧。
        struct DummySrc;
        impl LayerSource for DummySrc {
            fn compose(&self, _: &[bool]) -> anyhow::Result<Frame> {
                Ok(Frame { width: 2, height: 2, channels: 4, pixels: vec![0; 16], delay_ms: 0 })
            }
            fn layer(&self, i: usize) -> anyhow::Result<Frame> {
                let px = if i == 1 { [0, 0, 200, 255] } else { [200, 0, 0, 255] };
                Ok(Frame { width: 2, height: 2, channels: 4, pixels: px.repeat(4), delay_ms: 0 })
            }
        }
        let mut rep = HashMap::new();
        rep.insert(0, Arc::new(Frame { width: 1, height: 1, channels: 4, pixels: vec![200, 0, 0, 255], delay_ms: 0 }));
        let mut off2 = HashMap::new();
        off2.insert(0, (1, 0));
        let (out, _) = compose_with_overrides(
            (2, 2),
            &layers,
            &[true, true],
            &op,
            &off2,
            &rep,
            &HashMap::new(),
            &DummySrc,
            &std::sync::atomic::AtomicU64::new(1),
            1,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .expect("compose")
        .expect("not superseded");
        assert_eq!(out.pixel_rgba(0, 0), Some([0, 0, 200, 255]));
        let blended = out.pixel_rgba(1, 0).expect("pixel");
        assert!(blended[0] > 90 && blended[2] > 90 && blended[3] == 255, "{blended:?}");
    }

    #[test]
    fn thumbnails_keep_aspect_and_alpha_weight() {
        let f = Frame { width: 200, height: 100, channels: 4, pixels: vec![9; 200 * 100 * 4], delay_ms: 0 };
        let t = shrink(&f).unwrap();
        assert_eq!((t.width, t.height), (super::THUMB_PX, super::THUMB_PX / 2));
        assert!(t.pixels.iter().all(|&b| b == 9));

        // 半透明与全透明混合时，全透明像素的黑色 RGB 不会污染彩色像素。
        let mut pixels = vec![0u8; 4 * 4 * 4];
        for y in 0..4 {
            for x in 0..2 {
                let i = (y * 4 + x) * 4;
                pixels[i..i + 4].copy_from_slice(&[200, 100, 50, 255]);
            }
        }
        let half = Frame { width: 4, height: 4, channels: 4, pixels, delay_ms: 0 };
        // 直接把 4×4 压缩验证（不放大时保持原尺寸；造一个 104×104 测 2×2 区域平均）。
        let mut big = vec![0u8; 104 * 104 * 4];
        for y in 0..104 {
            for x in 0..104 {
                if (x + y) % 2 == 0 {
                    let i = (y * 104 + x) * 4;
                    big[i..i + 4].copy_from_slice(&[200, 100, 50, 255]);
                }
            }
        }
        let shrunk = shrink(&Frame { width: 104, height: 104, channels: 4, pixels: big, delay_ms: 0 }).unwrap();
        assert_eq!((shrunk.width, shrunk.height), (super::THUMB_PX, super::THUMB_PX));
        assert_eq!(&shrunk.pixels[0..3], &[200, 100, 50]);
        assert!(shrunk.pixels[3] >= 127 && shrunk.pixels[3] <= 128);
        assert_eq!(shrink(&half).unwrap().width, 4);
    }
}
