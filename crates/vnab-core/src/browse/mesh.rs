//! Static triangle mesh shared by read-only previews. Coordinates are Z-up.
use super::Frame;
#[path = "mesh_environment.rs"]
mod environment;
#[path = "mesh_camera.rs"]
mod perspective;
use anyhow::{Result, ensure};
pub use environment::{Environment, Fog, Light, Source, Surface};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq)]
pub struct Albedo {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}
impl Albedo {
    fn sample(&self, u: f32, v: f32, light: f32) -> [u8; 4] {
        let axis = |x: f32, n: u32| ((x.rem_euclid(1.) * n as f32) as usize).min(n as usize - 1);
        let i = (axis(v, self.height) * self.width as usize + axis(u, self.width)) * 4;
        let channel = |j: usize| (self.rgba[i + j] as f32 * light) as u8;
        [channel(0), channel(1), channel(2), self.rgba[i + 3]]
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Section {
    /// Exclusive end in the main triangle buffer. Implicit start = previous end.
    pub end: u32,
    pub texture: Option<u32>,
    pub surface: Surface,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Viewpoint {
    pub name: String,
    pub position: [f32; 3],
    /// Camera space axes: right, down, forward.
    pub axes: [[f32; 3]; 3],
    pub fov: f32,
}
/// Optional scene layout selector backed by a declared engine setting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayoutSelect {
    pub setting: String,
    pub selected: String,
    pub options: Vec<(String, String)>,
}
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Mesh {
    /// Position XYZ and primary texture coordinates UV.
    pub vertices: Vec<[f32; 5]>,
    pub faces: Vec<[u32; 3]>,
    pub textures: Vec<Albedo>,
    pub sections: Vec<Section>,
    pub scene: bool,
    pub environment: Environment,
    pub viewpoints: Vec<Viewpoint>,
    pub layout: Option<LayoutSelect>,
}

impl Mesh {
    pub const MAX_VERTICES: usize = 1_000_000;
    pub const MAX_FACES: usize = 2_000_000;
    pub const MAX_TEX_BYTES: usize = 96 << 20;
    pub fn check(&self) -> Result<()> {
        ensure!(self.textures.len() <= 256 && self.sections.len() <= 65536);
        self.environment.check()?;
        ensure!(self.viewpoints.len() <= 128);
        if let Some(l) = &self.layout {
            ensure!(
                self.scene
                    && l.setting.len() <= 128
                    && l.options.len() <= 16
                    && l.options.iter().all(|(v, name)| !v.is_empty() && v.len() <= 128 && name.len() <= 256)
                    && l.options.iter().any(|(v, _)| v == &l.selected),
                "invalid scene selector"
            );
        }
        for v in &self.viewpoints {
            ensure!(v.name.len() <= 4096 && (5.0..=175.).contains(&v.fov) && v.position.iter().all(|x| x.is_finite() && x.abs() < 1e8), "invalid camera");
            ensure!(
                v.axes.iter().all(|a| a.iter().map(|x| x * x).sum::<f32>().is_finite() && (a.iter().map(|x| x * x).sum::<f32>() - 1.).abs() < 0.01),
                "invalid camera axis"
            );
            for i in 0..3 {
                for j in i + 1..3 {
                    ensure!(v.axes[i].iter().zip(v.axes[j]).map(|(a, b)| a * b).sum::<f32>().abs() < 0.01, "non-orthogonal camera");
                }
            }
        }
        let mut bytes = 0;
        for t in &self.textures {
            ensure!(
                (1..=4096).contains(&t.width) && (1..=4096).contains(&t.height) && t.rgba.len() == (t.width * t.height * 4) as usize && t.name.len() <= 4096,
                "invalid texture"
            );
            bytes += t.rgba.len();
            ensure!(bytes <= Self::MAX_TEX_BYTES);
        }
        let mut last = 0;
        for s in &self.sections {
            ensure!(s.end > last && s.texture.is_none_or(|i| (i as usize) < self.textures.len()), "invalid mesh section");
            last = s.end;
        }
        ensure!(self.sections.is_empty() || last as usize == self.faces.len(), "incomplete mesh sections");
        let factor = if self.scene { 3 } else { 1 };
        ensure!(
            (3..=Self::MAX_VERTICES * factor).contains(&self.vertices.len()) && (1..=Self::MAX_FACES * factor).contains(&self.faces.len()),
            "invalid mesh size"
        );
        ensure!(self.vertices.iter().flatten().all(|x| x.is_finite() && x.abs() < 1e15), "invalid mesh coordinate");
        ensure!(self.faces.iter().flatten().all(|&i| (i as usize) < self.vertices.len()), "invalid mesh index");
        Ok(())
    }
    #[must_use]
    pub fn byte_size(&self) -> usize {
        std::mem::size_of_val(&self.vertices[..])
            + std::mem::size_of_val(&self.faces[..])
            + std::mem::size_of_val(&self.sections[..])
            + self.textures.iter().map(|t| t.rgba.len() + t.name.len()).sum::<usize>()
    }

    pub fn obj(&self, task: &crate::Task) -> Result<Vec<u8>> {
        use std::io::Write;
        self.check()?;
        let mut out = Vec::new();
        writeln!(out, "# vnab static mesh; Y up, UV0")?;
        for (i, &[x, y, z, u, v]) in self.vertices.iter().enumerate() {
            if i % 4096 == 0 {
                task.check()?;
            }
            writeln!(out, "v {x} {z} {y}\nvt {u} {}", 1.0 - v)?;
        }
        for (i, face) in self.faces.iter().enumerate() {
            if i % 4096 == 0 {
                task.check()?;
            }
            let [a, b, c] = face.map(|n| n + 1);
            writeln!(out, "f {a}/{a} {b}/{b} {c}/{c}")?;
        }
        Ok(out)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Camera {
    pub yaw: f32,
    pub pitch: f32,
    pub zoom: f32,
    /// Camera-plane shift in fractions of the unzoomed viewport.
    pub pan: [f32; 2],
    pub wire: bool,
    pub textured: bool,
    pub cut: f32,
    pub lighting: bool,
}
impl Default for Camera {
    fn default() -> Self {
        Self { yaw: 0.68, pitch: 0.38, zoom: 1.0, pan: [0.; 2], wire: false, textured: true, cut: 0., lighting: true }
    }
}

impl Mesh {
    /// Orthographic inspection with a depth buffer. No engine shaders or game code.
    pub fn draw(&self, camera: Camera, side: u32) -> Result<Frame> {
        self.check()?;
        ensure!((32..=2048).contains(&side));
        let Camera { yaw, pitch, zoom, pan, wire, textured, cut, lighting } = camera;
        ensure!((0.0..=1.).contains(&cut));
        ensure!([yaw, pitch, zoom, pan[0], pan[1]].iter().all(|v| v.is_finite()));
        let mut lo = [f32::MAX; 3];
        let mut hi = [f32::MIN; 3];
        for v in &self.vertices {
            for i in 0..3 {
                lo[i] = lo[i].min(v[i]);
                hi[i] = hi[i].max(v[i]);
            }
        }
        let center = std::array::from_fn::<_, 3, _>(|i| (lo[i] + hi[i]) * 0.5);
        let (s, c) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();
        let mut points: Vec<_> = self
            .vertices
            .iter()
            .map(|v| {
                let [x, y, z] = std::array::from_fn(|i| v[i] - center[i]);
                let depth = x * s - y * c;
                [x * c + y * s, depth * sp - z * cp, depth * cp + z * sp]
            })
            .collect();
        let radius = points.iter().map(|[x, y, z]| x * x + y * y + z * z).fold(0.0_f32, f32::max).sqrt();
        ensure!(radius > 1e-12, "empty mesh bounds");
        let mid = side as f32 * 0.5;
        let zoom = zoom.clamp(0.1, 32.0);
        let scale = mid * 0.94 * zoom / radius;
        let [cx, cy] = pan.map(|offset| mid + offset.clamp(-1., 1.) * side as f32 * zoom);
        for p in &mut points {
            p[0] = cx + p[0] * scale;
            p[1] = cy + p[1] * scale;
            p[2] *= scale;
        }
        let near = if cut == 0. {
            f32::INFINITY
        } else {
            let (lo, hi) = points.iter().fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p[2]), b.max(p[2])));
            hi - (hi - lo) * cut
        };
        let n = side as usize;
        let mut depth = vec![f32::NEG_INFINITY; n * n];
        let mut pixels = vec![0u8; n * n * 4];
        // Prevent pathological overdraw from tying up a worker indefinitely.
        let mut budget = 160_000_000usize;
        let mut pass = environment::Pass::new(self, n * n, lighting && !wire);
        let mut group = 0;
        for (face_no, face) in self.faces.iter().enumerate() {
            if self.sections.get(group).is_some_and(|s| face_no == s.end as usize) {
                group += 1;
            }
            let surface = if textured && !wire { self.sections.get(group).map_or(Surface::Opaque, |s| s.surface) } else { Surface::Opaque };
            if surface == Surface::Proxy {
                continue;
            }
            let tex = if textured && !wire { self.sections.get(group).and_then(|s| s.texture).map(|id| &self.textures[id as usize]) } else { None };
            let [a, b, c] = face.map(|i| points[i as usize]);
            let [dx, dy, dz] = std::array::from_fn(|i| b[i] - a[i]);
            let [ex, ey, ez] = std::array::from_fn(|i| c[i] - a[i]);
            let (nx, ny, nz) = (dy * ez - dz * ey, dz * ex - dx * ez, dx * ey - dy * ex);
            if nz.abs() < 1e-6 {
                continue;
            }
            let bounds = |j: usize| {
                let min = a[j].min(b[j]).min(c[j]).floor() as usize;
                let max = a[j].max(b[j]).max(c[j]).ceil() as usize;
                min.min(n)..max.min(n)
            };
            let (xs, ys) = (bounds(0), bounds(1));
            if xs.is_empty() || ys.is_empty() {
                continue;
            }
            let cost = xs.len() * ys.len();
            ensure!(budget >= cost, "mesh overdraw limit");
            budget -= cost;
            let light = ((-0.35 * nx - 0.55 * ny + 0.75 * nz) / (nx * nx + ny * ny + nz * nz).sqrt()).abs();
            let shade = if wire { 0.31 } else { 0.32 + 0.68 * light };
            let fill = [(191. * shade) as u8, (214. * shade) as u8, (238. * shade) as u8, 255];
            let threshold = if wire {
                let r = 0.8 / nz.abs();
                [r * ex.hypot(ey), r * dx.hypot(dy), r * (ex - dx).hypot(ey - dy)]
            } else {
                [0.; 3]
            };
            for y in ys {
                let sy = y as f32 + 0.5 - a[1];
                for x in xs.clone() {
                    let sx = x as f32 + 0.5 - a[0];
                    let u = (sx * ey - sy * ex) / nz;
                    let v = (sy * dx - sx * dy) / nz;
                    let w = 1. - u - v;
                    if u < 0. || v < 0. || w < 0. {
                        continue;
                    }
                    let z = a[2] + u * dz + v * ez;
                    let i = y * n + x;
                    if z <= depth[i] || z > near {
                        continue;
                    }
                    let outline = u < threshold[0] || v < threshold[1] || w < threshold[2];
                    let rgba = if outline {
                        [110, 212, 255, 255]
                    } else if let Some(tex) = tex {
                        let coord =
                            |j: usize| w * self.vertices[face[0] as usize][j] + u * self.vertices[face[1] as usize][j] + v * self.vertices[face[2] as usize][j];
                        tex.sample(coord(3), coord(4), if lighting && self.environment.active() { 1. } else { 0.72 + 0.28 * light })
                    } else if matches!(surface, Surface::Blend { .. }) {
                        [255; 4]
                    } else {
                        fill
                    };
                    if pass.write(i, face_no, z, surface, rgba, &mut pixels[i * 4..i * 4 + 4]) {
                        depth[i] = z;
                    }
                }
            }
        }
        pass.finish(&mut pixels, &depth, None, |i, z| {
            let x = ((i % n) as f32 + 0.5 - cx) / scale;
            let y = ((i / n) as f32 + 0.5 - cy) / scale;
            let d = y * sp + z / scale * cp;
            [center[0] + x * c + d * s, center[1] + x * s - d * c, center[2] - y * cp + z / scale * sp]
        });
        Ok(Frame { width: side, height: side, channels: 4, pixels, delay_ms: 0 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn triangle() -> Mesh {
        Mesh { vertices: vec![[0., 0., 0., 0., 0.], [1., 0., 0., 1., 0.], [0., 0., 1., 0., 1.]], faces: vec![[0, 1, 2]], ..Mesh::default() }
    }

    #[test]
    fn mesh_draw_and_export() -> Result<()> {
        let m = triangle();
        let camera = Camera { yaw: 0., pitch: 0., ..Camera::default() };
        let solid = m.draw(camera, 128)?;
        solid.check()?;
        let coverage = |f: &Frame| f.pixels.as_chunks::<4>().0.iter().filter(|p| p[3] != 0).count();
        assert!(coverage(&solid) > 3000);
        let wire = m.draw(Camera { wire: true, ..camera }, 128)?;
        assert_eq!(coverage(&solid), coverage(&wire));
        assert!(solid.pixels != wire.pixels);
        assert!(coverage(&m.draw(Camera { zoom: 0.5, ..camera }, 128)?) < coverage(&solid) / 3);
        assert!(m.draw(Camera { pan: [0.15, 0.], ..camera }, 128)?.pixels != solid.pixels);
        assert!(m.draw(Camera { yaw: 1., ..camera }, 128)?.pixels != solid.pixels);
        let task = crate::Task::silent();
        let obj = String::from_utf8(m.obj(&task)?)?;
        assert!(obj.ends_with("v 0 1 0\nvt 0 0\nf 1/1 2/2 3/3\n"));
        task.cancel();
        assert!(m.obj(&task).is_err());
        Ok(())
    }

    #[test]
    fn mesh_base_color_and_cut() -> Result<()> {
        let mut m = triangle();
        m.textures = vec![Albedo { name: "test".into(), width: 2, height: 1, rgba: vec![255, 0, 0, 255, 0, 0, 255, 255] }];
        m.sections = vec![Section { end: 1, texture: Some(0), surface: Surface::Opaque }];
        let camera = Camera { yaw: 0., pitch: 0., ..Camera::default() };
        let f = m.draw(camera, 128)?;
        assert!(f.pixels.as_chunks::<4>().0.iter().any(|p| p[0] > 0 && p[1] == 0 && p[2] == 0));
        assert!(f.pixels.as_chunks::<4>().0.iter().any(|p| p[2] > 0 && p[0] == 0 && p[1] == 0));
        let plain = m.draw(Camera { textured: false, ..camera }, 128)?;
        assert_ne!(f.pixels, plain.pixels);
        let view = Camera { yaw: 0.6, ..camera };
        let before = m.draw(view, 128)?;
        let after = m.draw(Camera { cut: 0.5, ..view }, 128)?;
        assert!(before.pixels.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count() > after.pixels.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count());
        m.sections[0].texture = Some(1);
        assert!(m.check().is_err());
        m.sections[0].texture = Some(0);
        m.textures[0].rgba.pop();
        assert!(m.check().is_err());
        Ok(())
    }

    #[test]
    fn mesh_rejects_invalid_input() {
        let mut m = triangle();
        assert!(m.draw(Camera::default(), 2049).is_err());
        assert!(m.draw(Camera { pan: [f32::NAN, 0.], ..Camera::default() }, 128).is_err());
        m.faces[0][1] = 3;
        assert!(m.draw(Camera::default(), 128).is_err());
        m.faces[0][1] = 1;
        m.vertices[0][4] = f32::NAN;
        assert!(m.obj(&crate::Task::silent()).is_err());
        m.vertices.clear();
        assert!(m.check().is_err());
    }
}
