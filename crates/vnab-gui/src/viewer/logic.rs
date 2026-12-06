//! 立绘查看器的纯逻辑辅助模块：预览几何（Fit、光标锚定缩放、平移）、列表展平、搜索、键盘步进、
//! 维度解析、颜色解析与像素处理（裁边、缩略图）。不依赖 GPUI 类型，可直接单元测试。

use std::collections::{BTreeMap, BTreeSet};

use vnab_core::browse::Frame;
use vnab_core::engine::Facet;

pub use crate::preview::image::Zoom as View;
#[cfg(test)]
use crate::preview::image::{ZOOM_MAX, ZOOM_MIN};

// ---------------------------------------------------------------------- 几何计算

/// 计算图像适配舞台的缩放比（仅缩小不放大），并留出少量边距。
#[must_use]
pub fn fit_scale(stage: (f32, f32), img: (f32, f32)) -> f32 {
    crate::preview::image::fit_scale_with(stage, img, 0.96, 1.0)
}

/// 返回立绘舞台图像相对舞台原点的矩形 `(x, y, w, h)` 及实际缩放倍率。
#[must_use]
pub fn view_rect(view: &View, stage: (f32, f32), img: (f32, f32)) -> ((f32, f32, f32, f32), f32) {
    view.rect_for(stage, img, fit_scale(stage, img))
}

/// 滚轮像素增量（正值 = 向上滚）→ 缩放倍率（每 20px 约 1.16×，与主预览一致）。
#[must_use]
pub fn wheel_factor(dy: f32) -> f32 {
    (dy.clamp(-600., 600.) / crate::preview::image::WHEEL_DIV).exp()
}

/// 计算宽度为 `width` 的缩略图网格列数。
#[must_use]
pub fn grid_cols(width: f32, cell: f32, gap: f32) -> usize {
    (((width + gap) / (cell + gap)).floor() as usize).max(1)
}

// ---------------------------------------------------------------------- 列表

/// 分组列表中的一行：可折叠分类标题或其下的单个条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    /// 分类索引、展开状态、条目数与变体总数。
    Header { cat: usize, open: bool, items: usize, variants: usize },
    /// 分类索引与条目索引。
    Item { cat: usize, item: usize },
}

/// 生成分组列表行：多分类或分类名非空时输出分类标题，未折叠时紧跟其下可见条目。
/// `listed[c]` 为分类 `c` 中经搜索与隐藏过滤后的 `(条目索引, 变体数)`；无可见条目的分类不输出行。
#[must_use]
pub fn flatten(names: &[String], listed: &[Vec<(usize, usize)>], collapsed: &BTreeSet<String>) -> Vec<Row> {
    let mut rows = Vec::new();
    let headers = names.len() > 1 || names.first().is_some_and(|n| !n.is_empty());
    for (c, name) in names.iter().enumerate() {
        let items = listed.get(c).map_or(&[][..], Vec::as_slice);
        if items.is_empty() && names.len() > 1 {
            continue;
        }
        let open = !collapsed.contains(name);
        if headers {
            rows.push(Row::Header { cat: c, open, items: items.len(), variants: items.iter().map(|x| x.1).sum() });
        }
        if open || !headers {
            rows.extend(items.iter().map(|&(i, _)| Row::Item { cat: c, item: i }));
        }
    }
    rows
}

/// 一组的搜索材料（后台取到的）：各张图的名字、各张图的图层名，都是小写。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemText {
    pub variants: Vec<String>,
    pub layers: Vec<Vec<String>>,
}

impl ItemText {
    #[must_use]
    pub fn new(variants: &[(String, String)], layers: &[Vec<String>]) -> Self {
        let low = |s: &String| s.to_lowercase();
        Self { variants: variants.iter().map(|v| low(&v.1)).collect(), layers: layers.iter().map(|l| l.iter().map(low).collect()).collect() }
    }

    /// 名字或图层名里有 `q`（已经小写）的图有几张。
    #[must_use]
    pub fn hits(&self, q: &str) -> usize {
        (0..self.variants.len()).filter(|&v| self.variants[v].contains(q) || self.layers.get(v).is_some_and(|l| l.iter().any(|n| n.contains(q)))).count()
    }
}

/// 分组栏里列出的一组：下标、组名对上了搜索（高亮）、组里对上的图有几张。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listed {
    pub item: usize,
    pub name_hit: bool,
    pub hits: usize,
}

/// 分组栏按搜索过滤一类：类名对上的整类都列；否则组名对上的、组里有图（名字或图层名）对上的列出。`hidden[i]` 的不列
/// （隐藏无法合成的图）。`q` 已经小写；空的全列。
#[must_use]
pub fn filter_items(cat: &str, labels: &[&str], texts: &[Option<&ItemText>], hidden: &[bool], q: &str) -> Vec<Listed> {
    let whole = !q.is_empty() && cat.to_lowercase().contains(q);
    (0..labels.len())
        .filter(|&i| !hidden.get(i).copied().unwrap_or(false))
        .filter_map(|i| {
            if q.is_empty() || whole {
                return Some(Listed { item: i, name_hit: whole, hits: 0 });
            }
            let name_hit = labels[i].to_lowercase().contains(q);
            let hits = texts.get(i).copied().flatten().map_or(0, |t| t.hits(q));
            (name_hit || hits > 0).then_some(Listed { item: i, name_hit, hits })
        })
        .collect()
}

/// 动画自己的帧率：各帧的时长（毫秒）都给了时，按平均时长算；有帧没给时长的给 None（引擎没有给出，要手动定）。
#[must_use]
pub fn native_fps(delays: &[u32]) -> Option<f32> {
    if delays.is_empty() || delays.contains(&0) {
        return None;
    }
    let total: u64 = delays.iter().map(|&d| u64::from(d)).sum();
    Some(1000.0 * delays.len() as f32 / total as f32)
}

/// 规范化搜索词（去首尾空白并转小写）。
#[must_use]
pub fn normalize_query(q: &str) -> String {
    q.trim().to_lowercase()
}

/// 判断变体的标签、键或任一图层名是否命中规范化搜索词。
#[must_use]
pub fn matches(query: &str, label: &str, key: &str, layers: &[String]) -> bool {
    query.is_empty() || label.to_lowercase().contains(query) || key.to_lowercase().contains(query) || layers.iter().any(|l| l.to_lowercase().contains(query))
}

/// 在 `list` 中按偏移 `delta` 步进（如缩略图网格左右 `±1`、上下 `±cols`）。
#[must_use]
pub fn grid_step<T: PartialEq + Clone>(list: &[T], current: Option<&T>, delta: isize) -> Option<T> {
    if list.is_empty() {
        return None;
    }
    let pos = current.and_then(|c| list.iter().position(|x| x == c));
    let next = match pos {
        Some(p) => (p as isize + delta).clamp(0, list.len().saturating_sub(1) as isize) as usize,
        None if delta >= 0 => 0,
        None => list.len().saturating_sub(1),
    };
    list.get(next).cloned()
}

/// 将单帧 RGBA 裁剪到 `(x0, y0, cw, ch)`（自动钳制到画布边界）。
#[must_use]
pub fn crop_frame(f: &Frame, x0: usize, y0: usize, cw: usize, ch: usize) -> Frame {
    let (w, h) = (f.width as usize, f.height as usize);
    if x0 == 0 && y0 == 0 && cw == w && ch == h {
        return f.clone();
    }
    let src = f.to_rgba().unwrap_or_default();
    let mut out = vec![0u8; cw * ch * 4];
    for y in 0..ch.min(h.saturating_sub(y0)) {
        let n = cw.min(w.saturating_sub(x0));
        let s = ((y0 + y) * w + x0) * 4;
        if let (Some(src), Some(dst)) = (src.get(s..s + n * 4), out.get_mut(y * cw * 4..y * cw * 4 + n * 4)) {
            dst.copy_from_slice(src);
        }
    }
    Frame { width: cw as u32, height: ch as u32, channels: 4, pixels: out, delay_ms: f.delay_ms }
}

/// 将 `fg` 按 Alpha 合成到 `bg` 上（1×1 纯色或尺寸不一致的 `bg` 拉伸至 `fg` 画布，与舞台一致）。
pub fn composite_over(fg: &Frame, bg: &Frame) -> anyhow::Result<Frame> {
    let fg_px = fg.to_rgba()?;
    let bg_px = bg.to_rgba()?;
    let (w, h) = (fg.width as usize, fg.height as usize);
    let (bw, bh) = (bg.width.max(1) as usize, bg.height.max(1) as usize);
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let by = (y * bh) / h.max(1);
        for x in 0..w {
            let bx = (x * bw) / w.max(1);
            let fi = (y * w + x) * 4;
            let bi = (by * bw + bx) * 4;
            let fp = fg_px.get(fi..fi + 4).unwrap_or(&[0, 0, 0, 0]);
            let bp = bg_px.get(bi..bi + 4).unwrap_or(&[0, 0, 0, 255]);
            let fa = f32::from(fp[3]) / 255.0;
            let ba = f32::from(bp[3]) / 255.0;
            let oa = fa + ba * (1.0 - fa);
            let dst = &mut out[fi..fi + 4];
            if oa > 0.0 {
                for c in 0..3 {
                    let v = (f32::from(fp[c]) * fa + f32::from(bp[c]) * ba * (1.0 - fa)) / oa;
                    dst[c] = v.round().clamp(0.0, 255.0) as u8;
                }
            }
            dst[3] = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    Ok(Frame { width: fg.width, height: fg.height, channels: 4, pixels: out, delay_ms: fg.delay_ms })
}

/// 计算生效的维度选项：当前条目包含已记忆值时优先复用，否则取首项。
#[must_use]
pub fn resolve_facets(facets: &[Facet], saved: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    facets
        .iter()
        .filter_map(|(key, _, choices)| {
            let first = choices.first()?;
            let v = saved.get(key).filter(|v| choices.iter().any(|(c, _)| c == *v)).unwrap_or(&first.0);
            Some((key.clone(), v.clone()))
        })
        .collect()
}

// ---------------------------------------------------------------------- 颜色

/// 解析 `#rgb`、`#rrggbb`（`#` 可选）或十进制 `r, g, b` / `r g b` 颜色。
#[must_use]
pub fn parse_color(s: &str) -> Option<[u8; 3]> {
    let s = s.trim();
    let parts: Vec<&str> = s.split([',', ' ', ';']).filter(|p| !p.is_empty()).collect();
    if parts.len() == 3 {
        let mut c = [0u8; 3];
        for (d, p) in c.iter_mut().zip(&parts) {
            *d = p.trim().parse().ok()?;
        }
        return Some(c);
    }
    let h = s.strip_prefix('#').unwrap_or(s);
    if !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let digit = |i: usize, n: usize| u8::from_str_radix(h.get(i..i + n)?, 16).ok();
    match h.len() {
        6 => Some([digit(0, 2)?, digit(2, 2)?, digit(4, 2)?]),
        3 => Some([digit(0, 1)? * 17, digit(1, 1)? * 17, digit(2, 1)? * 17]),
        _ => None,
    }
}

#[must_use]
pub fn color_hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

#[must_use]
pub fn color_u32(c: [u8; 3]) -> u32 {
    (u32::from(c[0]) << 16) | (u32::from(c[1]) << 8) | u32::from(c[2])
}

/// 生成单色 1×1 不透明帧（用于纯色背景导出）。
#[must_use]
pub fn solid_frame(c: [u8; 3]) -> Frame {
    Frame { width: 1, height: 1, channels: 4, pixels: vec![c[0], c[1], c[2], 255], delay_ms: 0 }
}

// ---------------------------------------------------------------------- 像素处理

/// 计算 RGBA 缓冲区中 Alpha 大于 `threshold` 的像素包围盒 `(x0, y0, x1, y1)`（闭区间）。
fn opaque_box_rgba(px: &[u8], w: usize, h: usize, threshold: u8) -> Option<(usize, usize, usize, usize)> {
    if px.len() < w.saturating_mul(h).saturating_mul(4) {
        return None;
    }
    let mut b: Option<(usize, usize, usize, usize)> = None;
    for y in 0..h {
        let row = &px[y * w * 4..(y + 1) * w * 4];
        let mut xs = row.as_chunks::<4>().0.iter().enumerate().filter(|(_, p)| p[3] > threshold).map(|(x, _)| x);
        let Some(first) = xs.next() else { continue };
        let last = xs.next_back().unwrap_or(first);
        b = Some(match b {
            None => (first, y, last, y),
            Some((x0, y0, x1, y1)) => (x0.min(first), y0.min(y), x1.max(last), y1.max(y)),
        });
    }
    b
}

/// 计算所有帧中 Alpha 大于 `threshold` 的联合包围盒 `(x0, y0, x1, y1)`（闭区间）；无效帧显式报错。
pub fn opaque_box(frames: &[Frame], threshold: u8) -> anyhow::Result<Option<(usize, usize, usize, usize)>> {
    let mut b: Option<(usize, usize, usize, usize)> = None;
    for f in frames {
        let (w, h) = (f.width as usize, f.height as usize);
        let px = f.to_rgba()?;
        if let Some((fx0, fy0, fx1, fy1)) = opaque_box_rgba(&px, w, h, threshold) {
            b = Some(match b {
                None => (fx0, fy0, fx1, fy1),
                Some((x0, y0, x1, y1)) => (x0.min(fx0), y0.min(fy0), x1.max(fx1), y1.max(fy1)),
            });
        }
    }
    Ok(b)
}

/// 裁掉透明边缘：所有帧共用同一包围盒（防止动画抖动）；全透明输入原样返回，帧转换失败显式报错。
pub fn trim_frames(frames: Vec<Frame>) -> anyhow::Result<Vec<Frame>> {
    let mut rgbas: Vec<Vec<u8>> = Vec::with_capacity(frames.len());
    let mut bbox: Option<(usize, usize, usize, usize)> = None;
    for f in &frames {
        let px = f.to_rgba()?;
        if let Some((fx0, fy0, fx1, fy1)) = opaque_box_rgba(&px, f.width as usize, f.height as usize, 0) {
            bbox = Some(match bbox {
                None => (fx0, fy0, fx1, fy1),
                Some((x0, y0, x1, y1)) => (x0.min(fx0), y0.min(fy0), x1.max(fx1), y1.max(fy1)),
            });
        }
        rgbas.push(px);
    }
    let Some((x0, y0, x1, y1)) = bbox else { return Ok(frames) };
    let (cw, ch) = (x1 - x0 + 1, y1 - y0 + 1);
    Ok(frames
        .into_iter()
        .zip(rgbas)
        .map(|(f, src)| {
            let (w, h) = (f.width as usize, f.height as usize);
            if (cw, ch) == (w, h) {
                return f;
            }
            let mut out = vec![0u8; cw * ch * 4];
            for y in 0..ch.min(h.saturating_sub(y0)) {
                let n = cw.min(w.saturating_sub(x0));
                let s = ((y0 + y) * w + x0) * 4;
                if let (Some(src), Some(dst)) = (src.get(s..s + n * 4), out.get_mut(y * cw * 4..y * cw * 4 + n * 4)) {
                    dst.copy_from_slice(src);
                }
            }
            Frame { width: cw as u32, height: ch as u32, channels: 4, pixels: out, delay_ms: f.delay_ms }
        })
        .collect())
}

/// 生成缩略图：先裁透明边，再按 Alpha 加权面积平均缩放至长边不超过 `max` 像素（避免透明色渗边）；全透明帧返回 `None`。
#[must_use]
pub fn thumbnail(f: &Frame, max: u32) -> Option<Frame> {
    let (w, h) = (f.width as usize, f.height as usize);
    let px = f.to_rgba().ok()?;
    let (x0, y0, x1, y1) = opaque_box_rgba(&px, w, h, 8)?;
    let (cw, ch) = (x1 - x0 + 1, y1 - y0 + 1);
    let s = (cw.max(ch) as f32 / max.max(1) as f32).max(1.0);
    let (tw, th) = (((cw as f32 / s) as usize).max(1), ((ch as f32 / s) as usize).max(1));
    let span = |t: usize, origin: usize, end: usize| {
        let a = origin + (t as f32 * s) as usize;
        let b = (origin + ((t + 1) as f32 * s) as usize).min(end + 1).max(a + 1);
        a..b
    };
    let mut out = vec![0u8; tw * th * 4];
    for ty in 0..th {
        let ys = span(ty, y0, y1);
        for tx in 0..tw {
            let xs = span(tx, x0, x1);
            let (mut acc, mut n) = ([0u64; 4], 0u64);
            for y in ys.clone() {
                for x in xs.clone() {
                    let Some(p) = px.get((y * w + x) * 4..(y * w + x) * 4 + 4) else { continue };
                    let a = u64::from(p[3]);
                    acc[0] += u64::from(p[0]) * a;
                    acc[1] += u64::from(p[1]) * a;
                    acc[2] += u64::from(p[2]) * a;
                    acc[3] += a;
                    n += 1;
                }
            }
            let d = &mut out[(ty * tw + tx) * 4..(ty * tw + tx) * 4 + 4];
            for c in 0..3 {
                d[c] = acc[c].checked_div(acc[3]).unwrap_or(0) as u8;
            }
            d[3] = (acc[3] / n.max(1)) as u8;
        }
    }
    Some(Frame { width: tw as u32, height: th as u32, channels: 4, pixels: out, delay_ms: 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: u32, h: u32, opaque: &[(u32, u32)]) -> Frame {
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for &(x, y) in opaque {
            let i = ((y * w + x) * 4) as usize;
            pixels[i..i + 4].copy_from_slice(&[200, 100, 50, 255]);
        }
        Frame { width: w, height: h, channels: 4, pixels, delay_ms: 0 }
    }

    #[test]
    fn fit_never_enlarges() {
        assert!((fit_scale((1000., 1000.), (100., 50.)) - 0.96).abs() < 1e-6);
        assert!((fit_scale((500., 1000.), (1000., 1000.)) - 0.48).abs() < 1e-6);
        assert!((fit_scale((0., 0.), (10., 10.)) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn zoom_keeps_point_under_cursor() {
        let stage = (800., 600.);
        let img = (400., 300.);
        let fit = fit_scale(stage, img);
        let mut v = View { fit: false, zoom: 1.0, pan: (30., -20.) };
        let pointer = (120., 80.); // 相对舞台中心
        let image_point = |v: &View| {
            let ((x, y, _, _), s) = view_rect(v, stage, img);
            ((stage.0 / 2. + pointer.0 - x) / s, (stage.1 / 2. + pointer.1 - y) / s)
        };
        let before = image_point(&v);
        v.zoom_at(2.5, pointer, fit);
        let after = image_point(&v);
        assert!((before.0 - after.0).abs() < 1e-3 && (before.1 - after.1).abs() < 1e-3);
        assert!((v.zoom - 2.5).abs() < 1e-6);
        // 非 Fit 模式保存绝对倍率：舞台尺寸变化时倍率保持不变。
        assert!((view_rect(&v, (400., 300.), img).1 - 2.5).abs() < 1e-6);
    }

    #[test]
    fn zoom_is_clamped() {
        let mut v = View::default();
        v.zoom_at(1000., (0., 0.), 0.5);
        assert!((v.zoom - ZOOM_MAX).abs() < 1e-6);
        v.zoom_at(1e-6, (0., 0.), 0.5);
        assert!((v.zoom - ZOOM_MIN).abs() < 1e-6);
        v.zoom_at(f32::NAN, (0., 0.), 0.5);
        assert!((v.zoom - ZOOM_MIN).abs() < 1e-6);
        assert!(wheel_factor(20.) > 1.1 && wheel_factor(20.) < 1.25);
        assert!(wheel_factor(-20.) < 0.9);
        v.toggle_fit_actual();
        assert_eq!(v, View::default());
        v.toggle_fit_actual();
        assert!(!v.fit && (v.zoom - 1.0).abs() < 1e-6);
    }

    #[test]
    fn drag_and_rect() {
        let mut v = View::default();
        let fit = fit_scale((200., 200.), (100., 100.));
        v.pan_by((10., 5.), fit);
        let ((x, y, w, h), s) = view_rect(&v, (200., 200.), (100., 100.));
        assert!((s - 0.96).abs() < 1e-6);
        assert!((w - 96.).abs() < 1e-4 && (h - 96.).abs() < 1e-4);
        assert!((x - (100. + 10. - 48.)).abs() < 1e-4 && (y - (100. + 5. - 48.)).abs() < 1e-4);
    }

    #[test]
    fn grid_columns() {
        assert_eq!(grid_cols(300., 140., 8.), 2);
        assert_eq!(grid_cols(50., 140., 8.), 1);
        assert_eq!(grid_cols(148. * 3. - 8., 140., 8.), 3);
    }

    #[test]
    fn flatten_respects_collapse() {
        let names = vec!["A".to_owned(), "B".to_owned()];
        let counts = vec![vec![(0, 2), (1, 3)], vec![(0, 1)]];
        let mut collapsed = BTreeSet::new();
        let rows = flatten(&names, &counts, &collapsed);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0], Row::Header { cat: 0, open: true, items: 2, variants: 5 });
        collapsed.insert("A".to_owned());
        let rows = flatten(&names, &counts, &collapsed);
        assert_eq!(
            rows,
            vec![
                Row::Header { cat: 0, open: false, items: 2, variants: 5 },
                Row::Header { cat: 1, open: true, items: 1, variants: 1 },
                Row::Item { cat: 1, item: 0 }
            ]
        );
        // 单个无名分类不显示标题行且不可折叠。
        let rows = flatten(&[String::new()], &[vec![(0, 1), (1, 1)]], &collapsed);
        assert_eq!(rows, vec![Row::Item { cat: 0, item: 0 }, Row::Item { cat: 0, item: 1 }]);
        // 过滤掉的组不列；一组都不剩的类不列。
        let rows = flatten(&names, &[vec![(1, 3)], vec![]], &BTreeSet::new());
        assert_eq!(rows, vec![Row::Header { cat: 0, open: true, items: 1, variants: 3 }, Row::Item { cat: 0, item: 1 }]);
    }

    #[test]
    fn group_search_counts_hits() {
        let t = ItemText::new(&[("0".into(), "Smile".into()), ("1".into(), "angry".into())], &[vec![], vec!["face/SMILE2".into()]]);
        assert_eq!(t.hits("smile"), 2);
        let labels = ["花子", "太郎"];
        let texts = [Some(&t), None];
        // 组名对上：高亮；组里的图对上：写命中数；隐藏的不列；类名对上整类都列。
        assert_eq!(filter_items("立绘", &labels, &texts, &[false, false], "smile"), [Listed { item: 0, name_hit: false, hits: 2 }]);
        assert_eq!(filter_items("立绘", &labels, &texts, &[false, false], "太郎"), [Listed { item: 1, name_hit: true, hits: 0 }]);
        assert!(filter_items("立绘", &labels, &texts, &[true, false], "smile").is_empty());
        assert_eq!(filter_items("立绘", &labels, &texts, &[false, false], "立绘").len(), 2);
        assert_eq!(filter_items("立绘", &labels, &texts, &[false, true], "").len(), 1);
        assert_eq!(native_fps(&[33, 33, 34]).map(f32::round), Some(30.0));
        assert_eq!(native_fps(&[33, 0]), None);
    }

    #[test]
    fn search_by_name_or_layer() {
        let q = normalize_query("  Smile ");
        assert!(matches(&q, "a_smile", "k", &[]));
        assert!(matches(&q, "x", "k", &["face_SMILE".into()]));
        assert!(!matches(&q, "x", "k", &["face".into()]));
        assert!(matches(&normalize_query("0012"), "x", "sp_0012", &[]));
        assert!(matches("", "x", "y", &[]));
    }

    #[test]
    fn stepping() {
        let list = vec![1, 2, 3, 4, 5, 6];
        assert_eq!(grid_step(&list, Some(&2), 1), Some(3));
        assert_eq!(grid_step(&list, Some(&2), 3), Some(5));
        assert_eq!(grid_step(&list, Some(&5), -3), Some(2));
        assert_eq!(grid_step(&list, Some(&6), 1), Some(6));
        assert_eq!(grid_step(&list, Some(&1), -1), Some(1));
        assert_eq!(grid_step(&list, Some(&99), 1), Some(1));
        assert_eq!(grid_step(&list, None, -1), Some(6));
        assert_eq!(grid_step::<i32>(&[], None, 1), None);
    }

    #[test]
    fn facets_resolve() {
        let facets: Vec<Facet> = vec![
            ("size".into(), "Size".into(), vec![("".into(), "Normal".into()), ("L".into(), "L".into())]),
            ("file".into(), "File".into(), vec![("a".into(), "a".into())]),
            ("empty".into(), "Empty".into(), vec![]),
        ];
        let mut saved = BTreeMap::new();
        saved.insert("size".to_owned(), "L".to_owned());
        saved.insert("file".to_owned(), "zz".to_owned());
        let r = resolve_facets(&facets, &saved);
        assert_eq!(r.get("size").map(String::as_str), Some("L"));
        assert_eq!(r.get("file").map(String::as_str), Some("a"));
        assert!(!r.contains_key("empty"));
    }

    #[test]
    fn colours() {
        assert_eq!(parse_color("#282830"), Some([0x28, 0x28, 0x30]));
        assert_eq!(parse_color("FFF"), Some([255, 255, 255]));
        assert_eq!(parse_color("10, 20,30"), Some([10, 20, 30]));
        assert_eq!(parse_color("10 20 30"), Some([10, 20, 30]));
        assert_eq!(parse_color("300,0,0"), None);
        assert_eq!(parse_color("#12345"), None);
        assert_eq!(parse_color("#gg0000"), None);
        assert_eq!(color_hex([1, 171, 255]), "#01abff");
        assert_eq!(parse_color(&color_hex([9, 8, 7])), Some([9, 8, 7]));
        assert_eq!(color_u32([0x12, 0x34, 0x56]), 0x123456);
    }

    #[test]
    fn trim_shares_one_box() {
        let a = frame(10, 10, &[(2, 3)]);
        let b = frame(10, 10, &[(6, 7)]);
        let out = trim_frames(vec![a, b]).unwrap();
        assert_eq!((out[0].width, out[0].height), (5, 5));
        assert_eq!((out[1].width, out[1].height), (5, 5));
        assert_eq!(out[0].pixels[3], 255);
        assert_eq!(out[1].pixels[(4 * 5 + 4) * 4 + 3], 255);
        let empty = frame(4, 4, &[]);
        assert_eq!(trim_frames(vec![empty.clone()]).unwrap()[0].width, 4);
    }

    #[test]
    fn thumbnails_shrink() {
        let mut pts = Vec::new();
        for y in 0..100 {
            for x in 0..50 {
                pts.push((x + 10, y));
            }
        }
        let t = thumbnail(&frame(200, 100, &pts), 20).unwrap_or_else(|| frame(0, 0, &[]));
        assert_eq!((t.width, t.height), (10, 20));
        assert_eq!(&t.pixels[..4], &[200, 100, 50, 255]);
        assert!(thumbnail(&frame(8, 8, &[]), 20).is_none());
    }
}
