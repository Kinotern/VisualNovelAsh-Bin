//! 类 Photoshop 右侧停靠栏容器：选项卡面板组、可折叠子分区、紧凑计数徽章、1 px 细边框及折叠展开条。

use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px, rgb, rgba,
};

use crate::theme::{StudioTheme, studio_tip};

/// [`DockGroup`] 中的单个选项卡。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockTab {
    pub id: &'static str,
    pub label: SharedString,
    pub badge: Option<SharedString>,
}

impl DockTab {
    #[must_use]
    pub fn new(id: &'static str, label: impl Into<SharedString>) -> Self {
        Self { id, label: label.into(), badge: None }
    }

    #[must_use]
    pub fn with_badge(mut self, badge: impl Into<SharedString>) -> Self {
        self.badge = Some(badge.into());
        self
    }
}

/// 类 Photoshop 选项卡面板组（通常在右侧停靠栏中纵向堆叠 1 至 2 组）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockGroup {
    pub id: &'static str,
    pub tabs: Vec<DockTab>,
    pub active: usize,
    pub collapsed: bool,
}

impl DockGroup {
    #[must_use]
    pub fn new(id: &'static str, tabs: Vec<DockTab>, active: usize, collapsed: bool) -> Self {
        Self { id, tabs, active, collapsed }
    }
}

/// 折叠/展开停靠栏面板组的可选点击回调。
pub type CollapseFn = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// 渲染 [`DockGroup`] 的紧凑型类 Adobe 标题栏：选项卡条 + 可选尾部插槽 + 折叠箭头。
pub fn render_dock_group_header(
    group: &DockGroup, theme: StudioTheme, trailing: Option<AnyElement>, on_select: impl Fn(usize, &mut Window, &mut App) + Clone + 'static,
    on_toggle_collapse: Option<CollapseFn>,
) -> Div {
    let mut bar =
        div().flex_none().h(px(28.)).px(px(6.)).bg(rgb(theme.panel_alt)).border_b_1().border_color(rgb(theme.border)).flex().items_center().gap(px(2.));

    if let Some(toggle) = on_toggle_collapse {
        let chev = if group.collapsed { "▸" } else { "▾" };
        bar = bar.child(
            div()
                .id((group.id, 9999usize))
                .flex_none()
                .w(px(18.))
                .h(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(3.))
                .cursor_pointer()
                .text_size(px(10.5))
                .text_color(rgb(theme.muted))
                .hover(move |s| s.bg(rgba(theme.hover)).text_color(rgb(theme.text)))
                .child(chev)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(toggle),
        );
    }

    let mut strip = div().flex_1().min_w_0().h_full().flex().items_center().gap(px(2.)).overflow_hidden();
    for (idx, tab) in group.tabs.iter().enumerate() {
        let active = idx == group.active;
        let cb = on_select.clone();
        let mut pill = div()
            .id((group.id, idx))
            .debug_selector(|| tab.id.to_owned())
            .flex_none()
            .whitespace_nowrap()
            .h_full()
            .px(px(7.))
            .flex()
            .items_center()
            .gap(px(4.))
            .cursor_pointer()
            .border_b_2()
            .border_color(if active { rgb(theme.accent) } else { rgba(0) })
            .text_size(px(11.5))
            .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
            .text_color(rgb(if active { theme.text } else { theme.muted }))
            .hover(move |s| s.bg(rgba(theme.hover)).text_color(rgb(theme.text)))
            .child(tab.label.clone())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| cb(idx, window, cx));

        if let Some(badge) = &tab.badge {
            pill = pill.child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .px(px(4.))
                    .py(px(0.5))
                    .rounded(px(7.))
                    .bg(rgb(theme.control))
                    .font_family(theme.mono_font)
                    .text_size(px(9.5))
                    .text_color(rgb(theme.muted))
                    .child(badge.clone()),
            );
        }
        strip = strip.child(pill);
    }
    bar = bar.child(strip);
    if let Some(extra) = trailing {
        bar = bar.child(extra);
    }
    bar
}

/// 渲染可折叠的类 Adobe 子分区，包含标题栏、折叠箭头、可选计数徽章及正文区。
pub(crate) fn render_dock_section(
    id: impl Into<ElementId>, title: impl Into<SharedString>, badge: Option<SharedString>, collapsed: bool, theme: StudioTheme,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static, body: Option<AnyElement>,
) -> Div {
    let chev = if collapsed { "▸" } else { "▾" };
    let mut head = div()
        .id(id)
        .flex_none()
        .h(px(24.))
        .px(px(8.))
        .bg(rgb(theme.panel_alt))
        .border_b_1()
        .border_color(rgb(theme.border))
        .flex()
        .items_center()
        .gap(px(5.))
        .cursor_pointer()
        .hover(move |s| s.bg(rgb(theme.control)))
        .child(div().flex_none().w(px(10.)).text_size(px(10.)).text_color(rgb(theme.muted)).child(chev))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme.text))
                .child(title.into()),
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(on_toggle);

    if let Some(b) = badge {
        head = head.child(
            div()
                .flex_none()
                .px(px(5.))
                .py(px(0.5))
                .rounded(px(8.))
                .bg(rgb(theme.control))
                .font_family(theme.mono_font)
                .text_size(px(9.5))
                .text_color(rgb(theme.muted))
                .child(b),
        );
    }

    let mut sec = div().flex_none().w_full().flex().flex_col().child(head);
    if !collapsed && let Some(content) = body {
        sec = sec.child(div().w_full().border_b_1().border_color(rgb(theme.border)).child(content));
    }
    sec
}

/// 右侧停靠栏外层壳体容器（1 px 左边框与主题面板背景）。
pub fn render_dock_shell(id: impl Into<ElementId>, width: f32, theme: StudioTheme) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .w(px(width))
        .min_w(px(200.))
        .max_w(gpui::relative(0.55))
        .h_full()
        .flex()
        .flex_col()
        .bg(rgb(theme.panel))
        .border_l_1()
        .border_color(rgb(theme.border))
        .overflow_hidden()
}

/// 停靠栏折叠后贴靠右边缘的窄竖条，点击可重新展开。
pub fn render_dock_collapsed_rail(
    id: impl Into<ElementId>, label: impl Into<SharedString>, tip_text: impl Into<SharedString>, theme: StudioTheme,
    on_expand: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label = label.into();
    let chars: Vec<String> = label.chars().map(|c| c.to_string()).collect();
    div()
        .id(id)
        .flex_none()
        .w(px(26.))
        .h_full()
        .flex()
        .flex_col()
        .items_center()
        .pt(px(8.))
        .gap(px(2.))
        .bg(rgb(theme.panel))
        .border_l_1()
        .border_color(rgb(theme.border))
        .cursor_pointer()
        .hover(move |s| s.bg(rgba(theme.hover)))
        .text_size(px(11.5))
        .text_color(rgb(theme.muted))
        .child("«")
        .children(chars.into_iter().map(|c| div().child(c)))
        .tooltip(studio_tip(tip_text, theme))
        .on_click(on_expand)
        .into_any_element()
}
