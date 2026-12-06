//! 公共滚动区和滚动条：界面里**所有**能滚动的列表、容器都经这里建（守卫测试 `scroll_containers_come_from_one_place`
//! 查 `vnab-gui` 的源码，直接写 `overflow_y_scroll` / `uniform_list` / `track_scroll` 的报错），新写的列表用它就自带滚动条。
//!
//! 用法：
//!
//! - 长列表（虚拟化，只画看得见的行）：[`list`]`(id, 行数, &UniformListScrollHandle, |范围, window, cx| 行)`，返回 GPUI 的
//!   `UniformList`，照常加样式（`.flex_1()`、`.with_horizontal_sizing_behavior(Unconstrained)` 有横向滚动条）。
//!   [`list_marked`] 多给一组 [`Mark`]：滚动条上的小刻度（搜索命中、当前行、改过的行），位置是占全部内容的比例。
//! - 普通容器：[`area_with`]`(id, &ScrollHandle)` 竖向滚动、[`area_x_with`] 横向滚动（句柄由各视图实例持有，避免跨窗口串滚）。返回的 [`ScrollArea`] 像 `div` 一样加样式、子元素、事件。
//! - 行尾有大小、标签的列表右边留 [`GUTTER`] 宽（`.pr(px(GUTTER))`），滚动条不挡字。
//!
//! 滚动条只在内容超出时出现；颜色跟着亮 / 暗主题（`theme::scroll_thumb*`）；悬停变粗变亮；拖动滑块、点轨道翻一页；
//! 位置每一帧从滚动句柄读，所以滚轮、触摸拖动、键盘选择（`scroll_to_item`）都同步。滚动条盖住的区域挡鼠标点击，不挡滚轮。

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, CursorStyle, DispatchPhase, Div, ElementId, GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId, Interactivity,
    IntoElement, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, ScrollHandle, Stateful, Style,
    StyleRefinement, UniformList, UniformListDecoration, UniformListScrollHandle, Window, div, fill, point, prelude::*, px, rgba, size,
};

use crate::theme;

/// 滚动条占的宽度（列表右边留出这么宽）。
pub const GUTTER: f32 = 12.;
/// 平时滑块的粗细、悬停 / 拖动时的粗细。
const THIN: f32 = 6.;
const THICK: f32 = 10.;
/// 滑块离边的距离。
const INSET: f32 = 1.;
/// 滑块最短（内容很长时也抓得住）。
const MIN_THUMB: f32 = 24.;
/// 刻度的长短（沿滚动方向）。
const MARK_LEN: f32 = 2.;

/// 滚动条上的一个刻度：`at` 是在全部内容里的位置（0 = 开头，1 = 末尾），`color` 是 RGB。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mark {
    pub at: f32,
    pub color: u32,
}

/// 一个方向上的尺寸（像素）：滚动条的轨道多长、看得见的多长、内容多长、已经滚过多少。纯计算，单元测试查。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Axis {
    pub track: f32,
    pub viewport: f32,
    pub content: f32,
    pub scrolled: f32,
}

impl Axis {
    /// 最多能滚多少。
    #[must_use]
    pub fn max(&self) -> f32 {
        (self.content - self.viewport).max(0.)
    }

    /// 内容超出才有滚动条（不到半个像素的差算没超出）。
    #[must_use]
    pub fn shown(&self) -> bool {
        self.max() >= 0.5 && self.track > 0.
    }

    /// 滑块在轨道上的起点和长度：长度按看得见的比例，不短于 [`MIN_THUMB`]（轨道比它还短时占满轨道）。
    #[must_use]
    pub fn thumb(&self) -> (f32, f32) {
        if !self.shown() {
            return (0., self.track.max(0.));
        }
        let len = (self.track * self.viewport / self.content).clamp(MIN_THUMB.min(self.track), self.track);
        let start = (self.track - len) * (self.scrolled / self.max()).clamp(0., 1.);
        (start, len)
    }

    /// 拖动滑块：按下时滚过 `scrolled0`，鼠标沿轨道移了 `moved` 像素之后该滚到哪。
    #[must_use]
    pub fn dragged(&self, scrolled0: f32, moved: f32) -> f32 {
        let room = self.track - self.thumb().1;
        if room <= 0. {
            return scrolled0.clamp(0., self.max());
        }
        (scrolled0 + moved * self.max() / room).clamp(0., self.max())
    }

    /// 点轨道（不是滑块）：点在滑块前面往前翻一页，后面往后翻一页（一页 = 看得见的长度）。
    #[must_use]
    pub fn paged(&self, at: f32) -> f32 {
        let (start, len) = self.thumb();
        if at < start {
            (self.scrolled - self.viewport).max(0.)
        } else if at > start + len {
            (self.scrolled + self.viewport).min(self.max())
        } else {
            self.scrolled
        }
    }

    /// 刻度在轨道上的位置。
    #[must_use]
    pub fn mark_at(&self, at: f32) -> f32 {
        (at.clamp(0., 1.) * self.track - MARK_LEN / 2.).clamp(0., (self.track - MARK_LEN).max(0.))
    }
}

/// 刻度按轨道上的像素去重（几万行的命中画成几百个刻度）。
#[must_use]
pub fn dedup_marks(marks: &[Mark], track: f32) -> Vec<Mark> {
    let mut seen = std::collections::HashSet::new();
    marks.iter().filter(|m| seen.insert(((m.at.clamp(0., 1.) * track) as i32, m.color))).copied().collect()
}

// ---------------------------------------------------------------------- 元素

/// 两个方向：0 竖、1 横。
const V: usize = 0;
const H: usize = 1;

#[derive(Default)]
struct Live {
    hover: [bool; 2],
    /// 正在拖动：方向、按下时鼠标的坐标、按下时滚过多少。
    drag: Option<(usize, f32, f32)>,
}

/// 滚动条本身：画在滚动句柄的可视范围的右边 / 下边，不占排布（绝对定位、0 大小），位置、大小每一帧从句柄读。
pub struct Scrollbar {
    handle: ScrollHandle,
    marks: Rc<Vec<Mark>>,
}

impl Scrollbar {
    #[must_use]
    pub fn new(handle: ScrollHandle) -> Self {
        Self { handle, marks: Rc::default() }
    }

    #[must_use]
    pub fn marks(mut self, marks: Rc<Vec<Mark>>) -> Self {
        self.marks = marks;
        self
    }

    /// 这一帧两个方向的尺寸和轨道的位置。
    fn axes(&self) -> ([Axis; 2], [Bounds<Pixels>; 2]) {
        let vp = self.handle.bounds();
        let max = self.handle.max_offset();
        let off = self.handle.offset();
        let (w, h) = (f32::from(vp.size.width), f32::from(vp.size.height));
        let (max_v, max_h) = (f32::from(max.height), f32::from(max.width));
        let v_on = max_v >= 0.5;
        let h_on = max_h >= 0.5;
        let v = Axis { track: h - if h_on { GUTTER } else { 0. }, viewport: h, content: h + max_v, scrolled: -f32::from(off.y) };
        let hz = Axis { track: w - if v_on { GUTTER } else { 0. }, viewport: w, content: w + max_h, scrolled: -f32::from(off.x) };
        let v_rect = Bounds::new(point(vp.right() - px(GUTTER), vp.top()), size(px(GUTTER), px(v.track.max(0.))));
        let h_rect = Bounds::new(point(vp.left(), vp.bottom() - px(GUTTER)), size(px(hz.track.max(0.)), px(GUTTER)));
        ([v, hz], [v_rect, h_rect])
    }
}

pub struct Prepainted {
    axes: [Axis; 2],
    rects: [Bounds<Pixels>; 2],
    hitboxes: [Option<Hitbox>; 2],
    live: Rc<RefCell<Live>>,
}

impl IntoElement for Scrollbar {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for Scrollbar {
    type RequestLayoutState = ();
    type PrepaintState = Option<Prepainted>;

    fn id(&self) -> Option<ElementId> {
        Some("vnab-scrollbar".into())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _id: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let style = Style { position: gpui::Position::Absolute, size: size(px(0.).into(), px(0.).into()), ..Style::default() };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self, id: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, _cx: &mut App,
    ) -> Self::PrepaintState {
        let id = id?;
        let (axes, rects) = self.axes();
        let live = window.with_element_state(id, |s: Option<Rc<RefCell<Live>>>, _| {
            let s = s.unwrap_or_default();
            (s.clone(), s)
        });
        let hitboxes = [V, H].map(|i| {
            axes[i].shown().then(|| {
                crate::touch::no_pan(window, rects[i]);
                window.insert_hitbox(rects[i], HitboxBehavior::BlockMouseExceptScroll)
            })
        });
        Some(Prepainted { axes, rects, hitboxes, live })
    }

    fn paint(
        &mut self, _id: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _bounds: Bounds<Pixels>, _: &mut (), pre: &mut Self::PrepaintState,
        window: &mut Window, _cx: &mut App,
    ) {
        let Some(pre) = pre.take() else { return };
        let Prepainted { axes, rects, hitboxes, live } = pre;
        if hitboxes.iter().all(Option::is_none) {
            // 内容不超出：没有滚动条；拖到一半内容变短了也结束拖动。
            live.borrow_mut().drag = None;
            return;
        }
        {
            let l = live.borrow();
            for i in [V, H] {
                let Some(hb) = &hitboxes[i] else { continue };
                window.set_cursor_style(CursorStyle::Arrow, hb);
                let a = axes[i];
                let r = rects[i];
                let active = l.hover[i] || l.drag.is_some_and(|d| d.0 == i);
                if active {
                    window.paint_quad(fill(r, rgba(theme::scroll_track())));
                }
                let w = if active { THICK } else { THIN };
                let (start, len) = a.thumb();
                let thumb = if i == V {
                    Bounds::new(point(r.right() - px(INSET + w), r.top() + px(start)), size(px(w), px(len)))
                } else {
                    Bounds::new(point(r.left() + px(start), r.bottom() - px(INSET + w)), size(px(len), px(w)))
                };
                let color = if active { theme::scroll_thumb_hover() } else { theme::scroll_thumb() };
                window.paint_quad(fill(thumb, rgba(color)).corner_radii(px(w / 2.)));
                if i == V {
                    // 刻度：靠右的一条细线，盖在滑块上面也看得见。
                    for m in dedup_marks(&self.marks, a.track) {
                        let y = r.top() + px(a.mark_at(m.at));
                        let tick = Bounds::new(point(r.right() - px(INSET + THIN), y), size(px(THIN), px(MARK_LEN)));
                        window.paint_quad(fill(tick, gpui::rgb(m.color)));
                    }
                }
            }
        }
        let handle = self.handle.clone();
        let set = move |axis: usize, value: f32| {
            let mut o = handle.offset();
            if axis == V {
                o.y = px(-value);
            } else {
                o.x = px(-value);
            }
            handle.set_offset(o);
        };
        let along = move |axis: usize, p: Point<Pixels>| if axis == V { f32::from(p.y) } else { f32::from(p.x) };
        {
            let (live, hitboxes, set) = (live.clone(), hitboxes.clone(), set.clone());
            window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble || ev.button != MouseButton::Left {
                    return;
                }
                for i in [V, H] {
                    if !hitboxes[i].as_ref().is_some_and(|h| h.is_hovered(window)) {
                        continue;
                    }
                    let a = axes[i];
                    let start = if i == V { f32::from(rects[i].top()) } else { f32::from(rects[i].left()) };
                    let at = along(i, ev.position) - start;
                    let (s, len) = a.thumb();
                    if (s..=s + len).contains(&at) {
                        live.borrow_mut().drag = Some((i, along(i, ev.position), a.scrolled));
                    } else {
                        set(i, a.paged(at));
                    }
                    // 不让下面的行收到这次按下（选中、清空选择），也不让焦点跑掉（地址栏、输入框）。
                    window.prevent_default();
                    cx.stop_propagation();
                    window.refresh();
                    return;
                }
            });
        }
        {
            let (live, hitboxes) = (live.clone(), hitboxes.clone());
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, _cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let mut l = live.borrow_mut();
                let mut changed = false;
                if let Some((i, m0, s0)) = l.drag {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        set(i, axes[i].dragged(s0, along(i, ev.position) - m0));
                    } else {
                        l.drag = None;
                    }
                    changed = true;
                }
                for i in [V, H] {
                    let h = hitboxes[i].as_ref().is_some_and(|h| h.is_hovered(window));
                    if h != l.hover[i] {
                        l.hover[i] = h;
                        changed = true;
                    }
                }
                if changed {
                    window.refresh();
                }
            });
        }
        window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, _cx| {
            if phase == DispatchPhase::Bubble && ev.button == MouseButton::Left && live.borrow_mut().drag.take().is_some() {
                window.refresh();
            }
        });
    }
}

// ---------------------------------------------------------------------- 长列表

struct ListBar {
    handle: UniformListScrollHandle,
    marks: Rc<Vec<Mark>>,
}

impl UniformListDecoration for ListBar {
    fn compute(&self, _: Range<usize>, _: Bounds<Pixels>, _: Point<Pixels>, _: Pixels, _: usize, _: &mut Window, _: &mut App) -> AnyElement {
        let base = self.handle.0.borrow().base_handle.clone();
        Scrollbar::new(base).marks(self.marks.clone()).into_any_element()
    }
}

/// 虚拟化的长列表（只画看得见的行），带滚动条。`f` 和 GPUI 的 `uniform_list` 一样：给一段行号，回这些行。
pub fn list<R: IntoElement>(
    id: impl Into<ElementId>, count: usize, handle: &UniformListScrollHandle, f: impl 'static + Fn(Range<usize>, &mut Window, &mut App) -> Vec<R>,
) -> UniformList {
    list_marked(id, count, handle, Vec::new(), f)
}

/// [`list`]，滚动条上再画刻度（[`Mark`]：搜索命中、当前行、改过的行……）。
pub fn list_marked<R: IntoElement>(
    id: impl Into<ElementId>, count: usize, handle: &UniformListScrollHandle, marks: Vec<Mark>,
    f: impl 'static + Fn(Range<usize>, &mut Window, &mut App) -> Vec<R>,
) -> UniformList {
    list_marked_rc(id, count, handle, Rc::new(marks), f)
}

/// [`list_marked`]，复用调用方缓存的 `Rc<Vec<Mark>>`（零每帧拷贝）。
pub fn list_marked_rc<R: IntoElement>(
    id: impl Into<ElementId>, count: usize, handle: &UniformListScrollHandle, marks: Rc<Vec<Mark>>,
    f: impl 'static + Fn(Range<usize>, &mut Window, &mut App) -> Vec<R>,
) -> UniformList {
    let h = handle.clone();
    gpui::uniform_list(id, count, f)
        .track_scroll(handle.clone())
        .with_decoration(ListBar { handle: handle.clone(), marks })
        // 自身存在竖向可滚内容时消费滚轮事件，防止嵌套列表（如字体常用汉字表）穿透带动外层页面滚动。
        .on_scroll_wheel(move |_, _, cx| {
            if f32::from(h.0.borrow().base_handle.max_offset().height) >= 0.5 {
                cx.stop_propagation();
            }
        })
}

// ---------------------------------------------------------------------- 普通容器

/// 能滚动的容器：像 `div` 一样加样式、子元素、事件，滚动条最后画（盖在内容上）。
pub struct ScrollArea {
    div: Stateful<Div>,
    bar: Scrollbar,
}

/// 竖向滚动的容器，位置在调用方持有的实例级 `handle` 里（切换文件 / 页面时可直接重置，避免跨窗口串滚）。
#[must_use]
pub fn area_with(id: impl Into<ElementId>, handle: &ScrollHandle) -> ScrollArea {
    let h = handle.clone();
    let div = div().id(id).overflow_y_scroll().track_scroll(handle).on_scroll_wheel(move |_, _, cx| {
        if f32::from(h.max_offset().height) >= 0.5 {
            cx.stop_propagation();
        }
    });
    ScrollArea { div, bar: Scrollbar::new(handle.clone()) }
}

/// 横向滚动的容器（一排缩略图这类）。
#[must_use]
pub fn area_x_with(id: impl Into<ElementId>, handle: &ScrollHandle) -> ScrollArea {
    ScrollArea { div: div().id(id).overflow_x_scroll().track_scroll(handle), bar: Scrollbar::new(handle.clone()) }
}

impl Styled for ScrollArea {
    fn style(&mut self) -> &mut StyleRefinement {
        self.div.style()
    }
}

impl ParentElement for ScrollArea {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.div.extend(elements);
    }
}

impl InteractiveElement for ScrollArea {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.div.interactivity()
    }
}

impl StatefulInteractiveElement for ScrollArea {}

impl IntoElement for ScrollArea {
    type Element = Stateful<Div>;

    fn into_element(self) -> Self::Element {
        self.div.child(self.bar)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn axis(track: f32, viewport: f32, content: f32, scrolled: f32) -> Axis {
        Axis { track, viewport, content, scrolled }
    }

    /// 内容不超出没有滚动条；滑块长度按看得见的比例，位置按滚过的比例，到底时贴着轨道末尾。
    #[test]
    fn thumb_position_and_size() {
        assert!(!axis(400., 400., 400., 0.).shown());
        assert!(!axis(400., 400., 400.3, 0.).shown());
        let a = axis(400., 400., 1600., 0.);
        assert!(a.shown());
        assert_eq!(a.thumb(), (0., 100.));
        assert_eq!(axis(400., 400., 1600., 600.).thumb(), (150., 100.));
        assert_eq!(axis(400., 400., 1600., 1200.).thumb(), (300., 100.));
        // 滚过头（内容刚变短）也不出轨道。
        assert_eq!(axis(400., 400., 1600., 5000.).thumb(), (300., 100.));
        // 几万行：滑块不短于最短长度，末尾照样贴着轨道末尾。
        let long = axis(400., 400., 1_000_000., 999_600.);
        let (s, len) = long.thumb();
        assert_eq!(len, MIN_THUMB);
        assert!((s + len - 400.).abs() < 1e-3);
        // 横向滚动条在的时候竖向轨道短一截：长度、位置按轨道算。
        let a = axis(388., 400., 800., 400.);
        assert_eq!(a.thumb(), (194., 194.));
    }

    /// 拖动：滑块移过整个空余的轨道 = 滚过全部可滚的距离；拖出头停在两端。
    #[test]
    fn drag_maps_track_to_content() {
        let a = axis(400., 400., 1600., 0.);
        assert_eq!(a.dragged(0., 300.), 1200.);
        assert_eq!(a.dragged(0., 150.), 600.);
        assert_eq!(a.dragged(600., -1000.), 0.);
        assert_eq!(a.dragged(600., 1000.), 1200.);
        // 轨道全是滑块（不会发生，但不除以 0）。
        assert_eq!(axis(10., 400., 1600., 0.).dragged(5., 3.), 5.);
    }

    /// 点轨道翻一页，点在滑块上不动；翻到两端为止。
    #[test]
    fn track_click_pages() {
        let a = axis(400., 400., 1600., 600.);
        // 滑块在 150..250。
        assert_eq!(a.paged(50.), 200.);
        assert_eq!(a.paged(200.), 600.);
        assert_eq!(a.paged(390.), 1000.);
        assert_eq!(axis(400., 400., 1600., 1000.).paged(395.), 1200.);
        assert_eq!(axis(400., 400., 1600., 100.).paged(1.), 0.);
    }

    /// 刻度：按比例放在轨道上，不出轨道；同一个像素上同色的只画一个。
    #[test]
    fn marks_on_the_track() {
        let a = axis(400., 400., 4000., 0.);
        assert_eq!(a.mark_at(0.5), 199.);
        assert_eq!(a.mark_at(0.), 0.);
        assert_eq!(a.mark_at(1.), 398.);
        let many: Vec<Mark> = (0..50_000).map(|i| Mark { at: i as f32 / 50_000., color: 1 }).collect();
        let d = dedup_marks(&many, 400.);
        assert!(d.len() <= 401, "{}", d.len());
        let two = [Mark { at: 0.5, color: 1 }, Mark { at: 0.5, color: 2 }];
        assert_eq!(dedup_marks(&two, 400.).len(), 2);
    }

    /// 守卫：可滚动的容器只经本模块建，界面里新写的列表才都有滚动条。
    #[test]
    fn scroll_containers_come_from_one_place() {
        // 立绘查看器（viewer/）由另一项改动换成本模块，换完把它从这里去掉。
        const PENDING: &[&str] = &[];
        const BANNED: &[&str] = &["overflow_y_scroll(", "overflow_x_scroll(", "overflow_scroll(", "uniform_list(", ".track_scroll("];
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut bad = Vec::new();
        let mut stack = vec![src.clone()];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).unwrap() {
                let p = e.unwrap().path();
                let rel = p.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
                if p.is_dir() {
                    if !PENDING.contains(&rel.as_str()) {
                        stack.push(p);
                    }
                    continue;
                }
                if rel == "scrollbar.rs" || p.extension().is_none_or(|x| x != "rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&p).unwrap();
                for (n, line) in text.lines().enumerate() {
                    if line.trim_start().starts_with("//") {
                        continue;
                    }
                    for b in BANNED {
                        if line.contains(b) {
                            bad.push(format!("{rel}:{} {b}", n + 1));
                        }
                    }
                }
            }
        }
        assert!(bad.is_empty(), "可滚动的容器要经 scrollbar::list / area 建（自带滚动条）：\n{}", bad.join("\n"));
    }
}
