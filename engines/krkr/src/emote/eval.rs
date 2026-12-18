//! 求值：动作、时间、变量 → 各次绘制。
//!
//! 按 `emoteplayer.dll` 的步骤：每层找关键帧、插值（0x1002D9B0）→ 叠上父层的位置、矩阵、不透明度（0x1002E910）→ 子动作
//! （0x10031950）→ 网格（0x1002F3B0：贝塞尔面、沿父层的面再变形）→ 按优先级列出绘制（0x10039C80）、按深度稳定排序 →
//! 模板遮罩（0x10046440）。

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use anyhow::{Context as _, Result, bail, ensure};

use vnab_model::raster::{Blend, Draw};

use super::{Frame, Layer, Model, Motion, Source};

/// Keep the extension byte: 0x118 is buffered darken, not legacy mode 8.
fn blend_mode(raw: i64, label: &str) -> Result<Blend> {
    match raw & !0xF0 {
        0 | 6 => Ok(Blend::Normal),
        1 => Ok(Blend::Add),
        2 | 5 => Ok(Blend::Subtract),
        3 => Ok(Blend::Multiply),
        4 => Ok(Blend::Screen),
        0x108 => Ok(Blend::BufferedDarken),
        _ => bail!("{}", trf!("图层 {label} 的混合方式 0x{raw:X} 不支持", "layer {label} uses unsupported blend mode 0x{raw:X}")),
    }
}

/// 变量的值。
pub type Variables = BTreeMap<String, f64>;

/// 求值的结果。
#[derive(Debug, Default)]
pub struct Scene {
    pub draws: Vec<Draw>,
    /// 点形状图层的位置（摇摆的根）。
    pub shapes: HashMap<String, [f64; 2]>,
}

/// 子动作最多套多少层（防坏数据）。
const DEPTH: usize = 32;
/// 面最多分多少份。
const DIVISION: f64 = 50.0;

type Point = [f64; 2];
/// `x' = a x + b y; y' = c x + d y`。
type Matrix = [f64; 4];

const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0];
const NO_COLOR: u32 = 0xFF80_8080;

fn apply(m: &Matrix, p: Point) -> Point {
    [m[0] * p[0] + m[1] * p[1], m[2] * p[0] + m[3] * p[1]]
}

/// 先 `b` 后 `a`。
fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
    [a[0] * b[0] + a[1] * b[2], a[0] * b[1] + a[1] * b[3], a[2] * b[0] + a[3] * b[2], a[2] * b[1] + a[3] * b[3]]
}

fn mix(a: f64, b: f64, t: f64) -> f64 {
    if a == b { a } else { t * b + (1.0 - t) * a }
}

/// 图层这一刻的样子。
#[derive(Debug, Clone, Copy)]
struct State {
    coord: [f64; 3],
    flip: [bool; 2],
    angle: f64,
    zoom: [f64; 2],
    slant: [f64; 2],
    opacity: u32,
    visible: bool,
    active: bool,
    matrix: Matrix,
}

/// 网格的变形链：一层一个，从里到外。
#[derive(Debug)]
struct Warp {
    /// 面（世界坐标的 16 个点）和把世界坐标换到面里的变换；没有的只是断开。
    patch: Option<Patch>,
    /// 里面的不跟着变形，只整个移动。
    rigid: bool,
    /// 面的框多大、分多少份（给没有面的图层算细分用）。
    size: f64,
    division: f64,
    next: Option<Rc<Self>>,
}

#[derive(Debug, Clone)]
struct Patch {
    points: [Point; 16],
    inverse: Matrix,
    offset: Point,
}

impl Patch {
    fn at(&self, p: Point) -> Point {
        bezier(&self.points, apply(&self.inverse, [p[0] + self.offset[0], p[1] + self.offset[1]]))
    }
}

/// 双三次贝塞尔面。
fn bezier(points: &[Point; 16], p: Point) -> Point {
    let w = |t: f64| {
        let u = 1.0 - t;
        [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t]
    };
    let (x, y) = (w(p[0]), w(p[1]));
    let mut out = [0.0; 2];
    for (n, q) in points.iter().enumerate() {
        let k = x[n % 4] * y[n / 4];
        out[0] += q[0] * k;
        out[1] += q[1] * k;
    }
    out
}

/// 不变形的面。
fn flat(n: usize) -> Point {
    [(n % 4) as f64 / 3.0, (n / 4) as f64 / 3.0]
}

/// 模板的一个节点。
#[derive(Debug, Default)]
struct Node {
    /// 位 0–1：1 留下里面、2 挖掉里面；位 2：由几层合成。
    kind: i64,
    parent: Option<usize>,
    items: Vec<usize>,
}

/// 一次绘制（排序之前）。
struct Item {
    draw: Draw,
    z: f64,
    node: Option<usize>,
    /// 空白框：不画，也不当遮罩。
    blank: bool,
}

struct Context<'a> {
    model: &'a Model,
    variables: &'a Variables,
    items: Vec<Item>,
    nodes: Vec<Node>,
    shapes: HashMap<String, Point>,
}

/// 子动作从外层接过来的。
struct Outer {
    root: State,
    warp: Option<Rc<Warp>>,
    node: Option<usize>,
    color: u32,
    /// 这个动作的根乘上的颜色。
    tint: u32,
    independent: bool,
    clip: Option<super::clip::Rect>,
}

pub fn evaluate(model: &Model, chara: &str, name: &str, time: f64, variables: &Variables) -> Result<Scene> {
    let mut cx = Context { model, variables, items: Vec::new(), nodes: Vec::new(), shapes: HashMap::new() };
    let root =
        State { coord: [0.0; 3], flip: [false; 2], angle: 0.0, zoom: [1.0; 2], slant: [0.0; 2], opacity: 255, visible: true, active: true, matrix: IDENTITY };
    let outer = Outer { root, warp: None, node: None, color: NO_COLOR, tint: NO_COLOR, independent: false, clip: None };
    let m = model.motion(chara, name).with_context(|| trf!("没有动作 {chara}/{name}", "no motion {chara}/{name}"))?;
    let order = cx.play(m, time, outer, 0)?;
    Ok(cx.finish(order))
}

/// 一层找到的关键帧：这一帧、下一帧、走了多少。
struct Found<'a> {
    frame: &'a Frame,
    next: Option<(&'a Frame, f64)>,
}

fn find(l: &Layer, time: f64) -> Option<Found<'_>> {
    let n = l.frames.iter().rposition(|f| f.time <= time)?;
    let frame = l.frames.get(n)?;
    if frame.null {
        return None;
    }
    let next = l.frames.get(n + 1).filter(|x| frame.tween && !x.null && x.time > frame.time);
    let next = next.map(|x| {
        let mut gone = time - frame.time;
        if frame.step > 0.0 {
            gone = (gone / frame.step).floor() * frame.step;
        }
        (x, gone / (x.time - frame.time))
    });
    Some(Found { frame, next: next.filter(|x| x.1.abs() >= 1.192_092_895_507_812_5e-7) })
}

fn eased(c: Option<&super::Curve>, t: f64) -> f64 {
    c.map_or(t, |c| c.value(t))
}

/// 角度走近的一边，结果在 0–360。
fn turn(a: f64, b: f64, t: f64) -> f64 {
    if a == b {
        return a;
    }
    let b = if b <= a {
        if a - b > 180.0 { b + 360.0 } else { b }
    } else if b - a > 180.0 {
        b - 360.0
    } else {
        b
    };
    let v = mix(a, b, t);
    if v < 0.0 {
        v + 360.0
    } else if v >= 360.0 {
        v - 360.0
    } else {
        v
    }
}

fn clip_rect(state: &State, origin: Point, depth: bool) -> super::clip::Rect {
    let shift = apply(&state.matrix, origin);
    let point = |p| {
        let p = apply(&state.matrix, p);
        [p[0] + state.coord[0] - shift[0], p[1] + state.coord[if depth { 2 } else { 1 }] - shift[1]]
    };
    let (a, b) = (point([-16.0, -16.0]), point([16.0, 16.0]));
    [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])]
}

/// 打包的颜色按通道插值。
fn blend_color(a: u32, b: u32, t: f64) -> u32 {
    if a == b {
        return a;
    }
    let k = (t * 256.0) as i64;
    let part = |s: u32| (((i64::from(b >> s & 0xFF) * k + i64::from(a >> s & 0xFF) * (256 - k)) >> 8) as u32 & 0xFF) << s;
    part(0) | part(8) | part(16) | part(24)
}

/// 两层颜色乘起来（0x80 是 1）。
fn combine_color(a: u32, b: u32) -> u32 {
    if b == NO_COLOR {
        return a;
    }
    if a == NO_COLOR {
        return b;
    }
    let part = |s: u32| ((((a >> s) & 0xFF) * ((b >> s) & 0xFF)) >> 7).min(255) << s;
    let alpha = ((a >> 24) * (b >> 24)) / 255;
    part(0) | part(8) | part(16) | (alpha << 24)
}

/// 自己的变换，按规定的次序。
fn own_matrix(l: &Layer, s: &State) -> Matrix {
    let mut m = IDENTITY;
    for op in l.order {
        match op {
            0 => {
                if s.flip[0] {
                    m[0] = -m[0];
                    m[1] = -m[1];
                }
                if s.flip[1] {
                    m[2] = -m[2];
                    m[3] = -m[3];
                }
            }
            1 if s.angle != 0.0 => {
                let (sin, cos) = s.angle.to_radians().sin_cos();
                m = multiply(&[cos, -sin, sin, cos], &m);
            }
            2 => {
                m[0] *= s.zoom[0];
                m[1] *= s.zoom[0];
                m[2] *= s.zoom[1];
                m[3] *= s.zoom[1];
            }
            3 if s.slant != [0.0; 2] => m = multiply(&[1.0, s.slant[0], s.slant[1], 1.0], &m),
            _ => {}
        }
    }
    m
}

/// 求值时一层的全部东西。
struct Live {
    state: State,
    null: bool,
    /// 内容的框：宽、高、原点（加上帧里的偏移）。
    size: Point,
    origin: Point,
    source: Source,
    blend: i64,
    color: [u32; 4],
    /// 自己的面，和合并了父层之后的。
    patch: Vec<Point>,
    full: Vec<Point>,
    /// 沿这条链变形。
    chain: Option<Rc<Warp>>,
    /// 自己给子层的链。
    own: Option<Rc<Warp>>,
    /// 子层的模板。
    node: Option<usize>,
    inner_node: Option<usize>,
    /// 子动作的时间。
    time: f64,
    /// 变形前的四角对应的变换：原点在世界里的位置。
    corner: Point,
    clip: Option<super::clip::Rect>,
}

impl Context<'_> {
    fn value(&self, id: &str) -> f64 {
        self.variables.get(id).copied().unwrap_or(0.0)
    }

    /// 放一个动作；返回它的绘制（按次序）。
    fn play(&mut self, m: &Motion, time: f64, outer: Outer, depth: usize) -> Result<Vec<usize>> {
        ensure!(depth <= DEPTH, "{}", trf!("子动作套了超过 {DEPTH} 层（多半是互相引用）", "sub-motions are nested deeper than {DEPTH} (probably a loop)"));
        // 动作自己的时间：由变量定的，或者循环、停在最后。
        let time = match m.parameter.and_then(|p| m.parameters.get(p)) {
            Some(p) => p.time(self.value(&p.id)),
            None if m.repeat >= 0.0 && m.last > m.repeat && time >= m.last => m.repeat + (time - m.last).rem_euclid(m.last - m.repeat),
            None => time.clamp(0.0, m.last.max(0.0)),
        };
        let times: Vec<f64> = m.parameters.iter().map(|p| p.time(self.value(&p.id))).collect();
        let mut live: Vec<Live> = Vec::with_capacity(m.layers.len());
        live.push(Live {
            state: outer.root,
            null: false,
            size: [0.0; 2],
            origin: [0.0; 2],
            source: Source::None,
            blend: 16,
            color: [NO_COLOR; 4],
            patch: Vec::new(),
            full: Vec::new(),
            chain: outer.warp.clone(),
            own: outer.warp.clone(),
            node: outer.node,
            inner_node: outer.node,
            time,
            corner: [0.0; 2],
            clip: outer.clip,
        });
        for l in m.layers.iter().skip(1) {
            let one = self.layer(m, l, &times, time, &live, outer.independent);
            live.push(one);
        }
        // 子动作先放好（各层自己的绘制记下来，按优先级排）。
        let mut groups: Vec<Vec<usize>> = vec![Vec::new(); m.layers.len()];
        let tint = combine_color(outer.color, outer.tint);
        for (i, l) in m.layers.iter().enumerate().skip(1) {
            let Some(x) = live.get(i) else { continue };
            if l.kind == 1 && !x.null && l.shape == 0 && x.state.coord.iter().all(|v| v.is_finite()) {
                let p = warped(x.chain.as_ref(), [x.state.coord[0], x.state.coord[1]]);
                self.shapes.entry(l.label.clone()).or_insert(p);
            }
            // 某些作者导出明确保存NaN坐标：GPU没有可覆盖的屏幕几何。
            // 保留原始帧/检视告警；不要改成0把附件画到另一处。
            if !x.state.visible || x.null || !x.state.coord.iter().all(|v| v.is_finite()) {
                continue;
            }
            let group = match (&x.source, l.kind) {
                (Source::Motion(c, n), 3) => {
                    let sub = self.model.motion(c, n).with_context(|| trf!("找不到子动作 {c}/{n}", "sub-motion {c}/{n} not found"))?;
                    let shift = apply(&x.state.matrix, [-x.origin[0], -x.origin[1]]);
                    let mut root = x.state;
                    root.coord[0] += shift[0];
                    root.coord[if l.depth { 2 } else { 1 }] += shift[1];
                    let inner = Outer {
                        root,
                        warp: x.own.clone(),
                        node: x.node,
                        color: if l.inherit & 0x200 != 0 { tint } else { NO_COLOR },
                        tint: x.color[0],
                        independent: l.independent,
                        clip: x.clip,
                    };
                    let time = x.time;
                    self.play(sub, time, inner, depth + 1)?
                }
                (Source::Icon(_) | Source::Blank(_), 0 | 6 | 10 | 12) => vec![self.draw(m, &live, i, tint)?],
                _ => Vec::new(),
            };
            if let Some(n) = live.get(i).and_then(|x| x.inner_node).filter(|n| live.get(i).is_some_and(|x| Some(*n) != x.node))
                && let Some(node) = self.nodes.get_mut(n)
            {
                node.items.clone_from(&group);
            }
            if let Some(g) = groups.get_mut(i) {
                *g = group;
            }
        }
        // 合成的模板：自己和列出的各层。
        for (i, l) in m.layers.iter().enumerate().filter(|(_, l)| l.kind == 12 && l.stencil & 4 != 0) {
            let Some(n) = live.get(i).and_then(|x| x.inner_node).filter(|n| live.get(i).is_some_and(|x| Some(*n) != x.node)) else { continue };
            let mut list: Vec<usize> = Vec::new();
            for name in &l.composite {
                if let Some(k) = m.layers.iter().position(|x| x.label == *name) {
                    list.extend(groups.get(k).into_iter().flatten());
                    continue;
                }
                // 整个文件里都没有这个名字的是作废的引用（样本里有），没有可合成的；在别的动作里的这里做不了，报错。
                let elsewhere = self.model.objects.values().flat_map(|o| o.values()).flat_map(|x| &x.layers).any(|x| x.label == *name);
                ensure!(
                    !elsewhere,
                    "{}",
                    trf!(
                        "模板 {} 合成的图层 {name} 在别的动作里，不支持",
                        "layer {name} composed into stencil {} is in another motion; not supported",
                        l.label
                    )
                );
            }
            if let Some(node) = self.nodes.get_mut(n) {
                node.items.extend(list);
            }
        }
        // 次序：优先级表里后面的先画。
        let order = m.priority.iter().rfind(|p| p.0 <= time).or(m.priority.first());
        let mut out = Vec::new();
        match order {
            Some((_, list)) => list.iter().rev().filter_map(|i| groups.get(*i)).for_each(|g| out.extend(g)),
            None => groups.iter().rev().for_each(|g| out.extend(g)),
        }
        Ok(out)
    }

    /// 一层的求值。
    fn layer(&mut self, m: &Motion, l: &Layer, times: &[f64], time: f64, live: &[Live], independent: bool) -> Live {
        let direct = live.get(l.parent);
        // 标着“透明”的父层往上跳过。
        let mut up = l.parent;
        while up != 0 && m.layers.get(up).is_some_and(|p| p.inherit & 0x40_0000 != 0) {
            up = m.layers.get(up).map_or(0, |p| p.parent);
        }
        let parent = live.get(up).map_or_else(|| live[0].state, |p| p.state);
        let root = live[0].state;
        let t = l.parameter.and_then(|p| times.get(p)).copied().unwrap_or(time);
        // 模板：父层有就接父层的。
        let node = direct.and_then(|p| p.inner_node);
        let chain = direct.and_then(|p| p.own.clone());
        let Some(found) = find(l, t) else {
            let state = State { visible: false, ..parent };
            return Live {
                state,
                null: true,
                size: [0.0; 2],
                origin: [0.0; 2],
                source: Source::None,
                blend: 16,
                color: [NO_COLOR; 4],
                patch: Vec::new(),
                full: Vec::new(),
                own: chain.clone(),
                chain,
                node,
                inner_node: node,
                time: t,
                corner: [0.0; 2],
                clip: direct.and_then(|p| p.clip),
            };
        };
        let f = found.frame;
        let mut s = own_state(&found);
        let patch = patch_of(&found, l);
        let color = color_of(&found);
        s.active = parent.active;
        s.visible = s.active;
        if live.get(up).is_some_and(|p| !p.null)
            && let (Some(pl), Some(p)) = (m.layers.get(up), live.get(up))
        {
            follow_mesh(pl, p, l, &mut s);
        }
        // 位置。
        let k = if m.layers.get(up).is_some_and(|p| p.depth) { 2 } else { 1 };
        let moved = apply(&parent.matrix, [s.coord[0], s.coord[k]]);
        s.coord[0] = moved[0];
        s.coord[k] = moved[1];
        for c in 0..3 {
            s.coord[c] += parent.coord[c];
        }
        let of = |a: u32, b: u32| a * b / 255;
        if l.inherit & 0x400 != 0 {
            s.opacity = of(s.opacity, parent.opacity);
        } else if !independent {
            s.opacity = of(s.opacity, root.opacity);
        }
        // 变换：全继承的接在父层的矩阵后面；部分继承的把选中的几样加起来再算，外面再套动作的根。
        let bit = |b: i64| l.inherit & b != 0;
        let add = |s: &mut State, o: &State, sign: f64| {
            if bit(4) {
                s.flip[0] ^= o.flip[0];
            }
            if bit(8) {
                s.flip[1] ^= o.flip[1];
            }
            if bit(0x10) {
                s.angle += o.angle * sign;
            }
            for (k, b) in [(0, 0x20), (1, 0x40)] {
                if bit(b) {
                    s.zoom[k] = if sign > 0.0 {
                        s.zoom[k] * o.zoom[k]
                    } else if o.zoom[k] != 0.0 {
                        s.zoom[k] / o.zoom[k]
                    } else {
                        0.0
                    };
                }
            }
            for (k, b) in [(0, 0x80), (1, 0x100)] {
                if bit(b) {
                    s.slant[k] += o.slant[k] * sign;
                }
            }
        };
        if l.inherit & 0x1FC == 0x1FC {
            s.matrix = multiply(&parent.matrix, &own_matrix(l, &s));
            add(&mut s, &parent, 1.0);
        } else {
            add(&mut s, &parent, 1.0);
            if independent {
                s.matrix = own_matrix(l, &s);
            } else {
                add(&mut s, &root, -1.0);
                s.matrix = own_matrix(l, &s);
                add(&mut s, &root, 1.0);
                s.matrix = multiply(&root.matrix, &s.matrix);
            }
        }
        let (size, base) = match &f.source {
            Source::Icon(n) => self.model.icons.get(*n).map_or(([0.0; 2], [0.0; 2]), |x| (x.size, x.origin)),
            Source::Blank(b) => ([b[0], b[1]], [b[2], b[3]]),
            _ => ([0.0; 2], [0.0; 2]),
        };
        let origin = [base[0] + f.origin[0], base[1] + f.origin[1]];
        let shift = apply(&s.matrix, origin);
        let corner = [s.coord[0] - shift[0], s.coord[1] - shift[1]];
        let boxed = matches!(f.source, Source::Icon(_) | Source::Blank(_));
        let mut one = Live {
            state: s,
            null: false,
            size,
            origin: if boxed { origin } else { f.origin },
            source: f.source.clone(),
            blend: f.blend,
            color,
            full: patch.clone(),
            patch,
            own: None,
            chain,
            node,
            inner_node: node,
            time: t - f.time + f.offset,
            corner,
            clip: direct.and_then(|p| p.clip),
        };
        if l.kind == 7 && matches!(one.source, Source::Clip) && one.state.visible {
            // Native 10044d55..10044ee8 transforms the two opposite corners
            // [-16,-16]/[16,16], normalizes them, then intersects the parent AABB.
            let rect = clip_rect(&one.state, one.origin, l.depth);
            one.clip = Some(super::clip::intersect(one.clip, rect));
        }
        // 自己的面、自己断不断开。
        let spreads = l.mesh != 0 && !one.patch.is_empty() && boxed && l.sync & 8 != 0;
        let rigid = one.chain.is_some() && l.inherit & 0x200_0000 == 0;
        if l.combine {
            if spreads {
                self.combine(m, live, l, &mut one);
            } else {
                one.full.clear();
            }
        }
        let world = if l.mesh == 1 && boxed { world_patch(&one) } else { None };
        one.own = if spreads || rigid {
            let patch = world.filter(|_| spreads);
            let size = one.size[0] + one.size[1];
            Some(Rc::new(Warp { patch, rigid, size, division: l.division, next: one.chain.clone() }))
        } else {
            one.chain.clone()
        };
        // 模板。
        let has_image = !matches!(l.kind, 0 | 11 | 12) || boxed;
        if l.stencil != 0 && one.state.visible && has_image {
            self.nodes.push(Node { kind: l.stencil, parent: node, items: Vec::new() });
            one.inner_node = Some(self.nodes.len() - 1);
        }
        one
    }

    /// 把父层的面的变化加到自己的面上，链里就不用再走那一层。
    fn combine(&self, m: &Motion, live: &[Live], l: &Layer, one: &mut Live) {
        let mut up = l.parent;
        while let (Some(p), Some(pl)) = (live.get(up).filter(|_| up != 0), m.layers.get(up)) {
            let spreads = !p.null && pl.mesh != 0 && pl.sync & 8 != 0 && !p.patch.is_empty() && matches!(p.source, Source::Icon(_) | Source::Blank(_));
            if spreads {
                if let (Some(c), Some(o)) = (&one.chain, &p.own)
                    && Rc::ptr_eq(c, o)
                {
                    one.chain = o.next.clone();
                }
                for (n, (a, b)) in one.full.iter_mut().zip(&p.patch).enumerate() {
                    let base = flat(n);
                    a[0] += b[0] - base[0];
                    a[1] += b[1] - base[1];
                }
            }
            if !pl.combine {
                break;
            }
            up = pl.parent;
        }
    }

    /// 一层的绘制。
    fn draw(&mut self, m: &Motion, live: &[Live], i: usize, tint: u32) -> Result<usize> {
        let (Some(x), Some(l)) = (live.get(i), m.layers.get(i)) else { bail!("{}", tr!("图层编号越界", "layer index out of range")) };
        let s = &x.state;
        let [w, h] = x.size;
        let place = |u: f64, v: f64| {
            let p = apply(&s.matrix, [u * w, v * h]);
            [p[0] + x.corner[0], p[1] + x.corner[1]]
        };
        // 分成多少格。
        let total = w + h;
        let share = |n: f64| ((w * n / total.max(1.0)).floor(), n);
        let patch = if l.mesh == 1 { world_patch(x) } else { None };
        let outer = std::iter::successors(x.chain.as_ref(), |c| c.next.as_ref()).find(|c| c.patch.is_some());
        let division = match (l.mesh, outer) {
            (1, _) => l.division.min(DIVISION),
            (_, Some(c)) => (c.division.min(DIVISION) * total / c.size.max(1.0)).floor().min(DIVISION),
            _ => 0.0,
        };
        let (nx, ny) = if patch.is_some() || (outer.is_some() && division > 0.0) || x.chain.is_some() {
            let (a, n) = share(division);
            (a as usize + 1, (n - a) as usize + 1)
        } else {
            (1, 1)
        };
        let mut points = Vec::with_capacity((nx + 1) * (ny + 1));
        let mut uvs = Vec::with_capacity(points.capacity());
        for y in 0..=ny {
            for xx in 0..=nx {
                let (u, v) = (xx as f64 / nx as f64, y as f64 / ny as f64);
                points.push(patch.as_ref().map_or_else(|| place(u, v), |p| bezier(&p.points, [u, v])));
                uvs.push([u as f32, v as f32]);
            }
        }
        self.chain_points(x, l, &mut points);
        let mut indices = Vec::with_capacity(nx * ny * 6);
        for y in 0..ny {
            for xx in 0..nx {
                let a = y * (nx + 1) + xx;
                let q = [a, a + 1, a + nx + 1, a + 1, a + nx + 2, a + nx + 1];
                indices.extend(q.map(|n| u16::try_from(n).unwrap_or(0)));
            }
        }
        let mode = x.blend & 0xF;
        let blend = blend_mode(x.blend, &l.label)?;
        let tint = if matches!(mode, 2 | 3 | 5) { NO_COLOR } else { tint };
        let colors = x.color.map(|c| combine_color(c, tint));
        let one = if x.blend & 0xF0 == 0 { 255.0 } else { 128.0 };
        let channel = |s: u32, base: f32| colors.iter().map(|c| (c >> s & 0xFF) as f32).sum::<f32>() / 4.0 / base;
        let (texture, blank) = match x.source {
            Source::Icon(n) => (n, false),
            _ => (0, true),
        };
        let mut draw = Draw {
            points: points.iter().map(|p| [p[0] as f32, p[1] as f32]).collect(),
            uvs,
            indices,
            texture,
            opacity: s.opacity as f32 / 255.0 * channel(24, 255.0),
            // 颜色从高到低是 ARGB。
            multiply: [channel(16, one), channel(8, one), channel(0, one)],
            screen: [0.0; 3],
            blend,
            masks: Vec::new(),
            // 只当遮罩的、空白的不画。
            hidden: blank || !matches!(l.kind, 0 | 6 | 10),
            // 驱动将模式6延后，用该纹理的alpha遮住像素化的场景。
            // 这里先标记，View::place按预览宽度换算格子大小。
            mosaic: if mode == 6 { 1.0 } else { 0.0 },
            cull: false,
        };
        super::clip::apply(&mut draw, x.clip)?;
        self.items.push(Item { draw, z: s.coord[2], node: x.node, blank });
        Ok(self.items.len() - 1)
    }

    /// 沿父层的面变形；断开的那一层以外只整个移动。
    fn chain_points(&self, x: &Live, l: &Layer, points: &mut [Point]) {
        let start = [x.state.coord[0], x.state.coord[1]];
        let mut mark = start;
        let mut at = x.chain.as_ref();
        let rigid = x.chain.is_some() && l.inherit & 0x200_0000 == 0;
        if !rigid {
            while let Some(c) = at {
                if let Some(p) = &c.patch {
                    points.iter_mut().for_each(|q| *q = p.at(*q));
                    mark = p.at(mark);
                }
                at = c.next.as_ref();
                if c.rigid {
                    break;
                }
            }
        }
        let from = mark;
        while let Some(c) = at {
            if let Some(p) = &c.patch {
                mark = p.at(mark);
            }
            at = c.next.as_ref();
        }
        if from != mark {
            points.iter_mut().for_each(|q| *q = [q[0] + mark[0] - from[0], q[1] + mark[1] - from[1]]);
        }
    }

    /// 按深度排好，接上模板。
    fn finish(mut self, mut order: Vec<usize>) -> Scene {
        // 次序里没有的只可能是遮罩。
        let mut present = vec![false; self.items.len()];
        for &i in &order {
            if let Some(p) = present.get_mut(i) {
                *p = true;
            }
        }
        for (i, seen) in present.into_iter().enumerate() {
            if !seen {
                order.push(i);
                if let Some(x) = self.items.get_mut(i) {
                    x.draw.hidden = true;
                }
            }
        }
        // 模式6在普通场景完成后处理；重排完成后再给模板建立下标。
        order.sort_by(|a, b| {
            let mosaic = |i: usize| self.items[i].draw.mosaic > 0.0;
            mosaic(*a).cmp(&mosaic(*b)).then_with(|| self.depth(*a).total_cmp(&self.depth(*b)))
        });
        let mut place = vec![usize::MAX; self.items.len()];
        for (k, i) in order.iter().enumerate() {
            if let Some(p) = place.get_mut(*i) {
                *p = k;
            }
        }
        let mut draws = Vec::with_capacity(order.len());
        for i in order {
            let Some(x) = self.items.get_mut(i) else { continue };
            let mut d = std::mem::take(&mut x.draw);
            let mut at = self.items.get(i).and_then(|x| x.node);
            while let Some(n) = at.and_then(|n| self.nodes.get(n)) {
                let list = n.items.iter().filter(|k| self.items.get(**k).is_some_and(|x| !x.blank));
                let list: Vec<usize> = list.filter_map(|k| place.get(*k).copied()).collect();
                match n.kind & 3 {
                    1 => d.masks.push((list, false)),
                    2 => d.masks.push((list, true)),
                    _ => {}
                }
                at = n.parent;
            }
            draws.push(d);
        }
        Scene { draws, shapes: self.shapes }
    }

    fn depth(&self, i: usize) -> f64 {
        self.items.get(i).map_or(0.0, |x| x.z)
    }
}

fn own_state(found: &Found<'_>) -> State {
    let f = found.frame;
    let mut s = State {
        coord: f.coord,
        flip: f.flip,
        angle: f.angle,
        zoom: f.zoom,
        slant: f.slant,
        opacity: f.opacity.clamp(0.0, 255.0) as u32,
        visible: true,
        active: true,
        matrix: IDENTITY,
    };
    if let Some((n, t)) = found.next {
        s.angle = turn(f.angle, n.angle, eased(f.angle_curve.as_ref(), t));
        let (z, k) = (eased(f.zoom_curve.as_ref(), t), eased(f.slant_curve.as_ref(), t));
        s.zoom = std::array::from_fn(|i| mix(f.zoom[i], n.zoom[i], z));
        s.slant = std::array::from_fn(|i| mix(f.slant[i], n.slant[i], k));
        if f.coord != n.coord {
            let c = eased(f.coord_curve.as_ref(), t);
            s.coord = std::array::from_fn(|i| mix(f.coord[i], n.coord[i], c));
        }
        let o = eased(f.color_curve.as_ref(), t);
        s.opacity = mix(f.opacity, n.opacity, o).round().clamp(0.0, 255.0) as u32;
    }
    s
}

fn color_of(found: &Found<'_>) -> [u32; 4] {
    let f = found.frame;
    match found.next {
        Some((n, t)) => {
            let t = eased(f.color_curve.as_ref(), t);
            std::array::from_fn(|i| blend_color(f.color[i], n.color[i], t))
        }
        None => f.color,
    }
}

fn patch_of(found: &Found<'_>, l: &Layer) -> Vec<Point> {
    if l.mesh != 1 {
        return Vec::new();
    }
    let f = found.frame;
    let Some((n, t)) = found.next else { return f.patch.clone() };
    if f.patch.is_empty() && n.patch.is_empty() {
        return Vec::new();
    }
    let t = eased(f.mesh_curve.as_ref(), t);
    let get = |v: &[Point], i: usize| v.get(i).copied().unwrap_or_else(|| flat(i));
    (0..16).map(|i| [0, 1].map(|k| mix(get(&f.patch, i)[k], get(&n.patch, i)[k], t))).collect()
}

/// 父层的面带着子层走（位置、角度、缩放）。
fn follow_mesh(pl: &Layer, p: &Live, l: &Layer, s: &mut State) {
    if p.patch.is_empty() || !p.state.visible || pl.sync & 1 == 0 || pl.mesh != 1 || p.size[0] == 0.0 || p.size[1] == 0.0 {
        return;
    }
    let Ok(patch) = <[Point; 16]>::try_from(p.patch.as_slice()) else { return };
    let k = if pl.depth { 2 } else { 1 };
    let at = [(p.origin[0] + s.coord[0]) / p.size[0], (p.origin[1] + s.coord[k]) / p.size[1]];
    let q = bezier(&patch, at);
    s.coord[0] = p.size[0] * q[0] - p.origin[0];
    s.coord[k] = p.size[1] * q[1] - p.origin[1];
    let turns = pl.sync & 2 != 0 && l.inherit & 0x10 != 0;
    let scales = pl.sync & 4 != 0 && l.inherit & 0x60 != 0;
    if !turns && !scales {
        return;
    }
    let near = |dx: f64, dy: f64| bezier(&patch, [at[0] + dx, at[1] + dy]);
    let e = 0.0001;
    let (a, b, c, d) = (near(-e, 0.0), near(e, 0.0), near(0.0, -e), near(0.0, e));
    if turns {
        let across = (b[1] - a[1]).atan2(b[0] - a[0]);
        let down = (-(d[0] - c[0])).atan2(d[1] - c[1]);
        s.angle += ((across + down) * 0.5).to_degrees();
    }
    if scales {
        let area = |p: Point| ((b[0] - a[0]) * (p[1] - a[1]) - (p[0] - a[0]) * (b[1] - a[1])).abs() * 0.5;
        let k = ((area(c) + area(d)) * 2.0).sqrt() / (2.0 * e);
        if l.inherit & 0x20 != 0 {
            s.zoom[0] *= k;
        }
        if l.inherit & 0x40 != 0 {
            s.zoom[1] *= k;
        }
    }
}

/// 面的世界坐标和反过来的变换。
fn world_patch(x: &Live) -> Option<Patch> {
    let local = <[Point; 16]>::try_from(x.full.as_slice()).ok()?;
    let m = &x.state.matrix;
    let [a, b, c, d] = [m[0] * x.size[0], m[1] * x.size[1], m[2] * x.size[0], m[3] * x.size[1]];
    let det = d * a - c * b;
    if det == 0.0 {
        return None;
    }
    let at = |p: Point| [p[0] * a + p[1] * b + x.corner[0], p[1] * d + p[0] * c + x.corner[1]];
    Some(Patch { points: local.map(at), inverse: [d / det, -b / det, -c / det, a / det], offset: [-x.corner[0], -x.corner[1]] })
}

/// 一个点沿整条链变形（形状、摇摆的根）。
fn warped(chain: Option<&Rc<Warp>>, p: Point) -> Point {
    std::iter::successors(chain, |c| c.next.as_ref()).filter_map(|c| c.patch.as_ref()).fold(p, |p, w| w.at(p))
}

#[cfg(test)]
mod tests {
    use super::super::tests::*;
    use super::*;
    use crate::psb::{Psb, Value};

    #[test]
    fn blend_dispatch_preserves_extension_bits() {
        assert_eq!(blend_mode(0x118, "shadow").unwrap(), Blend::BufferedDarken);
        assert_eq!(blend_mode(0x108, "shadow").unwrap(), Blend::BufferedDarken);
        assert_eq!(blend_mode(0x13, "legacy").unwrap(), Blend::Multiply);
        for raw in [8, 0x18, 0x208, 0x10008] {
            let error = blend_mode(raw, "unknown").unwrap_err().to_string();
            assert!(error.contains(&format!("0x{raw:X}")), "{error}");
        }
    }

    #[test]
    fn mosaic_pass_follows_color_and_remaps_stencil() {
        let model = Model::open(&sample()).unwrap();
        let values = Variables::new();
        let mut cx = Context { model: &model, variables: &values, items: Vec::new(), nodes: Vec::new(), shapes: HashMap::new() };
        // 即使马赛克在最底部，也必须在普通图层之后画；遮罩下标随排序移动。
        cx.items = vec![
            Item { draw: Draw { mosaic: 1.0, texture: 0, ..Draw::default() }, z: -10.0, node: Some(0), blank: false },
            Item { draw: Draw { texture: 1, ..Draw::default() }, z: 10.0, node: None, blank: false },
            Item { draw: Draw { texture: 2, ..Draw::default() }, z: 20.0, node: None, blank: false },
        ];
        cx.nodes.push(Node { kind: 1, parent: None, items: vec![2] });
        let scene = cx.finish(vec![0, 1]);
        assert_eq!(scene.draws.iter().map(|d| d.texture).collect::<Vec<_>>(), [1, 2, 0]);
        assert!(scene.draws[1].hidden);
        assert_eq!(scene.draws[2].masks, [(vec![1], false)]);
    }

    #[test]
    fn invalid_layout_coordinates_do_not_poison_other_draws() {
        let icon = || key(0.0, 2, &[("mask", Value::int(0)), ("src", Value::str("src/body/a"))]);
        let child = layer_of("attachment", 0, vec![icon()], Vec::new(), &[]);
        let bad = layer_of("authored_nan", 2, vec![key(0.0, 2, &[("mask", Value::int(2)), ("coord", list(&[f64::NAN, f64::NAN, 0.0]))])], vec![child], &[]);
        let good = layer_of("valid", 0, vec![icon()], Vec::new(), &[]);
        let motion = d(&[
            ("layer", Value::List(vec![bad, good])),
            ("lastTime", f(1.0)),
            ("loopTime", f(-1.0)),
            ("parameterize", Value::Null),
            ("parameter", Value::List(Vec::new())),
            ("priority", Value::List(Vec::new())),
        ]);
        let mut p = sample();
        *p.root.pick_mut(&[crate::psb::Step::Key("object".into())]).unwrap() = d(&[("all", d(&[("motion", d(&[("top", motion)]))]))]);
        let model = Model::open(&p).unwrap();
        let scene = evaluate(&model, "all", "top", 0.0, &Variables::new()).unwrap();
        assert_eq!(scene.draws.iter().filter(|d| !d.hidden).count(), 1);
        assert!(scene.draws.iter().flat_map(|d| d.points.iter().flatten()).all(|v| v.is_finite()));
        assert!(super::super::inspect(&model).warnings.iter().any(|s| s.contains("NaN")));
    }

    #[test]
    fn clip_rect_keeps_native_diagonal_rule_under_scale_flip_and_origin() {
        let mut state = State {
            coord: [10., 20., 30.],
            flip: [false; 2],
            angle: 0.,
            zoom: [1.; 2],
            slant: [0.; 2],
            opacity: 255,
            visible: true,
            active: true,
            matrix: [-2., 0., 0., 3.],
        };
        assert_eq!(clip_rect(&state, [1., 2.], false), [-20., -34., 44., 62.]);
        // Native clips the AABB of two opposite transformed corners, rather than
        // the full rotated square. This distinction matters with shear/rotation.
        state.matrix = [1., -1., 1., 1.];
        assert_eq!(clip_rect(&state, [0., 0.], false), [10., -12., 10., 52.]);
    }

    #[test]
    fn clip_layer_limits_children_and_submotions_without_clipping_siblings() {
        let icon = |x| {
            layer_of(
                "icon",
                0,
                vec![key(0.0, 2, &[("mask", Value::int(2)), ("coord", list(&[x, 0.0, 0.0])), ("src", Value::str("src/body/a"))])],
                Vec::new(),
                &[],
            )
        };
        let call = layer_of(
            "sub",
            3,
            vec![key(0.0, 2, &[("mask", Value::int(2)), ("coord", list(&[16.0, 0.0, 0.0])), ("src", Value::str("motion/part/m"))])],
            Vec::new(),
            &[],
        );
        let clip = layer_of(
            "clip",
            7,
            vec![key(0.0, 2, &[("mask", Value::int(2)), ("coord", list(&[5.0, 0.0, 0.0])), ("src", Value::str("clip"))])],
            vec![icon(16.0), call],
            &[],
        );
        let motion = d(&[
            ("layer", Value::List(vec![clip, icon(16.0)])),
            ("lastTime", f(1.0)),
            ("loopTime", f(-1.0)),
            ("parameterize", Value::Null),
            ("parameter", Value::List(Vec::new())),
            ("priority", Value::List(Vec::new())),
        ]);
        let mut p = sample();
        let Value::Dict(objects) = p.root.pick_mut(&[crate::psb::Step::Key("object".into())]).unwrap() else { panic!() };
        objects.push(("all".into(), d(&[("motion", d(&[("top", motion)]))])));
        let model = Model::open(&p).unwrap();
        let scene = evaluate(&model, "all", "top", 0.0, &Variables::new()).unwrap();
        let mut ends: Vec<_> = scene
            .draws
            .iter()
            .filter(|d| !d.hidden && !d.indices.is_empty())
            .map(|d| d.points.iter().map(|p| p[0]).fold(f32::NEG_INFINITY, f32::max))
            .collect();
        ends.sort_by(f32::total_cmp);
        assert_eq!(ends, vec![18.0, 21.0, 21.0]);
    }

    #[test]
    fn patches_and_colors() {
        let p: [Point; 16] = std::array::from_fn(flat);
        let q = bezier(&p, [0.3, 0.7]);
        assert!((q[0] - 0.3).abs() < 1e-12 && (q[1] - 0.7).abs() < 1e-12);
        assert_eq!(combine_color(NO_COLOR, 0xFF10_2030), 0xFF10_2030);
        assert_eq!(combine_color(0xFF80_4020, 0x80FF_8080), 0x80FF_4020);
        assert_eq!(turn(350.0, 10.0, 0.5), 0.0);
        assert_eq!(blend_color(0, 0x0000_0100, 1.0), 0x100);
    }

    /// 父层的面把子层的图推走；模板把图裁掉。
    #[test]
    fn mesh_and_stencil() {
        // 面：整个右移 10（框是 10×10，原点在左上角）。
        let shifted: Vec<f64> = (0..16).flat_map(|n| [flat(n)[0] + 1.0, flat(n)[1]]).collect();
        let icon = |coord: [f64; 3]| vec![("mask", Value::int(3)), ("ox", f(0.0)), ("oy", f(0.0)), ("coord", list(&coord)), ("src", Value::str("src/body/a"))];
        let child = layer_of("child", 0, vec![key(0.0, 2, &icon([5.0, 5.0, 0.0]))], Vec::new(), &[]);
        let frame = key(
            0.0,
            2,
            &[("mask", Value::int(0x200_0000)), ("src", Value::str("blank/10:10:0:0")), ("mesh", d(&[("bp", list(&shifted)), ("cc", Value::Null)]))],
        );
        let bend =
            layer_of("bend", 0, vec![frame], vec![child], &[("meshTransform", Value::int(1)), ("meshSyncChildMask", Value::int(8)), ("meshDivision", f(4.0))]);
        let inner = layer_of("in", 0, vec![key(0.0, 2, &icon([1.0, 0.0, 0.0]))], Vec::new(), &[]);
        let mask = layer_of("mask", 0, vec![key(0.0, 2, &icon([0.0, 0.0, 0.0]))], vec![inner], &[("stencilType", Value::int(1))]);
        let motion = d(&[
            ("layer", Value::List(vec![bend, mask])),
            ("lastTime", f(1.0)),
            ("loopTime", f(-1.0)),
            ("parameterize", Value::Null),
            ("parameter", Value::List(Vec::new())),
            ("priority", Value::List(vec![d(&[("content", list(&[3.0, 2.0, 1.0, 0.0])), ("time", f(0.0)), ("type", Value::int(1))])])),
        ]);
        let mut p: Psb = sample();
        if let Value::Dict(root) = &mut p.root {
            for (k, v) in root.iter_mut() {
                if k == "object" {
                    *v = d(&[("all", d(&[("motion", d(&[("top", motion.clone())]))]))]);
                }
            }
        }
        let model = Model::open(&p).unwrap();
        let s = evaluate(&model, "all", "top", 0.0, &Variables::new()).unwrap();
        let shown: Vec<&Draw> = s.draws.iter().filter(|d| !d.hidden).collect();
        assert_eq!(shown.len(), 3);
        let left = |d: &Draw| d.points.iter().map(|p| p[0]).fold(f32::MAX, f32::min);
        assert!((left(shown[0]) - 13.0).abs() < 1e-3, "{:?}", shown[0].points);
        // 面上细分了。
        assert!(shown[0].points.len() > 4);
        // 次序：优先级表倒过来。
        assert!((left(shown[1]) + 2.0).abs() < 1e-3 && (left(shown[2]) + 1.0).abs() < 1e-3);
        assert!(shown[1].masks.is_empty() && shown[2].masks.len() == 1);
        assert!(!shown[2].masks[0].1 && shown[2].masks[0].0.len() == 1);
    }
}
