//! Bounded CPU preview, not an Unreal shader interpreter. World units are cm.
use super::Mesh;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

type V = [f32; 3];

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Surface {
    #[default]
    Opaque,
    Masked,
    // Depth-only geometry or a media plane without a bound frame.
    Proxy,
    Blend {
        tint: [u8; 3],
        opacity: u8,
        additive: bool,
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fog {
    pub height: f32,
    pub half_height: f32,
    pub distance: f32,
    pub color: V,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Source {
    Sun,
    Point,
    Spot { inner_cos: f32, outer_cos: f32 },
    Rect,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Light {
    pub source: Source,
    pub position: V,
    pub direction: V,
    pub power: f32,
    pub radius: Option<f32>,
    pub color: V,
}
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
pub struct Environment {
    pub lights: Vec<Light>,
    pub fog: Option<Fog>,
}
fn dot(a: V, b: V) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn sub(a: V, b: V) -> V {
    std::array::from_fn(|i| a[i] - b[i])
}
impl Environment {
    pub fn active(&self) -> bool {
        !self.lights.is_empty() || self.fog.is_some()
    }
    pub(super) fn check(&self) -> Result<()> {
        ensure!(self.lights.len() <= 64, "light count");
        let color = |a: V| a.iter().all(|x| (0.0..=10000.).contains(x));
        if let Some(f) = &self.fog {
            ensure!(f.height.abs() < 1e8 && (0.001..=1e8).contains(&f.half_height) && (0.001..=1e8).contains(&f.distance) && color(f.color), "fog parameters");
        }
        for l in &self.lights {
            ensure!(
                l.position.iter().all(|x| x.abs() < 1e8)
                    && (dot(l.direction, l.direction) - 1.).abs() < 0.01
                    && l.radius.is_none_or(|x| (0.001..=1e8).contains(&x))
                    && color(l.color)
                    && (0.0..=1e9).contains(&l.power),
                "light parameters"
            );
            if let Source::Spot { inner_cos, outer_cos } = l.source {
                ensure!((0.0..=1.).contains(&outer_cos) && (outer_cos..=1.).contains(&inner_cos), "spot cone");
            }
        }
        Ok(())
    }

    // Two-sided diffuse term: the resident LOD does not carry the material's
    // tangent-space normal in this preview. Only shade the final visible face.
    fn shade(&self, pos: V, normal: V, eye: Option<V>, pixel: &mut [u8]) {
        let mut rgb = [if self.lights.iter().all(|l| matches!(l.source, Source::Point)) { 1. } else { 0.22 }; 3];
        for l in &self.lights {
            let weight = if matches!(l.source, Source::Sun) {
                l.power.sqrt() * 0.65 * dot(l.direction, normal).abs()
            } else {
                let delta = sub(pos, l.position);
                let d2 = dot(delta, delta).max(0.01);
                let attenuation = if let Some(radius) = l.radius {
                    if d2 >= radius * radius {
                        continue;
                    }
                    (1. - (d2 / (radius * radius)).powi(2)).powi(2)
                } else {
                    1.
                };
                let ray = delta.map(|x| x / d2.sqrt());
                let cos = dot(ray, l.direction);
                let cone = match l.source {
                    Source::Spot { inner_cos, outer_cos } => ((cos - outer_cos) / (inner_cos - outer_cos).max(1e-5)).clamp(0., 1.).powi(2),
                    Source::Rect => cos.max(0.),
                    _ => 1.,
                };
                // Softened attenuation; authored units and exposure vary by light.
                attenuation * cone * dot(normal, ray).abs() * l.power * 24. / (d2 + 2500.)
            };
            for (x, c) in rgb.iter_mut().zip(l.color) {
                *x += weight * c;
            }
        }
        for i in 0..3 {
            rgb[i] = (pixel[i] as f32 / 255.).powi(2) * rgb[i].min(4.);
        }
        if let (Some(f), Some(eye)) = (&self.fog, eye) {
            let ray = sub(pos, eye);
            let rho = ((f.height - (pos[2] + eye[2]) * 0.5) / f.half_height).clamp(-16., 4.).exp2();
            let opacity = 1. - (-dot(ray, ray).sqrt() * rho / f.distance).exp();
            for (x, c) in rgb.iter_mut().zip(f.color) {
                *x += opacity * (c / (1. + c) - *x);
            }
        }
        for i in 0..3 {
            pixel[i] = (rgb[i].max(0.).sqrt() * 255. + 0.5) as u8;
        }
    }
}

#[derive(Clone, Copy)]
struct Overlay {
    z: f32,
    rgba: [u8; 4],
    add: bool,
}

/// Store only the closest translucent shell, separately from opaque depth.
/// This avoids double tint from front/back faces and is order-independent
/// for distinct depths. Full overlapping translucent stacks are not simulated.
pub(super) struct Pass<'a> {
    mesh: &'a Mesh,
    visible: Vec<u32>,
    overlays: Vec<Overlay>,
}
impl<'a> Pass<'a> {
    pub fn new(mesh: &'a Mesh, size: usize, lit: bool) -> Self {
        let visible = if lit && mesh.environment.active() { vec![0; size] } else { vec![] };
        let overlays = if mesh.sections.iter().any(|s| matches!(s.surface, Surface::Blend { .. })) {
            vec![Overlay { z: f32::NEG_INFINITY, rgba: [0; 4], add: false }; size]
        } else {
            vec![]
        };
        Self { mesh, visible, overlays }
    }
    pub fn write(&mut self, i: usize, face: usize, z: f32, surface: Surface, mut color: [u8; 4], dst: &mut [u8]) -> bool {
        match surface {
            Surface::Proxy => return false,
            Surface::Masked if color[3] < 85 => return false,
            Surface::Blend { tint, opacity, additive } => {
                let p = &mut self.overlays[i];
                let alpha = (color[3] as u16 * opacity as u16 / 255) as u8;
                if z > p.z && alpha != 0 {
                    for j in 0..3 {
                        color[j] = (color[j] as u16 * tint[j] as u16 / 255) as u8;
                    }
                    color[3] = alpha;
                    *p = Overlay { z, rgba: color, add: additive };
                }
                return false;
            }
            _ => {}
        }
        if let Some(f) = self.visible.get_mut(i) {
            *f = face as u32;
        }
        color[3] = 255;
        dst.copy_from_slice(&color);
        true
    }
    pub fn finish(self, rgba: &mut [u8], depth: &[f32], eye: Option<V>, point: impl Fn(usize, f32) -> V) {
        if self.visible.is_empty() && self.overlays.is_empty() {
            return;
        }
        for (i, pixel) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if pixel[3] != 0
                && let Some(&face) = self.visible.get(i)
            {
                let [a, b, c] = self.mesh.faces[face as usize].map(|j| {
                    let [x, y, z, ..] = self.mesh.vertices[j as usize];
                    [x, y, z]
                });
                let [x, y, z] = sub(b, a);
                let [u, v, w] = sub(c, a);
                let n = [y * w - z * v, z * u - x * w, x * v - y * u];
                let len = dot(n, n).sqrt().max(1e-12);
                self.mesh.environment.shade(point(i, depth[i]), n.map(|x| x / len), eye, pixel);
            }
            if let Some(p) = self.overlays.get(i)
                && p.z > depth[i]
            {
                if pixel[3] == 0 {
                    pixel.copy_from_slice(&p.rgba);
                    continue;
                }
                let t = p.rgba[3] as f32 / 255.;
                for (dst, src) in pixel[..3].iter_mut().zip(p.rgba) {
                    let d = *dst as f32;
                    *dst = (d + t * (src as f32 - if p.add { 0. } else { d }) + 0.5) as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browse::mesh::{Albedo, Camera, Section, Viewpoint};
    #[test]
    fn layered_depth_and_mask() -> Result<()> {
        let mut m = Mesh {
            vertices: [1.5, 2., 3.].into_iter().flat_map(|z| [[z, -3., -3., 0., 0.], [z, 3., -3., 0., 0.], [z, 0., 3., 0., 0.]]).collect(),
            faces: vec![[0, 1, 2], [3, 4, 5], [6, 7, 8]],
            sections: vec![
                Section { end: 1, surface: Surface::Proxy, texture: None },
                Section { end: 2, surface: Surface::Blend { opacity: 128, tint: [255, 0, 0], additive: false }, texture: None },
                Section { end: 3, surface: Surface::Opaque, texture: Some(0) },
            ],
            textures: vec![Albedo { name: "t".into(), width: 1, height: 1, rgba: vec![0, 0, 255, 0] }],
            viewpoints: vec![Viewpoint { name: "test".into(), position: [0.; 3], axes: [[0., 1., 0.], [0., 0., -1.], [1., 0., 0.]], fov: 80. }],
            ..Default::default()
        };
        let center = |m: &Mesh| -> Result<[u8; 4]> { Ok(m.draw_viewpoint(0, Camera::default(), 64)?.pixels.as_chunks::<4>().0[18 * 64 + 32]) };
        assert_eq!(center(&m)?, [128, 0, 127, 255]);
        m.sections[0].surface = Surface::Masked;
        m.sections[0].texture = Some(0);
        assert_eq!(center(&m)?, [128, 0, 127, 255]);
        m.textures[0].rgba[3] = 255;
        assert_eq!(center(&m)?, [0, 0, 255, 255]);
        m.environment.fog = Some(Fog { height: 0., half_height: 20., distance: 1., color: [1.; 3] });
        assert!(center(&m)?[0] > 0);
        m.environment.fog.as_mut().unwrap().distance = 0.;
        assert!(m.check().is_err());
        Ok(())
    }
}
