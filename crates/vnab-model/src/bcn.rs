//! 块压缩的编码（BC1、BC2、BC3、BC7），给改过的贴图编回原来的格式用。
//!
//! 简单可靠的编法：颜色端点取 4×4 块里各像素沿主方向投影的两头，BC3 的透明度端点取最小、最大值；
//! BC7 只用第 6 种模式（一个子集、RGBA 端点 7 位加 1 位 P、4 位下标）。每个像素取最近的一档。
//! 画质不如专门的压缩器，但解出来都是对的，大片平滑的区域误差在几个色阶以内。

/// 一块 4×4 的 RGBA。
pub type Block = [[u8; 4]; 16];

fn dist(a: &[i32; 4], b: &[u8; 4], channels: usize) -> i32 {
    (0..channels).map(|c| (a[c] - i32::from(b[c])).pow(2)).sum()
}

fn to565(c: [i32; 3]) -> u16 {
    let r = (c[0].clamp(0, 255) * 31 + 127) / 255;
    let g = (c[1].clamp(0, 255) * 63 + 127) / 255;
    let b = (c[2].clamp(0, 255) * 31 + 127) / 255;
    ((r << 11) | (g << 5) | b) as u16
}

fn from565(v: u16) -> [i32; 3] {
    let (r, g, b) = (i32::from(v >> 11), i32::from((v >> 5) & 63), i32::from(v & 31));
    [(r << 3) | (r >> 2), (g << 2) | (g >> 4), (b << 3) | (b >> 2)]
}

/// 端点：各像素沿主方向（协方差的最大特征向量，幂迭代）投影的两头。`channels`：看前几个通道。
fn axis(px: &[[u8; 4]], channels: usize) -> ([i32; 4], [i32; 4]) {
    if px.is_empty() {
        return ([0; 4], [0; 4]);
    }
    let n = px.len() as f32;
    let mean: [f32; 4] = std::array::from_fn(|c| if c < channels { px.iter().map(|p| f32::from(p[c])).sum::<f32>() / n } else { 255.0 });
    let mean_i: [i32; 4] = std::array::from_fn(|c| if c < channels { mean[c].round().clamp(0.0, 255.0) as i32 } else { 255 });
    // 初值取距 mean 最远的像素向量，避免 [1, 1, 1, 1] 与红/绿等正交色块垂直导致协方差乘积归零。
    let mut best_sq = 0.0f32;
    let mut v = [0.0f32; 4];
    let mut cov = [[0f32; 4]; 4];
    for p in px {
        let mut d = [0.0f32; 4];
        let mut sq = 0.0f32;
        for c in 0..channels {
            let dc = f32::from(p[c]) - mean[c];
            d[c] = dc;
            sq += dc * dc;
        }
        if sq > best_sq {
            best_sq = sq;
            v = d;
        }
        for i in 0..channels {
            for j in 0..channels {
                cov[i][j] += d[i] * d[j];
            }
        }
    }
    if best_sq < 1e-6 {
        return (mean_i, mean_i);
    }
    let inv = best_sq.sqrt().recip();
    for x in v.iter_mut().take(channels) {
        *x *= inv;
    }
    for _ in 0..8 {
        let mut next = [0f32; 4];
        let mut sq = 0.0f32;
        for i in 0..channels {
            let mut s = 0.0f32;
            for j in 0..channels {
                s += cov[i][j] * v[j];
            }
            next[i] = s;
            sq += s * s;
        }
        let len = sq.sqrt();
        if len < 1e-6 {
            break;
        }
        let inv = len.recip();
        for c in 0..channels {
            v[c] = next[c] * inv;
        }
    }
    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
    for p in px {
        let mut dot = 0.0f32;
        for c in 0..channels {
            dot += (f32::from(p[c]) - mean[c]) * v[c];
        }
        lo = lo.min(dot);
        hi = hi.max(dot);
    }
    let at = |s: f32| -> [i32; 4] { std::array::from_fn(|c| if c < channels { (mean[c] + v[c] * s).round().clamp(0.0, 255.0) as i32 } else { 255 }) };
    (at(lo), at(hi))
}

/// BC1 的颜色部分（8 字节）。`alpha`：透明度低于 128 的像素用第 3 档（透明的黑，三色模式）。
pub fn bc1(px: &Block, alpha: bool) -> [u8; 8] {
    let mut transparent = [false; 16];
    let mut solid = [[0u8; 4]; 16];
    let mut n_solid = 0usize;
    let mut three = false;
    for (i, &p) in px.iter().enumerate() {
        if alpha && p[3] < 128 {
            transparent[i] = true;
            three = true;
        } else {
            solid[n_solid] = p;
            n_solid += 1;
        }
    }
    let (l, h) = axis(&solid[..n_solid], 3);
    let (lo, hi) = ([l[0], l[1], l[2]], [h[0], h[1], h[2]]);
    let (mut c0, mut c1) = (to565(hi), to565(lo));
    // 四色模式 c0 > c1，三色模式 c0 <= c1。
    if three {
        if c0 > c1 {
            std::mem::swap(&mut c0, &mut c1);
        }
    } else if c0 < c1 {
        std::mem::swap(&mut c0, &mut c1);
    }
    let (a, b) = (from565(c0), from565(c1));
    let mix = |x: i32, y: i32, wx: i32, wy: i32, d: i32| (x * wx + y * wy) / d;
    let (palette, pal_len): ([[i32; 4]; 4], usize) = if three || c0 == c1 {
        let mid: [i32; 3] = std::array::from_fn(|c| mix(a[c], b[c], 1, 1, 2));
        ([[a[0], a[1], a[2], 255], [b[0], b[1], b[2], 255], [mid[0], mid[1], mid[2], 255], [0; 4]], 3)
    } else {
        let p2: [i32; 3] = std::array::from_fn(|c| mix(a[c], b[c], 2, 1, 3));
        let p3: [i32; 3] = std::array::from_fn(|c| mix(a[c], b[c], 1, 2, 3));
        ([[a[0], a[1], a[2], 255], [b[0], b[1], b[2], 255], [p2[0], p2[1], p2[2], 255], [p3[0], p3[1], p3[2], 255]], 4)
    };
    let mut bits = 0u32;
    for (i, p) in px.iter().enumerate() {
        let k = if transparent[i] { 3 } else { (0..pal_len).min_by_key(|&k| dist(&palette[k], p, 3)).unwrap_or(0) as u32 };
        bits |= k << (i * 2);
    }
    let mut out = [0u8; 8];
    out[..2].copy_from_slice(&c0.to_le_bytes());
    out[2..4].copy_from_slice(&c1.to_le_bytes());
    out[4..].copy_from_slice(&bits.to_le_bytes());
    out
}

/// BC2：4 位的透明度 + BC1 的颜色（四色）。
pub fn bc2(px: &Block) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (i, p) in px.iter().enumerate() {
        let a = (u32::from(p[3]) * 15 + 127) / 255;
        out[i / 2] |= (a as u8) << ((i % 2) * 4);
    }
    out[8..].copy_from_slice(&bc1(px, false));
    out
}

/// BC3：8 档的透明度 + BC1 的颜色（四色）。
pub fn bc3(px: &Block) -> [u8; 16] {
    let (lo, hi) = px.iter().fold((255u8, 0u8), |(l, h), p| (l.min(p[3]), h.max(p[3])));
    let mut out = [0u8; 16];
    out[0] = hi;
    out[1] = lo;
    let (a0, a1) = (i32::from(hi), i32::from(lo));
    let mut palette = [a0; 8];
    let pal_len = if hi > lo {
        palette[1] = a1;
        for (k, slot) in palette.iter_mut().enumerate().skip(2) {
            *slot = ((8 - k as i32) * a0 + (k as i32 - 1) * a1) / 7;
        }
        8
    } else {
        1
    };
    let mut bits = 0u64;
    for (i, p) in px.iter().enumerate() {
        let k = (0..pal_len).min_by_key(|&k| (palette[k] - i32::from(p[3])).abs()).unwrap_or(0) as u64;
        bits |= k << (i * 3);
    }
    out[2..8].copy_from_slice(&bits.to_le_bytes()[..6]);
    out[8..].copy_from_slice(&bc1(px, false));
    out
}

const WEIGHTS4: [i32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];

/// 一个端点：7 位的值 + 共用的 P 位，误差最小的那种。
fn endpoint(v: [i32; 4]) -> ([i32; 4], i32) {
    let best = (0..2)
        .map(|p| {
            let q: [i32; 4] = std::array::from_fn(|c| ((v[c] - p + 1) / 2).clamp(0, 127));
            let err: i32 = (0..4).map(|c| (((q[c] << 1) | p) - v[c]).pow(2)).sum();
            (err, q, p)
        })
        .min_by_key(|x| x.0)
        .unwrap_or((0, [0; 4], 0));
    (best.1, best.2)
}

/// BC7 第 6 种模式。
pub fn bc7(px: &Block) -> [u8; 16] {
    let (lo, hi) = axis(px, 4);
    let (mut e0, mut p0) = endpoint(lo);
    let (mut e1, mut p1) = endpoint(hi);
    let full = |e: [i32; 4], p: i32| -> [i32; 4] { std::array::from_fn(|c| (e[c] << 1) | p) };
    let (a, b) = (full(e0, p0), full(e1, p1));
    let palette: [[i32; 4]; 16] = std::array::from_fn(|k| {
        let w = WEIGHTS4[k];
        std::array::from_fn(|c| ((64 - w) * a[c] + w * b[c] + 32) >> 6)
    });
    let mut idx: [usize; 16] = std::array::from_fn(|i| (0..16).min_by_key(|&k| dist(&palette[k], &px[i], 4)).unwrap_or(0));
    // 第一个像素的下标最高位必须是 0：不是的就交换端点、下标反过来。
    if idx[0] >= 8 {
        std::mem::swap(&mut e0, &mut e1);
        std::mem::swap(&mut p0, &mut p1);
        idx.iter_mut().for_each(|k| *k = 15 - *k);
    }
    let mut bits = 1u128 << 6;
    let mut at = 7;
    let mut put = |v: u128, n: usize| {
        bits |= v << at;
        at += n;
    };
    for c in 0..4 {
        put(e0[c] as u128, 7);
        put(e1[c] as u128, 7);
    }
    put(p0 as u128, 1);
    put(p1 as u128, 1);
    for (i, k) in idx.iter().enumerate() {
        put(*k as u128, if i == 0 { 3 } else { 4 });
    }
    bits.to_le_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient() -> Block {
        std::array::from_fn(|i| [(i * 16) as u8, 255 - (i * 10) as u8, 128, (i * 15 + 30) as u8])
    }

    fn err(a: &Block, b: &[u8]) -> i32 {
        a.iter().flatten().zip(b).map(|(x, y)| (i32::from(*x) - i32::from(*y)).abs()).max().unwrap_or(0)
    }

    #[test]
    fn blocks_decode_close() {
        let px = gradient();
        let mut out = [0u8; 64];
        bcdec_rs::bc7(&bc7(&px), &mut out, 16);
        assert!(err(&px, &out) <= 12, "bc7 {}", err(&px, &out));
        bcdec_rs::bc3(&bc3(&px), &mut out, 16);
        assert!(out.chunks(4).zip(&px).all(|(o, p)| (i32::from(o[3]) - i32::from(p[3])).abs() <= 20));
        bcdec_rs::bc2(&bc2(&px), &mut out, 16);
        assert!(out.chunks(4).zip(&px).all(|(o, p)| (i32::from(o[3]) - i32::from(p[3])).abs() <= 9));
        // 一样的颜色：BC1、BC7 都解得一模一样（或差 1）。
        let flat: Block = [[200, 100, 50, 255]; 16];
        bcdec_rs::bc1(&bc1(&flat, false), &mut out, 16);
        assert!(err(&flat, &out) <= 4);
        bcdec_rs::bc7(&bc7(&flat), &mut out, 16);
        assert!(err(&flat, &out) <= 1);
        // 透明的像素（BC1 三色模式）。
        let mut holes = flat;
        holes[3] = [0, 0, 0, 0];
        bcdec_rs::bc1(&bc1(&holes, true), &mut out, 16);
        assert_eq!(&out[12..16], &[0, 0, 0, 0]);
        // 正交红+绿块：不能退化塌缩成泥色，必须保留纯红与纯绿两端点。
        let red_green: Block = std::array::from_fn(|i| if i % 2 == 0 { [255, 0, 0, 255] } else { [0, 255, 0, 255] });
        bcdec_rs::bc1(&bc1(&red_green, false), &mut out, 16);
        assert!(err(&red_green, &out) <= 8, "bc1 orthogonal red/green {}", err(&red_green, &out));
        bcdec_rs::bc7(&bc7(&red_green), &mut out, 16);
        assert!(err(&red_green, &out) <= 2, "bc7 orthogonal red/green {}", err(&red_green, &out));
    }
}
