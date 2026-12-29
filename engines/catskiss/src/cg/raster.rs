//! CPU composition at the requested canvas size. Premultiplied interpolation
//! avoids dark fringes around Sprite cuts; only transformed bounds are visited.
use anyhow::{Context, Result, ensure};
use std::{collections::HashMap, sync::Arc};
use vnab_core::{Task, browse::Frame};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Blend {
    Over,
    LinearBurn,
    LinearDodge,
}
#[derive(Clone, Debug)]
pub(super) struct Draw {
    pub key: String,
    pub name: String,
    pub matrix: [f32; 6],
    pub color: [f32; 4],
    pub blend: Blend,
    pub base: [f32; 4],
    pub extra: [f32; 4],
}
fn pixel(f: &Frame, x: i32, y: i32) -> [f32; 4] {
    let x = x.clamp(0, f.width as i32 - 1) as usize;
    let y = y.clamp(0, f.height as i32 - 1) as usize;
    let i = (y * f.width as usize + x) * 4;
    let a = f32::from(f.pixels[i + 3]) / 255.;
    [f32::from(f.pixels[i]) / 255. * a, f32::from(f.pixels[i + 1]) / 255. * a, f32::from(f.pixels[i + 2]) / 255. * a, a]
}
fn sample(f: &Frame, x: f32, y: f32) -> [f32; 4] {
    let x = x - 0.5;
    let y = y - 0.5;
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let dx = x - ix as f32;
    let dy = y - iy as f32;
    let a = pixel(f, ix, iy);
    let b = pixel(f, ix + 1, iy);
    let c = pixel(f, ix, iy + 1);
    let d = pixel(f, ix + 1, iy + 1);
    std::array::from_fn(|i| (a[i] * (1. - dx) + b[i] * dx) * (1. - dy) + (c[i] * (1. - dx) + d[i] * dx) * dy)
}
// DXBC: output RGB = grab*base + source - burn + extra; output alpha
// = source alpha + extra alpha. Render state is SrcAlpha/InvSrcAlpha.
fn blend(src: [f32; 4], dst: [f32; 4], grab: [f32; 4], mode: Blend, base: [f32; 4], extra: [f32; 4]) -> [f32; 4] {
    let mut out = [0.; 4];
    if mode == Blend::Over {
        for c in 0..4 {
            out[c] = src[c] + dst[c] * (1. - src[3]);
        }
    } else {
        let a = (src[3] + extra[3]).clamp(0., 1.);
        for c in 0..3 {
            let s = if src[3] > 0. { src[c] / src[3] } else { 0. };
            let rgb = grab[c] * base[c] + s - if mode == Blend::LinearBurn { 1. } else { 0. } + extra[c];
            out[c] = rgb.clamp(0., 1.) * a + dst[c] * (1. - a);
        }
        out[3] = a * a + dst[3] * (1. - a);
    }
    out.map(|x| (x.clamp(0., 1.) * 255.).round() / 255.)
}
pub(super) fn render(size: [u32; 2], draws: &[Draw], images: &HashMap<String, Arc<Frame>>, task: &Task, opaque: bool) -> Result<Frame> {
    task.check()?;
    let [w, h] = size;
    ensure!(w > 0 && h > 0 && u64::from(w) * u64::from(h) <= 16 * 1024 * 1024, "CG canvas outside limit");
    ensure!(draws.len() <= 4096, "too many CG draws");
    let mut out = vec![[0_f32; 4]; w as usize * h as usize];
    let mut grab = None;
    for draw in draws {
        if draw.blend != Blend::Over && grab.is_none() {
            grab = Some(out.clone());
        }
        task.check()?;
        let f = images.get(&draw.key).context("CG texture not loaded")?;
        f.check()?;
        ensure!(f.channels == 4, "CG requires RGBA");
        let [a, b, c, d, tx, ty] = draw.matrix;
        ensure!(draw.matrix.iter().chain(&draw.color).all(|x| x.is_finite()), "invalid CG draw");
        let det = a * d - b * c;
        if det.abs() < 1e-12 {
            continue;
        }
        let tw = f.width as f32;
        let th = f.height as f32;
        let corners = [[tx, ty], [tx + a * tw, ty + b * tw], [tx + c * th, ty + d * th], [tx + a * tw + c * th, ty + b * tw + d * th]];
        let lo = std::array::from_fn::<_, 2, _>(|i| corners.iter().map(|p| p[i]).fold(f32::INFINITY, f32::min).floor().max(0.) as u32);
        let hi = [
            corners.iter().map(|p| p[0]).fold(f32::NEG_INFINITY, f32::max).ceil().clamp(0., w as f32) as u32,
            corners.iter().map(|p| p[1]).fold(f32::NEG_INFINITY, f32::max).ceil().clamp(0., h as f32) as u32,
        ];
        for y in lo[1]..hi[1] {
            if y % 32 == 0 {
                task.check()?;
            }
            for x in lo[0]..hi[0] {
                let dx = x as f32 + 0.5 - tx;
                let dy = y as f32 + 0.5 - ty;
                let sx = (d * dx - c * dy) / det;
                let sy = (-b * dx + a * dy) / det;
                if sx < 0. || sy < 0. || sx >= tw || sy >= th {
                    continue;
                }
                let mut s = sample(f, sx, sy);
                for (c, v) in s.iter_mut().enumerate() {
                    *v *= draw.color[c].clamp(0., 1.) * if c < 3 { draw.color[3].clamp(0., 1.) } else { 1. };
                }
                let i = y as usize * w as usize + x as usize;
                out[i] = blend(s, out[i], grab.as_ref().map_or([0.; 4], |g| g[i]), draw.blend, draw.base, draw.extra);
            }
        }
    }
    let mut pixels = Vec::with_capacity(out.len() * 4);
    for p in out {
        for c in &p[..3] {
            pixels.push(
                (if opaque {
                    *c
                } else if p[3] > 0. {
                    c / p[3]
                } else {
                    0.
                } * 255.)
                    .round()
                    .clamp(0., 255.) as u8,
            );
        }
        pixels.push(if opaque { 255 } else { (p[3] * 255.).round() as u8 });
    }
    Ok(Frame { width: w, height: h, channels: 4, pixels, delay_ms: 0 })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovered_modes_keep_opaque_background() {
        let d = [0.4, 0.5, 0.6, 1.];
        let s = [0.1, 0.2, 0.3, 0.5];
        let burn = blend(s, d, d, Blend::LinearBurn, [1.; 4], [0.; 4]);
        let add = blend(s, d, d, Blend::LinearDodge, [1.; 4], [0.; 4]);
        assert_eq!(burn[3], 191. / 255.);
        assert_eq!(add[3], 191. / 255.);
        assert!(burn[0] < d[0] && add[0] > d[0]);
        assert_eq!(blend([0.; 4], d, [0.; 4], Blend::Over, [1.; 4], [0.; 4]), d.map(|v| (v * 255.).round() / 255.));
    }
    #[test]
    fn affine_mirror_and_alpha_are_not_stacked() {
        let f = Arc::new(Frame { width: 2, height: 1, channels: 4, pixels: vec![255, 0, 0, 255, 0, 255, 0, 255], delay_ms: 0 });
        let images = HashMap::from([("s".into(), f)]);
        let draw = Draw {
            key: "s".into(),
            name: "sprite".into(),
            matrix: [-1., 0., 0., 1., 2., 0.],
            color: [1.; 4],
            blend: Blend::Over,
            base: [1.; 4],
            extra: [0.; 4],
        };
        let f = render([2, 1], &[draw], &images, &Task::silent(), true).unwrap();
        assert_eq!(f.pixels, [0, 255, 0, 255, 255, 0, 0, 255]);
    }
    #[test]
    fn unorm_clamps_source_before_target_blend() {
        let out = blend([0.05, 0.05, 0.05, 0.5], [0.2, 0.2, 0.2, 1.], [0.2; 4], Blend::LinearBurn, [1.; 4], [0.; 4]);
        assert_eq!(out[0], 26. / 255.);
        assert_eq!(out[3], 191. / 255.);
    }
    #[test]
    fn two_effects_reuse_the_first_grab() {
        let texture = |rgba: Vec<u8>| Arc::new(Frame { width: 1, height: 1, channels: 4, pixels: rgba, delay_ms: 0 });
        let images = HashMap::from([
            ("base".into(), texture(vec![100, 100, 100, 255])),
            ("light".into(), texture(vec![128, 0, 0, 128])),
            ("shade".into(), texture(vec![200, 200, 200, 128])),
        ]);
        let draw = |key: &str, blend| Draw {
            key: key.into(),
            name: key.into(),
            matrix: [1., 0., 0., 1., 0., 0.],
            color: [1.; 4],
            blend,
            base: [1.; 4],
            extra: [0.; 4],
        };
        let result =
            render([1, 1], &[draw("base", Blend::Over), draw("light", Blend::LinearDodge), draw("shade", Blend::LinearBurn)], &images, &Task::silent(), true)
                .unwrap();
        assert_eq!(result.pixels, [104, 72, 72, 255]);
    }
}
