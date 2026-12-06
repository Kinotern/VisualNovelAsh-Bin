//! 图像、分层图、音频、视频与字体预览共用的右侧 Studio 检视面板状态与辅助渲染。

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::Arc;

use gpui::{prelude::*, *};
use vnab_core::browse::{Body, Frame};
use vnab_core::inspect::InspectReport;
use vnab_studio::{ChannelStats, ChannelView, ExtraNote, MarkerJumpFn};

use super::{Drag, Preview, render_image, tip};
use crate::app::Browser;
use crate::input::{InputEvent, TextInput};
use crate::theme::*;

/// 单份预览的 Studio 工作区状态（通道隔离、面板页签、元数据搜索与区块折叠）。
pub struct StudioState {
    pub channel: ChannelView,
    /// 通道隔离视图的 GPU 纹理缓存 `(帧键, 通道, 纹理)`。
    pub channel_tex: Option<(u64, ChannelView, Arc<RenderImage>)>,
    /// 惰性计算的 O(N) 通道直方图与统计信息缓存 `(帧键, 统计)`。
    pub stats_cache: RefCell<Option<(u64, ChannelStats)>>,
    /// 图像面板上组页签（`0 = 通道`，`1 = 直方图`，`2 = 调色板`）。
    pub img_top_tab: usize,
    /// 图像面板下组页签（`0 = 属性`，`1 = 元数据 / 区块`）。
    pub img_bot_tab: usize,
    /// 分层图面板上组页签（`0 = 图层`，`1 = 通道`）。
    pub layer_top_tab: usize,
    /// 分层图面板下组页签（`0 = 属性`，`1 = 元数据`，`2 = 直方图`）。
    pub layer_bot_tab: usize,
    /// 音频面板页签（`0 = 属性`，`1 = 元数据`，`2 = 音轨与标记`）。
    pub audio_tab: usize,
    /// 视频面板页签（`0 = 流与章节`，`1 = 属性`，`2 = 元数据`）。
    pub video_tab: usize,
    pub top_collapsed: bool,
    pub bot_collapsed: bool,
    pub collapsed_sections: HashSet<String>,
    pub meta_filter: Entity<TextInput>,
    pub meta_query: String,
    pub top_scroll: ScrollHandle,
    pub bot_scroll: ScrollHandle,
    pub font_dock_scroll: ScrollHandle,
    pub pe_dock_scroll: ScrollHandle,
    _sub: Subscription,
}

impl StudioState {
    #[must_use]
    pub fn new(cx: &mut Context<Browser>) -> Self {
        let meta_filter = cx.new(|cx| TextInput::new(tr!("筛选元数据…", "Filter metadata…"), cx).compact());
        let sub = cx.subscribe(&meta_filter, |this: &mut Browser, inp, ev: &InputEvent, cx| match ev {
            InputEvent::Changed(t) => {
                if let Some(p) = &mut this.preview {
                    p.studio.meta_query = t.trim().to_owned();
                }
                cx.notify();
            }
            InputEvent::Dismissed => {
                let clear = this.preview.as_mut().and_then(|p| {
                    if !p.studio.meta_query.is_empty() {
                        p.studio.meta_query.clear();
                        Some(p.studio.meta_filter.clone())
                    } else {
                        None
                    }
                });
                if let Some(input) = clear {
                    input.update(cx, |i, cx| i.set_text(String::new(), cx));
                }
                cx.notify();
            }
            InputEvent::Submitted(_) => {}
            InputEvent::ContextMenu(pos) => this.open_text_input_menu(inp.clone(), *pos, cx),
        });
        Self {
            channel: ChannelView::Rgba,
            channel_tex: None,
            stats_cache: RefCell::new(None),
            img_top_tab: 0,
            img_bot_tab: 1,
            layer_top_tab: 0,
            layer_bot_tab: 0,
            audio_tab: 1,
            video_tab: 0,
            top_collapsed: false,
            bot_collapsed: false,
            collapsed_sections: HashSet::new(),
            meta_filter,
            meta_query: String::new(),
            top_scroll: ScrollHandle::new(),
            bot_scroll: ScrollHandle::new(),
            font_dock_scroll: ScrollHandle::new(),
            pe_dock_scroll: ScrollHandle::new(),
            _sub: sub,
        }
    }

    pub fn refresh_language(&mut self, cx: &mut App) {
        self.meta_filter.update(cx, |t, cx| t.set_placeholder(tr!("筛选元数据…", "Filter metadata…"), cx));
    }

    pub fn release(mut self, cx: &mut App) {
        if let Some((_, _, tex)) = self.channel_tex.take() {
            cx.drop_image(tex, None);
        }
    }
}

/// 获取当前显示图像/动画/分层画布的稳定缓存键与活跃 [`Frame`]。
#[must_use]
pub fn active_frame_and_key(p: &Preview) -> Option<(u64, &Frame)> {
    match (&p.layers, &p.content.body) {
        (Some(s), Body::Layered(l)) => {
            if s.only
                && let Some(idx) = s.selected
                && let Some((_, f)) = s.singles.get(&idx)
            {
                let k = 0x8000_0000_0000_0000u64 | ((idx as u64) << 32) | (s.round & 0xFFFF_FFFF);
                return Some((k, f.as_ref()));
            }
            if let Some((_, f)) = &s.composite {
                let k = 0x4000_0000_0000_0000u64 | s.round;
                return Some((k, f.as_ref()));
            }
            Some((0x2000_0000_0000_0000u64, &l.composite))
        }
        _ => {
            let frames = p.content.body.frames().or_else(|| p.content.merged.as_deref().and_then(|m| m.body.frames()))?;
            let frame = frames.get(p.clock.frame)?;
            Some((p.clock.frame as u64, frame))
        }
    }
}

/// 计算或复用当前活跃帧的 [`ChannelStats`] 缓存。
#[must_use]
pub fn active_stats(p: &Preview) -> Option<ChannelStats> {
    let (key, frame) = active_frame_and_key(p)?;
    if let Some((k, st)) = p.studio.stats_cache.borrow().as_ref()
        && *k == key
    {
        return Some(st.clone());
    }
    let st = ChannelStats::from_frame(frame);
    *p.studio.stats_cache.borrow_mut() = Some((key, st.clone()));
    Some(st)
}

/// 当 `channel != Rgba` 且当前帧或通道发生变化时，重建通道隔离 GPU 纹理。
pub fn sync_channel_texture(p: &mut Preview, cx: &mut App) {
    let ch = p.studio.channel;
    if ch == ChannelView::Rgba {
        if let Some((_, _, old)) = p.studio.channel_tex.take() {
            cx.drop_image(old, None);
        }
        return;
    }
    let Some((key, frame)) = active_frame_and_key(p) else { return };
    if p.studio.channel_tex.as_ref().is_some_and(|(k, c, _)| *k == key && *c == ch) {
        return;
    }
    if let Ok(filtered) = vnab_studio::apply_channel_filter(frame, ch)
        && let Ok(tex) = render_image(&filtered)
        && let Some((_, _, old)) = p.studio.channel_tex.replace((key, ch, tex))
    {
        cx.drop_image(old, None);
    }
}

/// 切换当前预览的活跃 [`ChannelView`] 并同步更新过滤后的 GPU 纹理。
pub fn set_channel(this: &mut Browser, ch: ChannelView, cx: &mut Context<Browser>) {
    if let Some(p) = &mut this.preview {
        p.studio.channel = ch;
        sync_channel_texture(p, cx);
    }
    cx.notify();
}

/// 将 `Content::notes` 转换为 [`ExtraNote`] 列表，供 `vnab_studio::render_inspect_report` 展示。
#[must_use]
pub fn extra_notes(notes: &[String]) -> Vec<ExtraNote> {
    notes
        .iter()
        .map(|n| {
            let (label, value, detail) = vnab_core::browse::split_prop(n);
            ExtraNote { label: label.map(str::to_owned), value: value.to_owned(), detail: detail.map(str::to_owned) }
        })
        .collect()
}

/// 收集当前预览激活的元数据报告分区 ID，供 Studio 面板“全部展开 / 全部折叠”右键操作使用。
pub fn set_all_sections_collapsed(this: &mut Browser, collapsed: bool) {
    let Some(p) = &mut this.preview else { return };
    if !collapsed {
        p.studio.collapsed_sections.clear();
        return;
    }
    let mut ids: Vec<String> = Vec::new();
    let mut collect = |rep: Option<&InspectReport>| {
        if let Some(r) = rep {
            ids.extend(r.sections.iter().map(|s| s.id.clone()));
        }
    };
    collect(p.content.inspect.as_deref());
    collect(p.video.as_ref().and_then(|v| v.probe_inspect.as_ref()));
    collect(p.font.as_ref().and_then(|f| f.inspect.as_ref()));
    collect(p.pe.as_ref().and_then(|pv| pv.inspect.as_ref()));
    if !p.content.notes.is_empty() {
        ids.push("engine_notes".to_owned());
    }
    p.studio.collapsed_sections.extend(ids);
}

fn format_meta_clipboard(report: Option<&InspectReport>, extras: &[ExtraNote]) -> String {
    let mut out = String::new();
    if let Some(r) = report {
        for s in &r.sections {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&format!("[{}]\n", s.title));
            for row in &s.rows {
                out.push_str(&format!("{}: {}\n", row.key, row.value));
            }
        }
    }
    if !extras.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        for n in extras {
            match &n.label {
                Some(l) => out.push_str(&format!("{l}: {}\n", n.value)),
                None => out.push_str(&format!("{}\n", n.value)),
            }
        }
    }
    out.trim_end().to_owned()
}

/// 渲染可筛选、可滚动的通用元数据检视面板（`InspectReport` + 可选 `Content::notes`）。
pub fn render_meta_panel(
    this: &Browser, report: Option<&InspectReport>, notes: &[String], scroll: &ScrollHandle, scroll_id: &'static str, on_jump: Option<MarkerJumpFn>,
    cx: &mut Context<Browser>,
) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    let st = crate::theme::studio();
    let extras = extra_notes(notes);
    let has_sections = report.is_some_and(|r| !r.sections.is_empty()) || !extras.is_empty();
    let all_text = format_meta_clipboard(report, &extras);
    let weak = cx.entity().downgrade();
    let body = vnab_studio::render_inspect_report(
        report,
        &extras,
        &p.studio.meta_query,
        &p.studio.collapsed_sections,
        st,
        move |sec_id, _, cx| {
            let _ = weak.update(cx, |this, cx| {
                if let Some(p) = &mut this.preview
                    && !p.studio.collapsed_sections.remove(&sec_id)
                {
                    p.studio.collapsed_sections.insert(sec_id);
                }
                cx.notify();
            });
        },
        on_jump,
    );
    let search_bar = div()
        .flex_none()
        .w_full()
        .px(px(6.))
        .py(px(5.))
        .border_b_1()
        .border_color(rgb(border()))
        .flex()
        .items_center()
        .child(div().flex_1().min_w_0().child(p.studio.meta_filter.clone()));
    let scroll_box = crate::scrollbar::area_with(scroll_id, scroll)
        .flex_1()
        .min_h_0()
        .w_full()
        .pr(px(crate::scrollbar::GUTTER))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let model = crate::menu::registry::build_studio_dock_menu(has_sections, all_text.clone());
                this.open_context_menu("studio-dock-menu", crate::menu::MenuAnchor::Cursor(ev.position), model, cx);
            }),
        )
        .child(body);
    div().size_full().flex().flex_col().child(search_bar).child(scroll_box).into_any_element()
}

/// 右侧 Studio 面板左缘的宽度拖拽分隔条。
pub fn dock_resize_handle(width: f32, cx: &mut Context<Browser>) -> AnyElement {
    div()
        .id("studio-dock-resize")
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
                    this.settings.studio_dock_w = super::layers::PANEL_W.2;
                    this.save_settings();
                } else if let Some(p) = &mut this.preview {
                    p.drag = Some(Drag::StudioDock { x0: f32::from(ev.position.x), w0: width });
                }
                cx.notify();
            }),
        )
        .into_any_element()
}

/// 用于收起 Studio 面板的紧凑 `»` 按钮。
pub fn dock_hide_button(cx: &mut Context<Browser>) -> AnyElement {
    div()
        .id("studio-dock-hide")
        .flex_none()
        .px(px(5.))
        .py(px(1.))
        .rounded(px(3.))
        .cursor_pointer()
        .text_size(px(11.5))
        .text_color(rgb(secondary()))
        .hover(|s| s.bg(rgba(hover())).text_color(rgb(text())))
        .child("»")
        .tooltip(tip(tr!("收起检视面板", "Hide the inspector dock")))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|this, _, _, cx| {
            this.settings.studio_dock = false;
            this.save_settings();
            cx.notify();
        }))
        .into_any_element()
}

/// Studio 面板收起后贴靠右缘的重新展开竖条。
pub fn dock_collapsed_rail(label: &'static str, cx: &mut Context<Browser>) -> AnyElement {
    let st = crate::theme::studio();
    let weak = cx.entity().downgrade();
    vnab_studio::render_dock_collapsed_rail("studio-dock-show", label, tr!("展开检视面板", "Open the inspector dock"), st, move |_, _, cx| {
        let _ = weak.update(cx, |this, cx| {
            this.settings.studio_dock = true;
            this.save_settings();
            cx.notify();
        });
    })
}
