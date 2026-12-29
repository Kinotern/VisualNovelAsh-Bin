//! Perspective inspection from an authored camera component.
use super::{Albedo, Camera, Frame, Mesh, Surface, Viewpoint, environment::Pass};
use anyhow::{Context, Result, ensure};

const NEAR: f32 = 1.;
type Vertex = [f32; 5];

struct Target<'a> {
    pass: Pass<'a>,
    surface: Surface,
    face: usize,
    width: usize,
    height: usize,
    depth: Vec<f32>,
    rgba: Vec<u8>,
    budget: usize,
}
impl Target<'_> {
    fn triangle(&mut self, [a, b, c]: [Vertex; 3], tex: Option<&Albedo>, wire: bool) -> Result<()> {
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let ex = c[0] - a[0];
        let ey = c[1] - a[1];
        let area = dx * ey - dy * ex;
        if !area.is_finite() || area.abs() < 1e-6 {
            return Ok(());
        }
        let bounds = |j: usize, n: usize| {
            let low = a[j].min(b[j]).min(c[j]).floor() as usize;
            let high = a[j].max(b[j]).max(c[j]).ceil() as usize;
            low.min(n)..high.min(n)
        };
        let xs = bounds(0, self.width);
        let ys = bounds(1, self.height);
        let cost = xs.len() * ys.len();
        if cost == 0 {
            return Ok(());
        }
        ensure!(cost <= self.budget, "camera overdraw limit");
        self.budget -= cost;
        let shade = if wire { [55, 67, 82, 255] } else { [147, 165, 188, 255] };
        let r = 0.85 / area.abs();
        let edge = [r * ex.hypot(ey), r * dx.hypot(dy), r * (dx - ex).hypot(dy - ey)];
        let inv = area.recip();
        for y in ys {
            let sy = y as f32 + 0.5 - a[1];
            for x in xs.clone() {
                let sx = x as f32 + 0.5 - a[0];
                let u = (sx * ey - sy * ex) * inv;
                let v = (sy * dx - sx * dy) * inv;
                let w = 1. - u - v;
                if u < 0. || v < 0. || w < 0. {
                    continue;
                }
                let depth = w * a[2] + u * b[2] + v * c[2];
                let i = y * self.width + x;
                if depth <= self.depth[i] {
                    continue;
                }
                let color = if wire && (u < edge[0] || v < edge[1] || w < edge[2]) {
                    [110, 212, 255, 255]
                } else if let Some(t) = tex {
                    let uv = |k: usize| (w * a[k] + u * b[k] + v * c[k]) / depth;
                    t.sample(uv(3), uv(4), 1.)
                } else if matches!(self.surface, Surface::Blend { .. }) {
                    [255; 4]
                } else {
                    shade
                };
                if self.pass.write(i, self.face, depth, self.surface, color, &mut self.rgba[i * 4..i * 4 + 4]) {
                    self.depth[i] = depth;
                }
            }
        }
        Ok(())
    }
}

fn clip_near(input: [Vertex; 3], out: &mut [Vertex; 4]) -> usize {
    let mut len = 0;
    let mut a = input[2];
    for b in input {
        if (a[2] >= NEAR) != (b[2] >= NEAR) {
            let t = (NEAR - a[2]) / (b[2] - a[2]);
            out[len] = std::array::from_fn(|i| if i == 2 { NEAR } else { a[i] + (b[i] - a[i]) * t });
            len += 1;
        }
        if b[2] >= NEAR {
            out[len] = b;
            len += 1;
        }
        a = b;
    }
    len
}
fn at(view: &Viewpoint, [x, y, z, u, v]: Vertex) -> Vertex {
    let d = std::array::from_fn::<_, 3, _>(|i| [x, y, z][i] - view.position[i]);
    let dot = |a: [f32; 3]| a[0] * d[0] + a[1] * d[1] + a[2] * d[2];
    [dot(view.axes[0]), dot(view.axes[1]), dot(view.axes[2]), u, v]
}
impl Mesh {
    /// Use the stored horizontal FOV in a 16:9 preview viewport.
    pub fn draw_viewpoint(&self, index: usize, camera: Camera, side: u32) -> Result<Frame> {
        self.check()?;
        ensure!((32..=2048).contains(&side));
        let view = self.viewpoints.get(index).context("camera index")?;
        let width = side as usize;
        let height = width * 9 / 16;
        let mut target = Target {
            pass: Pass::new(self, width * height, camera.lighting && !camera.wire),
            surface: Surface::Opaque,
            face: 0,
            width,
            height,
            depth: vec![0.; width * height],
            rgba: vec![0; width * height * 4],
            budget: 200_000_000,
        };
        let points: Vec<_> = self.vertices.iter().map(|&v| at(view, v)).collect();
        let ax = width as f32 * 0.5;
        let ay = height as f32 * 0.5;
        let focal = ax / (view.fov.to_radians() * 0.5).tan();
        let project = |[x, y, z, u, v]: Vertex| {
            let iz = z.recip();
            [ax + x * focal * iz, ay + y * focal * iz, iz, u * iz, v * iz]
        };
        let mut group = 0;
        for (i, f) in self.faces.iter().enumerate() {
            if self.sections.get(group).is_some_and(|s| s.end as usize == i) {
                group += 1;
            }
            target.face = i;
            target.surface = if camera.textured && !camera.wire { self.sections.get(group).map_or(Surface::Opaque, |s| s.surface) } else { Surface::Opaque };
            if target.surface == Surface::Proxy {
                continue;
            }
            let p = f.map(|j| points[j as usize]);
            if p.iter().all(|v| v[2] < NEAR) {
                continue;
            }
            let tex = if camera.textured && !camera.wire { self.sections.get(group).and_then(|s| s.texture).map(|t| &self.textures[t as usize]) } else { None };
            if p.iter().all(|v| v[2] >= NEAR) {
                target.triangle(p.map(project), tex, camera.wire)?;
            } else {
                let mut clips = [[0.; 5]; 4];
                let n = clip_near(p, &mut clips);
                for j in 1..n.saturating_sub(1) {
                    target.triangle([clips[0], clips[j], clips[j + 1]].map(project), tex, camera.wire)?;
                }
            }
        }
        target.pass.finish(&mut target.rgba, &target.depth, Some(view.position), |i, iz| {
            let x = ((i % width) as f32 + 0.5 - ax) / focal;
            let y = ((i / width) as f32 + 0.5 - ay) / focal;
            std::array::from_fn(|j| view.position[j] + (view.axes[2][j] + x * view.axes[0][j] + y * view.axes[1][j]) / iz)
        });
        Ok(Frame { width: side, height: height as u32, channels: 4, pixels: target.rgba, delay_ms: 0 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clipping_and_perspective() -> Result<()> {
        let mut clips = [[0.; 5]; 4];
        let n = clip_near([[0., 1., 2., 1., 0.], [1., 0., 2., 1., 0.], [0., 0., 0., 0., 0.]], &mut clips);
        assert_eq!(n, 4);
        assert!(clips.iter().all(|v| v[2] >= NEAR));
        assert!(clips.iter().any(|v| v[2] == NEAR && v[3] == 0.5));
        let model = Mesh {
            vertices: vec![[2., -1., -1., 0., 0.], [2., 1., -1., 1., 0.], [0.5, 0., 1., 0.5, 1.]],
            faces: vec![[0, 1, 2]],
            viewpoints: vec![Viewpoint { name: "test".into(), position: [0.; 3], axes: [[0., 1., 0.], [0., 0., -1.], [1., 0., 0.]], fov: 80. }],
            ..Mesh::default()
        };
        let image = model.draw_viewpoint(0, Camera::default(), 128)?;
        image.check()?;
        assert_eq!(image.height, 72);
        assert!(image.pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
        assert!(model.draw_viewpoint(1, Camera::default(), 128).is_err());
        Ok(())
    }
}
