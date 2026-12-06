//! 类 Photoshop 通道、64 档直方图与索引调色板面板。

use gpui::{
    AnyElement, App, Bounds, ContentMask, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, StatefulInteractiveElement, Styled, Window,
    canvas, div, fill, point, prelude::FluentBuilder as _, px, rgb, rgba, size,
};
use vnab_core::browse::Frame;

use crate::theme::{StudioTheme, studio_tip};

/// 当前激活的通道隔离视图（对应 Photoshop 的通道面板）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChannelView {
    #[default]
    Rgba,
    Red,
    Green,
    Blue,
    Alpha,
}

impl ChannelView {
    pub const ALL: [Self; 5] = [Self::Rgba, Self::Red, Self::Green, Self::Blue, Self::Alpha];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Rgba => "RGB",
            Self::Red => tr!("红 (R)", "Red (R)"),
            Self::Green => tr!("绿 (G)", "Green (G)"),
            Self::Blue => tr!("蓝 (B)", "Blue (B)"),
            Self::Alpha => "Alpha (A)",
        }
    }

    #[must_use]
    pub const fn short(self) -> &'static str {
        match self {
            Self::Rgba => "RGB",
            Self::Red => "R",
            Self::Green => "G",
            Self::Blue => "B",
            Self::Alpha => "A",
        }
    }

    #[must_use]
    pub const fn swatch_rgb(self) -> u32 {
        match self {
            Self::Rgba => 0x8b5cf6,
            Self::Red => 0xef4444,
            Self::Green => 0x22c55e,
            Self::Blue => 0x3b82f6,
            Self::Alpha => 0xd4d4d8,
        }
    }
}

/// 单次 O(N) 遍历 [`Frame`] 算出的各通道 64 档直方图与汇总统计。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelStats {
    pub bins_r: [u32; 64],
    pub bins_g: [u32; 64],
    pub bins_b: [u32; 64],
    pub bins_luma: [u32; 64],
    pub bins_a: [u32; 64],
    pub pixels: u64,
    pub mean_rgb: [u8; 3],
    pub mean_luma: u8,
    pub min_alpha: u8,
    pub max_alpha: u8,
    pub opaque_pixels: u64,
    pub transparent_pixels: u64,
    pub has_alpha: bool,
}

impl Default for ChannelStats {
    fn default() -> Self {
        Self {
            bins_r: [0; 64],
            bins_g: [0; 64],
            bins_b: [0; 64],
            bins_luma: [0; 64],
            bins_a: [0; 64],
            pixels: 0,
            mean_rgb: [0; 3],
            mean_luma: 0,
            min_alpha: 255,
            max_alpha: 255,
            opaque_pixels: 0,
            transparent_pixels: 0,
            has_alpha: false,
        }
    }
}

impl ChannelStats {
    /// 在 O(N) 时间内计算 `frame` 的各通道统计值与 64 档直方图。
    #[must_use]
    pub fn from_frame(frame: &Frame) -> Self {
        let mut st = Self { has_alpha: matches!(frame.channels, 2 | 4), ..Self::default() };
        let ch = usize::from(frame.channels);
        if !(1..=4).contains(&ch) || frame.width == 0 || frame.height == 0 {
            return st;
        }
        let Some(expected) = (frame.width as usize).checked_mul(frame.height as usize).and_then(|p| p.checked_mul(ch)) else {
            return st;
        };
        if frame.pixels.len() != expected {
            return st;
        }
        let (mut sum_r, mut sum_g, mut sum_b, mut sum_y) = (0u64, 0u64, 0u64, 0u64);
        let mut min_a = 255u8;
        let mut max_a = 0u8;
        let mut opaque = 0u64;
        let mut transparent = 0u64;
        let mut count = 0u64;

        for px in frame.pixels.chunks_exact(ch) {
            let (r, g, b, a) = match px {
                [r, g, b, a] => (*r, *g, *b, *a),
                [r, g, b] => (*r, *g, *b, 255),
                [v, a] => (*v, *v, *v, *a),
                [v] => (*v, *v, *v, 255),
                _ => continue,
            };
            // 按 ITU-R BT.709 整数近似计算亮度 Y。
            let y = ((54 * u32::from(r) + 183 * u32::from(g) + 19 * u32::from(b)) >> 8) as u8;
            st.bins_r[usize::from(r >> 2)] += 1;
            st.bins_g[usize::from(g >> 2)] += 1;
            st.bins_b[usize::from(b >> 2)] += 1;
            st.bins_luma[usize::from(y >> 2)] += 1;
            st.bins_a[usize::from(a >> 2)] += 1;
            sum_r += u64::from(r);
            sum_g += u64::from(g);
            sum_b += u64::from(b);
            sum_y += u64::from(y);
            min_a = min_a.min(a);
            max_a = max_a.max(a);
            if a == 255 {
                opaque += 1;
            } else if a == 0 {
                transparent += 1;
            }
            count += 1;
        }
        st.pixels = count;
        if let Some(mr) = sum_r.checked_div(count) {
            let mg = sum_g.checked_div(count).unwrap_or(0);
            let mb = sum_b.checked_div(count).unwrap_or(0);
            let my = sum_y.checked_div(count).unwrap_or(0);
            st.mean_rgb = [mr as u8, mg as u8, mb as u8];
            st.mean_luma = my as u8;
            st.min_alpha = min_a;
            st.max_alpha = max_a;
            st.opaque_pixels = opaque;
            st.transparent_pixels = transparent;
        }
        st
    }
}

/// 按所选 [`ChannelView`] 生成隔离后的可显示 RGBA [`Frame`]。
/// 单通道模式（`Red`/`Green`/`Blue`/`Alpha`）仿照 Photoshop 输出不透明灰度 `[v, v, v, 255]`。
pub fn apply_channel_filter(frame: &Frame, view: ChannelView) -> anyhow::Result<Frame> {
    let mut rgba = frame.to_rgba()?;
    match view {
        ChannelView::Rgba => {}
        ChannelView::Red => {
            for p in rgba.as_chunks_mut::<4>().0 {
                let v = p[0];
                *p = [v, v, v, 255];
            }
        }
        ChannelView::Green => {
            for p in rgba.as_chunks_mut::<4>().0 {
                let v = p[1];
                *p = [v, v, v, 255];
            }
        }
        ChannelView::Blue => {
            for p in rgba.as_chunks_mut::<4>().0 {
                let v = p[2];
                *p = [v, v, v, 255];
            }
        }
        ChannelView::Alpha => {
            for p in rgba.as_chunks_mut::<4>().0 {
                let v = p[3];
                *p = [v, v, v, 255];
            }
        }
    }
    Ok(Frame { width: frame.width, height: frame.height, channels: 4, pixels: rgba, delay_ms: frame.delay_ms })
}

/// 渲染类 Photoshop 通道列表（RGB 复合通道及 R / G / B / Alpha 单通道行）。
#[must_use]
pub fn render_channels_panel(
    active: ChannelView, has_alpha: bool, stats: Option<&ChannelStats>, theme: StudioTheme,
    on_select: impl Fn(ChannelView, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let mut list = div().w_full().flex().flex_col().gap(px(2.)).p(px(6.));
    for (idx, ch) in ChannelView::ALL.into_iter().enumerate() {
        let selected = active == ch;
        let dim = ch == ChannelView::Alpha && !has_alpha;
        let cb = on_select.clone();
        let metric = stats.map(|st| match ch {
            ChannelView::Rgba => format!("Y {}", st.mean_luma),
            ChannelView::Red => format!("μ {}", st.mean_rgb[0]),
            ChannelView::Green => format!("μ {}", st.mean_rgb[1]),
            ChannelView::Blue => format!("μ {}", st.mean_rgb[2]),
            ChannelView::Alpha => format!("{}..{}", st.min_alpha, st.max_alpha),
        });
        let swatch = if ch == ChannelView::Rgba {
            div()
                .flex_none()
                .w(px(18.))
                .h(px(14.))
                .rounded(px(2.))
                .overflow_hidden()
                .border_1()
                .border_color(rgb(theme.border))
                .flex()
                .child(div().flex_1().h_full().bg(rgb(0xef4444)))
                .child(div().flex_1().h_full().bg(rgb(0x22c55e)))
                .child(div().flex_1().h_full().bg(rgb(0x3b82f6)))
        } else {
            div().flex_none().w(px(18.)).h(px(14.)).rounded(px(2.)).border_1().border_color(rgb(theme.border)).bg(rgb(ch.swatch_rgb()))
        };
        let row = div()
            .id(("studio-ch", idx))
            .w_full()
            .h(px(26.))
            .px(px(7.))
            .rounded(px(4.))
            .flex()
            .items_center()
            .gap(px(7.))
            .cursor_pointer()
            .bg(if selected { rgb(theme.accent) } else { rgb(theme.panel) })
            .border_1()
            .border_color(if selected { rgb(theme.accent) } else { rgba(0) })
            .hover(move |s| if selected { s } else { s.bg(rgba(theme.hover)) })
            .child(
                div()
                    .flex_none()
                    .w(px(14.))
                    .text_size(px(11.))
                    .text_color(rgb(if selected { theme.on_accent } else { theme.subtle }))
                    .child(if selected || active == ChannelView::Rgba { "●" } else { "○" }),
            )
            .child(swatch)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(12.))
                    .font_weight(if selected { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                    .text_color(rgb(if selected {
                        theme.on_accent
                    } else if dim {
                        theme.subtle
                    } else {
                        theme.text
                    }))
                    .child(ch.label()),
            )
            .when_some(metric, |d, m| {
                d.child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .font_family(theme.mono_font)
                        .text_size(px(10.5))
                        .text_color(rgb(if selected { theme.on_accent } else { theme.muted }))
                        .child(m),
                )
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| cb(ch, window, cx));
        list = list.child(row);
    }

    if let Some(st) = stats
        && st.pixels > 0
    {
        let opaque_pct = st.opaque_pixels as f64 * 100.0 / st.pixels as f64;
        let trans_pct = st.transparent_pixels as f64 * 100.0 / st.pixels as f64;
        list = list.child(
            div()
                .mt(px(4.))
                .pt(px(5.))
                .px(px(4.))
                .border_t_1()
                .border_color(rgb(theme.border))
                .flex()
                .flex_col()
                .gap(px(2.))
                .font_family(theme.mono_font)
                .text_size(px(10.5))
                .text_color(rgb(theme.muted))
                .child(trf!("不透明 {opaque_pct:.1}% · 全透 {trans_pct:.1}%", "Opaque {opaque_pct:.1}% · Clear {trans_pct:.1}%"))
                .child(format!("RGB μ ({}, {}, {}) · A [{}..{}]", st.mean_rgb[0], st.mean_rgb[1], st.mean_rgb[2], st.min_alpha, st.max_alpha)),
        );
    }
    list.into_any_element()
}

/// 针对 `stats` 与当前 [`ChannelView`] 渲染类 Adobe 64 档直方图。
#[must_use]
pub fn render_histogram(stats: &ChannelStats, active: ChannelView, theme: StudioTheme) -> AnyElement {
    let stats_c = stats.clone();
    let plot = canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let bw = f32::from(bounds.size.width);
            let bh = f32::from(bounds.size.height);
            if bw <= 4.0 || bh <= 4.0 || stats_c.pixels == 0 {
                return;
            }
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                window.paint_quad(fill(bounds, rgb(theme.ruler_bg)).corner_radii(px(4.)));
                // 绘制四等分淡色竖向网格线。
                for q in 1..4 {
                    let gx = ox + bw * (q as f32 / 4.0);
                    window.paint_quad(fill(Bounds::new(point(px(gx), px(oy)), size(px(1.0), px(bh))), rgba(StudioTheme::with_alpha(theme.border, 0x80))));
                }

                let series: Vec<(&[u32; 64], u32)> = match active {
                    ChannelView::Rgba => vec![
                        (&stats_c.bins_r, 0xef444466),
                        (&stats_c.bins_g, 0x22c55e66),
                        (&stats_c.bins_b, 0x3b82f666),
                        (&stats_c.bins_luma, StudioTheme::with_alpha(theme.text, 0x88)),
                    ],
                    ChannelView::Red => vec![(&stats_c.bins_r, 0xef4444cc)],
                    ChannelView::Green => vec![(&stats_c.bins_g, 0x22c55ecc)],
                    ChannelView::Blue => vec![(&stats_c.bins_b, 0x3b82f6cc)],
                    ChannelView::Alpha => vec![(&stats_c.bins_a, StudioTheme::with_alpha(theme.text, 0xcc))],
                };
                // 按所有绘制序列的峰值桶归一化，并经 sqrt 曲线压缩提升可读性。
                let peak = series.iter().flat_map(|(bins, _)| bins.iter().copied()).max().unwrap_or(1).max(1) as f32;
                let col_w = bw / 64.0;
                for (bins, color) in series {
                    for (i, &v) in bins.iter().enumerate() {
                        if v == 0 {
                            continue;
                        }
                        let norm = (v as f32 / peak).powf(0.65).clamp(0.0, 1.0);
                        let h = (norm * (bh - 4.0)).max(1.0);
                        let x = ox + i as f32 * col_w;
                        window.paint_quad(fill(Bounds::new(point(px(x), px(oy + bh - h)), size(px(col_w.max(1.0)), px(h))), rgba(color)));
                    }
                }
            });
        },
    )
    .w_full()
    .h(px(92.));

    let summary = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .font_family(theme.mono_font)
        .text_size(px(10.))
        .text_color(rgb(theme.muted))
        .child(format!("{} · {} px", active.label(), vnab_core::log::count(stats.pixels as usize)))
        .child(format!("μY {} · RGB {},{},{}", stats.mean_luma, stats.mean_rgb[0], stats.mean_rgb[1], stats.mean_rgb[2]));

    div().w_full().flex().flex_col().gap(px(6.)).p(px(8.)).child(plot).child(summary).into_any_element()
}

/// 渲染索引色 / 16 位 RGBA 调色板色块网格，悬停提示十六进制色值与 Alpha。
#[must_use]
pub fn render_palette_grid(palette: &[[u8; 4]], theme: StudioTheme) -> AnyElement {
    let mut grid = div().w_full().flex().flex_wrap().gap(px(2.));
    for (idx, &[r, g, b, a]) in palette.iter().enumerate() {
        let rgba_u32 = (u32::from(r) << 24) | (u32::from(g) << 16) | (u32::from(b) << 8) | u32::from(a);
        let tip_s = format!("#{idx} · #{r:02X}{g:02X}{b:02X} · RGBA({r}, {g}, {b}, {a})");
        let tile = div()
            .id(("studio-pal", idx))
            .flex_none()
            .size(px(16.))
            .rounded(px(2.))
            .border_1()
            .border_color(rgb(theme.border))
            .bg(rgb(theme.ruler_bg))
            .overflow_hidden()
            .child(div().size_full().bg(rgba(rgba_u32)))
            .tooltip(studio_tip(tip_s, theme));
        grid = grid.child(tile);
    }
    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .text_size(px(11.))
        .text_color(rgb(theme.muted))
        .child(tr!("调色板", "Palette"))
        .child(div().font_family(theme.mono_font).child(trf!("{} 色", "{} colors", palette.len())));

    div().w_full().flex().flex_col().gap(px(6.)).p(px(8.)).child(header).child(grid).into_any_element()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn channel_stats_and_filter_work_on_rgba_and_gray() {
        let frame = Frame {
            width: 2,
            height: 2,
            channels: 4,
            pixels: vec![
                255, 0, 0, 255, // 不透明红
                0, 255, 0, 128, // 半透明绿
                0, 0, 255, 0, // 全透明蓝
                128, 128, 128, 255, // 中灰
            ],
            delay_ms: 0,
        };
        let st = ChannelStats::from_frame(&frame);
        assert_eq!(st.pixels, 4);
        assert!(st.has_alpha);
        assert_eq!(st.min_alpha, 0);
        assert_eq!(st.max_alpha, 255);
        assert_eq!(st.opaque_pixels, 2);
        assert_eq!(st.transparent_pixels, 1);
        assert_eq!(st.bins_r[63], 1);
        assert_eq!(st.bins_g[63], 1);
        assert_eq!(st.bins_b[63], 1);
        assert_eq!(st.bins_a[0], 1);
        assert_eq!(st.bins_a[63], 2);

        let red = apply_channel_filter(&frame, ChannelView::Red).unwrap();
        assert_eq!(&red.pixels[0..4], &[255, 255, 255, 255]);
        assert_eq!(&red.pixels[4..8], &[0, 0, 0, 255]);
        let alpha = apply_channel_filter(&frame, ChannelView::Alpha).unwrap();
        assert_eq!(&alpha.pixels[4..8], &[128, 128, 128, 255]);
        assert_eq!(&alpha.pixels[8..12], &[0, 0, 0, 255]);
    }
}
