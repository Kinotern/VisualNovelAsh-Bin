//! CPU reference for recovered DDLC/AnimatedMask D3D11 instructions. It is a
//! correctness/export path, not a claim of realtime CPU performance.
use anyhow::{Context, Result, ensure};
use std::collections::HashMap;
use vnab_core::{
    Task,
    browse::Frame,
    scene::{Blend, Sample, Texture, Wrap},
};

/// DXBC: q=2*b²+a³, two saturating edges, reversed smoothstep, then a.
/// D3D saturate maps NaN to zero (not Rust clamp's NaN propagation).
pub fn mask_alpha(a: f32, b: f32, t: f32) -> f32 {
    let sat = |x: f32| if x.is_nan() { 0. } else { x.clamp(0., 1.) };
    let q = 2. * b * b + a * a * a;
    let lo = sat(q * 0.5);
    let hi = sat(q * 1.2);
    let x = sat((1. - 1.5 * t - lo) / (hi - lo));
    a * (1. - x * x * (3. - 2. * x))
}
fn coord(i: i32, n: i32, wrap: Wrap) -> usize {
    match wrap {
        Wrap::Repeat => i.rem_euclid(n) as usize,
        Wrap::Clamp => i.clamp(0, n - 1) as usize,
        Wrap::Mirror => {
            let k = i.rem_euclid(2 * n);
            (if k < n { k } else { 2 * n - 1 - k }) as usize
        }
        Wrap::MirrorOnce => (if i < 0 { -i - 1 } else { i }).clamp(0, n - 1) as usize,
    }
}
fn sample(tex: &Texture, uv: [f32; 2]) -> [f32; 4] {
    let f = &tex.frame;
    let w = f.width as i32;
    let h = f.height as i32;
    let at = |x: i32, y: i32| {
        let off = (coord(y, h, tex.sampling.wrap[1]) * w as usize + coord(x, w, tex.sampling.wrap[0])) * 4;
        std::array::from_fn::<_, 4, _>(|c| {
            let value = if c < 3 { (u32::from(f.pixels[off + c]) * u32::from(f.pixels[off + 3]) + 127) / 255 } else { u32::from(f.pixels[off + c]) };
            value as f32 / 255.
        })
    };
    if !tex.sampling.linear {
        return at((uv[0] * w as f32).floor() as i32, (uv[1] * h as f32).floor() as i32);
    }
    let x = uv[0] * w as f32 - 0.5;
    let y = uv[1] * h as f32 - 0.5;
    let ix = x.floor() as i32;
    let iy = y.floor() as i32;
    let dx = x - ix as f32;
    let dy = y - iy as f32;
    let a = at(ix, iy);
    let b = at(ix + 1, iy);
    let c = at(ix, iy + 1);
    let d = at(ix + 1, iy + 1);
    std::array::from_fn(|i| (a[i] * (1. - dx) + b[i] * dx) * (1. - dy) + (c[i] * (1. - dx) + d[i] * dx) * dy)
}
pub fn render(size: [u32; 2], list: &Sample, textures: &HashMap<String, Texture>, task: &Task) -> Result<Frame> {
    ensure!(size.iter().all(|&n| n > 0 && n <= 8192) && u64::from(size[0]) * u64::from(size[1]) <= 16 * 1024 * 1024, "scene canvas exceeds limit");
    list.check()?;
    for t in textures.values() {
        crate::check_texture(t)?
    }
    let [w, h] = size;
    let mut dst = vec![[0f32; 4]; w as usize * h as usize];
    let mut grab = None;
    for draw in &list.draws {
        let is_grab = matches!(draw.blend, Blend::GrabBurn | Blend::GrabDodge);
        if is_grab && grab.is_none() {
            grab = Some(dst.clone());
        }
        task.check()?;
        let tex = textures.get(&draw.texture).context("scene texture missing")?;
        let mask = draw.mask.as_ref().map(|m| textures.get(&m.texture).context("scene alpha texture missing")).transpose()?;
        let [a, b, c, d, tx, ty] = draw.matrix;
        let det = a * d - b * c;
        if det.abs() < 1e-12 {
            continue;
        }
        let tw = tex.frame.width as f32;
        let th = tex.frame.height as f32;
        for y in 0..h {
            if y % 32 == 0 {
                task.check()?
            }
            for x in 0..w {
                let dx = x as f32 + 0.5 - tx;
                let dy = y as f32 + 0.5 - ty;
                let sx = (d * dx - c * dy) / det;
                let sy = (-b * dx + a * dy) / det;
                if sx < 0. || sy < 0. || sx >= tw || sy >= th {
                    continue;
                }
                let uv = [sx / tw, sy / th];
                let mut src = if let (Some(m), Some(alpha)) = (&draw.mask, mask) {
                    let main = sample(tex, [uv[0] + m.uv[0], 1. - (m.invert - (1. - uv[1]) - m.uv[1]).abs()]);
                    let b = sample(alpha, uv)[3];
                    [draw.color[0], draw.color[1], draw.color[2], mask_alpha(main[3], b, m.t)]
                } else {
                    let s = sample(tex, uv);
                    std::array::from_fn(|c| if c < 3 { if s[3] > 0. { s[c] / s[3] * draw.color[c] } else { 0. } } else { s[c] * draw.color[c] })
                };
                if is_grab {
                    let bg = grab.as_ref().context("missing grab snapshot")?[y as usize * w as usize + x as usize];
                    for c in 0..3 {
                        src[c] = (src[c] + bg[c] - if draw.blend == Blend::GrabBurn { 1. } else { 0. }).clamp(0., 1.);
                    }
                    src[3] = src[3].clamp(0., 1.);
                } else {
                    for c in &mut src {
                        *c = c.clamp(0., 1.);
                    }
                }
                let dest = &mut dst[y as usize * w as usize + x as usize];
                let back = if draw.blend == Blend::Add { 1. } else { 1. - src[3] };
                for c in 0..3 {
                    dest[c] = (src[c] * src[3] + dest[c] * back).clamp(0., 1.)
                }
                dest[3] = ((if draw.blend == Blend::Add || is_grab { src[3] * src[3] } else { src[3] }) + dest[3] * back).clamp(0., 1.);
                // The actual target is UNORM, quantized after each draw.
                for c in dest.iter_mut() {
                    *c = (*c * 255.).round() / 255.
                }
            }
        }
    }
    let mut pixels = Vec::with_capacity(dst.len() * 4);
    for p in dst {
        for c in 0..3 {
            pixels.push(if list.opaque {
                (p[c] * 255.).round().clamp(0., 255.) as u8
            } else if p[3] > 0. {
                (p[c] / p[3] * 255.).round().clamp(0., 255.) as u8
            } else {
                0
            })
        }
        pixels.push(if list.opaque { 255 } else { (p[3] * 255.).round() as u8 })
    }
    Ok(crate::rgba(w, h, pixels))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovered_mask_edges_and_nan_saturate() {
        assert_eq!(mask_alpha(0., 0., 2. / 3.), 0.);
        assert_eq!(mask_alpha(1., 1., 0.), 1.);
        assert_eq!(mask_alpha(1., 0., 0.25), 0.84375);
        assert!(mask_alpha(0.7, 0.2, 0.1) < mask_alpha(0.7, 0.2, 0.6));
    }
}
