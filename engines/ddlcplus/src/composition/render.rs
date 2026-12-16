//! Affine compositing on a fixed logical canvas, with premultiplied-alpha filtering.
use super::Asset;
use anyhow::{Result, ensure};
use std::sync::Arc;
use vnab_core::{Task, browse::Frame};
pub(crate) type Matrix = [f64; 6];
pub(crate) const ID: Matrix = [1., 0., 0., 1., 0., 0.];
pub(crate) fn point(m: Matrix, x: f64, y: f64) -> [f64; 2] {
    [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]]
}
pub(crate) fn mul(a: Matrix, b: Matrix) -> Matrix {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}
#[derive(Debug, Clone)]
pub(crate) struct Part {
    pub asset: Asset,
    pub name: String,
    pub matrix: Matrix,
    pub color: [f64; 4],
    pub parent_offset: Option<[f64; 2]>,
}
impl Part {
    /// ApplyPosition writes world coordinates; convert that offset back through
    /// the parent's transform at child creation before applying its later pose.
    pub fn bind_parent(&mut self, bind: [f64; 4]) -> Result<()> {
        let Some([x, y]) = self.parent_offset.take() else { return Ok(()) };
        let [a, b, c, d] = bind;
        let det = a * d - b * c;
        ensure!(det.abs() > 1e-12, "parent scale is singular at child creation");
        self.matrix[4] += (d * x - c * y) / det - x;
        self.matrix[5] += (-b * x + a * y) / det - y;
        Ok(())
    }
}
#[derive(Debug, Clone)]
pub(crate) struct Plan {
    pub size: [u32; 2],
    pub parts: Vec<Part>,
}
impl Plan {
    /// Standalone portraits may extend beyond their runtime root's anchor size.
    /// Expand only their presentation canvas; story cameras keep the original plan.
    pub fn portrait_canvas(&mut self) -> Result<()> {
        let mut lo = [0f64; 2];
        let mut hi = self.size.map(f64::from);
        for part in &self.parts {
            if part.color[3] <= 0. {
                continue;
            }
            for (x, y) in [(0., 0.), (part.asset.size[0] as f64, 0.), (0., part.asset.size[1] as f64), (part.asset.size[0] as f64, part.asset.size[1] as f64)] {
                let p = point(part.matrix, x, y);
                ensure!(p.iter().all(|n| n.is_finite()), "nonfinite portrait bounds");
                for axis in 0..2 {
                    lo[axis] = lo[axis].min(p[axis]);
                    hi[axis] = hi[axis].max(p[axis]);
                }
            }
        }
        let lo = lo.map(|n| (n + 1e-4).floor());
        let hi = hi.map(|n| (n - 1e-4).ceil());
        let size = [(hi[0] - lo[0]) as u32, (hi[1] - lo[1]) as u32];
        ensure!(size.iter().all(|&n| n > 0 && n <= 8192), "portrait presentation canvas exceeds limit");
        for part in &mut self.parts {
            part.matrix = mul([1., 0., 0., 1., -lo[0], -lo[1]], part.matrix)
        }
        self.size = size;
        Ok(())
    }

    pub fn resize(&mut self, size: [u32; 2]) -> Result<()> {
        ensure!(size.iter().all(|&v| v > 0 && v <= 8192), "composition canvas out of bounds");
        let m = [size[0] as f64 / self.size[0] as f64, 0., 0., size[1] as f64 / self.size[1] as f64, 0., 0.];
        for p in &mut self.parts {
            p.matrix = mul(m, p.matrix)
        }
        self.size = size;
        Ok(())
    }
    pub fn frame(&self, task: &Task, max: Option<u32>, mut load: impl FnMut(&Asset) -> Result<Arc<Frame>>) -> Result<Frame> {
        ensure!(self.size.iter().all(|&v| v > 0 && v <= 8192), "invalid composition canvas");
        let scale = max.map_or(1., |n| (n as f64 / self.size[0].max(self.size[1]) as f64).min(1.));
        let (w, h) = ((self.size[0] as f64 * scale).round().max(1.) as usize, (self.size[1] as f64 * scale).round().max(1.) as usize);
        ensure!(w * h <= 32 * 1024 * 1024, "composition too large");
        let mut output = vec![0u8; w * h * 4];
        for part in &self.parts {
            task.check()?;
            if part.color[3] <= 0. {
                continue;
            }
            let source = load(&part.asset)?;
            ensure!(source.channels == 4 && source.pixels.len() == source.width as usize * source.height as usize * 4, "invalid source frame");
            let m = mul([scale, 0., 0., scale, 0., 0.], part.matrix);
            ensure!(m.iter().all(|x| x.is_finite()) && part.color.iter().all(|x| x.is_finite()), "nonfinite composition transform");
            let det = m[0] * m[3] - m[1] * m[2];
            if det.abs() < 1e-12 {
                continue;
            }
            let corners =
                [[0., 0.], [source.width as f64, 0.], [0., source.height as f64], [source.width as f64, source.height as f64]].map(|p| point(m, p[0], p[1]));
            let left = corners.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min).floor().max(0.) as usize;
            let right = (corners.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max).ceil().max(0.) as usize).min(w);
            let top = corners.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min).floor().max(0.) as usize;
            let bottom = (corners.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max).ceil().max(0.) as usize).min(h);
            for y in top..bottom {
                if y % 32 == 0 {
                    task.check()?
                }
                for x in left..right {
                    let dx = x as f64 + 0.5 - m[4];
                    let dy = y as f64 + 0.5 - m[5];
                    let sx = (m[3] * dx - m[2] * dy) / det - 0.5;
                    let sy = (-m[1] * dx + m[0] * dy) / det - 0.5;
                    if sx < -0.5 || sy < -0.5 || sx >= source.width as f64 - 0.5 || sy >= source.height as f64 - 0.5 {
                        continue;
                    }
                    let (ix, iy) = (sx.floor() as i64, sy.floor() as i64);
                    let (fx, fy) = (sx - ix as f64, sy - iy as f64);
                    let mut rgba = [0.; 4];
                    for (ox, oy, weight) in [(0, 0, (1. - fx) * (1. - fy)), (1, 0, fx * (1. - fy)), (0, 1, (1. - fx) * fy), (1, 1, fx * fy)] {
                        let xx = (ix + ox).clamp(0, source.width as i64 - 1);
                        let yy = (iy + oy).clamp(0, source.height as i64 - 1);
                        let at = (yy as usize * source.width as usize + xx as usize) * 4;
                        let a = source.pixels[at + 3] as f64 / 255. * weight;
                        rgba[3] += a;
                        for c in 0..3 {
                            rgba[c] += source.pixels[at + c] as f64 / 255. * a
                        }
                    }
                    for c in 0..3 {
                        rgba[c] *= part.color[c] * part.color[3]
                    }
                    rgba[3] *= part.color[3];
                    if rgba[3] <= 0. {
                        continue;
                    }
                    let at = (y * w + x) * 4;
                    let da = output[at + 3] as f64 / 255.;
                    let a = rgba[3] + da * (1. - rgba[3]);
                    for c in 0..3 {
                        let p = rgba[c] + output[at + c] as f64 / 255. * da * (1. - rgba[3]);
                        output[at + c] = (p / a * 255.).round().clamp(0., 255.) as u8;
                    }
                    output[at + 3] = (a * 255.).round().clamp(0., 255.) as u8;
                }
            }
        }
        Ok(Frame { width: w as u32, height: h as u32, channels: 4, pixels: output, delay_ms: 0 })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transparent_color_does_not_bleed() {
        let asset = Asset { key: "test".into(), size: [2, 1], alternatives: vec![] };
        let plan =
            Plan { size: [3, 1], parts: vec![Part { asset, name: "alpha".into(), matrix: [1.5, 0., 0., 1., 0., 0.], parent_offset: None, color: [1.; 4] }] };
        let frame = Arc::new(Frame { width: 2, height: 1, channels: 4, pixels: vec![255, 0, 0, 0, 0, 0, 255, 255], delay_ms: 0 });
        let out = plan.frame(&Task::silent(), None, |_| Ok(frame.clone())).unwrap();
        assert_eq!(&out.pixels[4..7], [0, 0, 255]);
    }
}
