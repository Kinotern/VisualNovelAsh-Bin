//! 通用属性与二进制元数据/块检视面板：渲染任意 [`InspectReport`]
//! （警告横幅、可点击时间轴标记、可折叠分区、搜索过滤与详情悬停提示）。

use std::collections::HashSet;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Div, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString, StatefulInteractiveElement, Styled, Window,
    div, prelude::FluentBuilder as _, px, rgb, rgba,
};
use vnab_core::inspect::{InspectReport, MarkerKind, MetaRow, TimelineMarker};

use crate::dock::render_dock_section;
use crate::theme::{StudioTheme, studio_tip};

/// 点击时间轴标记行时的跳转回调（定位至 `start_sec`）。
pub type MarkerJumpFn = Rc<dyn Fn(f64, &mut Window, &mut App)>;

/// 合并显示在检视面板中的可选文件级附加属性行 `(label, value, detail)`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraNote {
    pub label: Option<String>,
    pub value: String,
    pub detail: Option<String>,
}

/// 判断单条 [`MetaRow`] 或所属 [`MetaSection`] 是否匹配小写查询字符串。
#[must_use]
pub fn row_matches(row: &MetaRow, section_title: &str, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    row.key.to_lowercase().contains(query_lower)
        || row.value.to_lowercase().contains(query_lower)
        || row.detail.as_deref().is_some_and(|d| d.to_lowercase().contains(query_lower))
        || section_title.to_lowercase().contains(query_lower)
}

/// 将秒数格式化为标记行时间文本（`m:ss.mmm`）。
#[must_use]
pub(crate) fn format_marker_time(secs: f64) -> String {
    let s = secs.max(0.0);
    let mins = (s / 60.0).floor() as u64;
    let rem = s - (mins as f64 * 60.0);
    format!("{mins}:{rem:06.3}")
}

/// 渲染可点击的时间轴标记列表（音频循环、Cue 标记、影片章节与标签）。
#[must_use]
pub fn render_markers_list(markers: &[TimelineMarker], theme: StudioTheme, on_jump: Option<MarkerJumpFn>) -> Div {
    let mut list = div().w_full().flex().flex_col().gap(px(2.)).p(px(6.));
    for (idx, m) in markers.iter().enumerate() {
        let (tag, color) = match m.kind {
            MarkerKind::Loop => (tr!("循环", "LOOP"), theme.success),
            MarkerKind::Cue => ("CUE", theme.warn),
            MarkerKind::Chapter => (tr!("章节", "CH"), theme.accent),
            MarkerKind::Label => (tr!("标记", "TAG"), theme.accent_text),
        };
        let time_s = match m.end_sec {
            Some(e) => format!("{} – {}", format_marker_time(m.start_sec), format_marker_time(e)),
            None => format_marker_time(m.start_sec),
        };
        let sample_s = match (m.start_sample, m.end_sample) {
            (Some(a), Some(b)) => Some(format!("{a}..{b} smp")),
            (Some(a), None) => Some(format!("@{a} smp")),
            _ => None,
        };
        let jump_sec = m.start_sec;
        let jump_cb = on_jump.clone();
        let mut row = div()
            .id(("studio-marker", idx))
            .w_full()
            .px(px(6.))
            .py(px(4.))
            .rounded(px(4.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .bg(rgb(theme.panel))
            .border_1()
            .border_color(rgb(theme.border))
            .hover(move |s| s.bg(rgba(theme.hover)))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(
                        div()
                            .flex_none()
                            .px(px(4.))
                            .py(px(0.5))
                            .rounded(px(3.))
                            .bg(rgba(StudioTheme::with_alpha(color, 0x2e)))
                            .text_size(px(9.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(color))
                            .child(tag),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(11.5))
                            .text_color(rgb(theme.text))
                            .child(m.label.clone()),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .font_family(theme.mono_font)
                    .text_size(px(10.))
                    .text_color(rgb(theme.muted))
                    .child(time_s)
                    .when_some(sample_s, |d, s| d.child(s)),
            );

        if let Some(cb) = jump_cb {
            row = row
                .cursor_pointer()
                .tooltip(studio_tip(trf!("点击跳转到 {:.3} s", "Click to seek to {:.3} s", jump_sec), theme))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| cb(jump_sec, window, cx));
        }
        list = list.child(row);
    }
    list
}

fn render_meta_rows(sec_idx: usize, rows: &[&MetaRow], theme: StudioTheme) -> Div {
    let mut box_el = div().w_full().flex().flex_col().gap(px(2.)).px(px(8.)).py(px(5.));
    for (r_idx, row) in rows.iter().enumerate() {
        let val_color = if row.warn { theme.warn } else { theme.text };
        let key_color = if row.warn { theme.warn } else { theme.muted };
        let mut line = div()
            .id(("studio-meta", sec_idx * 10_000 + r_idx))
            .w_full()
            .py(px(2.))
            .px(px(2.))
            .flex()
            .items_start()
            .gap(px(8.))
            .rounded(px(3.))
            .hover(move |s| s.bg(rgba(theme.hover)))
            .child(
                div()
                    .flex_none()
                    .w(gpui::relative(0.42))
                    .min_w(px(92.))
                    .max_w(px(138.))
                    .overflow_hidden()
                    .text_size(px(11.))
                    .text_color(rgb(key_color))
                    .child(row.key.clone()),
            )
            .child(
                div().flex_1().min_w_0().overflow_hidden().font_family(theme.mono_font).text_size(px(11.)).text_color(rgb(val_color)).child(row.value.clone()),
            );

        if row.warn {
            line = line.child(
                div()
                    .flex_none()
                    .px(px(3.5))
                    .rounded(px(3.))
                    .bg(rgba(StudioTheme::with_alpha(theme.warn, 0x2e)))
                    .text_size(px(9.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(theme.warn))
                    .child("!"),
            );
        }

        let tip_msg = match &row.detail {
            Some(d) if !d.is_empty() => Some(format!("{}: {}\n{d}", row.key, row.value)),
            _ if row.key.len() > 14 || row.value.len() > 36 => Some(format!("{}: {}", row.key, row.value)),
            _ => None,
        };
        if let Some(t) = tip_msg {
            if row.detail.is_some() {
                line = line.child(div().flex_none().text_size(px(10.)).text_color(rgb(theme.subtle)).child("ⓘ"));
            }
            line = line.tooltip(studio_tip(t, theme));
        }
        box_el = box_el.child(line);
    }
    box_el
}

/// 将完整 [`InspectReport`]（及可选文件级附加说明）渲染为可折叠的类 Adobe 子面板。
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn render_inspect_report(
    report: Option<&InspectReport>, extra_notes: &[ExtraNote], query: &str, collapsed: &HashSet<String>, theme: StudioTheme,
    on_toggle_section: impl Fn(String, &mut Window, &mut App) + Clone + 'static, on_jump_marker: Option<MarkerJumpFn>,
) -> AnyElement {
    let q = query.trim().to_lowercase();
    let mut col = div().w_full().flex().flex_col();
    let mut rendered_any = false;

    // 存在警告时在顶部渲染警告横幅。
    if let Some(rep) = report
        && !rep.warnings.is_empty()
    {
        let mut banner = div()
            .w_full()
            .p(px(7.))
            .bg(rgba(StudioTheme::with_alpha(theme.warn, 0x20)))
            .border_b_1()
            .border_color(rgb(theme.warn))
            .flex()
            .flex_col()
            .gap(px(2.));
        for w in &rep.warnings {
            banner = banner.child(div().text_size(px(11.)).text_color(rgb(theme.warn)).child(format!("⚠ {w}")));
        }
        col = col.child(banner);
        rendered_any = true;
    }

    // 可快速跳转的时间轴标记分区。
    if let Some(rep) = report
        && !rep.markers.is_empty()
    {
        let filtered: Vec<TimelineMarker> = rep.markers.iter().filter(|m| q.is_empty() || m.label.to_lowercase().contains(&q)).cloned().collect();
        if !filtered.is_empty() {
            let sec_id = "__markers__".to_owned();
            let is_col = collapsed.contains(&sec_id);
            let cb = on_toggle_section.clone();
            let toggle_id = sec_id.clone();
            let body = (!is_col).then(|| render_markers_list(&filtered, theme, on_jump_marker).into_any_element());
            col = col.child(render_dock_section(
                "studio-sec-markers",
                tr!("时间轴标记（循环 / Cue / 章节）", "Timeline Markers"),
                Some(SharedString::from(filtered.len().to_string())),
                is_col,
                theme,
                move |_, window, cx| cb(toggle_id.clone(), window, cx),
                body,
            ));
            rendered_any = true;
        }
    }

    // 文件级附加说明（如 `Content::notes`）。
    if !extra_notes.is_empty() {
        let note_rows: Vec<MetaRow> = extra_notes
            .iter()
            .map(|n| MetaRow {
                key: n.label.clone().unwrap_or_else(|| tr!("说明", "Note").to_owned()),
                value: n.value.clone(),
                detail: n.detail.clone(),
                warn: false,
            })
            .collect();
        let title = tr!("文件与封包属性", "File & Package Properties");
        let matched: Vec<&MetaRow> = note_rows.iter().filter(|r| row_matches(r, title, &q)).collect();
        if !matched.is_empty() {
            let sec_id = "__file_notes__".to_owned();
            let is_col = collapsed.contains(&sec_id);
            let cb = on_toggle_section.clone();
            let toggle_id = sec_id.clone();
            let body = (!is_col).then(|| render_meta_rows(0, &matched, theme).into_any_element());
            col = col.child(render_dock_section(
                "studio-sec-notes",
                title,
                Some(SharedString::from(matched.len().to_string())),
                is_col,
                theme,
                move |_, window, cx| cb(toggle_id.clone(), window, cx),
                body,
            ));
            rendered_any = true;
        }
    }

    // `InspectReport` 中的结构化元数据分区。
    if let Some(rep) = report {
        for (i, sec) in rep.sections.iter().enumerate() {
            let matched: Vec<&MetaRow> = sec.rows.iter().filter(|r| row_matches(r, &sec.title, &q)).collect();
            if matched.is_empty() {
                continue;
            }
            let is_col = collapsed.contains(&sec.id);
            let cb = on_toggle_section.clone();
            let toggle_id = sec.id.clone();
            let body = (!is_col).then(|| render_meta_rows(i + 1, &matched, theme).into_any_element());
            col = col.child(render_dock_section(
                ("studio-sec", i),
                sec.title.clone(),
                Some(SharedString::from(matched.len().to_string())),
                is_col,
                theme,
                move |_, window, cx| cb(toggle_id.clone(), window, cx),
                body,
            ));
            rendered_any = true;
        }
    }

    if !rendered_any {
        let msg = if q.is_empty() {
            tr!("暂无结构化元数据", "No structured metadata")
        } else {
            tr!("未匹配到相关字段", "No matching metadata fields")
        };
        col = col.child(div().p(px(12.)).text_size(px(11.5)).text_color(rgb(theme.subtle)).child(msg));
    }

    col.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_filter_matches_key_value_detail_and_section() {
        let row = MetaRow::with_detail("pHYs", "72 × 72 DPI", "pixels per meter");
        assert!(row_matches(&row, "PNG Chunks", ""));
        assert!(row_matches(&row, "PNG Chunks", "phys"));
        assert!(row_matches(&row, "PNG Chunks", "72"));
        assert!(row_matches(&row, "PNG Chunks", "meter"));
        assert!(row_matches(&row, "PNG Chunks", "chunks"));
        assert!(!row_matches(&row, "PNG Chunks", "exif"));
    }

    #[test]
    fn marker_time_formats_cleanly() {
        assert_eq!(format_marker_time(0.0), "0:00.000");
        assert_eq!(format_marker_time(65.25), "1:05.250");
        assert_eq!(format_marker_time(-1.0), "0:00.000");
    }
}
