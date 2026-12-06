//! 类 Photoshop 水平与垂直像素标尺（自适应刻度、实时光标指示）及引擎无关的
//! [`CanvasGuide`] 辅助叠加层绘制（原点准星、占位框、判定框、参考线）。

use gpui::{
    AnyElement, App, BorderStyle, Bounds, ContentMask, FontWeight, IntoElement, PathBuilder, Pixels, SharedString, Styled, TextRun, Window, canvas, div, fill,
    font, outline, point, px, rgb, rgba, size,
};
use vnab_core::inspect::{CanvasGuide, GuideKind};

use crate::theme::StudioTheme;

/// 水平标尺高度与垂直标尺宽度（逻辑 px）。
pub const RULER_SIZE: f32 = 20.0;

/// 按当前缩放比例（屏幕 px / 文档 px）计算自适应刻度步长 `(major_px, minor_px)`。
#[must_use]
pub(crate) fn tick_step(scale: f32) -> (i64, i64) {
    const MAJORS: [i64; 10] = [5, 10, 25, 50, 100, 250, 500, 1000, 2500, 5000];
    let s = if scale.is_finite() && scale > 1e-4 { scale } else { 1.0 };
    let major = MAJORS.iter().copied().find(|&m| m as f32 * s >= 56.0).unwrap_or(10_000);
    let minor = match major {
        5 => 1,
        10 => 2,
        25 => 5,
        50 => 10,
        _ => (major / 5).max(1),
    };
    (major, minor)
}

/// 描述标尺与相邻画布舞台对齐关系的几何参数。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RulerSpec {
    /// 文档像素 `0` 相对标尺起边（水平为左、垂直为上）的屏幕 px 偏移。
    pub doc_origin: f32,
    /// 当前缩放倍率（屏幕像素 / 文档像素）。
    pub scale: f32,
    /// 文档沿该轴向的像素长度（图像宽或高）。
    pub doc_len: f32,
    /// 当前悬停位置沿该轴向的文档像素坐标（未悬停时为 `None`）。
    pub cursor_doc: Option<f32>,
}

/// 根据舞台尺寸、缩放倍率、平移偏移、图像尺寸与悬停像素，计算水平与垂直 [`RulerSpec`]。
#[must_use]
pub fn specs_for_stage(stage_size: (f32, f32), img_size: (f32, f32), scale: f32, pan: (f32, f32), cursor_px: Option<(u32, u32)>) -> (RulerSpec, RulerSpec) {
    let w = img_size.0 * scale;
    let h = img_size.1 * scale;
    let ox = stage_size.0 * 0.5 + pan.0 - w * 0.5;
    let oy = stage_size.1 * 0.5 + pan.1 - h * 0.5;
    (
        RulerSpec { doc_origin: ox, scale, doc_len: img_size.0, cursor_doc: cursor_px.map(|(x, _)| x as f32 + 0.5) },
        RulerSpec { doc_origin: oy, scale, doc_len: img_size.1, cursor_doc: cursor_px.map(|(_, y)| y as f32 + 0.5) },
    )
}

/// 左上角 `20×20` px 标尺交汇格（显示单位 `px`）。
#[must_use]
pub fn render_ruler_corner(theme: StudioTheme) -> AnyElement {
    use gpui::ParentElement;
    div()
        .flex_none()
        .w(px(RULER_SIZE))
        .h(px(RULER_SIZE))
        .bg(rgb(theme.ruler_bg))
        .border_r_1()
        .border_b_1()
        .border_color(rgb(theme.border))
        .flex()
        .items_center()
        .justify_center()
        .font_family(theme.mono_font)
        .text_size(px(8.5))
        .text_color(rgb(theme.subtle))
        .child("px")
        .into_any_element()
}

/// 渲染类 Photoshop 水平像素标尺（画布上边缘）。
#[must_use]
pub fn render_h_ruler(spec: RulerSpec, theme: StudioTheme) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| {
            let bw = f32::from(bounds.size.width);
            let bh = f32::from(bounds.size.height);
            if bw <= 1.0 || bh <= 1.0 || spec.scale <= 1e-4 {
                return;
            }
            let (major, minor) = tick_step(spec.scale);
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                // 绘制背景与底边框。
                window.paint_quad(fill(bounds, rgb(theme.ruler_bg)));
                // 高亮当前文档覆盖区间。
                let d0 = (spec.doc_origin).clamp(0.0, bw);
                let d1 = (spec.doc_origin + spec.doc_len * spec.scale).clamp(0.0, bw);
                if d1 > d0 {
                    window
                        .paint_quad(fill(Bounds::new(point(px(ox + d0), px(oy)), size(px(d1 - d0), px(bh))), rgba(StudioTheme::with_alpha(theme.text, 0x0a))));
                }
                window.paint_quad(fill(Bounds::new(point(px(ox), px(oy + bh - 1.0)), size(px(bw), px(1.0))), rgb(theme.border)));

                let start_doc = ((-spec.doc_origin) / spec.scale).floor() as i64;
                let end_doc = ((bw - spec.doc_origin) / spec.scale).ceil() as i64;
                let first_tick = start_doc.div_euclid(minor) * minor;
                let mut t = first_tick;
                let mut count = 0usize;
                let run_font = font(theme.mono_font);
                while t <= end_doc && count < 1200 {
                    count += 1;
                    let sx = spec.doc_origin + t as f32 * spec.scale;
                    if sx >= -2.0 && sx <= bw + 2.0 {
                        let is_major = t.rem_euclid(major) == 0;
                        let is_mid = !is_major && major >= 10 && t.rem_euclid(major / 2) == 0;
                        let tick_h = if is_major {
                            bh * 0.55
                        } else if is_mid {
                            bh * 0.34
                        } else {
                            bh * 0.22
                        };
                        window.paint_quad(fill(
                            Bounds::new(point(px(ox + sx.round()), px(oy + bh - tick_h - 1.0)), size(px(1.0), px(tick_h))),
                            rgb(theme.ruler_tick),
                        ));
                        if is_major {
                            let label = SharedString::from(t.to_string());
                            let run = TextRun {
                                len: label.len(),
                                font: run_font.clone(),
                                color: rgb(theme.ruler_text).into(),
                                background_color: None,
                                underline: None,
                                strikethrough: None,
                            };
                            let shaped = window.text_system().shape_line(label, px(9.0), &[run], None);
                            let _ = shaped.paint(point(px(ox + sx.round() + 3.0), px(oy + 1.5)), px(10.0), window, cx);
                        }
                    }
                    t += minor;
                }

                // 实时悬停光标指示线。
                if let Some(cd) = spec.cursor_doc {
                    let cx_pos = spec.doc_origin + cd * spec.scale;
                    if cx_pos >= 0.0 && cx_pos <= bw {
                        window.paint_quad(fill(Bounds::new(point(px(ox + cx_pos - 0.75), px(oy)), size(px(1.5), px(bh))), rgb(theme.accent)));
                    }
                }
            });
        },
    )
    .h(px(RULER_SIZE))
    .w_full()
    .into_any_element()
}

/// 渲染类 Photoshop 垂直像素标尺（画布左边缘）。
#[must_use]
pub fn render_v_ruler(spec: RulerSpec, theme: StudioTheme) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| {
            let bw = f32::from(bounds.size.width);
            let bh = f32::from(bounds.size.height);
            if bw <= 1.0 || bh <= 1.0 || spec.scale <= 1e-4 {
                return;
            }
            let (major, minor) = tick_step(spec.scale);
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                window.paint_quad(fill(bounds, rgb(theme.ruler_bg)));
                let d0 = (spec.doc_origin).clamp(0.0, bh);
                let d1 = (spec.doc_origin + spec.doc_len * spec.scale).clamp(0.0, bh);
                if d1 > d0 {
                    window
                        .paint_quad(fill(Bounds::new(point(px(ox), px(oy + d0)), size(px(bw), px(d1 - d0))), rgba(StudioTheme::with_alpha(theme.text, 0x0a))));
                }
                window.paint_quad(fill(Bounds::new(point(px(ox + bw - 1.0), px(oy)), size(px(1.0), px(bh))), rgb(theme.border)));

                let start_doc = ((-spec.doc_origin) / spec.scale).floor() as i64;
                let end_doc = ((bh - spec.doc_origin) / spec.scale).ceil() as i64;
                let first_tick = start_doc.div_euclid(minor) * minor;
                let mut t = first_tick;
                let mut count = 0usize;
                let run_font = font(theme.mono_font);
                while t <= end_doc && count < 1200 {
                    count += 1;
                    let sy = spec.doc_origin + t as f32 * spec.scale;
                    if sy >= -2.0 && sy <= bh + 2.0 {
                        let is_major = t.rem_euclid(major) == 0;
                        let is_mid = !is_major && major >= 10 && t.rem_euclid(major / 2) == 0;
                        let tick_w = if is_major {
                            bw * 0.55
                        } else if is_mid {
                            bw * 0.34
                        } else {
                            bw * 0.22
                        };
                        window.paint_quad(fill(
                            Bounds::new(point(px(ox + bw - tick_w - 1.0), px(oy + sy.round())), size(px(tick_w), px(1.0))),
                            rgb(theme.ruler_tick),
                        ));
                        if is_major {
                            // 逐位纵向堆叠数字，使其完整容纳在 20 px 窄标尺内。
                            let digits = t.to_string();
                            for (di, ch) in digits.chars().enumerate() {
                                let mut buf = [0u8; 4];
                                let s = SharedString::from(ch.encode_utf8(&mut buf).to_owned());
                                let run = TextRun {
                                    len: s.len(),
                                    font: run_font.clone(),
                                    color: rgb(theme.ruler_text).into(),
                                    background_color: None,
                                    underline: None,
                                    strikethrough: None,
                                };
                                let shaped = window.text_system().shape_line(s, px(8.5), &[run], None);
                                let _ = shaped.paint(point(px(ox + 2.5), px(oy + sy.round() + 2.0 + di as f32 * 8.5)), px(9.0), window, cx);
                            }
                        }
                    }
                    t += minor;
                }

                if let Some(cd) = spec.cursor_doc {
                    let cy_pos = spec.doc_origin + cd * spec.scale;
                    if cy_pos >= 0.0 && cy_pos <= bh {
                        window.paint_quad(fill(Bounds::new(point(px(ox), px(oy + cy_pos - 0.75)), size(px(bw), px(1.5))), rgb(theme.accent)));
                    }
                }
            });
        },
    )
    .flex_none()
    .w(px(RULER_SIZE))
    .h_full()
    .into_any_element()
}

/// 将 [`CanvasGuide`] 叠加层直接绘制到图像舞台画布上（原点准星、占位框、判定框、帧框与参考线）。
pub fn paint_canvas_guides(
    guides: &[CanvasGuide], image_rect: Bounds<Pixels>, stage_bounds: Bounds<Pixels>, scale: f32, theme: StudioTheme, window: &mut Window, cx: &mut App,
) {
    if guides.is_empty() || scale <= 1e-4 {
        return;
    }
    let rx = f32::from(image_rect.origin.x);
    let ry = f32::from(image_rect.origin.y);
    let to_rect = |left: i64, top: i64, w: i64, h: i64| {
        Bounds::new(point(px(rx + left as f32 * scale), px(ry + top as f32 * scale)), size(px(w as f32 * scale), px(h as f32 * scale)))
    };
    let label_font = gpui::Font { weight: FontWeight::SEMIBOLD, ..font(theme.mono_font) };

    for g in guides {
        match g.kind {
            GuideKind::Placeholder => {
                if g.width <= 0 || g.height <= 0 {
                    continue;
                }
                let r = to_rect(g.left, g.top, g.width, g.height);
                window.paint_quad(fill(r, rgba(StudioTheme::with_alpha(theme.guide_placeholder, 0x1c))));
                let mut pb = PathBuilder::stroke(px(1.25)).dash_array(&[px(5.), px(3.)]);
                pb.move_to(r.origin);
                pb.line_to(point(r.right(), r.top()));
                pb.line_to(point(r.right(), r.bottom()));
                pb.line_to(point(r.left(), r.bottom()));
                pb.close();
                if let Ok(path) = pb.build() {
                    window.paint_path(path, rgba(StudioTheme::with_alpha(theme.guide_placeholder, 0xd8)));
                }
                paint_guide_tag(&g.label, r.origin, theme.guide_placeholder, &label_font, f32::from(r.size.width), window, cx);
            }
            GuideKind::Hitbox => {
                if g.width <= 0 || g.height <= 0 {
                    continue;
                }
                let r = to_rect(g.left, g.top, g.width, g.height);
                window.paint_quad(fill(r, rgba(StudioTheme::with_alpha(theme.guide_hitbox, 0x22))));
                window.paint_quad(outline(r, rgb(theme.guide_hitbox), BorderStyle::Solid));
                paint_guide_tag(&g.label, r.origin, theme.guide_hitbox, &label_font, f32::from(r.size.width), window, cx);
            }
            GuideKind::Frame => {
                if g.width <= 0 || g.height <= 0 {
                    continue;
                }
                let r = to_rect(g.left, g.top, g.width, g.height);
                window.paint_quad(outline(r, rgba(StudioTheme::with_alpha(theme.accent, 0xc8)), BorderStyle::Dashed));
            }
            GuideKind::Origin => {
                let cx_pt = rx + g.left as f32 * scale;
                let cy_pt = ry + g.top as f32 * scale;
                let arm = 10.0;
                window.paint_quad(fill(Bounds::new(point(px(cx_pt - arm), px(cy_pt - 0.75)), size(px(arm * 2.0), px(1.5))), rgb(theme.guide_origin)));
                window.paint_quad(fill(Bounds::new(point(px(cx_pt - 0.75), px(cy_pt - arm)), size(px(1.5), px(arm * 2.0))), rgb(theme.guide_origin)));
                window.paint_quad(outline(
                    Bounds::new(point(px(cx_pt - 3.5), px(cy_pt - 3.5)), size(px(7.0), px(7.0))),
                    rgb(theme.guide_origin),
                    BorderStyle::Solid,
                ));
                paint_guide_tag(&g.label, point(px(cx_pt + 6.0), px(cy_pt - 14.0)), theme.guide_origin, &label_font, 180.0, window, cx);
            }
            GuideKind::GuideLine => {
                let col = rgba(StudioTheme::with_alpha(theme.guide_line, 0xcc));
                if g.width == 0 {
                    let gx = rx + g.left as f32 * scale;
                    window.paint_quad(fill(Bounds::new(point(px(gx), stage_bounds.top()), size(px(1.0), stage_bounds.size.height)), col));
                } else if g.height == 0 {
                    let gy = ry + g.top as f32 * scale;
                    window.paint_quad(fill(Bounds::new(point(stage_bounds.left(), px(gy)), size(stage_bounds.size.width, px(1.0))), col));
                }
            }
        }
    }
}

fn paint_guide_tag(label: &str, pos: gpui::Point<Pixels>, color: u32, tag_font: &gpui::Font, avail_w: f32, window: &mut Window, cx: &mut App) {
    if label.is_empty() || avail_w < 26.0 {
        return;
    }
    let short = vnab_core::text::truncate(label, 24);
    let text = SharedString::from(short);
    let run = TextRun { len: text.len(), font: tag_font.clone(), color: rgb(0xffffff).into(), background_color: None, underline: None, strikethrough: None };
    let shaped = window.text_system().shape_line(text, px(9.5), &[run], None);
    let pill_w = (f32::from(shaped.width) + 8.0).min(avail_w.max(36.0));
    let pill = Bounds::new(point(pos.x + px(2.0), pos.y + px(2.0)), size(px(pill_w), px(14.0)));
    window.paint_quad(fill(pill, rgba(StudioTheme::with_alpha(color, 0xd8))).corner_radii(px(2.5)));
    let _ = shaped.paint(point(pill.origin.x + px(4.0), pill.origin.y + px(1.5)), px(11.0), window, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_tick_intervals_scale_monotonically() {
        assert_eq!(tick_step(16.0), (5, 1));
        assert_eq!(tick_step(4.0), (25, 5));
        assert_eq!(tick_step(1.0), (100, 20));
        assert_eq!(tick_step(0.5), (250, 50));
        assert_eq!(tick_step(0.1), (1000, 200));
        assert_eq!(tick_step(0.01), (10_000, 2000));
        // 退化缩放值安全回退，避免 panic。
        assert_eq!(tick_step(0.0), (100, 20));
        assert_eq!(tick_step(f32::NAN), (100, 20));
    }

    #[test]
    fn specs_for_stage_align_center_and_pan() {
        let (h, v) = specs_for_stage((800.0, 600.0), (400.0, 200.0), 1.0, (20.0, -10.0), Some((10, 25)));
        assert!((h.doc_origin - 220.0).abs() < 1e-4);
        assert!((v.doc_origin - 190.0).abs() < 1e-4);
        assert_eq!(h.cursor_doc, Some(10.5));
        assert_eq!(v.cursor_doc, Some(25.5));
    }
}
