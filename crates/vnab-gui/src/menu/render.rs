//! 宿主唯一菜单渲染器与 `Z_POPUP` 非穿透遮罩辅助组件。
//!
//! 所有菜单（主窗口与立绘查看器）强制走 [`render_menu`]，所有自定义弹层（动画滑块、背景选择器、纯色选择器）强制走 [`popup_scrim`]：
//! - 全窗遮罩消费左键与右键关闭，弹层内容阻断左键与右键冒泡；
//! - 菜单列表统一使用 [`crate::scrollbar::area_with`]，受 `min_w 220 / max_w 620 / max_h 520` 约束；
//! - 禁用项恒使用 `tertiary()`，优先级严格高于 `danger`；
//! - 键盘 `↑/↓/Home/End/Enter/Space/Esc` 与鼠标悬停同步驱动高亮。

use gpui::{prelude::*, *};

use crate::theme::{self, *};

use super::model::{MenuAnchor, MenuEntry, MenuState};

/// 键盘事件在菜单打开时的处理结果。
pub enum MenuKeyOutcome<A> {
    /// 事件与菜单无关（当前没有按需拦截的键）。
    Ignored,
    /// 菜单已消费该键（更新了高亮或拦截了底层导航键防止穿透），调用方应 `stop_propagation` + `prevent_default` + `notify`。
    Consumed,
    /// 按下 `Esc`，应关闭弹层。
    Dismiss,
    /// 按下 `Enter` / `Space` 激活了某条菜单项，应关闭弹层并派发动作。
    Activate(A),
}

/// 在窗口根部 `capture_key_down` 中优先处理的菜单键盘导航（先于 `CodeEditor` / `TextInput` 生效）。
pub fn handle_menu_key<A: Clone>(state: &mut MenuState<A>, ev: &KeyDownEvent) -> MenuKeyOutcome<A> {
    let key = ev.keystroke.key.as_str();
    match key {
        "escape" => MenuKeyOutcome::Dismiss,
        "up" => {
            state.move_highlight(-1);
            MenuKeyOutcome::Consumed
        }
        "down" => {
            state.move_highlight(1);
            MenuKeyOutcome::Consumed
        }
        "home" => {
            state.highlight_edge(false);
            MenuKeyOutcome::Consumed
        }
        "end" => {
            state.highlight_edge(true);
            MenuKeyOutcome::Consumed
        }
        "enter" | "space" => match state.active_action() {
            Some(act) => MenuKeyOutcome::Activate(act),
            None => MenuKeyOutcome::Consumed,
        },
        // 拦截可能驱动底层列表/预览的导航键，避免菜单打开时按键穿透。
        "pageup" | "pagedown" | "left" | "right" | "backspace" | "tab" => MenuKeyOutcome::Consumed,
        _ => MenuKeyOutcome::Ignored,
    }
}

/// 遮罩拖拽时的指针移动回调。
pub type ScrimMoveFn<V> = Box<dyn Fn(&mut V, &MouseMoveEvent, &mut Window, &mut Context<V>)>;

/// 遮罩拖拽结束时的按键抬起回调。
pub type ScrimUpFn<V> = Box<dyn Fn(&mut V, &MouseUpEvent, &mut Window, &mut Context<V>)>;

/// 全窗非穿透 `Z_POPUP` 遮罩壳：供所有上下文菜单与自定义弹层（滑块、背景列表、纯色面板）复用。
///
/// 背景遮罩消费左右键并触发 `on_dismiss`；锚定在 `anchor` 处的内容卡片自动阻断左右键冒泡，绝不穿透底层界面。
#[allow(clippy::too_many_arguments, reason = "通用 Z_POPUP 遮罩工厂需同时透传锚点、拖动手柄和关闭回调")]
pub fn popup_scrim<V: 'static>(
    scrim_id: &'static str, content_id: &'static str, anchor: MenuAnchor, corner: Corner, content: AnyElement,
    on_dismiss: impl Fn(&mut V, &mut Window, &mut Context<V>) + Clone + 'static, on_move: Option<ScrimMoveFn<V>>, on_up: Option<ScrimUpFn<V>>,
    cx: &mut Context<V>,
) -> AnyElement {
    let dismiss_l = on_dismiss.clone();
    let dismiss_r = on_dismiss;
    let mut scrim = div()
        .id(scrim_id)
        .absolute()
        .inset_0()
        .occlude()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                dismiss_l(this, window, cx);
                cx.notify();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                dismiss_r(this, window, cx);
                cx.notify();
            }),
        );
    if let Some(f) = on_move {
        scrim = scrim.on_mouse_move(cx.listener(move |this, ev, window, cx| f(this, ev, window, cx)));
    }
    if let Some(f) = on_up {
        scrim = scrim.on_mouse_up(MouseButton::Left, cx.listener(move |this, ev, window, cx| f(this, ev, window, cx)));
    }
    let card = div()
        .id(content_id)
        .bg(rgb(panel()))
        .border_1()
        .border_color(rgb(border()))
        .rounded(px(8.))
        .shadow_lg()
        .text_color(rgb(text()))
        .font_family(UI_FONT)
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(content);
    deferred(scrim.child(anchored().position(anchor.origin()).anchor(corner).snap_to_window().child(card))).with_priority(Z_POPUP).into_any_element()
}

/// 唯一菜单渲染器：统一绘制滚动容器、勾选槽、快捷键列、备注列、危险态、禁用态与键盘高亮行。
pub fn render_menu<V: 'static, A: Clone + 'static>(
    scrim_id: &'static str, state: &MenuState<A>, on_dismiss: impl Fn(&mut V, &mut Window, &mut Context<V>) + Clone + 'static,
    on_hover: impl Fn(&mut V, usize, &mut Context<V>) + Clone + 'static, on_select: impl Fn(&mut V, A, &mut Window, &mut Context<V>) + Clone + 'static,
    cx: &mut Context<V>,
) -> AnyElement {
    let has_checks = state.model.has_check_column();
    let menu_id = state.id;
    let mut list = crate::scrollbar::area_with(menu_id, &state.scroll)
        .flex()
        .flex_col()
        .p(px(5.))
        .pr(px(5. + crate::scrollbar::GUTTER))
        .min_w(px(220.))
        .max_w(px(620.))
        .max_h(px(520.));

    for (i, entry) in state.model.entries.iter().enumerate() {
        list = list.child(match entry {
            MenuEntry::Separator => div().my(px(4.)).mx(px(6.)).h(px(1.)).bg(rgb(border())).into_any_element(),
            MenuEntry::Heading(title) => div().px(px(10.)).pt(px(5.)).pb(px(2.)).child(caption(title.clone())).into_any_element(),
            MenuEntry::Loading => {
                div().px(px(10.)).py(px(5.)).text_size(px(12.)).text_color(rgb(tertiary())).child(tr!("读取中…", "Loading…")).into_any_element()
            }
            MenuEntry::Item(it) => {
                let enabled = it.enabled;
                let danger = it.danger;
                let highlighted = enabled && state.highlighted == Some(i);
                // 禁用态颜色恒优先于危险态（防止禁用危险项被强行标红）。
                let label_color = if !enabled {
                    tertiary()
                } else if danger {
                    theme::danger()
                } else {
                    text()
                };
                let note_color = if enabled { secondary() } else { tertiary() };

                let mut row = div()
                    .id((menu_id, i))
                    .px(px(10.))
                    .py(px(5.))
                    .rounded(px(5.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(12.5))
                    .when(highlighted, |s| s.bg(rgba(hover())));

                if has_checks {
                    let glyph = if it.checked == Some(true) { "✓" } else { "" };
                    row = row
                        .child(div().w(px(14.)).flex_none().text_size(px(11.5)).text_color(rgb(if enabled { accent_text() } else { tertiary() })).child(glyph));
                }

                row = row
                    .child(div().flex_1().min_w_0().text_color(rgb(label_color)).child(it.label.clone()))
                    .when(!it.note.is_empty(), |s| s.child(div().flex_none().pl(px(8.)).text_size(px(11.)).text_color(rgb(note_color)).child(it.note.clone())))
                    .when_some(it.shortcut, |s, sc| {
                        s.child(div().flex_none().pl(px(10.)).text_size(px(11.)).font_family(MONO_FONT).text_color(rgb(tertiary())).child(sc))
                    });

                if let Some(tip_text) = &it.tooltip {
                    let t = tip_text.clone();
                    row = row.tooltip(move |_, cx| crate::theme::tip(t.clone(), cx));
                }

                if enabled {
                    let act = it.action.clone();
                    let on_select = on_select.clone();
                    let on_hover = on_hover.clone();
                    row = row
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(hover())))
                        .on_mouse_move(cx.listener(move |this, _, _, cx| on_hover(this, i, cx)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                on_select(this, act.clone(), window, cx);
                                cx.notify();
                            }),
                        );
                }

                row.into_any_element()
            }
        });
    }

    popup_scrim(scrim_id, "vnab-menu-card", state.anchor, Corner::TopLeft, list.into_any_element(), on_dismiss, None, None, cx)
}
