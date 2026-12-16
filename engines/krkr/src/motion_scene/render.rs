//! 世界坐标到固定画布。先模型内部绘制，再按世界深度合成，保留模板索引。
use super::{
    Scene, actor_state,
    layout::{Camera, Placement},
};
use crate::{compose::Cache, game::Game, images::Image};
use anyhow::{Result, ensure};
use vnab_core::Task;
use vnab_model::{
    raster::{self, Draw},
    texture::{Image as TextureImage, Texture},
};

/// world.tjs: cameraoffsetz=-100；人物zorderMove/zorderZoom，stage仅zorderMove。
fn point(p: [f32; 2], place: &Placement, camera: &Camera, depth_move: bool, depth_zoom: bool, canvas: [u32; 2], scale: f64) -> [f32; 2] {
    let a = (-place.rotate).to_radians();
    let (sin, cos) = a.sin_cos();
    let (x, y) = (f64::from(p[0]) * place.zoom[0] / 100.0, f64::from(p[1]) * place.zoom[1] / 100.0);
    let local = [x * cos - y * sin, x * sin + y * cos];
    let depth = if depth_move { (100.0 - camera.z + place.z) / 100.0 } else { 1.0 };
    let extra = if depth_move && !depth_zoom { (100.0 - camera.z + place.z) / (100.0 - camera.z) } else { 1.0 };
    let origin = [camera.origin[0], -camera.origin[1]];
    let position = [place.x - camera.x - origin[0], -place.y + camera.y - origin[1]];
    let (x, y) = ((position[0] + local[0] * extra) * camera.zoom / 100.0 / depth, (position[1] + local[1] * extra) * camera.zoom / 100.0 / depth);
    let (sin, cos) = camera.rotate.to_radians().sin_cos();
    let p = [x * cos - y * sin + origin[0] + camera.shift[0], x * sin + y * cos + origin[1] - camera.shift[1]];
    let center = [camera.zoom_center[0], -camera.zoom_center[1]];
    [
        ((p[0] - center[0]) * camera.axis_zoom[0] / 100.0 + center[0] + f64::from(canvas[0]) / 2.0) as f32 * scale as f32,
        ((p[1] - center[1]) * camera.axis_zoom[1] / 100.0 + center[1] + f64::from(canvas[1]) / 2.0) as f32 * scale as f32,
    ]
}
fn quad(width: f32, height: f32, texture: usize) -> Draw {
    Draw {
        points: vec![[-width / 2.0, -height / 2.0], [width / 2.0, -height / 2.0], [-width / 2.0, height / 2.0], [width / 2.0, height / 2.0]],
        uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
        indices: vec![0, 1, 2, 1, 3, 2],
        texture,
        opacity: 1.0,
        multiply: [1.0; 3],
        ..Draw::default()
    }
}
struct Layer {
    name: String,
    placement: Placement,
    modes: super::profile::Modes,
    draws: Vec<Vec<Draw>>,
    textures: Vec<Texture>,
}

pub(super) fn render(scene: &Scene, game: &Game, cache: &Cache, max: u32, animated: bool, task: &Task) -> Result<(Vec<Image>, u32)> {
    ensure!(scene.source.view.problems.is_empty(), "scene layout: {}", scene.source.view.problems.join("; "));
    ensure!(max > 0 && scene.canvas.into_iter().all(|n| n > 0 && n <= 8192), "invalid scene canvas");
    let cam = &scene.source.view.camera;
    ensure!(cam.zoom > 0.0 && cam.z < 100.0, "scene camera is outside visible range");
    let scale = (f64::from(max) / f64::from(scene.canvas[0].max(scene.canvas[1]))).min(1.0);
    let size = scene.canvas.map(|n| (f64::from(n) * scale).round().max(1.0) as u32);
    let mut actors = Vec::new();
    let mut ticks = 1;
    for (i, actor) in scene.source.actors.iter().enumerate() {
        task.check()?;
        let mut state = actor_state(actor);
        if let Some((selected, name)) = &scene.selection {
            if *selected == i {
                state.timeline = Some(name.clone());
            }
        }
        let p = state.package(game, cache, task)?;
        let play = state.play(&p)?;
        ticks = ticks.max(p.model.length(&play).min(7201));
        actors.push((actor, p, play));
    }
    let frame_bytes = u64::from(size[0]) * u64::from(size[1]) * 4;
    let cap = (256u64 * 1024 * 1024 / frame_bytes.max(1)).clamp(1, 90) as usize;
    let step = if animated { ticks.div_ceil(cap).max(1) } else { 1 };
    let count = if animated { ticks.div_ceil(step) } else { 1 };
    let mut layers = Vec::new();
    for image in scene.source.view.images.values() {
        task.check()?;
        let b = game.picture(image.source.archive, image.source.index)?;
        let image_data = crate::images::decode(&b)?;
        let w = image_data.width;
        let h = image_data.height;
        let tex = Texture::new(TextureImage { width: w, height: h, rgba: image_data.rgba }, false, 0);
        layers.push(Layer {
            name: image.source.path.clone(),
            placement: image.placement.clone(),
            modes: image.modes,
            draws: vec![vec![quad(w as f32, h as f32, 0)]],
            textures: vec![tex],
        });
    }
    for (actor, p, play) in actors {
        let placement = scene.source.view.actors.get(&actor.person).cloned().unwrap_or_default();
        ensure!(100.0 - cam.z + placement.z > 0.0, "actor {} is behind the camera", actor.person);
        let textures = p.model.textures(&p.psb, 0)?;
        let draws = p.draws_with_values(&play, step, count, &actor.values, task)?;
        let modes = scene.source.view.modes.get("*actor").copied().ok_or_else(|| anyhow::anyhow!("scene actor class missing"))?;
        layers.push(Layer { name: actor.person.clone(), placement, modes, draws, textures });
    }
    layers.sort_by(|a, b| b.placement.z.total_cmp(&a.placement.z).then_with(|| a.placement.order.total_cmp(&b.placement.order)));
    let mut textures = vec![Texture::new(TextureImage { width: 1, height: 1, rgba: vec![0, 0, 0, 255] }, false, 0)];
    let mut offsets = Vec::new();
    for layer in &mut layers {
        offsets.push(textures.len());
        textures.append(&mut layer.textures);
    }
    let mut output = Vec::new();
    for frame in 0..count {
        task.check()?;
        let mut black = quad(size[0] as f32, size[1] as f32, 0);
        for p in &mut black.points {
            p[0] += size[0] as f32 / 2.0;
            p[1] += size[1] as f32 / 2.0;
        }
        let mut draws = vec![black];
        for (layer, &texture_offset) in layers.iter().zip(&offsets) {
            let draw_offset = draws.len();
            let current = layer.draws.get(frame).unwrap_or(&layer.draws[0]);
            for d in current {
                let mut d = d.clone();
                d.texture += texture_offset;
                for (indices, _) in &mut d.masks {
                    for i in indices {
                        *i += draw_offset;
                    }
                }
                for p in &mut d.points {
                    ensure!(p.iter().all(|v| v.is_finite()), "nonfinite model vertex {}: {p:?}, texture {}, hidden {}", layer.name, d.texture, d.hidden);
                    let mut camera = cam.clone();
                    if !layer.modes.camera {
                        camera.x = 0.0;
                        camera.y = 0.0;
                        camera.z = 0.0;
                        camera.zoom = 100.0;
                        camera.rotate = 0.0;
                        camera.origin = [0.0; 2];
                    }
                    if !layer.modes.shift {
                        camera.shift = [0.0; 2];
                        camera.axis_zoom = [100.0; 2];
                    }
                    *p = point(*p, &layer.placement, &camera, layer.modes.depth_move, layer.modes.depth_zoom, scene.canvas, scale);
                }
                d.opacity *= (layer.placement.opacity / 255.0).clamp(0.0, 1.0) as f32;
                if d.mosaic > 0.0 {
                    if scene.raw_pixels {
                        d.hidden = true;
                    } else {
                        d.mosaic = (f64::from(size[0]) / 100.0).round().max(1.0) as f32;
                    }
                }
                draws.push(d);
            }
        }
        let image = raster::render(size[0], size[1], &draws, &textures)?;
        output.push(Image { width: image.width, height: image.height, rgba: image.rgba });
    }
    Ok((output, (1000.0 * step as f64 / 60.0).round().max(1.0) as u32))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn world_position_camera_perspective_and_rotation() {
        let canvas = [1280, 720];
        let mut p = Placement { x: 100.0, y: 50.0, ..Placement::default() };
        let mut c = Camera::default();
        assert_eq!(point([0.0, 0.0], &p, &c, true, true, canvas, 1.0), [740.0, 310.0]);
        p.z = 100.0;
        assert_eq!(point([100.0, 0.0], &p, &c, true, true, canvas, 1.0), [740.0, 335.0]);
        assert_eq!(point([100.0, 0.0], &p, &c, true, false, canvas, 1.0), [790.0, 335.0]);
        p.z = 0.0;
        p.rotate = 90.0;
        let v = point([100.0, 0.0], &p, &c, true, true, canvas, 1.0);
        assert!((v[1] - 210.0).abs() < 0.001);
        c.x = 100.0;
        c.y = 50.0;
        c.zoom = 200.0;
        c.shift = [10.0, 20.0];
        assert_eq!(point([0.0, 0.0], &p, &c, true, true, canvas, 1.0), [650.0, 340.0]);
    }
}
