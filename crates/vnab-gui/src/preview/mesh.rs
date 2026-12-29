//! Interactive static mesh inspection. Coalesce fast drags into one pending view.
use super::{Drag, Preview, img_el, render_rgba_owned, small};
use crate::{app::Browser, theme::*};
use gpui::{prelude::*, *};
use std::{rc::Rc, sync::Arc};
use vnab_core::browse::{Body, mesh::Camera};

#[derive(Default)]
pub(super) struct State {
    id: Rc<()>,
    camera: Camera,
    viewpoint: Option<usize>,
    busy: bool,
    image: Option<Arc<RenderImage>>,
    error: Option<String>,
}
impl State {
    pub fn orbit(&mut self, dx: f32, dy: f32) {
        self.viewpoint = None;
        self.camera.yaw = (self.camera.yaw + dx * 0.01).rem_euclid(std::f32::consts::TAU);
        self.camera.pitch = (self.camera.pitch + dy * 0.01).clamp(-1.57, 1.57);
    }
    pub fn pan(&mut self, dx: f32, dy: f32, side: f32) {
        self.viewpoint = None;
        let scale = side.max(1.) * self.camera.zoom;
        for (offset, delta) in self.camera.pan.iter_mut().zip([dx, dy]) {
            *offset = (*offset + delta / scale).clamp(-1., 1.);
        }
    }
    pub fn release(self, cx: &mut App) {
        if let Some(image) = self.image {
            cx.drop_image(image, None);
        }
    }
}
fn request(p: &Preview) -> (Camera, Option<usize>, u32) {
    (p.mesh.camera, p.mesh.viewpoint, if matches!(p.drag, Some(Drag::Mesh { .. })) { 448 } else { 1024 })
}
pub(super) fn refresh(this: &mut Browser, cx: &mut Context<Browser>) {
    let Some(p) = this.preview.as_mut() else { return };
    let Body::Mesh(data) = &p.content.body else { return };
    cx.notify();
    if p.mesh.busy {
        return;
    }
    p.mesh.busy = true;
    let data = data.clone();
    let id = p.mesh.id.clone();
    let (camera, viewpoint, side) = request(p);
    let job = cx.background_executor().spawn(async move {
        let frame = match viewpoint {
            Some(index) => data.draw_viewpoint(index, camera, side),
            None => data.draw(camera, side),
        };
        frame.and_then(|f| render_rgba_owned(f.width, f.height, f.pixels))
    });
    cx.spawn(async move |weak, cx| {
        let result = job.await;
        let _ = weak.update(cx, |this, cx| {
            let Some(p) = this.preview.as_mut().filter(|p| Rc::ptr_eq(&p.mesh.id, &id)) else { return };
            p.mesh.busy = false;
            match result {
                Ok(img) => {
                    if let Some(old) = p.mesh.image.replace(img) {
                        cx.drop_image(old, None);
                    }
                    p.mesh.error = None;
                }
                Err(err) => p.mesh.error = Some(err.to_string()),
            }
            if request(p) != (camera, viewpoint, side) {
                refresh(this, cx);
            }
            cx.notify();
        });
    })
    .detach();
}

pub(super) fn view(p: &Preview, cx: &mut Context<Browser>) -> AnyElement {
    let camera = p.mesh.camera;
    let mut tools = div().flex().flex_wrap().items_center().gap(px(5.)).p(px(6.)).flex_none();
    let Body::Mesh(model) = &p.content.body else { return tools.into_any_element() };
    let maps = !model.textures.is_empty();
    let active = if camera.wire {
        1
    } else if camera.textured && maps {
        5
    } else {
        0
    };
    for (i, label) in [
        (5, tr!("贴图", "Texture")),
        (0, tr!("实体", "Solid")),
        (1, tr!("线框", "Wire")),
        (2, "−"),
        (3, "+"),
        (4, tr!("复位", "Reset")),
        (6, tr!("剖切−", "Cut−")),
        (7, tr!("剖切+", "Cut+")),
    ] {
        if (i == 5 && !maps) || (i >= 6 && (!model.scene || p.mesh.viewpoint.is_some())) || (matches!(i, 2 | 3) && p.mesh.viewpoint.is_some()) {
            continue;
        }
        tools = tools.child(chip(("mesh-view", i as usize), label, i == active).on_click(cx.listener(move |this, _, _, cx| {
            let Some(p) = this.preview.as_mut() else { return };
            let c = &mut p.mesh.camera;
            match i {
                0 | 1 | 5 => {
                    c.wire = i == 1;
                    c.textured = i == 5;
                }
                6 => c.cut = (c.cut - 0.05).max(0.),
                7 => c.cut = (c.cut + 0.05).min(0.95),
                2 => c.zoom = (c.zoom / 1.25).max(0.1),
                3 => c.zoom = (c.zoom * 1.25).min(32.0),
                _ => {
                    *c = Camera::default();
                    p.mesh.viewpoint = None;
                }
            }
            refresh(this, cx);
        })));
    }
    if model.environment.active() && !camera.wire {
        tools = tools.child(
            chip(
                ("mesh-view", 8usize),
                if p.mesh.viewpoint.is_some() && model.environment.fog.is_some() { tr!("灯光与雾", "Lighting & fog") } else { tr!("灯光", "Lighting") },
                camera.lighting,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                let Some(p) = this.preview.as_mut() else { return };
                p.mesh.camera.lighting = !p.mesh.camera.lighting;
                refresh(this, cx);
            })),
        );
    }
    if model.scene && p.mesh.viewpoint.is_none() {
        tools = tools.child(small(format!("{:.0}%", camera.cut * 100.)));
    }
    if let Some(layout) = &model.layout {
        let mut row = div().flex().flex_wrap().items_center().gap(px(5.)).p(px(6.)).flex_none().child(small(tr!("场景", "Layout")));
        for (i, (value, label)) in layout.options.iter().enumerate() {
            let key = layout.setting.clone();
            let value = value.clone();
            row = row.child(chip(("mesh-layout", i), label.clone(), layout.selected == value).on_click(cx.listener(move |this, _, _, cx| {
                let value = value.clone();
                let key = key.clone();
                this.guard(cx, move |this, cx| {
                    let Some(game) = this.current_game() else { return };
                    let engine = game.engine();
                    let declared = engine
                        .settings()
                        .into_iter()
                        .any(|f| f.key == key && matches!(f.kind,vnab_core::browse::SettingKind::Choice{options,..} if options.iter().any(|(v,_)|v==&value)));
                    if !declared {
                        return;
                    }
                    this.settings.engine.entry(engine.id().to_string()).or_default().insert(key, toml::Value::String(value));
                    this.save_settings();
                    this.reload_preview(cx);
                    cx.notify();
                });
            })));
        }
        tools = tools.child(row.w_full());
    }
    if !model.viewpoints.is_empty() {
        let mut row = div().flex().flex_wrap().items_center().gap(px(5.)).p(px(6.)).flex_none();
        for index in 0..=model.viewpoints.len() {
            let selected = index.checked_sub(1);
            let label = selected.map(|i| model.viewpoints[i].name.clone()).unwrap_or_else(|| tr!("自由视角", "Orbit").into());
            row = row.child(chip(("mesh-camera", index), label, p.mesh.viewpoint == selected).on_click(cx.listener(move |this, _, _, cx| {
                if let Some(p) = this.preview.as_mut() {
                    p.mesh.viewpoint = selected;
                }
                refresh(this, cx);
            })));
        }
        tools = tools.child(row.w_full());
    }
    let content = if let Some(err) = &p.mesh.error {
        small(err.clone()).into_any_element()
    } else if let Some(image) = &p.mesh.image {
        img_el(image.clone()).size_full().object_fit(ObjectFit::Contain).into_any_element()
    } else {
        small(tr!("正在绘制模型…", "Rendering mesh…")).into_any_element()
    };
    let bounds = p.stage.clone();
    let stage = div()
        .relative()
        .child(
            canvas(
                move |b, window, _| {
                    bounds.set(b);
                    crate::touch::no_pan(window, b);
                },
                |_, (), _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .id("mesh-viewport")
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .bg(rgb(0x20242b))
        .child(content)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                let Some(p) = this.preview.as_mut() else { return };
                if ev.click_count >= 2 {
                    p.mesh.camera = Camera::default();
                    p.mesh.viewpoint = None;
                    refresh(this, cx);
                } else {
                    p.drag = Some(Drag::Mesh { last: ev.position, pan: ev.modifiers.shift });
                }
                cx.stop_propagation();
            }),
        )
        .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
            let Some(p) = this.preview.as_mut() else { return };
            p.mesh.viewpoint = None;
            let dy = f32::from(ev.delta.pixel_delta(px(20.)).y);
            p.mesh.camera.zoom = (p.mesh.camera.zoom * (dy / 160.).exp()).clamp(0.1, 32.);
            refresh(this, cx);
            cx.stop_propagation();
        }));
    div()
        .size_full()
        .flex()
        .flex_col()
        .child(tools.child(small(format!("{:.0}%", camera.zoom * 100.))))
        .child(stage)
        .child(
            small(tr!("拖动旋转 · Shift 拖动平移 · 滚轮缩放 · 双击复位", "Drag to orbit · Shift-drag to pan · Scroll to zoom · Double-click to reset"))
                .p(px(6.)),
        )
        .into_any_element()
}
