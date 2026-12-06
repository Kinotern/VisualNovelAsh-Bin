//! 公共的属性区：信息行（格式 · 编码 · 加密 · 压缩 · 大小）和它下面的属性（偏移、存储方式、加密、校验、update……）。
//! 主窗口的预览和立绘查看器的信息栏都用它。
//!
//! 支持自由字符级拖选、双击选词、三击选行、Shift 扩展选区、Ctrl+C / Ctrl+A 与右键复制，并豁免左键拖屏（`no_pan`）。

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, Bounds, ClickEvent, CursorStyle, DispatchPhase, Div, HighlightStyle, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    ScrollHandle, SharedString, StyledText, TextRun, Window, black, canvas, div, font, point, prelude::*, px, rgb, rgba,
};

use crate::preview::{Pos, Sel, cell_span, copy_text};
use crate::theme::*;

/// 属性区的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prop {
    pub label: Option<String>,
    pub value: String,
    /// 悬停说明（依据、算法）。
    pub hint: Option<String>,
    /// 预览自己的问题（警告色、整行）。
    pub warn: bool,
}

impl Prop {
    /// 预览自己的问题：整行警告色，没有标签。
    #[must_use]
    pub fn warn(text: impl Into<String>) -> Self {
        Self { label: None, value: text.into(), hint: None, warn: true }
    }
}

/// `Content::notes`（`browse::prop` / `prop_hint` 写的）拆成行。
#[must_use]
pub fn from_notes(notes: &[String]) -> Vec<Prop> {
    notes
        .iter()
        .map(|n| {
            let (label, value, hint) = vnab_core::browse::split_prop(n);
            Prop { label: label.map(str::to_owned), value: value.to_owned(), hint: hint.map(str::to_owned), warn: false }
        })
        .collect()
}

/// 11.5 像素的字一个显示列（`vnab_core::text::width`：汉字 2 列）大约多宽。
const PX_PER_COL: f32 = 6.2;
const LABEL_MIN: f32 = 48.;
/// 再长的标签折行。
const LABEL_MAX: f32 = 200.;
/// 属性区默认最高（约 9 行）。
pub const DEFAULT_MAX_H: f32 = 150.;

/// 标签一列的宽度：最长的标签放得下（不叠到值上），在 [`LABEL_MIN`]、[`LABEL_MAX`] 之间。
#[must_use]
pub fn label_width(props: &[Prop]) -> f32 {
    let cols = props.iter().filter_map(|p| p.label.as_deref()).map(vnab_core::text::width).max().unwrap_or(0);
    (cols as f32 * PX_PER_COL + 8.).clamp(LABEL_MIN, LABEL_MAX)
}

/// 折叠按钮上的字。
#[must_use]
pub fn toggle_label(n: usize, folded: bool) -> String {
    format!("{} {n} {}", tr!("属性", "Properties"), if folded { "▾" } else { "▴" })
}

// ---------------------------------------------------------------------- 自由选取状态与命中

#[derive(Debug, Clone)]
struct CellHit {
    row: usize,
    cell: usize,
    bounds: Bounds<Pixels>,
    text: String,
    font_size: f32,
}

#[derive(Debug, Default)]
struct Inner {
    sel: Option<Sel>,
    drag: Option<(Point<Pixels>, bool)>,
    hits: Vec<CellHit>,
    rows: Vec<Vec<String>>,
}

/// 实例级属性区状态：滚动句柄与字符级自由选区。
#[derive(Clone)]
pub struct PropsState {
    pub scroll: ScrollHandle,
    inner: Rc<RefCell<Inner>>,
}

impl Default for PropsState {
    fn default() -> Self {
        Self::new()
    }
}

impl PropsState {
    #[must_use]
    pub fn new() -> Self {
        Self { scroll: ScrollHandle::new(), inner: Rc::default() }
    }

    #[must_use]
    pub fn has_selection(&self) -> bool {
        self.inner.borrow().sel.is_some_and(|s| !s.is_empty())
    }

    #[must_use]
    pub fn selected_text(&self) -> Option<String> {
        let inner = self.inner.borrow();
        let sel = inner.sel.filter(|s| !s.is_empty())?;
        let text = copy_text(&sel, |r| inner.rows.get(r).cloned().unwrap_or_default());
        (!text.is_empty()).then_some(text)
    }

    #[must_use]
    pub fn all_text(&self) -> String {
        let inner = self.inner.borrow();
        inner.rows.iter().map(|r| r.join("\t")).collect::<Vec<_>>().join("\r\n")
    }

    pub fn select_all(&self) {
        let mut inner = self.inner.borrow_mut();
        let Some(last_row) = inner.rows.len().checked_sub(1) else { return };
        let last_cell = inner.rows[last_row].len().saturating_sub(1);
        let end = inner.rows[last_row].get(last_cell).map_or(0, String::len);
        inner.sel = Some(Sel { anchor: Pos::default(), head: Pos { row: last_row, cell: last_cell, idx: end } });
        inner.drag = None;
    }

    pub fn clear_selection(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.sel = None;
        inner.drag = None;
    }
}

fn end_of_rows(rows: &[Vec<String>]) -> Pos {
    let Some(last_row) = rows.len().checked_sub(1) else { return Pos::default() };
    let last_cell = rows[last_row].len().saturating_sub(1);
    let idx = rows[last_row].get(last_cell).map_or(0, String::len);
    Pos { row: last_row, cell: last_cell, idx }
}

fn hit_detail(inner: &Inner, pos: Point<Pixels>, window: &Window) -> Option<(Pos, bool)> {
    if inner.hits.is_empty() {
        return None;
    }
    let y = f32::from(pos.y);
    let x = f32::from(pos.x);
    let min_top = inner.hits.iter().map(|h| f32::from(h.bounds.top())).fold(f32::INFINITY, f32::min);
    let max_bottom = inner.hits.iter().map(|h| f32::from(h.bounds.bottom())).fold(f32::NEG_INFINITY, f32::max);
    if y < min_top {
        return Some((Pos::default(), false));
    }
    if y > max_bottom {
        return Some((end_of_rows(&inner.rows), false));
    }
    let target_row = inner
        .hits
        .iter()
        .find(|h| y >= f32::from(h.bounds.top()) && y <= f32::from(h.bounds.bottom()))
        .or_else(|| {
            inner.hits.iter().min_by(|a, b| {
                let da = (y - f32::from(a.bounds.top())).abs().min((y - f32::from(a.bounds.bottom())).abs());
                let db = (y - f32::from(b.bounds.top())).abs().min((y - f32::from(b.bounds.bottom())).abs());
                da.total_cmp(&db)
            })
        })
        .map(|h| h.row)?;
    let mut row_hits: Vec<&CellHit> = inner.hits.iter().filter(|h| h.row == target_row).collect();
    row_hits.sort_by_key(|h| h.cell);
    let chosen = row_hits.iter().rfind(|h| f32::from(h.bounds.left()) <= x).or_else(|| row_hits.first()).copied()?;
    if chosen.text.is_empty() {
        return Some((Pos { row: chosen.row, cell: chosen.cell, idx: 0 }, false));
    }
    if x <= f32::from(chosen.bounds.left()) && y <= f32::from(chosen.bounds.top()) + chosen.font_size * 1.4 {
        return Some((Pos { row: chosen.row, cell: chosen.cell, idx: 0 }, false));
    }
    let exp = crate::preview::tabs::ExpandedLine::new(&chosen.text);
    let run = TextRun { len: exp.text.len(), font: font(UI_FONT), color: black(), background_color: None, underline: None, strikethrough: None };
    let w = f32::from(chosen.bounds.size.width).max(1.0);
    let h = f32::from(chosen.bounds.size.height).max(chosen.font_size);
    let (idx, on_text) = match window.text_system().shape_text(exp.text.clone(), px(chosen.font_size), &[run], Some(px(w)), None) {
        Ok(lines) if !lines.is_empty() => {
            let line = &lines[0];
            let vis_lines = line.wrap_boundaries.len() + 1;
            let line_h = (h / vis_lines as f32).max(chosen.font_size);
            let lx = (x - f32::from(chosen.bounds.left())).max(0.0);
            let ly = (y - f32::from(chosen.bounds.top())).clamp(0.0, (h - 0.5).max(0.0));
            let raw = if y > f32::from(chosen.bounds.bottom()) || (vis_lines == 1 && x >= f32::from(chosen.bounds.right())) {
                chosen.text.len()
            } else {
                let disp = match line.closest_index_for_position(point(px(lx), px(ly)), px(line_h)) {
                    Ok(i) | Err(i) => i,
                };
                exp.disp_to_raw(disp)
            };
            (chosen.text.floor_char_boundary(raw), chosen.bounds.contains(&pos))
        }
        _ => (0, false),
    };
    Some((Pos { row: chosen.row, cell: chosen.cell, idx }, on_text))
}

fn styled_cell(text: String, span: Option<Range<usize>>) -> StyledText {
    let exp = crate::preview::tabs::ExpandedLine::from_owned(text);
    let mapped = span.filter(|r| !r.is_empty()).map(|r| exp.map_range(r)).filter(|r| !r.is_empty());
    let t = StyledText::new(exp.text);
    match mapped {
        Some(r) => t.with_highlights([(r, HighlightStyle { background_color: Some(rgba(text_sel()).into()), ..Default::default() })]),
        None => t,
    }
}

fn cell_box(inner: &Rc<RefCell<Inner>>, row: usize, cell: usize, text: String, font_size: f32, sel: Option<Sel>) -> Div {
    let sp = sel.as_ref().and_then(|s| cell_span(s, row, cell, &text));
    let hit_store = inner.clone();
    let hit_text = text.clone();
    div().relative().child(styled_cell(text, sp)).child(
        canvas(
            move |bounds, _, _| {
                if f32::from(bounds.size.width) > 0. && f32::from(bounds.size.height) > 0. {
                    hit_store.borrow_mut().hits.push(CellHit { row, cell, bounds, text: hit_text.clone(), font_size });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0(),
    )
}

fn drag_tracker(inner: Rc<RefCell<Inner>>) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |_, (), window, _| {
            let mv = inner.clone();
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, _| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let mut st = mv.borrow_mut();
                let Some((down, moved)) = st.drag else { return };
                if ev.pressed_button != Some(MouseButton::Left) {
                    st.drag = None;
                    return;
                }
                let moved = moved || (f32::from(ev.position.x - down.x)).abs() + (f32::from(ev.position.y - down.y)).abs() > 3.0;
                st.drag = Some((down, moved));
                if moved && let Some((h, _)) = hit_detail(&st, ev.position, window) {
                    if let Some(s) = &mut st.sel {
                        s.head = h;
                    }
                    window.refresh();
                }
            });
            let up = inner.clone();
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, _| {
                if phase == DispatchPhase::Capture && ev.button == MouseButton::Left {
                    up.borrow_mut().drag = None;
                }
            });
        },
    )
    .absolute()
    .size_0()
}

/// 属性区右键回调类型。
pub type RightClickFn = Box<dyn Fn(Point<Pixels>, &mut Window, &mut App) + 'static>;

/// 信息行 + 折叠按钮 + 属性区。`state` 为调用方持有的实例级状态；`max_h` 为 `None` 时铺满父容器剩余高度。
#[allow(clippy::too_many_arguments, reason = "shared panel component with optional callbacks for Browser and Viewer")]
pub fn panel(
    id: &'static str, info: impl Into<SharedString>, props: &[Prop], folded: bool, state: &PropsState, max_h: Option<f32>,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static, on_activate: impl Fn(&mut Window, &mut App) + 'static,
    on_right_click: Option<RightClickFn>,
) -> Div {
    let info_text: String = info.into().into();
    let n = props.len();
    let mut logical_rows = Vec::with_capacity(1 + if folded { 0 } else { n });
    logical_rows.push(vec![info_text.clone()]);
    if !folded {
        for p in props {
            match (&p.label, p.warn) {
                (Some(l), false) => logical_rows.push(vec![l.clone(), p.value.clone()]),
                _ => logical_rows.push(vec![p.value.clone()]),
            }
        }
    }
    let sel = {
        let mut inner = state.inner.borrow_mut();
        inner.rows = logical_rows;
        inner.hits.clear();
        inner.sel.filter(|s| !s.is_empty())
    };
    let mut head = div()
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .child(cell_box(&state.inner, 0, 0, info_text, 12., sel).flex_1().min_w_0().text_size(px(12.)).text_color(rgb(secondary())));
    if n > 0 {
        head = head.child(
            div()
                .id((id, usize::MAX))
                .flex_none()
                .px(px(6.))
                .rounded(px(4.))
                .cursor_pointer()
                .whitespace_nowrap()
                .text_size(px(11.))
                .text_color(rgb(tertiary()))
                .hover(|s| s.bg(rgba(hover())).text_color(rgb(text())))
                .child(toggle_label(n, folded))
                .tooltip(move |_, cx| tip(if folded { tr!("展开属性", "Show the properties") } else { tr!("收起属性，只留信息行", "Hide the properties") }, cx))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(on_toggle),
        );
    }
    let inner_down = state.inner.clone();
    let on_activate = Rc::new(on_activate);
    let act_left = on_activate.clone();
    let mut out = div()
        .relative()
        .flex()
        .flex_col()
        .gap_1()
        .cursor(CursorStyle::IBeam)
        .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            act_left(window, cx);
            let mut st = inner_down.borrow_mut();
            let Some((pos, on_text)) = hit_detail(&st, ev.position, window) else { return };
            if ev.click_count >= 3 {
                if on_text && let Some(cells) = st.rows.get(pos.row) {
                    let last_c = cells.len().saturating_sub(1);
                    let end = cells.get(last_c).map_or(0, String::len);
                    st.sel = Some(Sel { anchor: Pos { row: pos.row, cell: 0, idx: 0 }, head: Pos { row: pos.row, cell: last_c, idx: end } });
                } else {
                    st.sel = Some(Sel::at(pos));
                }
                st.drag = None;
                window.refresh();
                return;
            }
            if ev.click_count == 2 {
                if on_text && let Some(txt) = st.rows.get(pos.row).and_then(|c| c.get(pos.cell)) {
                    let r = crate::input::word_range_at(txt, pos.idx);
                    st.sel = Some(Sel { anchor: Pos { row: pos.row, cell: pos.cell, idx: r.start }, head: Pos { row: pos.row, cell: pos.cell, idx: r.end } });
                } else {
                    st.sel = Some(Sel::at(pos));
                }
                st.drag = None;
                window.refresh();
                return;
            }
            match (ev.modifiers.shift, &mut st.sel) {
                (true, Some(s)) => s.head = pos,
                _ => st.sel = Some(Sel::at(pos)),
            }
            st.drag = Some((ev.position, false));
            window.refresh();
        })
        .child(head);
    if let Some(rc_cb) = on_right_click {
        let act_right = on_activate;
        out = out.on_mouse_down(MouseButton::Right, move |ev: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            act_right(window, cx);
            rc_cb(ev.position, window, cx);
        });
    }
    if max_h.is_none() {
        out = out.flex_1().min_h_0();
    }
    if !folded && n > 0 {
        let lw = label_width(props);
        let mut list = crate::scrollbar::area_with(id, &state.scroll).flex().flex_col().gap(px(1.)).pr(px(crate::scrollbar::GUTTER)).text_size(px(11.5));
        list = match max_h {
            Some(h) => list.max_h(px(h)),
            None => list.flex_1().min_h_0(),
        };
        for (i, p) in props.iter().enumerate() {
            let row_idx = i + 1;
            let mut row = div().id((id, i)).flex_none().flex().items_start().gap_2();
            row = match (&p.label, p.warn) {
                (_, true) => row.child(cell_box(&state.inner, row_idx, 0, p.value.clone(), 11.5, sel).flex_1().min_w_0().text_color(rgb(warning()))),
                (Some(l), false) => row
                    .child(cell_box(&state.inner, row_idx, 0, l.clone(), 11.5, sel).flex_none().w(px(lw)).text_color(rgb(tertiary())))
                    .child(cell_box(&state.inner, row_idx, 1, p.value.clone(), 11.5, sel).flex_1().min_w_0().text_color(rgb(secondary()))),
                (None, false) => row.child(cell_box(&state.inner, row_idx, 0, p.value.clone(), 11.5, sel).flex_1().min_w_0().text_color(rgb(secondary()))),
            };
            if let Some(h) = p.hint.clone() {
                row = row.tooltip(move |_, cx| tip(h.clone(), cx));
            }
            list = list.child(row);
        }
        out = out.child(list);
    }
    out.child(crate::touch::no_pan_overlay()).child(drag_tracker(state.inner.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 标签列按最长的标签算：“加密（XP3 过滤器）”放得下；没有标签时取最小宽；特别长的到上限为止（折行）。
    #[test]
    fn label_column_fits_the_longest_label() {
        let p = |l: &str| Prop { label: Some(l.into()), value: "x".into(), hint: None, warn: false };
        let props = vec![p("所在封包"), p("加密（XP3 过滤器）"), p("校验"), p("update")];
        let w = label_width(&props);
        assert!(w >= vnab_core::text::width("加密（XP3 过滤器）") as f32 * PX_PER_COL, "{w}");
        assert!(w > 110., "旧的固定宽度放不下：{w}");
        assert_eq!(label_width(&[Prop::warn("x")]), LABEL_MIN);
        assert_eq!(label_width(&[p(&"很长".repeat(40))]), LABEL_MAX);
    }

    #[test]
    fn notes_split_into_rows() {
        let notes = vec![vnab_core::browse::prop("偏移", "0x10"), "单独一句".to_owned()];
        let rows = from_notes(&notes);
        assert_eq!(rows[0].label.as_deref(), Some("偏移"));
        assert_eq!(rows[0].value, "0x10");
        assert_eq!(rows[1].label, None);
        assert!(toggle_label(7, true).contains('7'));
    }

    #[test]
    fn props_state_copies_freeform_substring_and_select_all() {
        let st = PropsState::new();
        st.inner.borrow_mut().rows = vec![
            vec!["SCN 剧本 (PSB 第 3 版) · Hxv4 · 199.5 KB".into()],
            vec!["校验".into(), "Adler-32 = FB70A91D".into()],
            vec!["update".into(), "scn.xp3 → patch@r663.xp3 → patch@r671.xp3".into()],
        ];
        // 精确选中 `FB70A91D`。
        let start = "Adler-32 = ".len();
        st.inner.borrow_mut().sel = Some(Sel { anchor: Pos { row: 1, cell: 1, idx: start }, head: Pos { row: 1, cell: 1, idx: start + "FB70A91D".len() } });
        assert!(st.has_selection());
        assert_eq!(st.selected_text().as_deref(), Some("FB70A91D"));

        // 全选覆盖信息行与所有属性行。
        st.select_all();
        let all = st.selected_text().unwrap_or_default();
        assert!(all.contains("SCN 剧本") && all.contains("校验\tAdler-32 = FB70A91D") && all.contains("patch@r671.xp3"), "{all}");
        st.clear_selection();
        assert!(!st.has_selection());
    }
}
