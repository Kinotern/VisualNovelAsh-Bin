//! 确定性中位切分（Median-Cut）256 色调色板构建与索引映射。

use std::collections::HashMap;

struct ColorBox {
    start: usize,
    end: usize,
    r_min: u8,
    r_max: u8,
    g_min: u8,
    g_max: u8,
    b_min: u8,
    b_max: u8,
    total_count: u64,
}

impl ColorBox {
    fn from_slice(colors: &[([u8; 3], u64)], start: usize, end: usize) -> Self {
        let (mut r_min, mut r_max) = (255u8, 0u8);
        let (mut g_min, mut g_max) = (255u8, 0u8);
        let (mut b_min, mut b_max) = (255u8, 0u8);
        let mut total_count = 0u64;
        for &(rgb, count) in &colors[start..end] {
            r_min = r_min.min(rgb[0]);
            r_max = r_max.max(rgb[0]);
            g_min = g_min.min(rgb[1]);
            g_max = g_max.max(rgb[1]);
            b_min = b_min.min(rgb[2]);
            b_max = b_max.max(rgb[2]);
            total_count = total_count.saturating_add(count);
        }
        Self { start, end, r_min, r_max, g_min, g_max, b_min, b_max, total_count }
    }

    fn len(&self) -> usize {
        self.end - self.start
    }

    fn longest_axis(&self) -> (usize, u8) {
        let dr = self.r_max - self.r_min;
        let dg = self.g_max - self.g_min;
        let db = self.b_max - self.b_min;
        if dg >= dr && dg >= db {
            (1, dg)
        } else if dr >= db {
            (0, dr)
        } else {
            (2, db)
        }
    }

    fn average_rgb(&self, colors: &[([u8; 3], u64)]) -> [u8; 3] {
        let (mut sr, mut sg, mut sb, mut total) = (0u128, 0u128, 0u128, 0u128);
        for &(rgb, count) in &colors[self.start..self.end] {
            let c = u128::from(count);
            sr += u128::from(rgb[0]) * c;
            sg += u128::from(rgb[1]) * c;
            sb += u128::from(rgb[2]) * c;
            total += c;
        }
        if total == 0 {
            return colors.get(self.start).map_or([0, 0, 0], |&(rgb, _)| rgb);
        }
        let half = total / 2;
        [((sr + half) / total) as u8, ((sg + half) / total) as u8, ((sb + half) / total) as u8]
    }
}

/// 基于 RGBA8 像素构建确定性中位切分调色板（最多 `max_colors.min(256)` 种颜色）。
/// 若原图去重后的 RGB 颜色数不超过上限，则无损返回原色表。
#[must_use]
pub fn build_palette(rgba: &[u8], max_colors: usize) -> Vec<[u8; 3]> {
    let limit = max_colors.min(256);
    if limit == 0 || rgba.len() < 4 {
        return Vec::new();
    }

    let mut counts: HashMap<[u8; 3], u64> = HashMap::new();
    for &[r, g, b, _] in rgba.as_chunks::<4>().0 {
        *counts.entry([r, g, b]).or_insert(0) += 1;
    }

    let mut colors: Vec<([u8; 3], u64)> = counts.into_iter().collect();
    // 固定排序，避免受 HashMap 随机迭代顺序影响。
    colors.sort_unstable_by_key(|&(rgb, _)| rgb);

    if colors.len() <= limit {
        return colors.into_iter().map(|(rgb, _)| rgb).collect();
    }

    let mut boxes = Vec::with_capacity(limit);
    boxes.push(ColorBox::from_slice(&colors, 0, colors.len()));

    while boxes.len() < limit {
        let best = boxes
            .iter()
            .enumerate()
            .filter(|(_, b)| b.len() >= 2 && b.longest_axis().1 > 0)
            .max_by(|(_, a), (_, b)| {
                let ra = a.longest_axis().1;
                let rb = b.longest_axis().1;
                ra.cmp(&rb).then_with(|| a.total_count.cmp(&b.total_count)).then_with(|| b.start.cmp(&a.start))
            })
            .map(|(i, _)| i);

        let Some(idx) = best else { break };
        let b = boxes.swap_remove(idx);
        let (axis, _) = b.longest_axis();
        colors[b.start..b.end].sort_unstable_by_key(|&(rgb, _)| (rgb[axis], rgb));

        let half = b.total_count / 2;
        let mut acc = 0u64;
        let mut split = b.start + 1;
        for (offset, &(_, c)) in colors[b.start..b.end].iter().enumerate() {
            acc = acc.saturating_add(c);
            if acc >= half {
                split = (b.start + offset + 1).clamp(b.start + 1, b.end - 1);
                break;
            }
        }
        boxes.push(ColorBox::from_slice(&colors, b.start, split));
        boxes.push(ColorBox::from_slice(&colors, split, b.end));
    }

    let mut palette: Vec<[u8; 3]> = boxes.iter().map(|b| b.average_rgb(&colors)).collect();
    palette.sort_unstable();
    palette.dedup();
    palette
}

/// 将 RGBA8 像素映射到给定调色板索引（优先哈希精确命中，未命中按欧氏 RGB 平方距离取最近色并缓存）。
#[must_use]
pub fn map_to_palette(rgba: &[u8], palette: &[[u8; 3]]) -> Vec<u8> {
    let pixels = rgba.as_chunks::<4>().0;
    if pixels.is_empty() {
        return Vec::new();
    }
    let pal = &palette[..palette.len().min(256)];
    if pal.is_empty() {
        return vec![0; pixels.len()];
    }

    let mut lookup: HashMap<[u8; 3], u8> = HashMap::with_capacity(pal.len() * 2);
    for (idx, &rgb) in pal.iter().enumerate() {
        lookup.entry(rgb).or_insert(idx as u8);
    }

    let mut out = Vec::with_capacity(pixels.len());
    for &[r, g, b, _] in pixels {
        let key = [r, g, b];
        if let Some(&idx) = lookup.get(&key) {
            out.push(idx);
            continue;
        }
        let mut best_idx = 0u8;
        let mut best_dist = i32::MAX;
        for (idx, &[pr, pg, pb]) in pal.iter().enumerate() {
            let dr = i32::from(r) - i32::from(pr);
            let dg = i32::from(g) - i32::from(pg);
            let db = i32::from(b) - i32::from(pb);
            let dist = dr * dr + dg * dg + db * db;
            if dist < best_dist {
                best_dist = dist;
                best_idx = idx as u8;
            }
        }
        lookup.insert(key, best_idx);
        out.push(best_idx);
    }
    out
}

/// 严格无损查表：当且仅当每个像素的 RGB 都精确存在于 `palette` 中时返回 `Some(indices)`。
#[must_use]
pub fn exact_indices(rgba: &[u8], palette: &[[u8; 3]]) -> Option<Vec<u8>> {
    let pixels = rgba.as_chunks::<4>().0;
    if pixels.is_empty() {
        return Some(Vec::new());
    }
    let pal = &palette[..palette.len().min(256)];
    if pal.is_empty() {
        return None;
    }

    let mut lookup: HashMap<[u8; 3], u8> = HashMap::with_capacity(pal.len() * 2);
    for (idx, &rgb) in pal.iter().enumerate() {
        lookup.entry(rgb).or_insert(idx as u8);
    }

    let mut out = Vec::with_capacity(pixels.len());
    for &[r, g, b, _] in pixels {
        let &idx = lookup.get(&[r, g, b])?;
        out.push(idx);
    }
    Some(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn lossless_when_within_limit_and_exact_indices() {
        let rgba = [
            255, 0, 0, 255, // 红
            0, 255, 0, 255, // 绿
            0, 0, 255, 128, // 蓝
            255, 0, 0, 0, // 重复红
        ];
        let pal = build_palette(&rgba, 256);
        assert_eq!(pal, vec![[0, 0, 255], [0, 255, 0], [255, 0, 0]]);
        let exact = exact_indices(&rgba, &pal).unwrap();
        assert_eq!(exact, vec![2, 1, 0, 2]);
        assert_eq!(map_to_palette(&rgba, &pal), exact);

        // 存在调色板外颜色时 `exact_indices` 应返回 None。
        let extra = [255, 0, 0, 255, 1, 2, 3, 255];
        assert_eq!(exact_indices(&extra, &pal), None);
    }

    #[test]
    fn median_cut_is_deterministic_and_bounded() {
        let mut rgba = Vec::new();
        for r in (0..=255).step_by(17) {
            for g in (0..=255).step_by(17) {
                for b in (0..=255).step_by(51) {
                    rgba.extend_from_slice(&[r as u8, g as u8, b as u8, 255]);
                }
            }
        }
        let pal1 = build_palette(&rgba, 64);
        let pal2 = build_palette(&rgba, 64);
        assert_eq!(pal1, pal2);
        assert!(!pal1.is_empty() && pal1.len() <= 64);

        let mapped = map_to_palette(&rgba, &pal1);
        assert_eq!(mapped.len(), rgba.len() / 4);
        assert!(mapped.iter().all(|&i| usize::from(i) < pal1.len()));

        // 空输入与 0 色上限边界用例。
        assert!(build_palette(&[], 256).is_empty());
        assert!(build_palette(&rgba, 0).is_empty());
        assert_eq!(exact_indices(&[], &pal1), Some(Vec::new()));
    }
}
