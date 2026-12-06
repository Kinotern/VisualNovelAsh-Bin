//! 求值：参数 → 各网格的顶点、不透明度、次序、颜色。
//!
//! 按 Cubism Core（版本 4 的 `csmUpdateModel`）的步骤：参数限位 → 参数绑定找键 → 关键形的权重 → 插值 → 变形器从上往下
//! → 网格 → 胶合 → 绘制次序。下标都由 [`Moc3::check`] 核对过（`Moc3::parse` 读完就做），这里直接取；
//! `-1` 表示“没有”的那几个（父部件、父变形器、所属部件、变形器、子组）照规范当没有。

use anyhow::{Result, ensure};

use super::moc3::{Moc3, Ranges};

/// 一张网格这一刻的样子。
#[derive(Debug, Clone, Default)]
pub struct Drawable {
    pub visible: bool,
    /// 画布单位的坐标，y 向下。
    pub points: Vec<[f32; 2]>,
    pub opacity: f32,
    pub order: i32,
    pub multiply: [f32; 3],
    pub screen: [f32; 3],
}

/// 求值的输入。
#[derive(Debug, Clone)]
pub struct Pose {
    pub parameters: Vec<f32>,
    pub part_opacity: Vec<f32>,
    /// 整个模型的不透明度（动作里 `Model` 目标的 `Opacity`）。
    pub opacity: f32,
}

impl Pose {
    /// 模型的默认值。
    pub fn new(m: &Moc3) -> Self {
        Self { parameters: m.parameters.default.clone(), part_opacity: m.parts.visible.iter().map(|v| f32::from(*v != 0)).collect(), opacity: 1.0 }
    }

    /// 设一个参数。模型里没有这个参数时不动（Cubism 的动作对模型里没有的参数不起作用）。
    pub fn set(&mut self, m: &Moc3, id: &str, value: f32) {
        if let Some(i) = m.parameters.ids.iter().position(|x| x == id)
            && let Some(p) = self.parameters.get_mut(i)
        {
            *p = value;
        }
    }

    /// 设一个部件的不透明度。模型里没有这个部件时不动（同上）。
    pub fn set_part(&mut self, m: &Moc3, id: &str, value: f32) {
        if let Some(i) = m.parts.ids.iter().position(|x| x == id)
            && let Some(p) = self.part_opacity.get_mut(i)
        {
            *p = value;
        }
    }
}

/// 一个绑定的结果：各关键形（相对的编号、权重）；超出键的范围的不显示。
#[derive(Debug, Clone, Default)]
struct Weights {
    list: Vec<(usize, f32)>,
    out: bool,
}

/// 找键的结果：在哪个键、往下一个键走了多少、超出范围。
#[derive(Debug, Clone, Copy, Default)]
struct Found {
    index: usize,
    factor: f32,
    out: bool,
}

/// 普通参数找键：差 `eps` 以内算正好在键上。`keys` 不是空的（检查过）。
fn find(keys: &[f32], value: f32, eps: f32) -> Found {
    let at = |index, factor, out| Found { index, factor, out };
    let first = keys[0];
    if keys.len() == 1 {
        return at(0, 0.0, !(value > first - eps && value < first + eps));
    }
    if value < first - eps {
        return at(0, 0.0, true);
    }
    if value < first + eps {
        return at(0, 0.0, false);
    }
    let mut before = first;
    for (i, k) in keys.iter().enumerate().skip(1) {
        if k + eps > value {
            if value > k - eps {
                return at(i, 0.0, false);
            }
            let gap = k - before;
            return if gap <= 0.0 || gap < eps * 1.5 { at(i, 0.0, false) } else { at(i - 1, (value - before) / gap, false) };
        }
        before = *k;
    }
    at(keys.len() - 1, 0.0, true)
}

/// 融合形状的参数找键：不看误差，超出范围按最近的（Core 的做法）。
fn find_blend(keys: &[f32], value: f32) -> Found {
    let at = |index, factor| Found { index, factor, out: false };
    let Some(first) = keys.first().filter(|_| keys.len() > 1) else { return at(0, 0.0) };
    if *first >= value {
        return at(0, 0.0);
    }
    let mut before = *first;
    for (i, k) in keys.iter().enumerate().skip(1) {
        if *k > value {
            let gap = k - before;
            return if gap <= 0.0 { at(i, 0.0) } else { at(i - 1, (value - before) / gap) };
        }
        before = *k;
    }
    at(keys.len() - 1, 0.0)
}

/// 分段线性；没有键 = 不限制（1）。`values` 和 `keys` 一样长（检查过）。
fn piecewise(keys: &[f32], values: &[f32], x: f32) -> f32 {
    if keys.is_empty() {
        return 1.0;
    }
    let f = find_blend(keys, x);
    if f.factor == 0.0 { values[f.index] } else { values[f.index] * (1.0 - f.factor) + values[f.index + 1] * f.factor }
}

/// 可以是 -1（没有）的下标。
fn index(v: &[i32], i: usize) -> Option<usize> {
    usize::try_from(v[i]).ok()
}

/// 检查过不是负数的下标。
fn at(v: &[i32], i: usize) -> usize {
    v[i] as usize
}

/// 变形器这一刻的样子。
#[derive(Debug, Clone)]
pub(crate) enum Shape {
    Warp { grid: Grid, bilinear: bool },
    Rotation { angle: f32, base: f32, x: f32, y: f32, scale: f32, reflect: (bool, bool) },
}

#[derive(Debug, Clone)]
pub(crate) struct Deformer {
    pub(crate) shape: Shape,
    pub(crate) opacity: f32,
    pub(crate) scale: f32,
    pub(crate) multiply: [f32; 3],
    pub(crate) screen: [f32; 3],
}

/// 完整求值结果：变形器状态（供骨架可视化几何复用）与各网格绘制结果。
pub(crate) struct Evaluated {
    pub(crate) deformers: Vec<Option<Deformer>>,
    pub(crate) drawables: Vec<Drawable>,
}

/// 求值。`pose` 的参数、部件个数要和模型一样。
pub fn update(m: &Moc3, pose: &Pose) -> Result<Vec<Drawable>> {
    evaluate(m, pose).map(|e| e.drawables)
}

/// 求值并保留世界空间中的各变形器状态（`None` 表示该变形器当前未显示）。
pub(crate) fn evaluate(m: &Moc3, pose: &Pose) -> Result<Evaluated> {
    ensure!(
        pose.parameters.len() == m.parameters.ids.len() && pose.part_opacity.len() == m.parts.ids.len(),
        "Live2D: the pose has {} parameters / {} parts, the model {} / {}",
        pose.parameters.len(),
        pose.part_opacity.len(),
        m.parameters.ids.len(),
        m.parts.ids.len()
    );
    let found = search(m, pose);
    let weights: Vec<Weights> = (0..m.bindings.begin.len()).map(|b| combine(m, &found, b)).collect();
    let weight = |list: &[i32], i: usize| &weights[at(list, i)];
    let sum = |r: &Ranges, i: usize, w: &Weights, v: &[f32]| -> f32 {
        let begin = r.get(i).start;
        w.list.iter().map(|(k, f)| v[begin + k] * f).sum()
    };
    let colors = |begin: &[i32], i: usize, w: &Weights| -> ([f32; 3], [f32; 3]) {
        // 第 4 版以前没有关键形颜色：乘色白、屏幕色黑（Core 的默认）。
        if begin.is_empty() {
            return ([1.0; 3], [0.0; 3]);
        }
        let b = at(begin, i);
        let get = |v: &[f32]| w.list.iter().map(|(k, f)| v[b + k] * f).sum();
        (std::array::from_fn(|c| get(&m.colors.multiply[c])), std::array::from_fn(|c| get(&m.colors.screen[c])))
    };
    // 部件：显示、不透明度、绘制次序。父部件在前面（检查过）。
    let mut part_visible: Vec<bool> = Vec::with_capacity(m.parts.ids.len());
    let mut part_opacity: Vec<f32> = Vec::with_capacity(m.parts.ids.len());
    let mut part_order: Vec<i32> = Vec::with_capacity(m.parts.ids.len());
    for i in 0..m.parts.ids.len() {
        let w = weight(&m.parts.binding, i);
        let parent = index(&m.parts.parent, i);
        let shown = m.parts.enabled[i] != 0 && parent.is_none_or(|p| part_visible[p]) && !w.out;
        let own = pose.part_opacity[i].clamp(0.0, 1.0);
        part_visible.push(shown);
        part_opacity.push(own * parent.map_or(1.0, |p| part_opacity[p]));
        part_order.push((sum(&m.parts.keyforms, i, w, &m.parts.draw_order) + 0.001) as i32);
    }
    // 变形器：仅显示时才插值，零拷贝借用父变形器 `&list[p]`（父变形器在前面，检查过）。
    let mut list: Vec<Option<Deformer>> = Vec::with_capacity(m.deformers.ids.len());
    for d in 0..m.deformers.ids.len() {
        let part = index(&m.deformers.part, d);
        let parent = index(&m.deformers.parent, d);
        let w = weight(&m.deformers.binding, d);
        let shown = m.deformers.enabled[d] != 0 && part.is_none_or(|p| part_visible[p]) && parent.is_none_or(|p| list[p].is_some()) && !w.out;
        if !shown {
            list.push(None);
            continue;
        }
        let mut one = interpolate(m, d, &weights, &found, pose, &colors);
        if let Some(p) = parent.and_then(|p| list[p].as_ref()) {
            attach(&mut one, p);
        }
        list.push(Some(one));
    }
    // 网格。
    let mut out: Vec<Drawable> = Vec::with_capacity(m.meshes.ids.len());
    for i in 0..m.meshes.ids.len() {
        let mut d = Drawable { multiply: [1.0; 3], ..Drawable::default() };
        let part = index(&m.meshes.part, i);
        let parent_idx = index(&m.meshes.deformer, i);
        let parent = parent_idx.and_then(|p| list[p].as_ref());
        let w = weight(&m.meshes.binding, i);
        d.visible = m.meshes.enabled[i] != 0 && part.is_none_or(|p| part_visible[p]) && (parent_idx.is_none() || parent.is_some()) && !w.out;
        if d.visible {
            let n = at(&m.meshes.points, i);
            d.points = keyform_points(m, &m.meshes.keyforms, i, w, &m.meshes.position, n);
            blend_shapes(m, &found, pose, (&m.blend.mesh, &m.blend.mesh_bindings, &m.meshes.position), i, &mut d.points);
            d.opacity = sum(&m.meshes.keyforms, i, w, &m.meshes.opacity) * part.map_or(1.0, |p| part_opacity[p]);
            d.order = (sum(&m.meshes.keyforms, i, w, &m.meshes.draw_order) + 0.001) as i32;
            (d.multiply, d.screen) = colors(&m.meshes.color_begin, i, w);
            if let Some(p) = parent {
                d.opacity *= p.opacity;
                p.shape.apply(&mut d.points);
                for c in 0..3 {
                    d.multiply[c] *= p.multiply[c];
                    d.screen[c] = p.screen[c] + d.screen[c] - p.screen[c] * d.screen[c];
                }
            }
            d.multiply = d.multiply.map(|c| c.clamp(0.0, 1.0));
            d.screen = d.screen.map(|c| c.clamp(0.0, 1.0));
        }
        out.push(d);
    }
    glue(m, &weights, &mut out);
    if m.canvas.up {
        out.iter_mut().flat_map(|d| d.points.iter_mut()).for_each(|p| p[1] = -p[1]);
    }
    let orders = draw_orders(m, &out, &part_visible, &part_order);
    for (d, o) in out.iter_mut().zip(orders) {
        d.order = o;
    }
    Ok(Evaluated { deformers: list, drawables: out })
}

/// 各参数绑定、融合形状绑定找到的键。
struct Search {
    normal: Vec<Found>,
    blend: Vec<Found>,
}

fn search(m: &Moc3, pose: &Pose) -> Search {
    let p = &m.parameters;
    let mut out = Search { normal: vec![Found::default(); m.keys.begin.len()], blend: vec![Found::default(); m.blend.keys.begin.len()] };
    for i in 0..p.ids.len() {
        let value = parameter(m, pose, i);
        if p.kind[i] == 1 {
            for b in p.blend_bindings.get(i) {
                out.blend[b] = find_blend(&m.key_values[m.blend.keys.get(b)], value);
            }
        } else {
            let eps = 10f32.powi(-p.decimals[i]);
            for b in p.bindings.get(i) {
                out.normal[b] = find(&m.key_values[m.keys.get(b)], value, eps);
            }
        }
    }
    out
}

/// 参数限在范围里；循环的绕回来。
fn parameter(m: &Moc3, pose: &Pose, i: usize) -> f32 {
    let p = &m.parameters;
    let (v, min, max) = (pose.parameters[i], p.min[i], p.max[i]);
    if p.repeat[i] != 0 && max > min {
        let t = (v - min) / (max - min);
        return (t - t.floor()) * (max - min) + min;
    }
    if min <= v { v.min(max) } else { min }
}

/// 一个关键形绑定：各参数绑定的键组合起来。`factor == 0.0` 时原地推进下标，零额外分配。
fn combine(m: &Moc3, found: &Search, b: usize) -> Weights {
    let mut out = Weights { list: vec![(0, 1.0)], out: false };
    let mut stride = 1;
    for k in m.bindings.get(b) {
        let p = at(&m.binding_indices, k);
        let f = found.normal[p];
        out.out |= f.out;
        if f.factor == 0.0 {
            let off = stride * f.index;
            for x in &mut out.list {
                x.0 += off;
            }
        } else {
            let n = out.list.len();
            out.list.reserve(n);
            let off0 = stride * f.index;
            let off1 = stride * (f.index + 1);
            let w0 = 1.0 - f.factor;
            let w1 = f.factor;
            for i in 0..n {
                let (idx, w) = out.list[i];
                out.list[i] = (idx + off0, w * w0);
                out.list.push((idx + off1, w * w1));
            }
        }
        stride *= m.keys.get(p).len();
    }
    out
}

/// 关键形 `begin + k` 的顶点：`position` 里是它在顶点数组里的起点。
fn positions<'a>(m: &'a Moc3, position: &[i32], k: usize, n: usize) -> &'a [[f32; 2]] {
    let from = at(position, k);
    m.positions[from..from + n * 2].as_chunks::<2>().0
}

fn keyform_points(m: &Moc3, r: &Ranges, i: usize, w: &Weights, position: &[i32], n: usize) -> Vec<[f32; 2]> {
    let mut out = vec![[0f32; 2]; n];
    let begin = r.get(i).start;
    for (k, f) in &w.list {
        for (o, p) in out.iter_mut().zip(positions(m, position, begin + k, n)) {
            o[0] += p[0] * f;
            o[1] += p[1] * f;
        }
    }
    out
}

/// 加上融合形状。`what`：对象表、各对象的绑定、关键形顶点的起点。
fn blend_shapes(m: &Moc3, found: &Search, pose: &Pose, what: (&[i32], &Ranges, &[i32]), i: usize, points: &mut [[f32; 2]]) {
    let (targets, bindings, position) = what;
    let bl = &m.blend;
    for (n, _) in targets.iter().enumerate().filter(|(_, t)| usize::try_from(**t) == Ok(i)) {
        for b in bindings.get(n) {
            let p = at(&bl.binding, b);
            let f = found.blend[p];
            let base = at(&bl.base, p);
            let begin = at(&bl.keyform, b);
            let mut limit = 1f32;
            for c in bl.constraints.get(b) {
                let c = at(&bl.constraint_indices, c);
                let r = bl.constraint_values.get(c);
                let value = parameter(m, pose, at(&bl.constraint_parameter, c));
                limit = limit.min(piecewise(&bl.constraint_keys[r.clone()], &bl.constraint_weights[r], value));
            }
            let n = points.len();
            for (k, w) in [(f.index, 1.0 - f.factor), (f.index + 1, f.factor)] {
                if w == 0.0 || k == base {
                    continue;
                }
                for (o, p) in points.iter_mut().zip(positions(m, position, begin + k, n)) {
                    o[0] += p[0] * w * limit;
                    o[1] += p[1] * w * limit;
                }
            }
        }
    }
}

type Colors<'a> = dyn Fn(&[i32], usize, &Weights) -> ([f32; 3], [f32; 3]) + 'a;

/// 一个变形器插值之后、套上父变形器之前的样子。
fn interpolate(m: &Moc3, d: usize, weights: &[Weights], found: &Search, pose: &Pose, colors: &Colors<'_>) -> Deformer {
    let i = at(&m.deformers.index, d);
    let of = |list: &[i32]| &weights[at(list, i)];
    let sum = |r: &Ranges, w: &Weights, v: &[f32]| -> f32 {
        let begin = r.get(i).start;
        w.list.iter().map(|(k, f)| v[begin + k] * f).sum()
    };
    // 种类只有 0（弯曲）、1（旋转），检查过。
    if m.deformers.kind[d] == 1 {
        let r = &m.rotations;
        let w = of(&r.binding);
        // 翻转是开关，不插值：取组合里的第一个关键形。
        let first = r.keyforms.get(i).start + w.list[0].0;
        let scale = sum(&r.keyforms, w, &r.scale);
        let (multiply, screen) = colors(&r.color_begin, i, w);
        return Deformer {
            shape: Shape::Rotation {
                angle: sum(&r.keyforms, w, &r.angle),
                base: r.base_angle[i],
                x: sum(&r.keyforms, w, &r.x),
                y: sum(&r.keyforms, w, &r.y),
                scale,
                reflect: (r.reflect_x[first] != 0, r.reflect_y[first] != 0),
            },
            opacity: sum(&r.keyforms, w, &r.opacity),
            scale,
            multiply,
            screen,
        };
    }
    let r = &m.warps;
    let w = of(&r.binding);
    let n = at(&r.points, i);
    let mut points = keyform_points(m, &r.keyforms, i, w, &r.position, n);
    blend_shapes(m, found, pose, (&m.blend.warp, &m.blend.warp_bindings, &r.position), i, &mut points);
    let (multiply, screen) = colors(&r.color_begin, i, w);
    let grid = Grid::new(points, at(&r.rows, i), at(&r.columns, i));
    Deformer { shape: Shape::Warp { grid, bilinear: r.bilinear[i] != 0 }, opacity: sum(&r.keyforms, w, &r.opacity), scale: 1.0, multiply, screen }
}

/// 套上父变形器。
fn attach(one: &mut Deformer, parent: &Deformer) {
    match &mut one.shape {
        Shape::Warp { grid, .. } => {
            parent.shape.apply(&mut grid.points);
            grid.refresh_affine();
            one.scale = parent.scale;
        }
        Shape::Rotation { angle, x, y, scale, .. } => {
            let at = [*x, *y];
            // 看“上”方向变到哪里，转过去的角度加到自己身上。
            let mut dir = [0.0, if matches!(parent.shape, Shape::Rotation { .. }) { -10.0 } else { -0.1 }];
            let from = parent.shape.point(at);
            let mut to = [0.0f32; 2];
            let mut k = 1.0f32;
            for _ in 0..10 {
                let step = |s: f32| {
                    let p = parent.shape.point([at[0] + dir[0] * s, at[1] + dir[1] * s]);
                    [p[0] - from[0], p[1] - from[1]]
                };
                to = step(k);
                if to != [0.0; 2] {
                    break;
                }
                to = step(-k).map(|v| -v);
                if to != [0.0; 2] {
                    break;
                }
                k *= 0.1;
            }
            dir = dir.map(|v| v + 0.0);
            if to != [0.0; 2] {
                let mut turn = dir[1].atan2(dir[0]) - to[1].atan2(to[0]);
                let pi = std::f32::consts::PI;
                while turn < -pi {
                    turn += pi * 2.0;
                }
                while turn > pi {
                    turn -= pi * 2.0;
                }
                *angle -= turn.to_degrees();
            }
            [*x, *y] = from;
            *scale *= parent.scale;
            one.scale = *scale;
        }
    }
    one.opacity *= parent.opacity;
    for c in 0..3 {
        one.multiply[c] *= parent.multiply[c];
        one.screen[c] = parent.screen[c] + one.screen[c] - parent.screen[c] * one.screen[c];
    }
}

impl Shape {
    fn point(&self, p: [f32; 2]) -> [f32; 2] {
        let mut v = [p];
        self.apply(&mut v);
        v[0]
    }

    fn apply(&self, list: &mut [[f32; 2]]) {
        match self {
            Shape::Rotation { angle, base, x, y, scale, reflect } => {
                let (sin, cos) = f64::from((base + angle) * std::f32::consts::PI / 180.0).sin_cos();
                let (sin, cos) = (sin as f32, cos as f32);
                let sign = |b: bool| if b { -1.0f32 } else { 1.0 };
                let (rx, ry) = (sign(reflect.0), sign(reflect.1));
                for p in list {
                    let [a, b] = *p;
                    *p = [a * scale * cos * rx - b * sin * scale * ry + x, a * scale * sin * rx + b * scale * cos * ry + y];
                }
            }
            Shape::Warp { grid, bilinear } => {
                list.iter_mut().for_each(|p| *p = grid.point(*p, *bilinear));
            }
        }
    }
}

/// 弯曲变形的网格：里面按格子，外面接到按四角算的仿射变换上（±2 格以外全用它）。
#[derive(Debug, Clone)]
pub(crate) struct Grid {
    pub(crate) points: Vec<[f32; 2]>,
    pub(crate) rows: usize,
    pub(crate) columns: usize,
    /// 仿射变换：原点、x 方向、y 方向。
    base: [f32; 2],
    ex: [f32; 2],
    ey: [f32; 2],
}

impl Grid {
    fn new(points: Vec<[f32; 2]>, rows: usize, columns: usize) -> Self {
        let mut g = Self { points, rows, columns, base: [0.0; 2], ex: [0.0; 2], ey: [0.0; 2] };
        g.refresh_affine();
        g
    }

    fn refresh_affine(&mut self) {
        let (a, b, c, d) = (self.at(0, 0), self.at(self.columns, 0), self.at(0, self.rows), self.at(self.columns, self.rows));
        for k in 0..2 {
            let (across, side) = (d[k] - a[k], b[k] - c[k]);
            self.ex[k] = (side + across) * 0.5;
            self.ey[k] = (across - side) * 0.5;
            self.base[k] = (a[k] + b[k] + c[k] + d[k]) * 0.25 - across * 0.5;
        }
    }

    fn at(&self, x: usize, y: usize) -> [f32; 2] {
        self.points[y * (self.columns + 1) + x]
    }

    fn affine(&self, x: f32, y: f32) -> [f32; 2] {
        std::array::from_fn(|k| self.base[k] + self.ex[k] * x + self.ey[k] * y)
    }

    fn point(&self, p: [f32; 2], bilinear: bool) -> [f32; 2] {
        let [x, y] = p;
        let (c, r) = (self.columns as f32, self.rows as f32);
        if (0.0..1.0).contains(&x) && (0.0..1.0).contains(&y) {
            let (i, j) = ((x * c) as usize, (y * r) as usize);
            let (u, v) = (x * c - i as f32, y * r - j as f32);
            let q = [self.at(i, j), self.at(i + 1, j), self.at(i, j + 1), self.at(i + 1, j + 1)];
            return if bilinear {
                std::array::from_fn(|k| (1.0 - u) * q[0][k] * (1.0 - v) + u * q[1][k] * (1.0 - v) + (1.0 - u) * q[2][k] * v + u * q[3][k] * v)
            } else {
                triangles(q, u, v)
            };
        }
        if !(x > -2.0 && x < 3.0 && y > -2.0 && y < 3.0) {
            return self.affine(x, y);
        }
        // 每个方向分三段：外面（-2…0）、格子、外面（1…3）。给出两端的坐标、对应的格点、走了多少。
        let span = |v: f32, n: usize| -> ([f32; 2], [Option<usize>; 2], f32) {
            if v <= 0.0 {
                ([-2.0, 0.0], [None, Some(0)], (v + 2.0) * 0.5)
            } else if v >= 1.0 {
                ([1.0, 3.0], [Some(n), None], (v - 1.0) * 0.5)
            } else {
                let i = ((v * n as f32) as usize).min(n.saturating_sub(1));
                ([i as f32 / n as f32, (i + 1) as f32 / n as f32], [Some(i), Some(i + 1)], v * n as f32 - i as f32)
            }
        };
        let (xs, xi, u) = span(x, self.columns);
        let (ys, yi, v) = span(y, self.rows);
        let corner = |a: usize, b: usize| match (xi[a], yi[b]) {
            (Some(i), Some(j)) => self.at(i, j),
            _ => self.affine(xs[a], ys[b]),
        };
        triangles([corner(0, 0), corner(1, 0), corner(0, 1), corner(1, 1)], u, v)
    }
}

/// 一格分成两个三角形。
fn triangles(q: [[f32; 2]; 4], u: f32, v: f32) -> [f32; 2] {
    std::array::from_fn(|k| {
        if u + v <= 1.0 {
            q[0][k] + (q[1][k] - q[0][k]) * u + (q[2][k] - q[0][k]) * v
        } else {
            q[3][k] + (q[2][k] - q[3][k]) * (1.0 - u) + (q[1][k] - q[3][k]) * (1.0 - v)
        }
    })
}

/// 胶合：两张网格的点互相拉近。
fn glue(m: &Moc3, weights: &[Weights], out: &mut [Drawable]) {
    let g = &m.glues;
    for i in 0..g.a.len() {
        let (a, b, w) = (at(&g.a, i), at(&g.b, i), &weights[at(&g.binding, i)]);
        // 看不见的网格没有求顶点，胶合也就不做（Core 一样只处理显示着的）。
        if !(out[a].visible && out[b].visible) {
            continue;
        }
        let begin = g.keyforms.get(i).start;
        let k: f32 = w.list.iter().map(|(n, f)| g.intensity[begin + n] * f).sum();
        let range = g.info.get(i);
        for (w, p) in g.weights[range.clone()].as_chunks::<2>().0.iter().zip(g.points[range].as_chunks::<2>().0) {
            let (pa, pb) = (usize::from(p[0]), usize::from(p[1]));
            let (x, y) = (out[a].points[pa], out[b].points[pb]);
            let pull = |x: [f32; 2], y: [f32; 2], w: f32| std::array::from_fn(|c| (y[c] - x[c]) * w * k + x[c]);
            out[a].points[pa] = pull(x, y, w[0]);
            out[b].points[pb] = pull(y, x, w[1]);
        }
    }
}

/// 各网格的绘制次序：组里按次序值（相同的按列出的先后），部件在自己的位置展开成它那一组。
fn draw_orders(m: &Moc3, list: &[Drawable], part_visible: &[bool], part_order: &[i32]) -> Vec<i32> {
    let mut out = vec![0; list.len()];
    let mut next = 0;
    let mut seen = vec![false; m.orders.objects.begin.len()];
    fn walk(m: &Moc3, g: usize, list: &[Drawable], parts: (&[bool], &[i32]), seen: &mut [bool], next: &mut i32, out: &mut [i32]) {
        if seen[g] {
            return;
        }
        seen[g] = true;
        let min = m.orders.min[g];
        // 看不见的对象排在组的最小值上（Core 的做法）。
        let mut objects: Vec<(i32, usize)> = m
            .orders
            .objects
            .get(g)
            .map(|o| {
                let i = at(&m.orders.index, o);
                let value = if m.orders.kind[o] == 1 { parts.0[i].then_some(parts.1[i]) } else { list[i].visible.then_some(list[i].order) };
                (value.unwrap_or(min), o)
            })
            .collect();
        objects.sort_by_key(|x| x.0);
        for (_, o) in objects {
            if m.orders.kind[o] == 1 {
                if let Some(sub) = index(&m.orders.group, o) {
                    walk(m, sub, list, parts, seen, next, out);
                }
            } else {
                out[at(&m.orders.index, o)] = *next;
                *next += 1;
            }
        }
    }
    for g in 0..m.orders.objects.begin.len() {
        walk(m, g, list, (part_visible, part_order), &mut seen, &mut next, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_found_like_the_core() {
        let keys = [0.0, 10.0, 30.0];
        let f = |v: f32| {
            let f = find(&keys, v, 0.001);
            (f.index, f.factor, f.out)
        };
        assert_eq!(f(0.0), (0, 0.0, false));
        assert_eq!(f(5.0), (0, 0.5, false));
        assert_eq!(f(10.0), (1, 0.0, false));
        assert_eq!(f(20.0), (1, 0.5, false));
        assert_eq!(f(30.0), (2, 0.0, false));
        assert_eq!((f(31.0), f(-1.0)), ((2, 0.0, true), (0, 0.0, true)));
        assert!(find(&[1.0], 0.0, 0.001).out && !find(&[1.0], 1.0, 0.001).out);
        assert_eq!(piecewise(&[0.0, 1.0], &[0.0, 2.0], 0.25), 0.5);
    }

    #[test]
    fn warp_inside_and_outside() {
        let points = vec![[0.0, 0.0], [10.0, 0.0], [0.0, 10.0], [10.0, 10.0]];
        let g = Grid::new(points, 1, 1);
        // 没有弯的网格，里外都是同一个仿射变换。
        for p in [[0.5, 0.25], [-0.5, 0.5], [1.5, 1.5], [0.5, -1.0], [5.0, 5.0], [-3.0, 0.5], [0.9, 2.0], [2.0, -1.0], [-1.0, 2.0], [-1.0, -1.0], [1.0, 1.0]] {
            for bilinear in [false, true] {
                let o = g.point(p, bilinear);
                assert!((o[0] - p[0] * 10.0).abs() < 1e-3 && (o[1] - p[1] * 10.0).abs() < 1e-3, "{p:?} {o:?}");
            }
        }
    }

    #[test]
    fn evaluates_the_sample() {
        let m = Moc3::parse(&crate::live2d::moc3::tests::sample()).unwrap();
        let mut pose = Pose::new(&m);
        let d = update(&m, &pose).unwrap();
        assert!(update(&m, &Pose { parameters: Vec::new(), part_opacity: Vec::new(), opacity: 1.0 }).is_err());
        assert!(d[0].visible && (d[0].opacity - 0.5).abs() < 1e-6);
        assert_eq!(d[0].points[0], [-0.25, -0.25]);
        pose.set(&m, "Param", 1.0);
        assert_eq!(update(&m, &pose).unwrap()[0].points[0], [0.0, -0.25]);
        pose.set(&m, "Param", 9.0);
        assert_eq!(update(&m, &pose).unwrap()[0].points[3], [0.5, 0.25]);
        pose.set_part(&m, "Part", 0.5);
        assert!((update(&m, &pose).unwrap()[0].opacity - 0.25).abs() < 1e-6);
    }
}
