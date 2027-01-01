//! 立绘查看器窗口的界面渲染。

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{prelude::*, *};

use super::logic::{self, Row};
use super::store::{BG_CHECKER, BG_CUSTOM, BG_GAME, BG_LAYER, BG_SOLID};
use super::work::Scope;
use super::{Drag, PanelKind, Phase, Popup, SliderKind, Viewer};
use crate::props::Prop;
use crate::theme::*;
use vnab_core::engine::Shelf;

/// 缩略图单元格最小宽度、高度与网格间距。
pub const CELL_W: f32 = 132.;
const CELL_H: f32 = 164.;
pub const GAP: f32 = 8.;
const PAD: f32 = 10.;
/// 背景列表每个分区最多显示的条目数。
const BG_LIST_MAX: usize = 400;
/// 折叠后面板窄条宽度（点击可重新展开）。
const FOLDED_W: f32 = 26.;

/// 计算宽度为 `panel_w` 的缩略图面板内可供网格使用的宽度。
#[must_use]
pub fn grid_width(panel_w: f32) -> f32 {
    (panel_w - PAD * 2. - crate::scrollbar::GUTTER).max(CELL_W)
}

/// 在布局完成后采集元素边界（用于弹窗锚点、滑块轨道与预览舞台）。
fn bounds_probe(cell: Rc<Cell<Bounds<Pixels>>>) -> impl IntoElement {
    canvas(move |b, _, _| cell.set(b), |_, _, _, _| {}).absolute().size_full()
}

fn check(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .whitespace_nowrap()
        .flex()
        .items_center()
        .gap_1()
        .px(px(4.))
        .h(px(26.))
        .rounded(px(5.))
        .cursor_pointer()
        .text_size(px(12.5))
        .hover(|s| s.bg(rgba(hover())))
        .child(
            div()
                .size(px(14.))
                .rounded(px(3.))
                .border_1()
                .border_color(rgb(if on { accent() } else { tertiary() }))
                .bg(rgb(if on { accent() } else { control() }))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(10.))
                .text_color(rgb(on_accent()))
                .child(if on { "✓" } else { "" }),
        )
        .child(label.into())
}

fn muted(s: impl Into<SharedString>) -> Div {
    div().text_size(px(11.5)).text_color(rgb(secondary())).child(s.into())
}

fn tip(text: String) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text: SharedString = text.into();
    move |_, cx| crate::theme::tip(text.clone(), cx)
}

/// 水平滑块轨道（`frac` ∈ `0..=1`），鼠标拖拽由查看器统一处理。
fn slider(this: &Viewer, kind: SliderKind, frac: f32, width: f32, cx: &mut Context<Viewer>) -> impl IntoElement {
    let cell = this.sliders[kind as usize].clone();
    let frac = frac.clamp(0., 1.);
    div()
        .id(("slider", kind as usize))
        .relative()
        .w(px(width))
        .h(px(18.))
        .flex()
        .items_center()
        .cursor_pointer()
        .child(bounds_probe(cell))
        .child(crate::touch::no_pan_overlay())
        .child(div().w_full().h(px(4.)).rounded(px(2.)).bg(rgb(control())).child(div().h_full().w(relative(frac)).rounded(px(2.)).bg(rgb(accent()))))
        .child(div().absolute().left(relative(frac)).ml(px(-6.)).size(px(12.)).rounded(px(6.)).bg(rgb(text())).border_2().border_color(rgb(accent())))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                this.drag = Some(Drag::Slider(kind));
                this.slide(kind, ev.position.x, cx);
                cx.stop_propagation();
                cx.notify();
            }),
        )
}

/// 面板间的垂直拖拽分隔条；双击折叠左侧面板（信息栏双击恢复默认宽度）。
fn handle(which: PanelKind, cx: &mut Context<Viewer>) -> impl IntoElement {
    let hint = match which {
        PanelKind::Info => tr!("拖动调宽，双击还原", "Drag to resize; double-click to restore"),
        _ => tr!("拖动调宽，双击收起", "Drag to resize; double-click to fold"),
    };
    div()
        .id(("handle", which as usize))
        .relative()
        .w(px(5.))
        .h_full()
        .flex_none()
        .cursor(CursorStyle::ResizeLeftRight)
        .flex()
        .justify_center()
        .hover(|s| s.bg(rgba(hover())))
        .child(crate::touch::no_pan_overlay())
        .child(div().w(px(1.)).h_full().bg(rgb(border())))
        .tooltip(tip(hint.to_owned()))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                this.start_panel_drag(which, ev.position.x, ev.click_count >= 2);
                cx.stop_propagation();
                cx.notify();
            }),
        )
}

/// 已折叠面板的竖排标签条，点击展开。
fn folded_strip(id: &'static str, name: &'static str, shortcut: &'static str, which: usize, cx: &mut Context<Viewer>) -> AnyElement {
    div()
        .id(id)
        .flex_none()
        .w(px(FOLDED_W))
        .h_full()
        .flex()
        .flex_col()
        .items_center()
        .pt(px(8.))
        .gap_1()
        .bg(rgb(panel()))
        .border_r_1()
        .border_color(rgb(border()))
        .cursor_pointer()
        .hover(|s| s.bg(rgba(hover())))
        .text_size(px(12.))
        .text_color(rgb(secondary()))
        .child("»")
        .children(name.chars().map(|c| div().child(c.to_string())))
        .tooltip(tip(trf!("展开{name}（{shortcut}）", "Open the {name} ({shortcut})")))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.toggle_fold(which);
            cx.notify();
        }))
        .into_any_element()
}

/// 面板标题栏中的折叠按钮。
fn fold_button(id: &'static str, shortcut: &'static str, which: usize, cx: &mut Context<Viewer>) -> impl IntoElement {
    div()
        .id(id)
        .flex_none()
        .px(px(5.))
        .rounded(px(4.))
        .cursor_pointer()
        .text_size(px(12.))
        .text_color(rgb(secondary()))
        .hover(|s| s.bg(rgba(hover())).text_color(rgb(text())))
        .child("«")
        .tooltip(tip(trf!("收起，给预览腾地方（{shortcut}）", "Fold to make room for the preview ({shortcut})")))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.toggle_fold(which);
            cx.notify();
        }))
}

impl Viewer {
    fn top_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = matches!(self.phase, Phase::Ready) && self.gallery.is_some();
        let exporting = self.export.is_some();
        let bg_name = match self.settings.background.as_str() {
            BG_CHECKER => tr!("棋盘格", "Checkerboard").to_owned(),
            BG_SOLID => tr!("纯色", "Solid colour").to_owned(),
            k => {
                if let Some(spec) = k.strip_prefix(BG_LAYER) {
                    let clean = spec.rsplit('\t').next().unwrap_or(spec);
                    vnab_core::text::truncate(clean, 18)
                } else {
                    let raw = k.strip_prefix(BG_GAME).or_else(|| k.strip_prefix(BG_CUSTOM)).unwrap_or(k);
                    let short = raw.rsplit(['\\', '/']).next().unwrap_or(raw);
                    let label = self.backgrounds.iter().find(|b| format!("{BG_GAME}{}", b.0) == k).map_or(short, |b| b.1.as_str());
                    vnab_core::text::truncate(label, 18)
                }
            }
        };
        let group_n = self.visible.len();
        let solid = self.settings.background == BG_SOLID;
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px(px(12.))
            .py(px(7.))
            .bg(rgb(panel()))
            .border_b_1()
            .border_color(rgb(border()))
            .child(div().flex_none().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(accent_text())).child(tr!("立绘查看器", "Character viewer")))
            // 只写游戏文件夹名（窗口标题已经是“立绘查看器 — 游戏”）。
            .child(
                div()
                    .id("game-name")
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(12.5))
                    .text_color(rgb(secondary()))
                    .child(vnab_core::text::truncate(&self.name, 48))
                    .tooltip(tip(self.name.clone())),
            )
            .child(div().flex_1().min_w(px(8.)))
            .child(
                div().relative().flex_none().child(bounds_probe(self.bg_button.clone())).child(
                    button("bg-pick", trf!("背景：{bg_name} ▾", "Background: {bg_name} ▾"), false, ready).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if ready {
                                this.open_bg_popup();
                                cx.notify();
                            }
                        }),
                    ),
                ),
            )
            .when(solid, |s| {
                s.child(
                    div().relative().flex_none().child(bounds_probe(self.colour_button.clone())).child(
                        div()
                            .id("colour")
                            .size(px(24.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(rgb(border()))
                            .cursor_pointer()
                            .bg(rgb(logic::color_u32(self.settings.solid_rgb())))
                            .tooltip(tip(tr!("选择颜色", "Pick a colour").to_owned()))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.popup = if matches!(this.popup, Some(Popup::Colour)) { None } else { Some(Popup::Colour) };
                                    cx.notify();
                                }),
                            ),
                    ),
                )
            })
            .child(
                check("hide-broken", tr!("隐藏无法合成的图", "Hide pictures that cannot be composed"), self.settings.hide_broken)
                    .tooltip(tip(tr!(
                        "开：缺素材、合成失败、只有占位图层（文件里没有像素）这些无可显示内容的组和图不列出，底栏写隐藏了几个；关：照样列出并写明原因",
                        "On: groups and pictures with nothing to show (missing members, failed compositions, only placeholder layers without pixels) are not listed; the status bar says how many. Off: listed with the reason"
                    )
                    .to_owned()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let on = !this.settings.hide_broken;
                        this.set_hide_broken(on);
                        cx.notify();
                    })),
            )
            .child(
                check("trim", tr!("裁边", "Trim"), self.settings.trim)
                    .tooltip(tip(tr!(
                        "预览和导出裁掉四周的透明边（动画各帧共用一个框，分层图同样保留图层面板）",
                        "Trim transparent borders in the preview and the export (one box for all frames; layered pictures keep the layer panel)"
                    )
                    .to_owned()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        let on = !this.settings.trim;
                        this.set_trim(on);
                        cx.notify();
                    })),
            )
            .child(
                check("with-bg", tr!("带背景导出", "Export with background"), self.settings.with_background)
                    .tooltip(tip(tr!(
                        "导出时贴在当前背景上（不裁边；棋盘格不算背景）",
                        "Paste onto the current background when exporting (no trimming; the checkerboard is no background)"
                    )
                    .to_owned()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.settings.with_background = !this.settings.with_background;
                        cx.notify();
                    })),
            )
            .child(div().w(px(1.)).h(px(18.)).bg(rgb(border())))
            .child(
                button("exp-cur", tr!("导出当前", "Export current"), true, ready && !exporting && self.variant.is_some())
                    .on_click(cx.listener(|this, _, _, cx| this.export(Scope::Current, cx))),
            )
            .child(
                button("exp-group", trf!("导出本组（{group_n}）", "Export group ({group_n})"), false, ready && !exporting && group_n > 0)
                    .tooltip(tip(tr!("当前组里按搜索和筛选后的全部图", "Every picture of the current group after search and filters").to_owned()))
                    .on_click(cx.listener(|this, _, _, cx| this.export(Scope::Group, cx))),
            )
            .child(
                button("exp-all", tr!("导出本页全部", "Export this page"), false, ready && !exporting && !self.cats.is_empty())
                    .tooltip(tip(tr!("这一页的所有组（按记住的筛选）", "Every group of this page (with the remembered filters)").to_owned()))
                    .on_click(cx.listener(|this, _, _, cx| this.export(Scope::All, cx))),
            )
            .when(exporting, |s| {
                s.child(button("exp-stop", tr!("停止", "Stop"), false, true).on_click(cx.listener(|this, _, _, cx| {
                    if let Some(t) = &this.export {
                        t.cancel();
                    }
                    cx.notify();
                })))
            })
            .child(div().w(px(1.)).h(px(18.)).bg(rgb(border())))
            .child(button("theme", if is_dark() { tr!("浅色", "Light") } else { tr!("深色", "Dark") }, false, true).on_click(cx.listener(|this, _, _, cx| {
                let dark = !is_dark();
                set_dark(dark);
                // 主题配置保存在 `browser.toml`，主窗口会自动同步。
                if let Err(e) = crate::settings::patch(crate::settings::Patch::Dark(dark)) {
                    this.status = trf!("保存主题设置失败：{e:#}", "Cannot save theme setting: {e:#}");
                }
                cx.refresh_windows();
            })))
    }

    fn status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let left: AnyElement = match &self.export {
            Some(t) => {
                let (stage, done, total) = t.progress();
                let frac = if total > 0 { done as f32 / total as f32 } else { 0. };
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(px(200.))
                            .h(px(6.))
                            .rounded(px(3.))
                            .bg(rgb(control()))
                            .child(div().h_full().w(relative(frac)).rounded(px(3.)).bg(rgb(accent()))),
                    )
                    .child(muted(format!("{stage} {done}/{total}")))
                    .into_any_element()
            }
            None => muted(self.status.clone()).into_any_element(),
        };
        let pending = self.pool.as_ref().map_or(0, super::work::ThumbPool::pending);
        let hidden = self.hidden.len();
        let failed = self.failed.len();
        let out = match &self.export_dir() {
            Some(d) => trf!("输出：{}", "Output: {}", d.display()),
            None => tr!("输出：导出时选择", "Output: chosen on export").to_owned(),
        };
        let hidden_tip = {
            let mut t = tr!("这些组没有可显示的像素（隐藏无法合成的图开着）：", "These groups have nothing to show (hiding is on):").to_owned();
            for (label, why) in self.hidden.iter().take(30) {
                t.push_str(&format!("\n{label} — {why}"));
            }
            if hidden > 30 {
                t.push_str(&trf!("\n……另外 {} 个", "\n… {} more", hidden - 30));
            }
            t
        };
        let failed_tip = {
            let mut t = tr!("画不出来的图：", "Pictures that failed:").to_owned();
            for ((item, v), why) in self.failed.iter().take(20) {
                t.push_str(&format!("\n{item} {v} — {why}"));
            }
            t
        };
        div()
            .flex()
            .items_center()
            .gap_3()
            .px(px(12.))
            .h(px(28.))
            .bg(rgb(panel()))
            .border_t_1()
            .border_color(rgb(border()))
            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().child(left))
            .when(pending > 0, |s| s.child(muted(trf!("缩略图 {pending}", "Thumbnails {pending}"))))
            .when(hidden > 0 && self.settings.hide_broken, |s| {
                s.child(
                    div()
                        .id("hidden-n")
                        .text_size(px(11.5))
                        .text_color(rgb(secondary()))
                        .child(trf!("隐藏 {} 无法合成", "{} that cannot be composed hidden", vnab_core::log::items(hidden, "个组", "groups")))
                        .tooltip(tip(hidden_tip)),
                )
            })
            .when(failed > 0 && !self.settings.hide_broken, |s| {
                s.child(
                    div()
                        .id("failed-n")
                        .text_size(px(11.5))
                        .text_color(rgb(warning()))
                        .child(trf!("缺素材 / 合成失败 {failed}", "Missing assets / failed {failed}"))
                        .tooltip(tip(failed_tip)),
                )
            })
            .child(
                div()
                    .id("out-path")
                    .max_w(px(320.))
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(11.5))
                    .text_color(rgb(secondary()))
                    .tooltip(tip(out.clone()))
                    .child(out),
            )
            .child(
                div()
                    .id("out-change")
                    .flex_none()
                    .whitespace_nowrap()
                    .text_size(px(11.5))
                    .text_color(rgb(accent_text()))
                    .cursor_pointer()
                    .child(tr!("更改…", "Change…"))
                    .on_click(cx.listener(|this, _, _, cx| this.ask_out_dir(None, cx))),
            )
    }

    fn center_message(title: String, note: String) -> Div {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child(title))
            .child(div().max_w(px(640.)).text_size(px(12.5)).text_color(rgb(secondary())).child(note))
    }

    fn loading_view(&self) -> Div {
        let (stage, done, total) = self.load_task.progress();
        let frac = if total > 0 { done as f32 / total as f32 } else { 0. };
        let bar = div().w(px(360.)).h(px(6.)).rounded(px(3.)).bg(rgb(control())).child(div().h_full().w(relative(frac)).rounded(px(3.)).bg(rgb(accent())));
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).child(tr!("正在建图库…", "Building the gallery…")))
            .child(muted(stage))
            .child(bar)
            .child(muted(if total > 0 {
                format!("{done} / {total} · {:.0} s", self.started.elapsed().as_secs_f32())
            } else {
                format!("{:.0} s", self.started.elapsed().as_secs_f32())
            }))
    }

    fn groups_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.folded()[0] {
            return folded_strip("groups-folded", tr!("分组", "groups"), "Ctrl+[", 0, cx);
        }
        let list = crate::scrollbar::list(
            "groups",
            self.rows.len(),
            &self.groups_scroll,
            cx.processor(|this, range: std::ops::Range<usize>, _w, cx| {
                range
                    .filter_map(|r| {
                        let row = this.rows.get(r)?.clone();
                        Some(match row {
                            Row::Header { cat, open, items, variants } => {
                                let name = this.cats.get(cat).map(|c| c.name.clone()).unwrap_or_default();
                                let name = if name.is_empty() { tr!("（未分类）", "(Uncategorized)").to_owned() } else { name };
                                div()
                                    .id(("row", r))
                                    .h(px(28.))
                                    .px(px(6.))
                                    .pr(px(crate::scrollbar::GUTTER))
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .rounded(px(5.))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgba(hover())))
                                    .text_color(rgb(accent_text()))
                                    .child(div().w(px(12.)).text_size(px(11.)).child(if open { "▾" } else { "▸" }))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(name.clone()),
                                    )
                                    .child(muted(format!("{items} · {variants}")))
                                    .tooltip(tip(trf!(
                                        "{name}：{}、{}",
                                        "{name}: {}, {}",
                                        vnab_core::log::items(items, "组", "groups"),
                                        vnab_core::log::items(variants, "张", "pictures")
                                    )))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.toggle_category(cat);
                                        cx.notify();
                                    }))
                                    .into_any_element()
                            }
                            Row::Item { cat, item } => {
                                let it = this.cats.get(cat)?.items.get(item)?.clone();
                                let n = it.count.or_else(|| this.details.get(&it.key).map(|d| d.variants.len()));
                                let found = this.listed.get(cat).and_then(|l| l.iter().find(|x| x.item == item)).copied();
                                let (name_hit, hits) = found.map_or((false, 0), |x| (x.name_hit, x.hits));
                                let on = this.item == Some((cat, item));
                                let problem = (!this.settings.hide_broken).then(|| this.item_problem(&it.key)).flatten();
                                let label = if hits > 0 { trf!("{}（{hits}）", "{} ({hits})", it.label) } else { it.label.clone() };
                                let mut hint_text = it.label.clone();
                                if hits > 0 {
                                    hint_text.push_str(&trf!(
                                        "\n组内有 {} 的名称或图层名与搜索匹配",
                                        "\n{} in the group match by name or layer",
                                        vnab_core::log::items(hits, "张图", "pictures")
                                    ));
                                }
                                if let Some(p) = &problem {
                                    hint_text.push('\n');
                                    hint_text.push_str(p);
                                }
                                div()
                                    .id(("row", r))
                                    .h(px(28.))
                                    .pl(px(18.))
                                    .pr(px(crate::scrollbar::GUTTER))
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .rounded(px(5.))
                                    .cursor_pointer()
                                    .when(on, |s| s.bg(rgb(selected_dim())).border_l_2().border_color(rgb(accent())))
                                    .when(!on, |s| s.hover(|s| s.bg(rgba(hover()))))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(px(12.5))
                                            .when(name_hit, |d| d.text_color(rgb(accent_text())).font_weight(FontWeight::SEMIBOLD))
                                            .when(problem.is_some(), |d| d.text_color(rgb(warning())))
                                            .child(label),
                                    )
                                    .child(muted(n.map_or_else(|| "…".to_owned(), |n| n.to_string())))
                                    .tooltip(tip(hint_text))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        window.focus(&this.focus);
                                        if this.item != Some((cat, item)) {
                                            this.pick_item(cat, item, cx);
                                        }
                                        cx.notify();
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            let ready = matches!(this.phase, Phase::Ready) && this.gallery.is_some() && this.export.is_none();
                                            let can_cur = ready && this.item == Some((cat, item)) && this.variant.is_some();
                                            let can_grp = ready && this.item == Some((cat, item)) && !this.visible.is_empty();
                                            let can_page = ready && !this.cats.is_empty();
                                            let model = crate::menu::registry::build_viewer_item_menu(
                                                &it.label,
                                                (this.item != Some((cat, item))).then_some((cat, item)),
                                                None,
                                                can_cur,
                                                can_grp,
                                                can_page,
                                            );
                                            this.open_context_menu("viewer-group-menu", crate::menu::MenuAnchor::Cursor(ev.position), model, cx);
                                        }),
                                    )
                                    .into_any_element()
                            }
                        })
                    })
                    .collect()
            }),
        )
        .flex_1();
        let shown: usize = self.listed.iter().map(Vec::len).sum();
        let all: usize = self.cats.iter().map(|c| c.items.len()).sum();
        div()
            .w(px(self.settings.groups_w))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap_1()
            .p(px(PAD))
            .bg(rgb(panel()))
            .child(div().flex().items_center().gap_1().child(div().flex_1().child(caption(tr!("分组", "Groups")))).child(fold_button(
                "groups-fold",
                "Ctrl+[",
                0,
                cx,
            )))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(self.group_search.clone()))
                    .when(!self.group_query.is_empty(), |d| d.child(muted(format!("{shown}/{all}")))),
            )
            .child(list)
            .into_any_element()
    }

    /// 渲染立绘 / CG / 其他三个页签及各自数量。
    fn page_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut bar = div().flex().items_end().gap_1().px(px(12.)).pt(px(6.)).bg(rgb(panel())).border_b_1().border_color(rgb(border()));
        for (n, page) in Shelf::ALL.into_iter().enumerate() {
            let (groups, pictures) = self.page_count(page);
            let on = page == self.page;
            let count = if groups == 0 { "0".to_owned() } else { format!("{groups} · {pictures}") };
            bar = bar.child(
                div()
                    .id(("page-tab", n))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px(px(14.))
                    .h(px(30.))
                    .rounded_t(px(6.))
                    .cursor_pointer()
                    .border_1()
                    .border_b_0()
                    .when(on, |s| s.bg(rgb(background())).border_color(rgb(border())).mb(px(-1.)))
                    .when(!on, |s| s.border_color(rgba(0)).hover(|s| s.bg(rgba(hover()))))
                    .child(
                        div()
                            .text_size(px(13.))
                            .when(on, |s| s.font_weight(FontWeight::SEMIBOLD).text_color(rgb(accent_text())))
                            .when(groups == 0, |s| s.text_color(rgb(tertiary())))
                            .child(page.title()),
                    )
                    .child(muted(count))
                    .tooltip(tip(trf!(
                        "{}：{}、{}（Ctrl+{}）",
                        "{}: {}, {} (Ctrl+{})",
                        page.title(),
                        vnab_core::log::items(groups, "组", "groups"),
                        vnab_core::log::items(pictures, "张", "pictures"),
                        n + 1
                    )))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        window.focus(&this.focus);
                        this.switch_page(page, cx);
                        cx.notify();
                    })),
            );
        }
        bar
    }

    /// 从 PSB 进入的模型：直接按动作名切换，播放/暂停与逐帧继续使用下方动画控制。
    fn motion_buttons(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let focus = self.focus_file.as_ref()?;
        let (cat, item) = self.item?;
        if !self.cats.get(cat)?.items.get(item)?.label.eq_ignore_ascii_case(super::focused_model_label(focus)) {
            return None;
        }
        let mut row = crate::scrollbar::area_x_with("emote-motion-scroll", &self.motion_scroll)
            .flex_none()
            .h(px(46.))
            .flex()
            .items_center()
            .gap_2()
            .px(px(10.))
            .pb(px(crate::scrollbar::GUTTER))
            .child(div().flex_none().text_size(px(11.5)).text_color(rgb(secondary())).child(tr!("动作", "Motions")));
        if self.variants.is_empty() {
            row = row.child(muted(tr!("没有可用动作", "No available motions")));
        }
        for (index, (key, label)) in self.variants.iter().enumerate() {
            let selected = self.variant.as_ref() == Some(key);
            let key = key.clone();
            row = row.child(chip(("emote-motion", index), label.clone(), selected).max_w(px(240.)).tooltip(tip(label.clone())).on_click(cx.listener(
                move |this, _, _, cx| {
                    // 重复点击同一按钮也从头播放；加载下一动作时先移除旧画面。
                    this.drop_preview(cx);
                    this.settings.playing = true;
                    this.select_variant(key.clone());
                    cx.notify();
                },
            )));
        }
        Some(div().flex_none().border_b_1().border_color(rgb(border())).bg(rgb(panel())).child(row).into_any_element())
    }

    /// 空页签提示文案。
    fn empty_page_note(&self) -> (String, String) {
        let title = match self.page {
            Shelf::Sprite => tr!("未找到可显示的立绘", "No displayable sprites found"),
            Shelf::Cg => tr!("未找到可显示的 CG", "No displayable CG found"),
            Shelf::Other => tr!("未找到其他图像", "No other pictures found"),
        }
        .to_owned();
        let note = match self.page {
            Shelf::Sprite => tr!(
                "引擎按游戏自己的立绘数据（立绘配置、立绘定义、立绘目录）没有找到立绘。",
                "The engine found no sprites in the game's own sprite data (sprite configuration, definitions, folders)."
            ),
            Shelf::Cg => tr!(
                "引擎按游戏自己的数据（CG 鉴赏表、事件 CG 的定义或目录）没有找到 CG。",
                "The engine found no CG in the game's own data (CG gallery table, event picture definitions or folders)."
            ),
            Shelf::Other => tr!("当前资源中没有识别到其他图像。", "No other pictures were identified in the available resources."),
        }
        .to_owned();
        (title, note)
    }

    fn facet_rows(&self, cx: &mut Context<Self>) -> Div {
        let mut col = div().flex().flex_col().gap_1();
        for (fi, (key, title, choices)) in self.facets.iter().enumerate() {
            if choices.len() < 2 {
                continue;
            }
            let current = self.chosen.get(key).cloned().unwrap_or_default();
            let mut row = div().flex().flex_wrap().items_center().gap_1().child(muted(title.clone()).mr(px(4.)));
            for (ci, (value, label)) in choices.iter().enumerate() {
                let on = *value == current;
                let (k, v) = (key.clone(), value.clone());
                let label = if label.is_empty() { tr!("标准", "Normal").to_owned() } else { label.clone() };
                row = row.child(chip(("facet", fi * 1000 + ci), label, on).on_click(cx.listener(move |this, _, _, cx| {
                    if !on {
                        this.set_facet(k.clone(), v.clone(), cx);
                    }
                    cx.notify();
                })));
            }
            col = col.child(row);
        }
        col
    }

    fn thumbs_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.folded()[1] {
            return folded_strip("thumbs-folded", tr!("图列表", "pictures"), "Ctrl+]", 1, cx);
        }
        let width = grid_width(self.settings.thumbs_w);
        let cols = logic::grid_cols(width, CELL_W, GAP);
        let cell_w = ((width - GAP * (cols as f32 - 1.)) / cols as f32).floor();
        let rows = self.visible.len().div_ceil(cols);
        let grid = crate::scrollbar::list(
            "thumbs",
            rows,
            &self.thumbs_scroll,
            cx.processor(move |this, range: std::ops::Range<usize>, _w, cx| {
                let Some(item) = this.item_key() else { return Vec::new() };
                let mut out = Vec::new();
                for r in range {
                    let mut row = div().flex().gap(px(GAP)).h(px(CELL_H + GAP)).pb(px(GAP));
                    for c in 0..cols {
                        let Some(&vi) = this.visible.get(r * cols + c) else { break };
                        let Some((vkey, label)) = this.variants.get(vi).cloned() else { break };
                        this.request_thumb(&item, &vkey);
                        let key = (item.clone(), vkey.clone());
                        let on = this.variant.as_deref() == Some(vkey.as_str());
                        let problem = this.problem(&item, &vkey).or_else(|| this.infos.get(&vkey).and_then(|i| i.problem.clone()));
                        let picture: AnyElement = match (this.thumbs.get(&key), &problem) {
                            (Some(Ok(img)), _) => img_el(img.clone()).into_any_element(),
                            (_, Some(p)) | (Some(Err(p)), None) => {
                                div().px(px(4.)).text_size(px(11.)).text_color(rgb(warning())).child(vnab_core::text::truncate(p, 60)).into_any_element()
                            }
                            (None, None) => div().text_size(px(16.)).text_color(rgb(tertiary())).child("…").into_any_element(),
                        };
                        let mut hover = label.clone();
                        if let Some(info) = this.infos.get(&vkey) {
                            for l in &info.layers {
                                hover.push('\n');
                                hover.push_str(if l.label.is_empty() { &l.name } else { &l.label });
                            }
                        }
                        if let Some(p) = &problem {
                            hover.push('\n');
                            hover.push_str(p);
                        }
                        row = row.child(
                            div()
                                .id(("thumb", r * cols + c))
                                .w(px(cell_w))
                                .h(px(CELL_H))
                                .flex()
                                .flex_col()
                                .p(px(5.))
                                .gap_1()
                                .rounded(px(7.))
                                .cursor_pointer()
                                .bg(rgb(if on { selected_dim() } else { panel() }))
                                .border_2()
                                .border_color(if on { rgb(accent()).into() } else { gpui::transparent_black() })
                                .when(!on, |s| s.hover(|s| s.bg(rgb(control()))))
                                .child(div().flex_1().min_h_0().flex().items_center().justify_center().overflow_hidden().child(picture))
                                .child(div().h(px(16.)).overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(11.5)).child(label.clone()))
                                .tooltip(tip(hover))
                                .on_click(cx.listener({
                                    let vkey = vkey.clone();
                                    move |this, _, window, cx| {
                                        window.focus(&this.focus);
                                        if this.variant.as_deref() != Some(vkey.as_str()) {
                                            this.select_variant(vkey.clone());
                                        }
                                        cx.notify();
                                    }
                                }))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        let ready = matches!(this.phase, Phase::Ready) && this.gallery.is_some() && this.export.is_none();
                                        let is_cur = this.variant.as_deref() == Some(vkey.as_str());
                                        let model = crate::menu::registry::build_viewer_item_menu(
                                            &label,
                                            None,
                                            (!is_cur).then(|| vkey.clone()),
                                            ready && is_cur,
                                            ready && !this.visible.is_empty(),
                                            false,
                                        );
                                        this.open_context_menu("viewer-thumb-menu", crate::menu::MenuAnchor::Cursor(ev.position), model, cx);
                                    }),
                                ),
                        );
                    }
                    out.push(row);
                }
                out
            }),
        )
        .flex_1();
        let shown = self.visible.len();
        let all = self.variants.len();
        div()
            .w(px(self.settings.thumbs_w))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap_2()
            .p(px(PAD))
            .bg(rgb(background()))
            .child(div().flex().items_center().gap_1().child(div().flex_1().child(caption(tr!("图", "Pictures")))).child(fold_button(
                "thumbs-fold",
                "Ctrl+]",
                1,
                cx,
            )))
            .child(
                crate::scrollbar::area_with("viewer-facets", &self.facets_scroll)
                    .max_h(relative(0.45))
                    .flex_shrink_0()
                    .min_h_0()
                    .pr(px(crate::scrollbar::GUTTER))
                    .child(self.facet_rows(cx)),
            )
            .child(div().flex().items_center().gap_2().child(div().flex_1().min_w_0().child(self.search.clone())).child(muted(if shown == all {
                trf!("{all} 张", "{all}")
            } else {
                format!("{shown}/{all}")
            })))
            .child(grid)
            .into_any_element()
    }

    /// 动画控制条：播放、帧步进与帧率——默认使用引擎自带时长（“原生”），
    /// 用户手动调节后切为“手动”，切换新分组时恢复原生。
    fn anim_controls(&self, n: usize, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(c) = &self.anim
            && c.synced()
        {
            return div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .px(px(10.))
                .py(px(6.))
                .child(button("play", if c.playing { tr!("暂停", "Pause") } else { tr!("播放", "Play") }, false, true).on_click(cx.listener(
                    |this, _, _, cx| {
                        if let Some(clock) = &mut this.anim {
                            clock.toggle();
                            this.settings.playing = clock.playing;
                            this.frame = clock.frame;
                            this.last_tick = std::time::Instant::now();
                        }
                        cx.notify();
                    },
                )))
                .child(slider(self, SliderKind::Frame, c.timeline_position(), 220., cx))
                .child(muted(format!("{:.2} / {:.2} s", c.time(), c.duration())))
                .child(chip("anim-loop", tr!("循环", "Loop"), self.settings.anim_loop).on_click(cx.listener(|this, _, _, cx| {
                    this.settings.anim_loop = !this.settings.anim_loop;
                    cx.notify();
                })))
                .children(c.problem.as_deref().map(|s| muted(s.to_owned())));
        }
        let frame_frac = if n > 1 { self.frame as f32 / (n - 1) as f32 } else { 0. };
        let delays = self.preview.as_ref().map(|p| p.delays.clone()).unwrap_or_default();
        let native = logic::native_fps(&delays);
        let manual = self.fps_manual;
        let rate_text = match (manual, native) {
            (Some(f), _) => trf!("{f} 帧/秒（手动）", "{f} fps (manual)"),
            (None, Some(f)) => {
                let ms = delays.get(self.frame).copied().unwrap_or(0);
                trf!("{f:.1} 帧/秒 · 这一帧 {ms} ms（动画自己的）", "{f:.1} fps · this frame {ms} ms (the animation's own)")
            }
            (None, None) => tr!("引擎没有给出帧时长：拖动滑块手动定帧率", "The engine gives no frame durations: drag the slider to set a rate").to_owned(),
        };
        let fps = manual.or(native.map(|f| f.round() as u32)).unwrap_or(1);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px(px(10.))
            .py(px(6.))
            .child(button("play", if self.settings.playing { tr!("暂停", "Pause") } else { tr!("播放", "Play") }, false, true).on_click(cx.listener(
                |this, _, _, cx| {
                    this.settings.playing = !this.settings.playing;
                    this.last_tick = std::time::Instant::now();
                    cx.notify();
                },
            )))
            .child(muted(tr!("帧", "Frame")))
            .child(slider(self, SliderKind::Frame, frame_frac, 220., cx))
            .child(muted(format!("{} / {n}", self.frame + 1)))
            .child(
                chip("rate-native", tr!("原速", "Native"), manual.is_none())
                    .tooltip(tip(tr!("按动画自己的帧时长播放（引擎给的每帧时长）", "Play at the animation's own frame durations (from the engine)").to_owned()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.fps_manual = None;
                        cx.notify();
                    })),
            )
            .child(
                chip("rate-manual", tr!("手动", "Manual"), manual.is_some())
                    .tooltip(tip(
                        tr!("自己定帧率（拖动滑块）；换一组回到原速", "Set the rate yourself (drag the slider); another group goes back to native").to_owned()
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.fps_manual = Some(fps.clamp(1, 60));
                        cx.notify();
                    })),
            )
            .child(slider(self, SliderKind::Fps, (fps.clamp(1, 60) - 1) as f32 / 59., 120., cx))
            .child(button("anim-step-prev", "-1f", false, true).on_click(cx.listener(|this, _, _, cx| {
                this.settings.playing = false;
                let n = this.preview.as_ref().map_or(1, |p| p.images.len().max(1));
                this.frame = (this.frame + n - 1) % n;
                if let Some(clock) = &mut this.anim {
                    clock.playing = false;
                    clock.frame = this.frame;
                    clock.hidden = false;
                }
                cx.notify();
            })))
            .child(button("anim-step-next", "+1f", false, true).on_click(cx.listener(|this, _, _, cx| {
                this.settings.playing = false;
                let n = this.preview.as_ref().map_or(1, |p| p.images.len().max(1));
                this.frame = (this.frame + 1) % n;
                if let Some(clock) = &mut this.anim {
                    clock.playing = false;
                    clock.frame = this.frame;
                    clock.hidden = false;
                }
                cx.notify();
            })))
            .child(chip("anim-loop", tr!("循环", "Loop"), self.settings.anim_loop).on_click(cx.listener(|this, _, _, cx| {
                this.settings.anim_loop = !this.settings.anim_loop;
                if let Some(clock) = &mut this.anim {
                    clock.loop_all = this.settings.anim_loop;
                }
                cx.notify();
            })))
            .child(muted(rate_text))
    }

    fn scene_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let time = self.scene.as_ref().map_or(0., |s| s.time);
        let speed = self.scene.as_ref().map_or(1., |s| s.speed);
        let wait = self.scene.as_ref().and_then(|s| s.wait.clone());
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px(px(10.))
            .py(px(6.))
            .child(button("scene-play", if self.settings.playing { tr!("暂停", "Pause") } else { tr!("播放", "Play") }, false, true).on_click(cx.listener(
                |this, _, _, cx| {
                    this.settings.playing = !this.settings.playing;
                    this.last_tick = std::time::Instant::now();
                    cx.notify()
                },
            )))
            .child(button("scene-back", "−1 s", false, true).on_click(cx.listener(|this, _, _, cx| {
                if let Some(s) = &mut this.scene {
                    s.seek(s.time - 1.)
                }
                cx.notify()
            })))
            .child(muted(format!("{time:.2} s")))
            .child(button("scene-forward", "+1 s", false, true).on_click(cx.listener(|this, _, _, cx| {
                if let Some(s) = &mut this.scene {
                    s.seek(s.time + 1.)
                }
                cx.notify()
            })))
            .child(button("scene-reset", tr!("重置", "Reset"), false, true).on_click(cx.listener(|this, _, _, cx| {
                if let Some(s) = &mut this.scene {
                    s.restart()
                }
                this.preview_err = None;
                this.last_tick = std::time::Instant::now();
                cx.notify()
            })))
            .child(button("scene-random", tr!("重新随机", "Randomize"), false, true).on_click(cx.listener(|this, _, _, cx| {
                if let Some(s) = &mut this.scene {
                    s.reroll()
                }
                this.preview_err = None;
                cx.notify()
            })))
            .child(button("scene-speed", format!("{speed}×"), false, true).on_click(cx.listener(|this, _, _, cx| {
                if let Some(s) = &mut this.scene {
                    s.speed = if s.speed == 1. {
                        0.5
                    } else if s.speed == 0.5 {
                        2.
                    } else {
                        1.
                    }
                }
                cx.notify()
            })))
            .children(wait.into_iter().map(|w| {
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(crate::scrollbar::area_with("scene-dialogue", &self.scene_dialogue_scroll).max_h(px(96.)).text_sm().child(w.label))
                    .child(div().flex().flex_wrap().gap_2().children(w.choices.into_iter().enumerate().map(|(index, label)| {
                        button(("scene-choice", index), &label, false, true).on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(scene) = &mut this.scene {
                                scene.advance(index as u32);
                            }
                            this.scene_dialogue_scroll = ScrollHandle::new();
                            this.last_tick = std::time::Instant::now();
                            cx.notify();
                        }))
                    })))
            }))
    }

    /// 流式视频舞台与紧凑播放控制栏（复用 `VideoState` 的无缝循环与 GPU 短循环缓存）。
    fn video_stage(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(v) = &self.video else { return div().into_any_element() };
        let playing = v.playing();
        let pos = v.seconds();
        let total = v.total();
        let frac = if total > 0.0 { (pos / total).clamp(0.0, 1.0) as f32 } else { 0.0 };
        let speed = v.speed;
        let muted_audio = v.muted;
        let vol = if muted_audio { 0.0 } else { v.volume };
        let has_audio = v.player.as_ref().is_some_and(|p| p.info.has_audio) || v.music.is_some();
        let time_s = format!("{} / {}", crate::preview::clock(pos, false), if total > 0.0 { crate::preview::clock(total, false) } else { "—".to_owned() });
        let (dw, dh) = v.display_size();
        let dim_s = if dw > 0 && dh > 0 { format!("{dw}×{dh}") } else { String::new() };
        let bar_cell = v.bar.clone();
        let vol_cell = v.vol_bar.clone();
        let img = v.image.clone();
        let err = v.open_error.clone();

        let scrubber = div()
            .id("viewer-v-seek")
            .relative()
            .flex_1()
            .min_w(px(120.))
            .h(px(18.))
            .flex()
            .items_center()
            .cursor_pointer()
            .child(bounds_probe(bar_cell))
            .child(div().w_full().h(px(5.)).rounded(px(3.)).bg(rgb(control())).child(div().h_full().w(relative(frac)).rounded(px(3.)).bg(rgb(accent()))))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if let Some(v) = &mut this.video {
                        let b = v.bar.get();
                        let w = f32::from(b.size.width);
                        if w > 0.0 {
                            let f = ((f32::from(ev.position.x - b.origin.x)) / w).clamp(0.0, 1.0);
                            v.seek(f64::from(f) * v.total());
                        }
                    }
                    this.drag = Some(Drag::VideoSeek);
                    cx.notify();
                }),
            );

        let mut bar = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px(px(10.))
            .py(px(6.))
            .bg(rgb(panel()))
            .border_b_1()
            .border_color(rgb(border()))
            .child(button("v-play", if playing { tr!("暂停", "Pause") } else { tr!("播放", "Play") }, playing, true).on_click(cx.listener(|this, _, _, cx| {
                if let Some(v) = &mut this.video {
                    let on = !v.playing();
                    v.set_playing(on);
                    this.settings.playing = on;
                }
                cx.notify();
            })))
            .child(button("v-stop", tr!("停止", "Stop"), false, true).on_click(cx.listener(|this, _, _, cx| {
                if let Some(v) = &mut this.video {
                    v.set_playing(false);
                    v.seek(0.0);
                }
                cx.notify();
            })))
            .child(button("v-step", "+1f", false, true).on_click(cx.listener(|this, _, _, cx| {
                if let Some(v) = &mut this.video {
                    v.step_forward(cx);
                }
                cx.notify();
            })))
            .child(scrubber)
            .child(div().flex_none().font_family(MONO_FONT).text_size(px(11.5)).text_color(rgb(secondary())).child(time_s));

        if !dim_s.is_empty() {
            bar = bar.child(muted(dim_s));
        }

        for (si, sp) in [0.5f64, 1.0, 1.5, 2.0].into_iter().enumerate() {
            let active = (speed - sp).abs() < 0.05;
            bar = bar.child(chip(("v-sp", si), format!("{sp}×"), active).on_click(cx.listener(move |this, _, _, cx| {
                if let Some(v) = &mut this.video {
                    v.set_speed(sp);
                }
                cx.notify();
            })));
        }

        if has_audio {
            bar = bar
                .child(chip("v-mute", if muted_audio { tr!("静音", "Muted") } else { tr!("声音", "Audio") }, !muted_audio).on_click(cx.listener(
                    |this, _, _, cx| {
                        if let Some(v) = &mut this.video {
                            v.toggle_mute();
                        }
                        cx.notify();
                    },
                )))
                .child(
                    div()
                        .id("viewer-v-vol")
                        .relative()
                        .w(px(64.))
                        .h(px(18.))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .child(bounds_probe(vol_cell))
                        .child(
                            div()
                                .w_full()
                                .h(px(4.))
                                .rounded(px(2.))
                                .bg(rgb(control()))
                                .child(div().h_full().w(relative(vol)).rounded(px(2.)).bg(rgb(accent()))),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if let Some(v) = &mut this.video {
                                    let b = v.vol_bar.get();
                                    let w = f32::from(b.size.width);
                                    if w > 0.0 {
                                        let f = ((f32::from(ev.position.x - b.origin.x)) / w).clamp(0.0, 1.0);
                                        v.set_volume(f);
                                    }
                                }
                                this.drag = Some(Drag::VideoVol);
                                cx.notify();
                            }),
                        ),
                );
        }

        bar = bar.child(chip("v-loop", tr!("循环", "Loop"), self.settings.anim_loop).on_click(cx.listener(|this, _, _, cx| {
            this.settings.anim_loop = !this.settings.anim_loop;
            if let Some(v) = &mut this.video
                && let Some(pl) = &v.player
            {
                pl.set_looping(this.settings.anim_loop);
            }
            cx.notify();
        })));

        let stage_inner: AnyElement = match (img, err) {
            (_, Some(e)) => {
                div().size_full().flex().items_center().justify_center().p(px(20.)).text_size(px(13.)).text_color(rgb(danger())).child(e).into_any_element()
            }
            (Some(frame), None) => {
                let mut pic = gpui::img(frame).size_full().object_fit(ObjectFit::Contain);
                if dw > 0 && dh > 0 {
                    pic = pic.max_w(px(dw as f32)).max_h(px(dh as f32));
                }
                div().size_full().flex().items_center().justify_center().child(pic).into_any_element()
            }
            (None, None) => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(13.))
                .text_color(rgb(secondary()))
                .child(tr!("正在解码影片…", "Decoding video…"))
                .into_any_element(),
        };

        div()
            .flex_1()
            .min_w(px(240.))
            .h_full()
            .flex()
            .flex_col()
            .child(bar)
            .child(div().flex_1().min_h_0().p(px(8.)).child(div().size_full().rounded(px(6.)).bg(rgb(stage())).overflow_hidden().child(stage_inner)))
            .into_any_element()
    }

    fn stage(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let frames = self.preview.as_ref().map_or(0, |p| p.images.len());
        let layered = self.layered.as_ref().map(|(l, s)| (s.picture(&[]), s.overlay(&l.layers)));
        let hidden = self.anim.as_ref().is_some_and(|c| c.hidden);
        let base = if hidden { None } else { self.preview.as_ref().and_then(|p| p.images.get(self.frame.min(p.images.len().saturating_sub(1))).cloned()) };
        let (image, overlay) = match layered {
            Some((pic, o)) => (pic.or(base), Some(o)),
            None => (base, None),
        };
        let size = self.preview.as_ref().map_or((0., 0.), |p| (p.size.0 as f32, p.size.1 as f32));
        let bg = match self.settings.background.as_str() {
            BG_CHECKER => StageBg::Checker,
            BG_SOLID => StageBg::Solid(logic::color_u32(self.settings.solid_rgb())),
            k => match &self.bg {
                Some((key, img, _)) if key == k => StageBg::Image(img.clone()),
                _ => StageBg::Checker,
            },
        };
        let paint = StagePaint {
            image: image.clone(),
            size,
            view: self.view,
            bg,
            border: border(),
            single: overlay.as_ref().and_then(|o| o.single.clone()),
            marquee: overlay.as_ref().and_then(|o| o.frame),
        };
        let b = self.stage_bounds.get();
        let stage_size = (f32::from(b.size.width), f32::from(b.size.height));
        let scale = logic::view_rect(&self.view, stage_size, size).1;
        let cell = self.stage_bounds.clone();
        let dragging_pan = matches!(self.drag, Some(Drag::Pan { .. }));
        let message = match (&image, &self.preview_err) {
            (_, Some(e)) => Some(e.clone()),
            (None, None) if self.variant.is_some() => Some(tr!("合成中…", "Composing…").to_owned()),
            (None, None) => Some(tr!("选一张图", "Pick a picture").to_owned()),
            _ => None,
        };
        let stage = div()
            .id("stage")
            .flex_1()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .rounded(px(6.))
            .bg(rgb(stage()))
            .cursor(if dragging_pan { CursorStyle::ClosedHand } else { CursorStyle::OpenHand })
            .child(
                canvas(
                    move |b, window, _| {
                        cell.set(b);
                        crate::touch::no_pan(window, b);
                    },
                    move |b, (), window, _| paint.paint(b, window),
                )
                .absolute()
                .size_full(),
            )
            .when_some(message, |s, m| {
                s.child(div().absolute().size_full().flex().items_center().justify_center().p(px(20.)).text_size(px(13.)).text_color(rgb(secondary())).child(m))
            })
            .when(self.motion_loading, |s| {
                s.child(
                    div()
                        .absolute()
                        .bottom(px(8.))
                        .left(px(8.))
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .bg(rgba(0x000000bb))
                        .text_color(rgb(0xffffff))
                        .text_size(px(11.5))
                        .child(tr!("正在准备动画…", "Preparing animation…")),
                )
            })
            .when(image.is_some(), |s| {
                s.child(
                    div()
                        .absolute()
                        .top(px(8.))
                        .right(px(8.))
                        .px(px(8.))
                        .py(px(2.))
                        .rounded(px(10.))
                        .bg(rgba(0x00000099))
                        .text_color(rgb(0xffffff))
                        .text_size(px(11.5))
                        .child(format!("{:.0}%", scale * 100.)),
                )
            })
            .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| this.on_wheel(ev, cx)))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.drag.is_none() {
                    let before = this.pointer;
                    this.track_pointer(ev.position);
                    if this.pointer != before {
                        cx.notify();
                    }
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus);
                    if ev.click_count >= 2 {
                        this.view.toggle_fit_actual();
                        this.drag = None;
                    } else {
                        this.drag = Some(Drag::Pan { last: ev.position });
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let ready = matches!(this.phase, Phase::Ready) && this.gallery.is_some() && this.export.is_none();
                    let current_name = this.variant.as_ref().and_then(|v| this.variants.iter().find(|x| &x.0 == v)).map(|x| x.1.clone());
                    let model = crate::menu::registry::build_viewer_stage_menu(
                        this.settings.trim,
                        ready && this.variant.is_some(),
                        ready && !this.visible.is_empty(),
                        current_name,
                    );
                    this.open_context_menu("viewer-stage-menu", crate::menu::MenuAnchor::Cursor(ev.position), model, cx);
                }),
            );
        div()
            .flex_1()
            .min_w(px(240.))
            .h_full()
            .flex()
            .flex_col()
            .when(frames > 1, |s| s.child(self.anim_controls(frames, cx)))
            .when(self.scene.is_some(), |s| s.child(self.scene_controls(cx)))
            .child(div().flex_1().min_h_0().flex().p(px(8.)).child(stage))
    }

    /// 生成当前图像的属性列表（使用共享属性面板 [`crate::props`]）。
    fn props(&self) -> (String, Vec<Prop>) {
        let p = |label: &str, value: String| Prop { label: Some(label.to_owned()), value, hint: None, warn: false };
        let ph = |label: &str, value: String, hint: String| Prop { label: Some(label.to_owned()), value, hint: Some(hint), warn: false };
        let info = self.info().cloned();
        let size = self.preview.as_ref().map(|p| p.size);
        let frames = self.preview.as_ref().map_or(0, |p| p.images.len());
        let b = self.stage_bounds.get();
        let scale = size.map(|s| logic::view_rect(&self.view, (f32::from(b.size.width), f32::from(b.size.height)), (s.0 as f32, s.1 as f32)).1);
        let mut out = Vec::new();
        if let Some(i) = &info {
            if !i.group.is_empty() {
                out.push(p(tr!("分组", "Group"), i.group.clone()));
            }
            if !i.kind.is_empty() {
                out.push(p(tr!("种类", "Kind"), i.kind.clone()));
            }
            if i.canvas != (0, 0) {
                out.push(p(tr!("画布", "Canvas"), trf!("{} × {} 像素", "{} × {} px", i.canvas.0, i.canvas.1)));
            }
        }
        if let Some((w, h)) = size {
            let label = if self.settings.trim { tr!("裁边后", "Trimmed") } else { tr!("显示的图", "Shown") };
            out.push(p(label, trf!("{w} × {h} 像素", "{w} × {h} px")));
        }
        if let Some(s) = scale {
            out.push(p(tr!("缩放", "Zoom"), format!("{:.0}%", s * 100.)));
        }
        if frames > 1 {
            let delays = self.preview.as_ref().map(|p| p.delays.clone()).unwrap_or_default();
            let timing = logic::native_fps(&delays)
                .map_or_else(|| tr!("引擎没有给出帧时长", "no frame durations from the engine").to_owned(), |f| trf!("{f:.1} 帧/秒", "{f:.1} fps"));
            out.push(ph(
                tr!("帧", "Frames"),
                format!("{frames} · {timing}"),
                tr!(
                    "帧率、每帧时长都按引擎给的（动作文件、动画数据里写的）",
                    "The rate and frame durations are the engine's (from the motion / animation data)"
                )
                .to_owned(),
            ));
        }
        if let Some(v) = &self.video {
            let (dw, dh) = v.display_size();
            if dw > 0 && dh > 0 {
                out.push(p(tr!("视频分辨率", "Video size"), format!("{dw}×{dh}")));
            }
            if let Some(pl) = &v.player {
                if pl.info.fps > 0.0 {
                    out.push(p(tr!("帧率", "Frame rate"), format!("{:.2} fps", pl.info.fps)));
                }
                if pl.info.seconds > 0.0 {
                    out.push(p(tr!("时长", "Duration"), format!("{:.2} s", pl.info.seconds)));
                }
                if let Some(det) = &pl.info.detail {
                    if !det.container.is_empty() {
                        out.push(p(tr!("封装", "Container"), det.container.clone()));
                    }
                    if !det.video_codec.is_empty() {
                        out.push(p(tr!("视频编码", "Video codec"), det.video_codec.clone()));
                    }
                    if !det.audio_codec.is_empty() {
                        out.push(p(tr!("音频编码", "Audio codec"), format!("{} · {} Hz", det.audio_codec, det.audio_rate)));
                    }
                }
            }
        }
        if let Some(i) = &info
            && self.video.is_none()
        {
            out.push(p(tr!("图层", "Layers"), i.layers.len().to_string()));
        }
        if let Some((x, y)) = self.pointer {
            let colour = self.pixel_at((x, y)).map_or_else(String::new, |c| format!(" · #{:02X}{:02X}{:02X}{:02X}", c[0], c[1], c[2], c[3]));
            out.push(ph(
                tr!("鼠标处", "Pointer"),
                format!("{x}, {y}{colour}"),
                tr!(
                    "画布上的像素坐标与当前显示画面的精确 RGBA 颜色（含图层显隐与单层模式）",
                    "Canvas pixel coordinates and exact RGBA colour of what is currently shown (including layer toggles and single-layer mode)"
                )
                .to_owned(),
            ));
        }
        let problem =
            info.as_ref().and_then(|i| i.problem.clone()).or_else(|| self.item_key().zip(self.variant.clone()).and_then(|(i, v)| self.problem(&i, &v)));
        if let Some(pr) = problem {
            out.push(Prop::warn(pr));
        }
        let line = info.as_ref().map_or_else(String::new, |i| i.kind.clone());
        (line, out)
    }

    /// 右侧信息栏：上方为可折叠属性区，下方为分层图的图层面板或非分层图的组件列表。
    fn info_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.info_folded() {
            let st = crate::theme::studio();
            let weak = cx.entity().downgrade();
            let rail_label = if self.layered.is_some() { tr!("图层", "Layers") } else { tr!("信息", "Info") };
            return vnab_studio::render_dock_collapsed_rail(
                "viewer-info-show",
                rail_label,
                tr!(r"展开右侧面板（Ctrl+\）", r"Open right panel (Ctrl+\)"),
                st,
                move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.toggle_info_fold();
                        cx.notify();
                    });
                },
            );
        }
        let label = self.variant.as_ref().and_then(|v| self.variants.iter().find(|x| &x.0 == v)).map(|x| x.1.clone()).unwrap_or_default();
        let (line, props) = self.props();
        let folded = self.settings.props_folded;
        let weak_props = cx.entity().downgrade();
        let props_el = crate::props::panel(
            "viewer-props",
            line,
            &props,
            folded,
            &self.props,
            None,
            cx.listener(|this, _, _, cx| {
                this.settings.props_folded = !this.settings.props_folded;
                cx.notify();
            }),
            |_, _| {},
            Some(Box::new(move |pos, _, cx| {
                let _ = weak_props.update(cx, |this, cx| this.open_props_menu(pos, cx));
            })),
        );
        let top = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .p(px(10.))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(accent_text()))
                            .child(if label.is_empty() { "—".to_owned() } else { label }),
                    )
                    .child(
                        div()
                            .id("viewer-info-hide")
                            .flex_none()
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(px(3.))
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(rgb(secondary()))
                            .hover(|s| s.bg(rgba(hover())).text_color(rgb(text())))
                            .child("»")
                            .tooltip(tip(tr!(r"收起右侧面板（Ctrl+\）", r"Hide right panel (Ctrl+\)").to_owned()))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_info_fold();
                                cx.notify();
                            })),
                    ),
            )
            .child(props_el);
        let top = if folded { top } else { top.h(px(self.settings.props_h)).overflow_hidden() };
        // 属性区与图层区之间的分隔条：拖拽调节高度。
        let split = div()
            .id("props-split")
            .relative()
            .flex_none()
            .h(px(5.))
            .cursor(CursorStyle::ResizeUpDown)
            .flex()
            .items_center()
            .hover(|s| s.bg(rgba(hover())))
            .child(crate::touch::no_pan_overlay())
            .child(div().w_full().h(px(1.)).bg(rgb(border())))
            .tooltip(tip(tr!("拖动调整属性区和图层的分界", "Drag to move the border between the properties and the layers").to_owned()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    this.drag = Some(Drag::Props { start_y: f32::from(ev.position.y), start_h: this.settings.props_h });
                    cx.stop_propagation();
                    cx.notify();
                }),
            );
        let lower: AnyElement = if self.layered.is_some() { crate::preview::layers::layer_panel(self, window, cx) } else { self.parts_list(cx) };
        div()
            .w(px(self.settings.info_w))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(panel()))
            .child(top)
            .when(!folded, |d| d.child(split))
            .child(div().flex_1().min_h_0().flex().flex_col().child(lower))
            .into_any_element()
    }

    /// 非分层图像的组成部件列表（自底向上排列），显示引擎提供的标签并在悬停时给出全称。
    fn parts_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let layers = self.info().map(|i| i.layers.clone()).unwrap_or_default();
        let mut list =
            crate::scrollbar::area_with("viewer-parts", &self.parts_scroll).flex().flex_col().gap_1().flex_1().min_h_0().pr(px(crate::scrollbar::GUTTER));
        for (k, l) in layers.iter().enumerate() {
            let mut lines = Vec::new();
            if l.offset != (0, 0) {
                lines.push(trf!("X {} 像素  Y {} 像素", "X {} px  Y {} px", l.offset.0, l.offset.1));
            }
            if l.size != (0, 0) {
                lines.push(trf!("W {} 像素  H {} 像素", "W {} px  H {} px", l.size.0, l.size.1));
            }
            let shown = if l.label.is_empty() { l.name.clone() } else { l.label.clone() };
            let mut hover = l.name.clone();
            if !l.source.is_empty() {
                hover.push('\n');
                hover.push_str(&l.source);
            }
            if !l.note.is_empty() {
                let n = &l.note;
                hover.push('\n');
                hover.push_str(n);
            }
            list =
                list.child(
                    div()
                        .id(("part", k))
                        .flex_none()
                        .flex()
                        .flex_col()
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(px(5.))
                        .bg(rgb(control()))
                        .child(div().flex().gap_2().child(div().text_size(px(11.)).text_color(rgb(accent_text())).child((k + 1).to_string())).child(
                            div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().font_family(MONO_FONT).text_size(px(12.)).child(shown),
                        ))
                        .when(!lines.is_empty(), |s| s.child(muted(lines.join(" · "))))
                        .when(!l.source.is_empty(), |s| s.child(muted(l.source.clone())))
                        .tooltip(tip(hover)),
                );
        }
        let has_layers = !layers.is_empty();
        let names = layers.iter().map(|l| l.name.clone()).collect::<Vec<_>>().join("\n");
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_2()
            .p(px(10.))
            .child(caption(tr!("组成（自下而上）", "Parts (bottom to top)")))
            .when(!has_layers, |s| s.child(muted(tr!("引擎没有提供组成的信息", "The engine gives no part details"))))
            .child(list)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(button("copy-layers", tr!("复制名字", "Copy names"), false, has_layers).on_click(cx.listener(move |this, _, _, cx| {
                        if !names.is_empty() {
                            cx.write_to_clipboard(ClipboardItem::new_string(names.clone()));
                            this.status = tr!("名字已复制到剪贴板", "Names copied to the clipboard").into();
                            cx.notify();
                        }
                    })))
                    .child(
                        button("bottom-bg", tr!("设为背景", "Set as background"), false, has_layers)
                            .tooltip(tip(tr!("把最底下的一部分当作预览背景", "Use the bottom part as the preview background").to_owned()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.bottom_as_background(cx);
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }

    /// 背景选择弹窗：每行显示缩略图、名称与尺寸，长名称省略并在悬停显示全名，高亮当前项，支持滚动与实时筛选。
    fn bg_popup(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let key = self.settings.background.clone();
        let q = self.bg_query.clone();
        let row = |id: ElementId, full: String, label: String, hint_in: String, on: bool, cx: &mut Context<Self>| {
            let thumb: AnyElement = match self.bg_thumbs.get(&full) {
                Some(Ok((img, _))) => img_el(img.clone()).into_any_element(),
                Some(Err(_)) => div().text_size(px(11.)).text_color(rgb(warning())).child("!").into_any_element(),
                None if full.starts_with(BG_GAME) || full.starts_with(BG_CUSTOM) => {
                    div().text_size(px(11.)).text_color(rgb(tertiary())).child("…").into_any_element()
                }
                None => div().into_any_element(),
            };
            let size = match self.bg_thumbs.get(&full) {
                Some(Ok((_, (w, h)))) => format!("{w}×{h}"),
                Some(Err(e)) => vnab_core::text::truncate(e, 24),
                None => String::new(),
            };
            let hint_text = match self.bg_thumbs.get(&full) {
                Some(Ok((_, (w, h)))) => format!("{hint_in}\n{w} × {h}"),
                Some(Err(e)) => format!("{hint_in}\n{e}"),
                None => hint_in,
            };
            div()
                .id(id)
                .flex_none()
                .w_full()
                .h(px(40.))
                .flex()
                .items_center()
                .gap_2()
                .px(px(6.))
                .pr(px(crate::scrollbar::GUTTER))
                .rounded(px(4.))
                .cursor_pointer()
                .text_size(px(12.5))
                .when(on, |s| s.bg(rgb(selected())).text_color(rgb(on_accent())))
                .when(!on, |s| s.hover(|s| s.bg(rgba(hover()))))
                .child(
                    div()
                        .flex_none()
                        .w(px(52.))
                        .h(px(32.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .overflow_hidden()
                        .rounded(px(3.))
                        .bg(rgb(control()))
                        .child(thumb),
                )
                .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(label))
                .child(div().flex_none().text_size(px(11.)).text_color(rgb(if on { on_accent_muted() } else { secondary() })).child(size))
                .tooltip(tip(hint_text))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_background(full.clone(), cx);
                    this.popup = None;
                    cx.notify();
                }))
        };
        let mut list = crate::scrollbar::area_with("bg-list", &self.bg_scroll).flex().flex_col().gap(px(1.)).max_h(px(440.));
        for (i, (k, label)) in [(BG_CHECKER, tr!("棋盘格", "Checkerboard")), (BG_SOLID, tr!("纯色", "Solid colour"))].into_iter().enumerate() {
            list = list.child(row(("bg-basic", i).into(), k.to_owned(), label.to_owned(), label.to_owned(), key == k, cx));
        }
        let games: Vec<&(String, String)> = self.backgrounds.iter().filter(|(k, l)| logic::matches(&q, l, k, &[])).collect();
        list = list.child(div().flex_none().pt(px(6.)).px(px(4.)).child(caption(trf!("游戏背景（{} 张）", "Game backgrounds ({})", self.backgrounds.len()))));
        if self.backgrounds.is_empty() {
            list = list.child(div().flex_none().px(px(8.)).child(muted(tr!("这个游戏没有列出背景图", "This game lists no backgrounds"))));
        }
        for (i, (k, label)) in games.iter().take(BG_LIST_MAX).enumerate() {
            let full = format!("{BG_GAME}{k}");
            let on = key == full;
            list = list.child(row(("bg-game", i).into(), full, label.clone(), label.clone(), on, cx));
        }
        if games.len() > BG_LIST_MAX {
            list = list.child(div().flex_none().px(px(8.)).child(muted(trf!("还有 {} 张，输入筛选", "{} more, type to filter", games.len() - BG_LIST_MAX))));
        }
        list = list.child(div().flex_none().pt(px(6.)).px(px(4.)).child(caption(tr!("自定义背景", "Custom backgrounds"))));
        let customs: Vec<&std::path::PathBuf> = self.custom.iter().filter(|p| logic::matches(&q, &p.to_string_lossy(), "", &[])).collect();
        for (i, p) in customs.iter().take(BG_LIST_MAX).enumerate() {
            let full = format!("{BG_CUSTOM}{}", p.display());
            let on = key == full;
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            list = list.child(row(("bg-custom", i).into(), full, name, p.display().to_string(), on, cx));
        }
        let body = div()
            .w(px(380.))
            .flex()
            .flex_col()
            .gap_2()
            .p(px(8.))
            .child(div().flex_none().child(self.bg_filter.clone()))
            .child(list)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .child(button("bg-import", tr!("导入图片…", "Import images…"), false, true).on_click(cx.listener(|this, _, _, cx| this.import_images(cx))))
                    .child(
                        button("bg-folder", tr!("导入文件夹…", "Import folder…"), false, true).on_click(cx.listener(|this, _, _, cx| this.import_folder(cx))),
                    )
                    .child(button("bg-clear", tr!("清空自定义", "Clear custom"), false, !self.custom.is_empty()).on_click(cx.listener(|this, _, _, cx| {
                        this.clear_custom();
                        cx.notify();
                    }))),
            )
            .child(muted(tr!(
                "支持 PNG、BMP、JPEG、GIF、WebP、TGA、TIFF、ICO、DDS、QOI、EXR、HDR、PSD、KTX、AVIF/HEIF 等全部常见图片格式",
                "Supports PNG, BMP, JPEG, GIF, WebP, TGA, TIFF, ICO, DDS, QOI, EXR, HDR, PSD, KTX, AVIF/HEIF and more"
            )))
            .into_any_element();
        crate::menu::popup_scrim(
            "bg-popup-scrim",
            "bg-popup",
            crate::menu::MenuAnchor::Below(self.bg_button.get()),
            Corner::TopLeft,
            body,
            |this: &mut Viewer, _, _| this.popup = None,
            None,
            None,
            cx,
        )
    }

    fn colour_popup(&self, cx: &mut Context<Self>) -> impl IntoElement {
        const SWATCHES: [u32; 16] = [
            0x000000, 0x202020, 0x282830, 0x404040, 0x808080, 0xc0c0c0, 0xe8e8e8, 0xffffff, 0x1e3a5f, 0x3a6ea5, 0x2e7d32, 0x8bc34a, 0x7b1fa2, 0xc2185b,
            0xd84315, 0xffc107,
        ];
        let c = self.settings.solid_rgb();
        let mut swatches = div().flex().flex_wrap().gap_1();
        for (i, s) in SWATCHES.iter().copied().enumerate() {
            let rgb3 = [(s >> 16) as u8, (s >> 8) as u8, s as u8];
            let on = rgb3 == c;
            swatches = swatches.child(
                div()
                    .id(("swatch", i))
                    .size(px(24.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .bg(rgb(s))
                    .border_2()
                    .border_color(rgb(if on { accent() } else { border() }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_solid(rgb3, cx);
                        cx.notify();
                    })),
            );
        }
        let channel = |name: &'static str, kind: SliderKind, v: u8, cx: &mut Context<Self>| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(14.)).text_size(px(12.)).child(name))
                .child(slider(self, kind, f32::from(v) / 255., 190., cx))
                .child(muted(v.to_string()))
        };
        let body = div()
            .w(px(272.))
            .flex()
            .flex_col()
            .gap_2()
            .p(px(10.))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.finish_drag() {
                        cx.notify();
                    }
                }),
            )
            .child(swatches)
            .child(channel("R", SliderKind::Red, c[0], cx))
            .child(channel("G", SliderKind::Green, c[1], cx))
            .child(channel("B", SliderKind::Blue, c[2], cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().size(px(26.)).rounded(px(5.)).border_1().border_color(rgb(border())).bg(rgb(logic::color_u32(c))))
                    .child(div().flex_1().min_w_0().child(self.hex.clone())),
            )
            .child(muted(tr!("#rrggbb 或 r, g, b", "#rrggbb or r, g, b")))
            .into_any_element();
        crate::menu::popup_scrim(
            "colour-popup-scrim",
            "colour-popup",
            crate::menu::MenuAnchor::Below(self.colour_button.get()),
            Corner::TopLeft,
            body,
            |this: &mut Viewer, _, _| this.popup = None,
            Some(Box::new(Self::on_mouse_move)),
            Some(Box::new(|this: &mut Viewer, _, _, cx| {
                if this.finish_drag() {
                    cx.notify();
                }
            })),
            cx,
        )
    }
}

fn img_el(image: Arc<RenderImage>) -> impl IntoElement {
    img(ImageSource::Render(image)).size_full().object_fit(ObjectFit::Contain)
}

enum StageBg {
    Checker,
    Solid(u32),
    Image(Arc<RenderImage>),
}

/// 预览舞台画布的全部绘制数据：投影、背景、主体图像（或独显单层）、轮廓线与选中图层虚线框。
struct StagePaint {
    image: Option<Arc<RenderImage>>,
    size: (f32, f32),
    view: logic::View,
    bg: StageBg,
    border: u32,
    /// 图层面板“仅看此层”模式下的单层图像及其画布矩形。
    single: Option<(Arc<RenderImage>, [f32; 4])>,
    /// 当前选中图层在画布上的包围框。
    marquee: Option<[f32; 4]>,
}

impl StagePaint {
    fn paint(self, bounds: Bounds<Pixels>, window: &mut Window) {
        let Some(image) = self.image else { return };
        let stage = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        let ((x, y, w, h), s) = logic::view_rect(&self.view, stage, self.size);
        let ox = f32::from(bounds.origin.x);
        let oy = f32::from(bounds.origin.y);
        let r = Bounds::new(point(px(ox + x), px(oy + y)), size(px(w), px(h)));
        // 画布坐标 → 屏幕坐标。
        let at = |[cx, cy, cw, ch]: [f32; 4]| Bounds::new(point(px(ox + x + cx * s), px(oy + y + cy * s)), size(px(cw * s), px(ch * s)));
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            window.paint_shadows(
                r,
                Corners::default(),
                &[BoxShadow { color: hsla(0., 0., 0., 0.45), offset: point(px(0.), px(4.)), blur_radius: px(14.), spread_radius: px(1.) }],
            );
            match self.bg {
                StageBg::Checker => paint_checker(window, r, false),
                StageBg::Solid(c) => window.paint_quad(fill(r, rgb(c))),
                StageBg::Image(bg) => {
                    let _ = window.paint_image(r, Corners::default(), bg, 0, false);
                }
            }
            match self.single {
                Some((one, place)) => {
                    let _ = window.paint_image(at(place), Corners::default(), one, 0, false);
                }
                None => {
                    let _ = window.paint_image(r, Corners::default(), image, 0, false);
                }
            }
            window.paint_quad(outline(r, rgb(self.border), BorderStyle::Solid));
            if let Some(m) = self.marquee {
                crate::preview::layers::paint_marquee(at(m), window);
            }
        });
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::touch::begin_frame(window);
        if self.title_dirty {
            self.title_dirty = false;
            window.set_window_title(&super::window_title(&self.name));
        }
        if self.refocus {
            self.refocus = false;
            window.focus(&self.focus);
        }
        let body: AnyElement = match &self.phase {
            Phase::Loading => self.loading_view().into_any_element(),
            Phase::Failed(e) => Self::center_message(tr!("没能打开立绘查看器", "Could not open the character viewer").to_owned(), e.clone()).into_any_element(),
            Phase::Ready if self.all_cats.iter().all(|c| c.items.is_empty()) => Self::center_message(
                tr!("没有可以显示的图", "Nothing to show").to_owned(),
                tr!("引擎未列出立绘、CG 或其他图像", "The engine lists no sprites, CG, or other images").to_owned(),
            )
            .into_any_element(),
            // 所有页签始终保留顶栏切换；空页签说明本页用途及无内容原因。
            Phase::Ready if self.cats.iter().all(|c| c.items.is_empty()) => {
                let (title, note) = self.empty_page_note();
                div().flex_1().min_h_0().flex().flex_col().child(self.page_tabs(cx)).child(Self::center_message(title, note)).into_any_element()
            }
            Phase::Ready => {
                let [groups_folded, thumbs_folded] = self.folded();
                let info_folded = self.info_folded();
                let mut main_row = div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.groups_panel(cx))
                    .when(!groups_folded, |d| d.child(handle(PanelKind::Groups, cx)))
                    .child(self.thumbs_panel(cx))
                    .when(!thumbs_folded, |d| d.child(handle(PanelKind::Thumbs, cx)));
                if self.live2d.is_some() {
                    main_row = main_row.child(div().flex_1().min_w(px(240.)).h_full().child(crate::preview::live2d::view(self, window, cx)));
                } else {
                    let center: AnyElement = if self.video.is_some() { self.video_stage(cx) } else { self.stage(cx).into_any_element() };
                    main_row = main_row.child(center).when(!info_folded, |d| d.child(handle(PanelKind::Info, cx))).child(self.info_panel(window, cx));
                }
                div().flex_1().min_h_0().flex().flex_col().child(self.page_tabs(cx)).children(self.motion_buttons(cx)).child(main_row).into_any_element()
            }
        };
        let mut root = div()
            .id("viewer")
            .key_context("Viewer")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::on_capture_key_down))
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.finish_drag() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.finish_drag() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.popup.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(background()))
            .text_color(rgb(text()))
            .font_family(UI_FONT)
            .text_size(px(13.))
            .child(self.top_bar(cx))
            .child(body)
            .child(self.status_bar(cx));
        match &self.popup {
            Some(Popup::Background) => root = root.child(self.bg_popup(cx)),
            Some(Popup::Colour) => root = root.child(self.colour_popup(cx)),
            Some(Popup::Menu(state)) => {
                root = root.child(crate::menu::render_menu(
                    "viewer-menu-scrim",
                    state,
                    |this: &mut Viewer, _, _| this.popup = None,
                    |this: &mut Viewer, idx, cx| {
                        if let Some(Popup::Menu(st)) = &mut this.popup
                            && st.highlighted != Some(idx)
                        {
                            st.highlighted = Some(idx);
                            cx.notify();
                        }
                    },
                    |this: &mut Viewer, act, window, cx| this.menu_action(act, window, cx),
                    cx,
                ));
            }
            None => {}
        }
        root
    }
}
