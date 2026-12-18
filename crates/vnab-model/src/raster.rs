//! 网格的软件光栅化。按行分段并行；段里各网格按次序画，遮罩现画。
//!
//! 颜色是预乘的 RGBA（0–1）。三角形的公共边按左上规则，不会画两次。

use std::collections::HashMap;

use anyhow::{Result, bail, ensure};
use rayon::prelude::*;

use crate::texture::{Image, Texture};

/// 混合方式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Blend {
    #[default]
    Normal,
    Add,
    Multiply,
    /// 屏幕（1-(1-a)(1-b)）。
    Screen,
    /// 从下面减去。
    Subtract,
    /// E-mote buffered darken: shader-composited RGB, destination alpha preserved.
    BufferedDarken,
}

/// 一次绘制。
#[derive(Debug, Clone, Default)]
pub struct Draw {
    /// 顶点位置（像素）、贴图坐标（0–1，左上角是原点）。
    pub points: Vec<[f32; 2]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u16>,
    pub texture: usize,
    pub opacity: f32,
    /// 乘上的颜色、屏幕色。
    pub multiply: [f32; 3],
    pub screen: [f32; 3],
    pub blend: Blend,
    /// 遮罩：一组里的几个绘制合起来算（第二项：反过来用），各组之间相乘。
    pub masks: Vec<(Vec<usize>, bool)>,
    /// 只当遮罩，自己不画。
    pub hidden: bool,
    /// 用贴图alpha遮住下面画面的马赛克，数值为格子大小（像素）。
    pub mosaic: f32,
    /// 只画正面。
    pub cull: bool,
}

/// 一段最少多少行。
const BAND: usize = 32;

#[derive(Clone, Copy)]
struct Triangle {
    p: [[f32; 2]; 3],
    t: [[f32; 2]; 3],
    inv_area: f32,
    x_min: f32,
    x_max: f32,
    y_min: f32,
    y_max: f32,
    level: usize,
}

/// 准备好的绘制。
struct Prepared<'a> {
    draw: &'a Draw,
    texture: &'a Texture,
    triangles: Vec<Triangle>,
    /// 上下的范围。
    range: (f32, f32),
    /// 去重后的遮罩槽编号及是否反相（指向 `render` 构建的唯一遮罩表）。
    masks: Vec<(usize, bool)>,
}

/// 核对各次绘制：顶点、贴图坐标、三角形、遮罩、贴图的下标都在范围里，坐标是有限的数。
fn check(draws: &[Draw], textures: &[Texture]) -> Result<()> {
    for (n, d) in draws.iter().enumerate() {
        ensure!(d.indices.len() % 3 == 0, "raster: draw {n} has {} indices (not triangles)", d.indices.len());
        let points = d.points.len().min(d.uvs.len());
        if let Some(i) = d.indices.iter().find(|i| usize::from(**i) >= points) {
            bail!("raster: draw {n} index {i} past its {} points / {} uvs", d.points.len(), d.uvs.len());
        }
        ensure!(d.points.iter().flatten().all(|v| v.is_finite()), "raster: draw {n} has a point that is not a number");
        ensure!(d.opacity.is_finite() && d.mosaic.is_finite() && d.mosaic >= 0.0, "raster: draw {n} opacity {} mosaic {}", d.opacity, d.mosaic);
        ensure!(d.texture < textures.len(), "raster: draw {n} uses texture {}, there are {}", d.texture, textures.len());
        for (list, _) in &d.masks {
            for m in list {
                ensure!(*m < draws.len(), "raster: draw {n} is masked by {m}, there are {} draws", draws.len());
            }
        }
    }
    Ok(())
}

fn prepare<'a>(d: &'a Draw, textures: &'a [Texture], masks: Vec<(usize, bool)>) -> Prepared<'a> {
    // 每次绘制都有贴图（检查过）；马赛克自己不画贴图，但当遮罩时用它的透明度。
    let texture = &textures[d.texture];
    let mut triangles = Vec::with_capacity(d.indices.len() / 3);
    let mut range = (f32::MAX, f32::MIN);
    for c in d.indices.as_chunks::<3>().0 {
        let at = |i: usize| (d.points[usize::from(c[i])], d.uvs[usize::from(c[i])]);
        let (a, b, e) = (at(0), at(1), at(2));
        let (mut p, mut t) = ([a.0, b.0, e.0], [a.1, b.1, e.1]);
        let area = cross(p[0], p[1], p[2]);
        // 退化的三角形（面积 0）盖不住任何像素；背面不画的跳过。
        if !area.is_finite() || area == 0.0 || (d.cull && area < 0.0) {
            continue;
        }
        // 统一成正的方向。
        if area < 0.0 {
            p.swap(1, 2);
            t.swap(1, 2);
        }
        let pos_area = area.abs();
        let inv_area = pos_area.recip();
        let level = {
            let (w, h) = (texture.width as f32, texture.height as f32);
            let size = |q: [f32; 2]| [q[0] * w, q[1] * h];
            let tex = cross(size(t[0]), size(t[1]), size(t[2])).abs();
            texture.level((tex * inv_area).sqrt())
        };
        let x_min = p[0][0].min(p[1][0]).min(p[2][0]);
        let x_max = p[0][0].max(p[1][0]).max(p[2][0]);
        let y_min = p[0][1].min(p[1][1]).min(p[2][1]);
        let y_max = p[0][1].max(p[1][1]).max(p[2][1]);
        range = (range.0.min(y_min), range.1.max(y_max));
        triangles.push(Triangle { p, t, inv_area, x_min, x_max, y_min, y_max, level });
    }
    Prepared { draw: d, texture, triangles, range, masks }
}

#[inline]
fn cross(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

/// 段里一个三角形盖住的像素：`f(像素下标, u, v)`。行首算边缘值，内层按像素增量步进（0 除法）。
#[inline]
fn fill(t: &Triangle, width: usize, top: usize, rows: usize, mut f: impl FnMut(usize, f32, f32)) {
    let band_top = top as f32;
    let band_bottom = (top + rows) as f32;
    if t.y_max < band_top || t.y_min > band_bottom || t.x_max < 0.0 || t.x_min > width as f32 {
        return;
    }
    let x0 = (t.x_min - 0.5).ceil().max(0.0) as usize;
    let x1 = ((t.x_max - 0.5).floor() + 1.0).clamp(0.0, width as f32) as usize;
    let y0 = ((t.y_min - 0.5).ceil().max(0.0) as usize).max(top);
    let y1 = ((t.y_max - 0.5).floor() + 1.0).clamp(0.0, band_bottom) as usize;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let [a, b, c] = t.p;
    // 左上规则：正好在边上的点只归左边、上边。
    let keep = |p: [f32; 2], q: [f32; 2]| (p[1] == q[1] && q[0] > p[0]) || q[1] < p[1];
    let (tl0, tl1, tl2) = (keep(b, c), keep(c, a), keep(a, b));
    let (dx0, dx1, dx2) = (b[1] - c[1], c[1] - a[1], a[1] - b[1]);
    let inv = t.inv_area;
    let du_dx = (t.t[0][0] * dx0 + t.t[1][0] * dx1 + t.t[2][0] * dx2) * inv;
    let dv_dx = (t.t[0][1] * dx0 + t.t[1][1] * dx1 + t.t[2][1] * dx2) * inv;
    let x_start = x0 as f32 + 0.5;
    for y in y0..y1 {
        let p0 = [x_start, y as f32 + 0.5];
        let mut e0 = cross(b, c, p0);
        let mut e1 = cross(c, a, p0);
        let mut e2 = cross(a, b, p0);
        let mut u = (t.t[0][0] * e0 + t.t[1][0] * e1 + t.t[2][0] * e2) * inv;
        let mut v = (t.t[0][1] * e0 + t.t[1][1] * e1 + t.t[2][1] * e2) * inv;
        let row_base = (y - top) * width;
        for x in x0..x1 {
            if (e0 > 0.0 || (e0 == 0.0 && tl0)) && (e1 > 0.0 || (e1 == 0.0 && tl1)) && (e2 > 0.0 || (e2 == 0.0 && tl2)) {
                f(row_base + x, u, v);
            }
            e0 += dx0;
            e1 += dx1;
            e2 += dx2;
            u += du_dx;
            v += dv_dx;
        }
    }
}

/// 段里单个去重遮罩槽的惰性求值状态。
#[derive(Clone)]
enum MaskSlot {
    /// 本段尚未用到该遮罩。
    Uncomputed,
    /// 本段没有任何遮罩网格落入范围（整段覆盖度恒为 0，零分配）。
    Empty,
    /// 本段光栅化后的覆盖度缓冲。
    Buf(Vec<f32>),
}

/// 一段。
struct Band<'a> {
    width: usize,
    top: usize,
    rows: usize,
    px: &'a mut [[f32; 4]],
    /// 连续马赛克共用普通绘制完成时的快照，不能采到先前马赛克的结果。
    mosaic_source: Option<Vec<[f32; 4]>>,
}

impl Band<'_> {
    fn touches(&self, p: &Prepared<'_>) -> bool {
        p.range.0 < (self.top + self.rows) as f32 && p.range.1 > self.top as f32
    }

    /// 一组遮罩合起来：1 - Π(1 - a)。仅采样贴图 Alpha 通道；整组不触及本段时直接返回 `Empty`。
    fn mask(&self, list: &[usize], all: &[Prepared<'_>]) -> MaskSlot {
        let mut touched = false;
        let mut out = Vec::new();
        for p in list.iter().map(|i| &all[*i]).filter(|p| self.touches(p)) {
            if !touched {
                out.resize(self.px.len(), 1f32);
                touched = true;
            }
            let tex = p.texture;
            for t in &p.triangles {
                fill(t, self.width, self.top, self.rows, |i, u, v| {
                    let a = tex.sample_alpha(t.level, u, v);
                    if let Some(m) = out.get_mut(i) {
                        *m *= 1.0 - a;
                    }
                });
            }
        }
        if !touched {
            return MaskSlot::Empty;
        }
        out.iter_mut().for_each(|m| *m = 1.0 - *m);
        MaskSlot::Buf(out)
    }

    fn draw(&mut self, p: &Prepared<'_>, all: &[Prepared<'_>], unique_masks: &[&[usize]], cache: &mut [MaskSlot]) {
        let d = p.draw;
        if d.hidden || d.opacity <= 0.0 || !self.touches(p) {
            return;
        }
        for &(id, _) in &p.masks {
            if matches!(cache[id], MaskSlot::Uncomputed) {
                cache[id] = self.mask(unique_masks[id], all);
            }
        }
        // 非反相遮罩在本段为空时，覆盖度恒为 0，整次绘制（含马赛克）可直接跳过。
        if p.masks.iter().any(|&(id, inverted)| !inverted && matches!(cache[id], MaskSlot::Empty)) {
            return;
        }
        let has_masks = p.masks.iter().any(|&(id, _)| matches!(cache[id], MaskSlot::Buf(_)));
        let covered = |i: usize| -> f32 {
            p.masks.iter().fold(1.0, |m, &(id, inverted)| match &cache[id] {
                MaskSlot::Buf(buf) => {
                    let v = buf[i];
                    m * if inverted { 1.0 - v } else { v }
                }
                // 前面已过滤掉 !inverted && Empty；此处只剩 inverted && Empty（1 - 0 = 1）。
                MaskSlot::Empty | MaskSlot::Uncomputed => m,
            })
        };
        if d.mosaic > 0.0 {
            self.mosaic(p, &covered);
            return;
        }
        self.mosaic_source = None;
        let tex = p.texture;
        let unit_color = d.multiply == [1.0, 1.0, 1.0] && d.screen == [0.0, 0.0, 0.0];
        let opacity = d.opacity;
        match (has_masks, unit_color) {
            (false, true) => {
                for t in &p.triangles {
                    fill(t, self.width, self.top, self.rows, |i, u, v| {
                        let mut s = tex.sample(t.level, u, v);
                        if opacity != 1.0 {
                            for c in &mut s {
                                *c *= opacity;
                            }
                        }
                        if let Some(o) = self.px.get_mut(i) {
                            blend(d.blend, o, s);
                        }
                    });
                }
            }
            (false, false) => {
                for t in &p.triangles {
                    fill(t, self.width, self.top, self.rows, |i, u, v| {
                        let mut s = tex.sample(t.level, u, v);
                        for k in 0..3 {
                            let c = s[k] * d.multiply[k];
                            s[k] = (c + d.screen[k] * s[3] - c * d.screen[k]) * opacity;
                        }
                        s[3] *= opacity;
                        if let Some(o) = self.px.get_mut(i) {
                            blend(d.blend, o, s);
                        }
                    });
                }
            }
            (true, true) => {
                for t in &p.triangles {
                    fill(t, self.width, self.top, self.rows, |i, u, v| {
                        let m = opacity * covered(i);
                        if m <= 0.0 {
                            return;
                        }
                        let mut s = tex.sample(t.level, u, v);
                        for c in &mut s {
                            *c *= m;
                        }
                        if let Some(o) = self.px.get_mut(i) {
                            blend(d.blend, o, s);
                        }
                    });
                }
            }
            (true, false) => {
                for t in &p.triangles {
                    fill(t, self.width, self.top, self.rows, |i, u, v| {
                        let m = opacity * covered(i);
                        if m <= 0.0 {
                            return;
                        }
                        let mut s = tex.sample(t.level, u, v);
                        for k in 0..3 {
                            let c = s[k] * d.multiply[k];
                            s[k] = (c + d.screen[k] * s[3] - c * d.screen[k]) * m;
                        }
                        s[3] *= m;
                        if let Some(o) = self.px.get_mut(i) {
                            blend(d.blend, o, s);
                        }
                    });
                }
            }
        }
    }

    /// 把网格盖住的地方打上马赛克（取格子中心的颜色）。
    fn mosaic(&mut self, p: &Prepared<'_>, covered: &dyn Fn(usize) -> f32) {
        let before = self.mosaic_source.get_or_insert_with(|| self.px.to_vec());
        let opacity = p.draw.opacity.clamp(0.0, 1.0);
        for t in &p.triangles {
            fill(t, self.width, self.top, self.rows, |i, u, v| {
                let (x, y) = (i % self.width, self.top + i / self.width);
                let cell = |v: usize| ((v as f32 / p.draw.mosaic).floor() * p.draw.mosaic + p.draw.mosaic / 2.0) as usize;
                let y = cell(y).clamp(self.top, self.top + self.rows - 1) - self.top;
                let m = opacity * covered(i) * p.texture.sample_alpha(t.level, u, v);
                if m <= 0.0 {
                    return;
                }
                if let (Some(o), Some(s)) = (self.px.get_mut(i), before.get(y * self.width + cell(x).min(self.width - 1))) {
                    // 预乘场景的RGBA共同乘遮罩，再source-over；透明采样不能擦掉底图。
                    blend(Blend::Normal, o, s.map(|c| c * m));
                }
            });
        }
    }
}

#[inline]
fn blend(mode: Blend, o: &mut [f32; 4], s: [f32; 4]) {
    let keep = 1.0 - s[3];
    match mode {
        Blend::Normal => *o = std::array::from_fn(|k| s[k] + o[k] * keep),
        Blend::Add => {
            (0..3).for_each(|k| o[k] = (o[k] + s[k]).min(1.0));
            o[3] = (o[3] + s[3] * (1.0 - o[3])).min(1.0);
        }
        Blend::Multiply => (0..3).for_each(|k| o[k] = s[k] * o[k] + o[k] * keep),
        Blend::Subtract => (0..3).for_each(|k| o[k] = (o[k] - s[k]).max(0.0)),
        Blend::Screen => (0..3).for_each(|k| o[k] += s[k] * o[3] - s[k] * o[k]),
        Blend::BufferedDarken => {
            // Native bufferedBlend slot 9 lerps the target RGB with min(target,
            // straight source); state 11 writes RGB and preserves target alpha.
            // Texture sampling and coverage already premultiplied `s` by alpha.
            if s[3] > 0.0 {
                for k in 0..3 {
                    o[k] += (o[k].min(s[k] / s[3]) - o[k]) * s[3];
                }
            }
        }
    }
}

/// 画出来：没有预乘的 RGBA。下标不对的绘制是错误（不是跳过）。
pub fn render(width: u32, height: u32, draws: &[Draw], textures: &[Texture]) -> Result<Image> {
    check(draws, textures)?;
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 {
        return Ok(Image { width, height, rgba: Vec::new() });
    }
    // 帧级去重所有绘制引用的遮罩列表，为每组分配整数槽位，避免各段逐绘制线性比对 Vec<usize>。
    let mut mask_ids: HashMap<&[usize], usize> = HashMap::new();
    let mut unique_masks: Vec<&[usize]> = Vec::new();
    let all: Vec<Prepared<'_>> = draws
        .iter()
        .map(|d| {
            let masks = d
                .masks
                .iter()
                .map(|(list, inverted)| {
                    let id = *mask_ids.entry(list.as_slice()).or_insert_with(|| {
                        let next = unique_masks.len();
                        unique_masks.push(list.as_slice());
                        next
                    });
                    (id, *inverted)
                })
                .collect();
            prepare(d, textures, masks)
        })
        .collect();
    let threads = rayon::current_num_threads().max(1);
    // 马赛克的格子不能跨段；极大 cell 钳制到图像高度避免 next_multiple_of 溢出。
    let cell = draws.iter().map(|d| d.mosaic.ceil() as usize).max().unwrap_or(0);
    let base_band = h.div_ceil(threads * 2).max(BAND);
    let band = if cell > 1 && cell < h {
        base_band.checked_next_multiple_of(cell).unwrap_or(h).min(h)
    } else if cell >= h {
        h
    } else {
        base_band
    };
    let mut px = vec![[0f32; 4]; w * h];
    px.par_chunks_mut((band * w).max(1)).enumerate().for_each(|(n, px)| {
        let rows = px.len() / w.max(1);
        let mut b = Band { width: w, top: n * band, rows, px, mosaic_source: None };
        let mut cache = vec![MaskSlot::Uncomputed; unique_masks.len()];
        for p in &all {
            b.draw(p, &all, &unique_masks, &mut cache);
        }
    });
    let mut rgba = vec![0u8; w * h * 4];
    rgba.par_chunks_mut(4).zip(px.par_iter()).for_each(|(o, p)| {
        let a = p[3].clamp(0.0, 1.0);
        for (k, c) in o.iter_mut().enumerate() {
            let v = match k {
                3 => a,
                _ if a > 0.0 => (p[k] / a).clamp(0.0, 1.0),
                _ => 0.0,
            };
            *c = (v * 255.0 + 0.5) as u8;
        }
    });
    Ok(Image { width, height, rgba })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad(x: f32, y: f32, w: f32, h: f32) -> Draw {
        Draw {
            points: vec![[x, y], [x + w, y], [x, y + h], [x + w, y + h]],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            indices: vec![0, 1, 2, 1, 3, 2],
            opacity: 1.0,
            multiply: [1.0; 3],
            ..Draw::default()
        }
    }

    fn solid(p: [u8; 4]) -> Texture {
        Texture::new(Image { width: 2, height: 2, rgba: p.repeat(4) }, true, 0)
    }

    fn px(i: &Image, x: usize, y: usize) -> &[u8] {
        let at = (y * i.width as usize + x) * 4;
        &i.rgba[at..at + 4]
    }

    /// 公共边不重画，遮罩、混合、乘色。
    #[test]
    fn edges_masks_blends() {
        let tex = [solid([255, 0, 0, 128]), solid([255, 255, 255, 255])];
        let i = render(8, 8, &[quad(0.0, 0.0, 8.0, 8.0)], &tex).unwrap();
        assert!(i.rgba.chunks(4).all(|p| p == [255, 0, 0, 128]), "{:?}", px(&i, 3, 4));
        let mask = Draw { hidden: true, texture: 1, ..quad(0.0, 0.0, 4.0, 8.0) };
        let top = Draw { texture: 1, masks: vec![(vec![0], false)], multiply: [0.0, 1.0, 0.0], ..quad(0.0, 0.0, 8.0, 8.0) };
        let i = render(8, 8, &[mask.clone(), top.clone()], &tex).unwrap();
        assert_eq!((px(&i, 1, 1), px(&i, 6, 1)), (&[0, 255, 0, 255][..], &[0, 0, 0, 0][..]));
        let i = render(8, 8, &[mask, Draw { masks: vec![(vec![0], true)], ..top }], &tex).unwrap();
        assert_eq!((px(&i, 1, 1)[3], px(&i, 6, 1)[3]), (0, 255));
        let base = Draw { texture: 1, ..quad(0.0, 0.0, 8.0, 8.0) };
        let mul = Draw { blend: Blend::Multiply, ..quad(0.0, 0.0, 8.0, 8.0) };
        assert_eq!(px(&render(8, 8, &[base.clone(), mul], &tex).unwrap(), 0, 0), [255, 127, 127, 255]);
        let half = Draw { multiply: [0.5; 3], ..base };
        let add = Draw { blend: Blend::Add, ..quad(0.0, 0.0, 8.0, 8.0) };
        assert_eq!(px(&render(8, 8, &[half, add], &tex).unwrap(), 0, 0), [255, 128, 128, 255]);
        let front = Draw { cull: true, ..quad(0.0, 0.0, 8.0, 8.0) };
        let mut back = front.clone();
        back.indices.reverse();
        assert_eq!((px(&render(8, 8, &[front], &tex).unwrap(), 0, 0)[3], px(&render(8, 8, &[back], &tex).unwrap(), 0, 0)[3]), (128, 0));
        // 下标不对：报错，不是少画。
        let mut bad = quad(0.0, 0.0, 8.0, 8.0);
        bad.indices.extend([9, 0, 1]);
        assert!(render(8, 8, &[bad], &tex).is_err());
        assert!(render(8, 8, &[Draw { texture: 5, ..quad(0.0, 0.0, 8.0, 8.0) }], &tex).is_err());
        assert!(render(8, 8, &[Draw { masks: vec![(vec![3], false)], ..quad(0.0, 0.0, 8.0, 8.0) }], &tex).is_err());
        assert!(render(8, 8, &[Draw { points: vec![[f32::NAN, 0.0]; 4], ..quad(0.0, 0.0, 8.0, 8.0) }], &tex).is_err());
    }

    #[test]
    fn mosaic_uses_texture_alpha_and_original_scene() {
        let tex = [solid([255, 255, 255, 255]), solid([255, 255, 255, 0])];
        let red = Draw { multiply: [1.0, 0.0, 0.0], ..quad(0.0, 0.0, 8.0, 8.0) };
        let blue = Draw { multiply: [0.0, 0.0, 1.0], ..quad(4.0, 0.0, 2.0, 8.0) };
        let mosaic = Draw { mosaic: 8.0, ..quad(0.0, 0.0, 8.0, 8.0) };
        let transparent = Draw { texture: 1, ..mosaic.clone() };
        let unchanged = render(8, 8, &[red.clone(), blue.clone(), transparent], &tex).unwrap();
        assert_eq!(px(&unchanged, 1, 1), [255, 0, 0, 255]);
        let changed = render(8, 8, &[red.clone(), blue.clone(), mosaic.clone()], &tex).unwrap();
        assert_eq!(px(&changed, 1, 1), [0, 0, 255, 255]);
        // 第一层将(6,4)变蓝；第二层4像素格仍应读原始红色，而非前一层结果。
        let second = Draw { mosaic: 4.0, ..quad(4.0, 0.0, 4.0, 8.0) };
        let image = render(8, 8, &[red, blue, mosaic.clone(), second], &tex).unwrap();
        assert_eq!(px(&image, 5, 1), [255, 0, 0, 255]);
        // 场景采样为透明时，不能把网格内已有的红色擦掉。
        let left = Draw { multiply: [1.0, 0.0, 0.0], ..quad(0.0, 0.0, 4.0, 8.0) };
        let image = render(8, 8, &[left, mosaic], &tex).unwrap();
        assert_eq!(px(&image, 1, 1), [255, 0, 0, 255]);
        assert_eq!(px(&image, 6, 1), [0, 0, 0, 0]);
    }

    #[test]
    fn add_on_transparent_and_mosaic_opacity_and_huge_cell() {
        let tex = [solid([255, 128, 0, 128]), solid([255, 255, 255, 255])];
        // Blend::Add 画在透明背景上应同步更新 alpha，不丢光晕。
        let glow = Draw { blend: Blend::Add, texture: 0, ..quad(0.0, 0.0, 8.0, 8.0) };
        let i = render(8, 8, &[glow], &tex).unwrap();
        let p = px(&i, 4, 4);
        assert!(p[3] >= 120 && p[0] >= 250, "transparent add glow lost: {p:?}");

        // Band::mosaic 乘上 opacity，且超大 mosaic 值不触发 next_multiple_of 溢出。
        let bg_l = Draw { texture: 1, multiply: [1.0, 0.0, 0.0], ..quad(0.0, 0.0, 4.0, 8.0) };
        let bg_r = Draw { texture: 1, multiply: [0.0, 0.0, 1.0], ..quad(4.0, 0.0, 4.0, 8.0) };
        let mos_half = Draw { texture: 1, opacity: 0.5, mosaic: 8.0, ..quad(0.0, 0.0, 8.0, 8.0) };
        let m_img = render(8, 8, &[bg_l.clone(), bg_r.clone(), mos_half], &tex).unwrap();
        let p_left = px(&m_img, 1, 1);
        // 格子中心在 (4, 4) 为蓝色，半透明混合红色应得红蓝各半。
        assert!(p_left[0] > 100 && p_left[2] > 100, "mosaic opacity not applied: {p_left:?}");

        let mos_huge = Draw { texture: 1, opacity: 1.0, mosaic: 1e30, ..quad(0.0, 0.0, 8.0, 8.0) };
        assert!(render(8, 8, &[bg_l, bg_r, mos_huge], &tex).is_ok());
    }
    #[test]
    fn buffered_darken_matches_native_shader_and_preserves_target_alpha() {
        let cases = [
            ([0.8, 0.2, 0.5, 1.0], [0.1, 0.45, 0.2, 0.5], [0.5, 0.2, 0.45, 1.0]),
            ([0.3, 0.1, 0.2, 0.5], [0.05, 0.4, 0.2, 0.5], [0.2, 0.1, 0.2, 0.5]),
            ([0.0; 4], [0.1, 0.2, 0.3, 0.5], [0.0; 4]),
            ([0.3, 0.1, 0.2, 0.5], [0.0; 4], [0.3, 0.1, 0.2, 0.5]),
        ];
        for (mut target, source, expected) in cases {
            blend(Blend::BufferedDarken, &mut target, source);
            for (got, want) in target.into_iter().zip(expected) {
                assert!((got - want).abs() < 0.00001, "{got} != {want}");
            }
        }
        let top = Draw { blend: Blend::BufferedDarken, ..quad(0.0, 0.0, 8.0, 8.0) };
        let image = render(8, 8, &[top], &[solid([20, 30, 40, 255])]).unwrap();
        assert!(image.rgba.iter().all(|&c| c == 0));
    }
}
