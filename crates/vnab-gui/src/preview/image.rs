//! 图像与动画预览视图：Photoshop 风格像素标尺、棋盘格舞台、光标锚定滚轮缩放、拖拽平移、双击 Fit、
//! 通道隔离（RGB/R/G/B/A）、`CanvasGuide` 与占位层叠加、底部文档状态栏、右侧 Studio 检视面板
//! （通道 / 直方图 / 调色板 + 属性 / 元数据）、帧胶片条与动画控制（步进、播放、程序、倍速/帧率、重置）。

use gpui::{prelude::*, *};
use vnab_core::browse::Body;
use vnab_core::inspect::{CanvasGuide, GuideKind};
use vnab_studio::{ChannelView, DockGroup, DockTab, StatusChip};

use super::anim::{FPS_MAX, FPS_MIN, SPEED_MAX, SPEED_MIN};
use super::{Drag, Field, img_el, small, studio, tip};
use crate::app::Browser;
use crate::input::{InputEvent, TextInput};
use crate::theme::*;

pub const ZOOM_MIN: f32 = 0.05;
pub const ZOOM_MAX: f32 = 32.0;
/// 统一主窗与立绘查看器的滚轮缩放除数（1 格 20px → exp(20/135) ≈ 1.16×）。
pub const WHEEL_DIV: f32 = 135.0;

/// 图像缩放与平移状态：非 Fit 模式下保存绝对像素倍率，改变窗口大小时不会意外二次缩放。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Zoom {
    pub fit: bool,
    /// `!fit` 模式下的绝对缩放倍率（图像像素 → 屏幕像素）。
    pub zoom: f32,
    pub pan: (f32, f32),
}

impl Default for Zoom {
    fn default() -> Self {
        Self { fit: true, zoom: 1.0, pan: (0.0, 0.0) }
    }
}

/// 按给定边距系数与小图放大上限计算 `img` 适配 `view` 的缩放比（主预览与立绘查看器共用）。
#[must_use]
pub fn fit_scale_with(view: (f32, f32), img: (f32, f32), margin: f32, max_up: f32) -> f32 {
    if img.0 <= 0.0 || img.1 <= 0.0 || view.0 <= 0.0 || view.1 <= 0.0 {
        return 1.0;
    }
    ((view.0 / img.0).min(view.1 / img.1).min(max_up) * margin).max(1e-4)
}

/// 计算 `img` 适配 `view` 的缩放比；小于 256 px 的小图最多放大至 4×。
#[must_use]
pub fn fit_scale(view: (f32, f32), img: (f32, f32)) -> f32 {
    let cap = if img.0.max(img.1) < 256.0 { 4.0 } else { 1.0 };
    fit_scale_with(view, img, 0.97, cap)
}

impl Zoom {
    /// 当前实际显示倍率（图像像素 → 屏幕像素）。
    #[must_use]
    pub fn scale(&self, fit: f32) -> f32 {
        if self.fit { fit } else { self.zoom }
    }

    /// 当前生效的平移偏移（Fit 模式下为零）。
    #[must_use]
    pub fn offset(&self) -> (f32, f32) {
        if self.fit { (0.0, 0.0) } else { self.pan }
    }

    /// 按 `factor` 缩放并保持 `rel`（指针 − 舞台中心）所指图像点不动。
    pub fn zoom_at(&mut self, factor: f32, rel: (f32, f32), fit: f32) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let old = self.scale(fit).max(1e-6);
        let pan = self.offset();
        let new = (old * factor).clamp(ZOOM_MIN, ZOOM_MAX);
        let k = new / old - 1.0;
        // 指针下图像点距图像中心的偏移为 `rel - pan`，缩放后保持其屏幕位置不变。
        self.pan = (pan.0 - (rel.0 - pan.0) * k, pan.1 - (rel.1 - pan.1) * k);
        self.zoom = new;
        self.fit = false;
    }

    /// `＋` / `－` 按钮：以视口中心为锚点缩放。
    pub fn zoom_by(&mut self, factor: f32, fit: f32) {
        self.zoom_at(factor, (0.0, 0.0), fit);
    }

    /// 切换为 1:1 原始像素比例。
    pub fn actual(&mut self) {
        self.zoom = 1.0;
        self.fit = false;
        self.pan = (0.0, 0.0);
    }

    /// 双击在 Fit 与 100%（1:1）之间切换。
    pub fn toggle_fit_actual(&mut self) {
        if self.fit {
            self.actual();
        } else {
            self.reset();
        }
    }

    pub fn pan_by(&mut self, d: (f32, f32), fit: f32) {
        let p = self.offset();
        if self.fit {
            self.zoom = fit.clamp(ZOOM_MIN, ZOOM_MAX);
        }
        self.pan = (p.0 + d.0, p.1 + d.1);
        self.fit = false;
    }

    /// 返回图像相对舞台原点的矩形 `(x, y, w, h)` 及实际缩放倍率（需传入已算好的适配比 `fit`）。
    #[must_use]
    pub fn rect_for(&self, stage: (f32, f32), img: (f32, f32), fit: f32) -> ((f32, f32, f32, f32), f32) {
        let s = self.scale(fit);
        let pan = self.offset();
        let (w, h) = (img.0 * s, img.1 * s);
        ((stage.0 / 2.0 + pan.0 - w / 2.0, stage.1 / 2.0 + pan.1 - h / 2.0, w, h), s)
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

fn preview_frames(p: &super::Preview) -> Option<&[vnab_core::browse::Frame]> {
    p.content.body.frames().or_else(|| p.content.merged.as_deref().and_then(|m| m.body.frames()))
}

pub(super) fn frame_size(this: &Browser) -> (f32, f32) {
    let Some(p) = &this.preview else { return (0.0, 0.0) };
    let Some(frames) = preview_frames(p) else { return (0.0, 0.0) };
    frames.get(p.clock.frame).map_or((0.0, 0.0), |f| (f.width as f32, f.height as f32))
}

pub(super) fn stage_fit(this: &Browser) -> f32 {
    let Some(p) = &this.preview else { return 1.0 };
    let b = p.stage.get();
    fit_scale((f32::from(b.size.width), f32::from(b.size.height)), frame_size(this))
}

/// 将窗口指针坐标映射到当前舞台图像的像素坐标 `(x, y)`。
fn pointer_pixel(p: &super::Preview, size_px: (f32, f32), pos: Point<Pixels>) -> Option<(u32, u32)> {
    let b = p.stage.get();
    if f32::from(b.size.width) <= 0. || f32::from(b.size.height) <= 0. || size_px.0 <= 0. || size_px.1 <= 0. {
        return None;
    }
    let fit = fit_scale((f32::from(b.size.width), f32::from(b.size.height)), size_px);
    let s = p.zoom.scale(fit);
    let (dx, dy) = p.zoom.offset();
    let (w, h) = (size_px.0 * s, size_px.1 * s);
    let c = b.center();
    let ix = ((f32::from(pos.x - c.x) - (dx - w / 2.0)) / s).floor();
    let iy = ((f32::from(pos.y - c.y) - (dy - h / 2.0)) / s).floor();
    if ix < 0. || iy < 0. || ix >= size_px.0 || iy >= size_px.1 {
        return None;
    }
    Some((ix as u32, iy as u32))
}

/// 读取当前显示帧在 `(x, y)` 处的精确 RGBA（经 `Frame::pixel_rgba` 零分配查询）。
fn sample_pixel(p: &super::Preview, x: u32, y: u32) -> Option<[u8; 4]> {
    match (&p.layers, &p.content.body) {
        (Some(s), Body::Layered(l)) => s.pixel_rgba(l, x, y),
        _ => preview_frames(p)?.get(p.clock.frame)?.pixel_rgba(x, y),
    }
}

/// 汇总当前预览的全部 [`CanvasGuide`] 辅助叠加（含 `InspectReport::guides` 与占位层矩形）。
fn collect_guides(p: &super::Preview) -> Vec<CanvasGuide> {
    let mut guides = p.content.inspect.as_deref().map(|r| r.guides.clone()).unwrap_or_default();
    if let (Some(s), Body::Layered(l)) = (&p.layers, &p.content.body) {
        for (idx, layer) in l.layers.iter().enumerate() {
            let is_placeholder = layer.placeholder || (!layer.group && !layer.pixels);
            if !is_placeholder || layer.width <= 0 || layer.height <= 0 {
                continue;
            }
            let (left, top) = s.effective_offset(l, idx);
            let g = CanvasGuide {
                label: layer.label.clone().unwrap_or_else(|| layer.name.clone()),
                left,
                top,
                width: layer.width,
                height: layer.height,
                kind: GuideKind::Placeholder,
            };
            if !guides.contains(&g) {
                guides.push(g);
            }
        }
    }
    guides
}

fn default_color_summary(p: &super::Preview) -> String {
    if let Some(cs) = p.content.inspect.as_deref().and_then(|r| r.color_summary.as_deref()) {
        return cs.to_owned();
    }
    match studio::active_frame_and_key(p).map(|(_, f)| f.channels) {
        Some(4) => "RGBA/8".to_owned(),
        Some(3) => "RGB/8".to_owned(),
        Some(2) => "GrayA/8".to_owned(),
        Some(1) => "Gray/8".to_owned(),
        _ => "RGB/8".to_owned(),
    }
}

fn status_bar_view(this: &Browser) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    let st = crate::theme::studio();
    let size_px = frame_size(this);
    let fit = stage_fit(this);
    let pct = format!("{:.0}%", p.zoom.scale(fit) * 100.0);
    let dpi_str = vnab_studio::format_dpi(p.content.inspect.as_deref().and_then(|r| r.dpi));
    let dims = match dpi_str {
        Some(dpi) => trf!("{} × {} 像素 ({dpi})", "{} × {} px ({dpi})", size_px.0 as u32, size_px.1 as u32),
        None => trf!("{} × {} 像素", "{} × {} px", size_px.0 as u32, size_px.1 as u32),
    };
    let mut chips = vec![StatusChip::mono(pct).with_accent(!p.zoom.fit), StatusChip::text(dims), StatusChip::mono(default_color_summary(p))];
    if p.studio.channel != ChannelView::Rgba {
        chips.push(StatusChip::mono(trf!("通道: {}", "Ch: {}", p.studio.channel.short())).with_accent(true));
    }
    if p.clock.animated()
        && let Some(frame) = preview_frames(p).and_then(|fs| fs.get(p.clock.frame))
        && frame.delay_ms > 0
    {
        chips.push(StatusChip::mono(format!("{}/{} · {} ms", p.clock.frame + 1, p.clock.frames, frame.delay_ms)));
    }
    if let Some((x, y, [r, g, b, a])) = p.hover_pixel {
        let sw = (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
        chips.push(StatusChip::mono(format!("X:{x} Y:{y} #{r:02X}{g:02X}{b:02X} A:{a}")).with_swatch(sw));
    } else {
        chips.push(StatusChip::mono("X:— Y:—"));
    }
    vnab_studio::render_status_bar(&chips, st)
}

fn stage_view(this: &Browser, cx: &mut Context<Browser>) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    let st = crate::theme::studio();
    let active_ch = p.studio.channel;
    let filtered_tex = (active_ch != ChannelView::Rgba).then(|| p.studio.channel_tex.as_ref().map(|(_, _, t)| t.clone())).flatten();

    // 分层图：重新合成过的图、只看一层时的那一层、选中的层的框。
    let (img, overlay) = match (&p.layers, &p.content.body) {
        (Some(s), Body::Layered(l)) => (s.picture(&p.images), Some(s.overlay(&l.layers))),
        _ => (p.images.get(p.clock.frame).cloned(), None),
    };
    let size_px = frame_size(this);
    let zoom = p.zoom;
    let hidden = p.clock.hidden && p.clock.uses_program();
    let cell = p.stage.clone();
    let stage_bounds = p.stage.get();
    let fit = stage_fit(this);
    let scale = zoom.scale(fit);
    let pct = format!("{:.0}%", scale * 100.0);
    let dragging = matches!(p.drag, Some(Drag::Pan(_)));
    let show_rulers = this.settings.studio_rulers;
    let show_guides = this.settings.studio_guides;
    let bar_open = this.settings.studio_stage_bar;
    let guides = collect_guides(p);
    let has_guides = !guides.is_empty();
    let guides_for_paint = if show_guides { guides } else { Vec::new() };
    let cursor_xy = p.hover_pixel.map(|(x, y, _)| (x, y));

    let picture = canvas(
        move |b, window, _| {
            cell.set(b);
            crate::touch::no_pan(window, b);
        },
        move |b, (), window, cx| {
            let fit = fit_scale((f32::from(b.size.width), f32::from(b.size.height)), size_px);
            let s = zoom.scale(fit);
            let (dx, dy) = zoom.offset();
            let (w, h) = (size_px.0 * s, size_px.1 * s);
            let c = b.center();
            let rect = Bounds::new(point(c.x + px(dx - w / 2.0), c.y + px(dy - h / 2.0)), size(px(w), px(h)));
            window.with_content_mask(Some(ContentMask { bounds: b }), |window| {
                paint_checker(window, rect, false);
                // 画布上的坐标 → 屏幕。
                let at = |[x, y, w, h]: [f32; 4]| Bounds::new(point(rect.origin.x + px(x * s), rect.origin.y + px(y * s)), size(px(w * s), px(h * s)));
                match overlay.as_ref().and_then(|o| o.single.clone()) {
                    Some((one, place)) => {
                        let tex = filtered_tex.clone().unwrap_or(one);
                        let _ = window.paint_image(at(place), Corners::default(), tex, 0, false);
                    }
                    None => {
                        let tex = filtered_tex.clone().or(img);
                        if !hidden && let Some(img) = tex {
                            let _ = window.paint_image(rect, Corners::default(), img, 0, false);
                        }
                    }
                }
                if !guides_for_paint.is_empty() {
                    vnab_studio::paint_canvas_guides(&guides_for_paint, rect, b, s, st, window, cx);
                }
                if let Some(f) = overlay.as_ref().and_then(|o| o.frame) {
                    super::layers::paint_marquee(at(f), window);
                }
                window.paint_quad(outline(rect, rgb(border()), BorderStyle::Solid));
            });
        },
    )
    .size_full();

    let zoom_btn = |id: &'static str, label: &'static str, on: bool| chip(id, label, on).h(px(21.)).px(px(6.)).text_size(px(11.));
    let mut toolbar = div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap(px(3.))
        .p(px(3.))
        .rounded(px(6.))
        .bg(rgba((panel() << 8) | 0xdc))
        .border_1()
        .border_color(rgb(border()))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

    if bar_open {
        // 紧凑通道隔离切换胶囊（RGB / R / G / B / A）。
        for (ci, ch) in ChannelView::ALL.into_iter().enumerate() {
            let on = active_ch == ch;
            toolbar = toolbar.child(
                chip(("stage-ch", ci), ch.short(), on)
                    .h(px(21.))
                    .px(px(5.))
                    .text_size(px(10.5))
                    .tooltip(tip(trf!("通道查看：{}", "Channel view: {}", ch.label())))
                    .on_click(cx.listener(move |this, _, _, cx| studio::set_channel(this, ch, cx))),
            );
        }
        toolbar = toolbar.child(div().flex_none().w(px(1.)).h(px(14.)).mx(px(2.)).bg(rgb(border()))).child(
            zoom_btn("z-rulers", tr!("标尺", "Rulers"), show_rulers)
                .tooltip(tip(tr!("显示 / 隐藏顶部与左侧像素标尺", "Toggle top and left pixel rulers")))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.settings.studio_rulers = !this.settings.studio_rulers;
                    this.save_settings();
                    cx.notify();
                })),
        );
        if has_guides {
            toolbar = toolbar.child(
                zoom_btn("z-guides", tr!("定位框", "Guides"), show_guides)
                    .tooltip(tip(tr!("显示 / 隐藏定位占位框、热区矩形与原点参考线", "Toggle placeholder boxes, hitboxes, and origin guides")))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.settings.studio_guides = !this.settings.studio_guides;
                        this.save_settings();
                        cx.notify();
                    })),
            );
        }
        toolbar = toolbar
            .child(div().flex_none().w(px(1.)).h(px(14.)).mx(px(2.)).bg(rgb(border())))
            .child(zoom_btn("z-fit", tr!("适应", "Fit"), zoom.fit).on_click(cx.listener(|this, _, _, cx| {
                if let Some(p) = &mut this.preview {
                    p.zoom.reset();
                }
                cx.notify();
            })))
            .child(zoom_btn("z-in", "＋", false).on_click(cx.listener(|this, _, _, cx| {
                let fit = stage_fit(this);
                if let Some(p) = &mut this.preview {
                    p.zoom.zoom_by(1.25, fit);
                }
                cx.notify();
            })))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .min_w(px(38.))
                    .flex()
                    .justify_center()
                    .font_family(MONO_FONT)
                    .text_size(px(11.))
                    .text_color(rgb(secondary()))
                    .child(pct),
            )
            .child(zoom_btn("z-out", "－", false).on_click(cx.listener(|this, _, _, cx| {
                let fit = stage_fit(this);
                if let Some(p) = &mut this.preview {
                    p.zoom.zoom_by(1.0 / 1.25, fit);
                }
                cx.notify();
            })))
            .child(zoom_btn("z-1", "1:1", !zoom.fit && (zoom.zoom - 1.0).abs() < 0.005).on_click(cx.listener(|this, _, _, cx| {
                if let Some(p) = &mut this.preview {
                    p.zoom.actual();
                }
                cx.notify();
            })))
            .child(
                zoom_btn("z-bar-hide", "»", false).px(px(5.)).tooltip(tip(tr!("收起悬浮工具栏（避免遮挡画面）", "Collapse floating stage toolbar"))).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.settings.studio_stage_bar = false;
                        this.save_settings();
                        cx.notify();
                    }),
                ),
            );
    } else {
        let label = if active_ch != ChannelView::Rgba { format!("« {} · {pct}", active_ch.short()) } else { format!("« {pct}") };
        toolbar = toolbar.child(
            chip("z-bar-show", label, active_ch != ChannelView::Rgba)
                .h(px(20.))
                .px(px(6.))
                .font_family(MONO_FONT)
                .text_size(px(10.5))
                .tooltip(tip(tr!("展开画布控制栏（通道、标尺、缩放）", "Expand stage toolbar (channels, rulers, zoom)")))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.settings.studio_stage_bar = true;
                    this.save_settings();
                    cx.notify();
                })),
        );
    }

    let toolbar_wrap = div().absolute().top(px(6.)).left(px(6.)).right(px(6.)).flex().justify_end().child(toolbar);

    let stage_box = div()
        .id("stage")
        .relative()
        .flex()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .h_full()
        .bg(rgb(stage()))
        .overflow_hidden()
        .cursor(if dragging { CursorStyle::ClosedHand } else { CursorStyle::OpenHand })
        .child(picture)
        .child(toolbar_wrap)
        .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
            let fit = stage_fit(this);
            let Some(p) = &mut this.preview else { return };
            let dy = f32::from(ev.delta.pixel_delta(px(20.)).y);
            if dy.abs() < 0.01 {
                return;
            }
            let b = p.stage.get();
            let c = b.center();
            let rel = (f32::from(ev.position.x - c.x), f32::from(ev.position.y - c.y));
            p.zoom.zoom_at((dy / WHEEL_DIV).exp(), rel, fit);
            cx.stop_propagation();
            cx.notify();
        }))
        .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
            let size_px = frame_size(this);
            let Some(p) = &mut this.preview else { return };
            let next = pointer_pixel(p, size_px, ev.position).and_then(|(x, y)| sample_pixel(p, x, y).map(|rgba| (x, y, rgba)));
            if p.hover_pixel != next {
                p.hover_pixel = next;
                cx.notify();
            }
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                let Some(p) = &mut this.preview else { return };
                window.focus(&p.focus);
                if ev.click_count >= 2 {
                    p.zoom.toggle_fit_actual();
                } else {
                    p.drag = Some(Drag::Pan(ev.position));
                }
                cx.notify();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                super::open_preview_menu(this, ev.position, cx);
            }),
        );

    let framed = if show_rulers {
        let (h_spec, v_spec) =
            vnab_studio::specs_for_stage((f32::from(stage_bounds.size.width), f32::from(stage_bounds.size.height)), size_px, scale, zoom.offset(), cursor_xy);
        div()
            .flex_1()
            .min_h_0()
            .m(px(6.))
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(border()))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .h(px(vnab_studio::RULER_SIZE))
                    .flex()
                    .flex_row()
                    .child(vnab_studio::render_ruler_corner(st))
                    .child(div().flex().flex_1().min_w_0().h_full().child(vnab_studio::render_h_ruler(h_spec, st))),
            )
            .child(div().flex_1().min_h_0().w_full().flex().flex_row().child(vnab_studio::render_v_ruler(v_spec, st)).child(stage_box))
    } else {
        div().flex_1().min_h_0().m(px(6.)).rounded(px(6.)).border_1().border_color(rgb(border())).overflow_hidden().flex().child(stage_box)
    };
    framed.into_any_element()
}

/// 设置动画数值控件（自动钳制）；修改 FPS 时同步写回全局设置。
pub fn set_value(this: &mut Browser, field: Field, v: f64) {
    match field {
        Field::Speed => {
            if let Some(p) = &mut this.preview {
                p.clock.speed = v.clamp(SPEED_MIN, SPEED_MAX);
            }
        }
        Field::Fps => {
            let v = v.round().clamp(FPS_MIN, FPS_MAX);
            this.settings.anim_fps = v as f32;
            if let Some(p) = &mut this.preview {
                p.clock.fps = v;
            }
        }
    }
}

/// 滑块位置转数值（倍速按对数映射，FPS 按线性映射；`frac = 0` 表示底端）。
#[must_use]
pub fn slider_value(field: Field, frac: f64) -> f64 {
    let f = frac.clamp(0.0, 1.0);
    match field {
        Field::Speed => SPEED_MIN * (SPEED_MAX / SPEED_MIN).powf(f),
        Field::Fps => FPS_MIN + (FPS_MAX - FPS_MIN) * f,
    }
}

#[must_use]
pub fn slider_frac(field: Field, v: f64) -> f64 {
    match field {
        Field::Speed => ((v / SPEED_MIN).ln() / (SPEED_MAX / SPEED_MIN).ln()).clamp(0.0, 1.0),
        Field::Fps => ((v - FPS_MIN) / (FPS_MAX - FPS_MIN)).clamp(0.0, 1.0),
    }
}

pub fn slide_to(this: &mut Browser, field: Field, pos: Point<Pixels>) {
    let Some(p) = &this.preview else { return };
    let b = p.slider_track.get();
    let h = f32::from(b.size.height);
    if h <= 0.0 {
        return;
    }
    let frac = f64::from(1.0 - (f32::from(pos.y - b.top()) / h));
    set_value(this, field, slider_value(field, frac));
}

fn value_of(this: &Browser, field: Field) -> f64 {
    match field {
        Field::Speed => this.preview.as_ref().map_or(1.0, |p| p.clock.speed),
        Field::Fps => f64::from(this.settings.anim_fps),
    }
}

fn value_text(field: Field, v: f64) -> String {
    match field {
        Field::Speed => format!("{v:.2}×"),
        Field::Fps => trf!("{} 帧/秒", "{} fps", v.round()),
    }
}

/// 可拖拽数值框：水平拖拽改值、双击键入、`▾` 展开纵向滑块。
fn value_box(this: &Browser, field: Field, cx: &mut Context<Browser>) -> AnyElement {
    let v = value_of(this, field);
    let id = match field {
        Field::Speed => "v-speed",
        Field::Fps => "v-fps",
    };
    let hint = match field {
        Field::Speed => {
            tr!("播放速度（1× = 原速）；拖动、双击输入，或点 ▾ 用竖向滑条", "Playback speed (1× = original); drag, double-click to type, or ▾ for a slider")
        }
        Field::Fps => tr!(
            "手动帧率（引擎没给帧时长、或关了按程序播放时用）；拖动、双击输入，或点 ▾ 用竖向滑条",
            "Manual frame rate (used when the engine gives no frame times, or the program is off); drag, double-click to type, or ▾ for a slider"
        ),
    };
    let editing = this.preview.as_ref().and_then(|p| p.value_edit.as_ref()).filter(|(f, _)| *f == field).map(|(_, e)| e.clone());
    let main: AnyElement = match editing {
        Some(input) => div().w(px(70.)).child(input).into_any_element(),
        None => div()
            .id(id)
            .h(px(24.))
            .min_w(px(62.))
            .px(px(8.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .bg(rgb(control()))
            .text_size(px(12.))
            .cursor(CursorStyle::ResizeLeftRight)
            .child(value_text(field, v))
            .tooltip(tip(hint))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if ev.click_count >= 2 {
                        start_value_edit(this, field, window, cx);
                    } else if let Some(p) = &mut this.preview {
                        p.drag = Some(Drag::Value { field, x: f32::from(ev.position.x), value: v });
                    }
                    cx.notify();
                }),
            )
            .into_any_element(),
    };
    let open = matches!(this.popup, Some(crate::app::BrowserPopup::Slider { field: f, .. }) if f == field);
    let anchor_idx = usize::from(field == Field::Fps);
    let anchor_cell = this.preview.as_ref().map(|p| p.slider_anchors[anchor_idx].clone()).unwrap_or_default();
    let anchor_click = anchor_cell.clone();
    div()
        .relative()
        .flex()
        .items_center()
        .gap(px(2.))
        .child(main)
        .child(
            chip(SharedString::from(format!("{id}-drop")), "▾", open)
                .relative()
                .h(px(24.))
                .px(px(5.))
                .child(canvas(move |b, _, _| anchor_cell.set(b), |_, (), _, _| {}).absolute().inset_0())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        let anchor = crate::menu::MenuAnchor::below_or_cursor(anchor_click.get(), ev.position);
                        this.toggle_slider_popup(field, anchor, cx);
                    }),
                ),
        )
        .into_any_element()
}

/// 渲染挂在窗口根部的动画竖向数值滑块（通过统一 `crate::menu::popup_scrim` 挂载，具备全窗非穿透遮罩）。
pub fn slider_popup(this: &Browser, field: Field, anchor: crate::menu::MenuAnchor, cx: &mut Context<Browser>) -> Option<AnyElement> {
    let p = this.preview.as_ref()?;
    let v = value_of(this, field);
    let frac = slider_frac(field, v) as f32;
    let cell = p.slider_track.clone();
    let track = div()
        .id("slider-track")
        .relative()
        .w(px(14.))
        .h(px(150.))
        .flex()
        .justify_center()
        .cursor_pointer()
        .child(
            div()
                .relative()
                .w(px(8.))
                .h_full()
                .rounded(px(4.))
                .bg(rgb(control()))
                .child(div().absolute().bottom_0().left_0().w_full().rounded(px(4.)).bg(rgb(accent())).h(relative(frac))),
        )
        .child(
            canvas(
                move |b, window, _| {
                    cell.set(b);
                    crate::touch::no_pan(window, b);
                },
                |_, (), _, _| {},
            )
            .absolute()
            .size_full(),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                slide_to(this, field, ev.position);
                if let Some(p) = &mut this.preview {
                    p.drag = Some(Drag::Slider(field));
                }
                cx.notify();
            }),
        );
    let body = div().p(px(10.)).flex().flex_col().items_center().gap_1().child(small(value_text(field, v))).child(track).into_any_element();
    Some(crate::menu::popup_scrim(
        "slider-pop-scrim",
        "slider-pop",
        anchor,
        Corner::TopLeft,
        body,
        |this: &mut Browser, _, _| this.close_all_popups(),
        None,
        None,
        cx,
    ))
}

fn start_value_edit(this: &mut Browser, field: Field, window: &mut Window, cx: &mut Context<Browser>) {
    let v = value_of(this, field);
    let text = match field {
        Field::Speed => format!("{v:.2}"),
        Field::Fps => format!("{}", v.round()),
    };
    let input = cx.new(|cx| {
        let mut t = TextInput::new("", cx);
        t.set_text(text, cx);
        t
    });
    let sub = cx.subscribe_in(&input, window, move |this, inp, ev: &InputEvent, window, cx| match ev {
        InputEvent::Submitted(t) => {
            if let Ok(v) = t.trim().trim_end_matches(['×', 'x']).trim().parse::<f64>() {
                set_value(this, field, v);
                if field == Field::Fps {
                    this.save_settings();
                }
            }
            if let Some(p) = &mut this.preview {
                p.value_edit = None;
            }
            window.focus(&this.focus);
            cx.notify();
        }
        InputEvent::Dismissed => {
            if let Some(p) = &mut this.preview {
                p.value_edit = None;
            }
            window.focus(&this.focus);
            cx.notify();
        }
        InputEvent::Changed(_) => {}
        InputEvent::ContextMenu(pos) => this.open_text_input_menu(inp.clone(), *pos, cx),
    });
    sub.detach();
    window.focus(&input.read(cx).focus_handle(cx));
    if let Some(p) = &mut this.preview {
        p.value_edit = Some((field, input));
    }
}

pub(super) fn seek_timed(p: &mut super::Preview, pos: Point<Pixels>, b: Bounds<Pixels>, cx: &mut Context<Browser>) {
    let w = f32::from(b.size.width);
    if w > 0. {
        p.clock.seek_fraction(f64::from(f32::from(pos.x - b.origin.x) / w));
        studio::sync_channel_texture(p, cx);
    }
}

fn controls(this: &Browser, cx: &mut Context<Browser>) -> Option<Div> {
    let p = this.preview.as_ref()?;
    let c = &p.clock;
    if !c.animated() {
        return None;
    }
    let mut row = div().flex().items_center().gap_2().px(px(10.)).py(px(5.)).flex_wrap();
    let prev_tip = if c.uses_program() { tr!("上一步", "Previous step") } else { tr!("上一帧", "Previous frame") };
    let next_tip = if c.uses_program() { tr!("下一步", "Next step") } else { tr!("下一帧", "Next frame") };
    row = row.child(chip("anim-prev", "‹", false).tooltip(tip(prev_tip)).on_click(cx.listener(|this, _, _, cx| {
        if let Some(p) = &mut this.preview {
            p.clock.nudge(-1);
            studio::sync_channel_texture(p, cx);
        }
        cx.notify();
    })));
    let label = if c.uses_program() && c.real {
        let total = c.steps();
        let tipt = match c.step_info(c.step) {
            Some((f, ticks, secs)) => {
                let img = f.map_or_else(|| tr!("不显示", "hidden").to_owned(), |f| trf!("图 {}", "image {}", f + 1));
                trf!("{img} · {ticks} tick（{secs:.2} 秒）", "{img} · {ticks} ticks ({secs:.2} s)")
            }
            None => String::new(),
        };
        div().id("anim-pos").child(small(trf!("步 {}/{total}", "Step {}/{total}", c.step + 1))).tooltip(tip(tipt))
    } else {
        div().id("anim-pos").child(small(format!("{} / {}", c.frame + 1, c.frames)))
    };
    row = row.child(label).child(chip("anim-next", "›", false).tooltip(tip(next_tip)).on_click(cx.listener(|this, _, _, cx| {
        if let Some(p) = &mut this.preview {
            p.clock.nudge(1);
            studio::sync_channel_texture(p, cx);
        }
        cx.notify();
    })));
    row =
        row.child(chip("anim-play", if c.playing { tr!("暂停", "Pause") } else { tr!("播放", "Play") }, c.playing).on_click(cx.listener(|this, _, _, cx| {
            if let Some(p) = &mut this.preview {
                p.clock.toggle();
            }
            cx.notify();
        })));
    if c.synced() {
        let frac = c.timeline_position();
        let b = std::rc::Rc::new(std::cell::Cell::new(Bounds::default()));
        let probe = b.clone();
        return Some(
            row.child(
                div()
                    .id("anim-seek")
                    .relative()
                    .w(px(180.))
                    .h(px(20.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(div().w_full().h(px(4.)).rounded(px(2.)).bg(rgb(control())).child(div().h_full().w(relative(frac)).bg(rgb(accent()))))
                    .child(
                        canvas(
                            move |bounds, window, _| {
                                probe.set(bounds);
                                crate::touch::no_pan(window, bounds);
                            },
                            |_, (), _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            if let Some(p) = &mut this.preview {
                                let bounds = b.get();
                                seek_timed(p, ev.position, bounds, cx);
                                p.drag = Some(Drag::SeekAnimation(bounds));
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ),
            )
            .child(small(format!("{:.2} / {:.2} s", c.time(), c.duration())))
            .children(c.problem.as_deref().map(|err| small(err.to_owned()))),
        );
    }
    if c.program.is_some() {
        row = row.child(
            chip("anim-prog", tr!("使用动画程序", "Use animation program"), c.by_program)
                .tooltip(tip(tr!(
                    "按文件里记录的顺序和等待时间播放；关掉按固定帧率轮流放每一帧",
                    "Play in the recorded order and timing; off = every frame at a fixed rate"
                )))
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(p) = &mut this.preview {
                        let on = !p.clock.by_program;
                        p.clock.set_by_program(on);
                    }
                    cx.notify();
                })),
        );
    }
    row = row.child(value_box(this, if c.uses_program() { Field::Speed } else { Field::Fps }, cx));
    if c.program.is_some() {
        row = row.child(
            button("anim-reset", tr!("复位", "Reset"), false, c.can_reset())
                .tooltip(tip(tr!("恢复成记录的顺序和时间（1×）", "Back to the recorded order and timing (1×)")))
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(p) = &mut this.preview {
                        p.clock.reset();
                        studio::sync_channel_texture(p, cx);
                    }
                    cx.notify();
                })),
        );
    }
    Some(row)
}

fn frame_strip(this: &Browser, cx: &mut Context<Browser>) -> Option<AnyElement> {
    let p = this.preview.as_ref()?;
    let n = p.images.len();
    if n < 2 {
        return None;
    }
    let mut strip = crate::scrollbar::area_x_with("frame-strip", &p.strip).flex().gap_2().px(px(8.)).pb(px(crate::scrollbar::GUTTER));
    for (i, img) in p.images.iter().enumerate() {
        let sel = i == p.clock.frame;
        strip = strip.child(
            div()
                .id(("thumb", i))
                .flex_none()
                .w(px(104.))
                .h(px(82.))
                .p(px(5.))
                .flex()
                .flex_col()
                .items_center()
                .rounded(px(6.))
                .bg(rgb(control()))
                .border_2()
                .border_color(if sel { rgb(accent()) } else { rgba(0) })
                .cursor_pointer()
                .child(div().flex_1().min_h_0().w_full().child(img_el(img.clone()).size_full().object_fit(ObjectFit::Contain)))
                .child(div().text_size(px(10.5)).text_color(rgb(secondary())).child((i + 1).to_string()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(p) = &mut this.preview {
                        p.clock.goto_frame(i);
                        studio::sync_channel_texture(p, cx);
                    }
                    cx.notify();
                })),
        );
    }
    Some(strip.into_any_element())
}

/// 可复用画布工作区（标尺 + 舞台 + 动画控制 + 帧胶片条 + 底部文档状态栏），
/// 由普通图像/动画预览与分层图像预览共享。
pub(super) fn workspace(this: &Browser, cx: &mut Context<Browser>) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    if p.images.is_empty() {
        return div()
            .p_4()
            .text_color(rgb(secondary()))
            .child(tr!("此文件不含图像（仅包含动画程序，图像位于其他文件）", "No images here (only an animation program; frames are in other files)"))
            .into_any_element();
    }
    let mut col = div().size_full().flex().flex_col().child(stage_view(this, cx));
    if let Some(c) = controls(this, cx) {
        col = col.child(c);
    }
    if let Some(s) = frame_strip(this, cx) {
        col = col.child(s);
    }
    if let Some(s) = super::layers::variant_strip(this, cx) {
        col = col.child(s);
    }
    col = col.child(status_bar_view(this));
    col.into_any_element()
}

fn image_props_summary(this: &Browser, stats: Option<&vnab_studio::ChannelStats>) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    let size_px = frame_size(this);
    let rep = p.content.inspect.as_deref();
    let mut list = crate::scrollbar::area_with("img-props-scroll", &p.studio.bot_scroll)
        .flex_1()
        .min_h_0()
        .w_full()
        .pr(px(crate::scrollbar::GUTTER))
        .p(px(8.))
        .flex()
        .flex_col()
        .gap(px(5.));

    let kv = |k: &'static str, v: String| {
        div()
            .flex()
            .items_start()
            .gap(px(8.))
            .child(div().flex_none().w(px(84.)).overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(11.)).text_color(rgb(tertiary())).child(k))
            .child(div().flex_1().min_w_0().overflow_hidden().font_family(MONO_FONT).text_size(px(11.)).text_color(rgb(text())).child(v))
    };

    list = list
        .child(kv(tr!("尺寸", "Dimensions"), format!("{} × {} px", size_px.0 as u32, size_px.1 as u32)))
        .child(kv(tr!("色彩模式", "Color mode"), default_color_summary(p)));
    if let Some(dpi) = vnab_studio::format_dpi(rep.and_then(|r| r.dpi)) {
        list = list.child(kv(tr!("分辨率", "Resolution"), dpi));
    }
    if p.images.len() > 1 {
        list = list.child(kv(tr!("总帧数", "Frames"), p.images.len().to_string()));
    }
    if let Some(st) = stats
        && st.pixels > 0
    {
        let opq = st.opaque_pixels as f64 * 100.0 / st.pixels as f64;
        list = list
            .child(kv(tr!("像素总数", "Pixel count"), vnab_core::log::count(st.pixels as usize)))
            .child(kv(tr!("Alpha 范围", "Alpha range"), format!("{}..{} ({opq:.1}%)", st.min_alpha, st.max_alpha)));
    }
    if let Some(g_cnt) = rep.map(|r| r.guides.len()).filter(|&n| n > 0) {
        list = list.child(kv(tr!("参考标记", "Canvas guides"), g_cnt.to_string()));
    }
    if !p.content.notes.is_empty() {
        list = list.child(div().my(px(4.)).h(px(1.)).bg(rgb(border())));
        for n in &p.content.notes {
            let (label, value, _) = vnab_core::browse::split_prop(n);
            list = list.child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(6.))
                    .child(div().flex_none().w(px(84.)).text_size(px(11.)).text_color(rgb(tertiary())).child(label.unwrap_or(tr!("说明", "Note")).to_owned()))
                    .child(div().flex_1().min_w_0().font_family(MONO_FONT).text_size(px(11.)).text_color(rgb(secondary())).child(value.to_owned())),
            );
        }
    }
    list.into_any_element()
}

fn image_studio_dock(this: &Browser, cx: &mut Context<Browser>) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    if !this.settings.studio_dock {
        return studio::dock_collapsed_rail(tr!("检视", "Inspect"), cx);
    }
    let st = crate::theme::studio();
    let width = this.settings.studio_dock_w;
    let rep = p.content.inspect.as_deref();
    let pal = rep.and_then(|r| r.palette.as_deref());
    let stats = studio::active_stats(p);
    let has_alpha = stats.as_ref().is_some_and(|s| s.has_alpha);

    // 上组标签：通道 | 直方图 | 调色板（存在时显示）。
    let mut top_tabs = vec![DockTab::new("img-ch", tr!("通道", "Channels")), DockTab::new("img-hist", tr!("直方图", "Histogram"))];
    if let Some(p_vec) = pal {
        top_tabs.push(DockTab::new("img-pal", tr!("调色板", "Palette")).with_badge(p_vec.len().to_string()));
    }
    let top_active = p.studio.img_top_tab.min(top_tabs.len().saturating_sub(1));
    let top_group = DockGroup::new("img-dock-top", top_tabs, top_active, p.studio.top_collapsed);
    let weak_top = cx.entity().downgrade();
    let weak_top_col = cx.entity().downgrade();
    let top_header = vnab_studio::render_dock_group_header(
        &top_group,
        st,
        Some(studio::dock_hide_button(cx)),
        move |idx, _, cx| {
            let _ = weak_top.update(cx, |this, cx| {
                if let Some(p) = &mut this.preview {
                    p.studio.img_top_tab = idx;
                    p.studio.top_collapsed = false;
                }
                cx.notify();
            });
        },
        Some(Box::new(move |_, _, cx| {
            let _ = weak_top_col.update(cx, |this, cx| {
                if let Some(p) = &mut this.preview {
                    p.studio.top_collapsed = !p.studio.top_collapsed;
                }
                cx.notify();
            });
        })),
    );

    let top_body: Option<AnyElement> = (!p.studio.top_collapsed).then(|| match top_active {
        0 => {
            let weak_ch = cx.entity().downgrade();
            vnab_studio::render_channels_panel(p.studio.channel, has_alpha, stats.as_ref(), st, move |ch, _, cx| {
                let _ = weak_ch.update(cx, |this, cx| studio::set_channel(this, ch, cx));
            })
        }
        1 => match &stats {
            Some(s) => vnab_studio::render_histogram(s, p.studio.channel, st),
            None => div().p(px(10.)).text_size(px(11.5)).text_color(rgb(tertiary())).child(tr!("无像素数据", "No pixel data")).into_any_element(),
        },
        _ => match pal {
            Some(entries) => crate::scrollbar::area_with("img-pal-scroll", &p.studio.top_scroll)
                .max_h(px(220.))
                .w_full()
                .pr(px(crate::scrollbar::GUTTER))
                .child(vnab_studio::render_palette_grid(entries, st))
                .into_any_element(),
            None => div().into_any_element(),
        },
    });

    // 下组标签：属性 | 元数据（区块）。
    let meta_count: usize = rep.map_or(0, |r| r.sections.iter().map(|s| s.rows.len()).sum());
    let mut meta_tab = DockTab::new("img-meta", tr!("元数据", "Metadata"));
    if meta_count > 0 {
        meta_tab = meta_tab.with_badge(meta_count.to_string());
    }
    let bot_tabs = vec![DockTab::new("img-props", tr!("属性", "Properties")), meta_tab];
    let bot_active = p.studio.img_bot_tab.min(bot_tabs.len().saturating_sub(1));
    let bot_group = DockGroup::new("img-dock-bot", bot_tabs, bot_active, p.studio.bot_collapsed);
    let weak_bot = cx.entity().downgrade();
    let weak_bot_col = cx.entity().downgrade();
    let bot_header = vnab_studio::render_dock_group_header(
        &bot_group,
        st,
        None,
        move |idx, _, cx| {
            let _ = weak_bot.update(cx, |this, cx| {
                if let Some(p) = &mut this.preview {
                    p.studio.img_bot_tab = idx;
                    p.studio.bot_collapsed = false;
                }
                cx.notify();
            });
        },
        Some(Box::new(move |_, _, cx| {
            let _ = weak_bot_col.update(cx, |this, cx| {
                if let Some(p) = &mut this.preview {
                    p.studio.bot_collapsed = !p.studio.bot_collapsed;
                }
                cx.notify();
            });
        })),
    );

    let bot_body: Option<AnyElement> = (!p.studio.bot_collapsed).then(|| match bot_active {
        0 => image_props_summary(this, stats.as_ref()),
        _ => studio::render_meta_panel(this, rep, &p.content.notes, &p.studio.bot_scroll, "img-meta-scroll", None, cx),
    });

    let mut shell = vnab_studio::render_dock_shell("img-studio-dock", width, st).relative().child(top_header);
    if let Some(tb) = top_body {
        shell = shell.child(div().flex_none().border_b_1().border_color(rgb(border())).child(tb));
    }
    shell = shell.child(bot_header);
    if let Some(bb) = bot_body {
        shell = shell.child(div().flex_1().min_h_0().w_full().flex().flex_col().child(bb));
    }
    shell = shell.child(studio::dock_resize_handle(width, cx));
    shell.into_any_element()
}

pub fn view(this: &Browser, cx: &mut Context<Browser>) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    if p.images.is_empty() {
        return workspace(this, cx);
    }
    div()
        .size_full()
        .flex()
        .flex_row()
        .child(div().flex_1().min_w_0().h_full().flex().flex_col().child(workspace(this, cx)))
        .child(image_studio_dock(this, cx))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{Field, SPEED_MAX, SPEED_MIN, ZOOM_MAX, ZOOM_MIN, Zoom, fit_scale, slider_frac, slider_value};

    #[test]
    fn fit_and_small_upscale() {
        // 大图缩小适配；小图最多放大至 4×。
        assert!((fit_scale((500.0, 500.0), (1000.0, 500.0)) - 0.485).abs() < 1e-4);
        assert!((fit_scale((1000.0, 1000.0), (100.0, 50.0)) - 3.88).abs() < 1e-4);
        assert!((fit_scale((1000.0, 1000.0), (300.0, 300.0)) - 0.97).abs() < 1e-4);
        assert!((fit_scale((0.0, 10.0), (10.0, 10.0)) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn zoom_keeps_pointer_still() {
        let mut z = Zoom::default();
        // 指针位于中心右侧 100 px：缩放后该处图像点位置保持不变。
        let fit = 0.5;
        let before = (100.0 - z.offset().0) / z.scale(fit);
        z.zoom_at(2.0, (100.0, 0.0), fit);
        assert!(!z.fit);
        let after = (100.0 - z.offset().0) / z.scale(fit);
        assert!((before - after).abs() < 1e-4);
        assert!((z.scale(fit) - 1.0).abs() < 1e-6);
        // 非 Fit 模式保存绝对倍率：窗口缩放导致 `fit` 变化时倍率保持不变。
        assert!((z.scale(0.25) - 1.0).abs() < 1e-6);
        // 倍率钳制在 0.05–32 范围内。
        z.zoom_at(1000.0, (0.0, 0.0), fit);
        assert!((z.zoom - ZOOM_MAX).abs() < 1e-6);
        z.zoom_by(1e-6, fit);
        assert!((z.zoom - ZOOM_MIN).abs() < 1e-6);
        // 切换 1:1 并双击切回 Fit。
        z.actual();
        assert!((z.scale(0.25) - 1.0).abs() < 1e-6 && z.pan == (0.0, 0.0));
        z.pan_by((5.0, -3.0), 0.25);
        assert_eq!(z.offset(), (5.0, -3.0));
        z.toggle_fit_actual();
        assert_eq!(z, Zoom::default());
        z.toggle_fit_actual();
        assert!(!z.fit && (z.zoom - 1.0).abs() < 1e-6);
    }

    #[test]
    fn slider_round_trip() {
        for f in [Field::Speed, Field::Fps] {
            for t in [0.0, 0.3, 1.0] {
                assert!((slider_frac(f, slider_value(f, t)) - t).abs() < 1e-9);
            }
        }
        assert!((slider_value(Field::Speed, 0.5) - (SPEED_MIN * SPEED_MAX).sqrt()).abs() < 1e-9);
    }
}
