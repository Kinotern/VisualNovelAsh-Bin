//! 变量随时间的变化：时间线、眼睛和眉毛的过渡、眨眼、胸和头发的摇摆。照 `emoteplayer.dll`：
//!
//! * 时间线（0x10078150、0x10078480）：到一个关键帧时，用（下一帧的时间 - 这一帧的时间 - 1）帧走到它的值，缓动是
//!   进度的幂（`easing` > 0 是 e + 1，< 0 是 1 / (1 - e)）；
//! * 眼睛、眉毛（0x100C5EA0、0x100C4990、0x100C64E0）：值分成几段（`edge`），段和段只在几组等价的值（`node`）之间相通，
//!   走最短的路；
//! * 眨眼（0x100C5EA0）：隔一段随机的时间闭一次，闭、停、睁各占一部分帧；
//! * 摇摆（0x100C4120 弹簧、0x100C8960 两节摆）：根是一个点形状图层的位置。

use std::collections::{BTreeMap, HashMap, VecDeque};

use super::eval::Variables;
use super::{Model, Play, integer, number, numbers};
use crate::psb::Value;

fn items<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::list).unwrap_or_default()
}

fn label(v: &Value) -> String {
    v.get("label").and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// 各条时间线的名字。
pub fn timelines(metadata: &Value) -> Vec<String> {
    items(metadata, "timelineControl").iter().map(label).collect()
}

/// 一条时间线放多少帧：循环的到循环结束，否则到最后；没写最后的按最后一个关键帧。
pub fn length(metadata: &Value, index: usize) -> f64 {
    let Some(t) = items(metadata, "timelineControl").get(index) else { return 1.0 };
    let (begin, end, last) = (number(t.get("loopBegin")), number(t.get("loopEnd")), number(t.get("lastTime")));
    if begin >= 0.0 && end > begin {
        return end;
    }
    if last > 0.0 {
        return last;
    }
    let keys = items(t, "variableList").iter().flat_map(|v| items(v, "frameList"));
    keys.map(|k| number(k.get("time"))).fold(1.0, f64::max)
}

/// 时间线里的一个关键帧。
#[derive(Debug, Clone, Copy)]
struct Key {
    time: f64,
    null: bool,
    value: f64,
    power: f64,
}

/// 从一个值走到另一个值。
#[derive(Debug, Clone, Default)]
struct Walk {
    /// 走过的各段（起点、终点），和总长。
    path: Vec<[f64; 2]>,
    total: f64,
    /// 进度 0–1，每帧走多少，幂。
    done: f64,
    speed: f64,
    power: f64,
    active: bool,
}

/// 一个变量怎么变。
#[derive(Debug, Clone)]
struct Channel {
    value: f64,
    walk: Walk,
    /// 段、等价的值（眼睛、眉毛）。
    graph: Option<Graph>,
    blink: Option<Blink>,
}

#[derive(Debug, Clone, Default)]
struct Graph {
    edges: Vec<[f64; 2]>,
    nodes: Vec<Vec<f64>>,
}

impl Graph {
    fn read(v: &Value) -> Self {
        let edges = items(v, "edge").iter().map(|e| numbers(Some(e))).filter(|e| e.len() == 2).map(|e| [e[0], e[1]]);
        Self { edges: edges.collect(), nodes: items(v, "node").iter().map(|n| numbers(Some(n))).collect() }
    }

    fn edge(&self, v: f64) -> Option<usize> {
        self.edges.iter().position(|e| e[0] <= v && v <= e[1])
    }

    /// 最短的路：各段的起点、终点。走不通的直接跳过去。
    fn path(&self, from: f64, to: f64) -> Vec<[f64; 2]> {
        let jump = vec![[to, to]];
        let (Some(start), Some(goal)) = (self.edge(from), self.edge(to)) else { return jump };
        // 状态：在哪一段、从哪个值进来。
        let mut best: Option<(f64, Vec<[f64; 2]>)> = None;
        let mut queue = VecDeque::from([(start, from, 0.0f64, Vec::<[f64; 2]>::new(), vec![start])]);
        while let Some((edge, at, cost, path, seen)) = queue.pop_front() {
            if best.as_ref().is_some_and(|b| b.0 <= cost) {
                continue;
            }
            if edge == goal {
                let cost = cost + (to - at).abs();
                if best.as_ref().is_none_or(|b| cost < b.0) {
                    best = Some((cost, [path.as_slice(), &[[at, to]]].concat()));
                }
                continue;
            }
            let Some(ends) = self.edges.get(edge) else { continue };
            // 段的两端接到等价的值上。
            for end in ends {
                for other in self.nodes.iter().filter(|n| n.contains(end)).flatten().filter(|o| *o != end) {
                    let Some(next) = self.edge(*other).filter(|n| !seen.contains(n)) else { continue };
                    let path = [path.as_slice(), &[[at, *end]]].concat();
                    let seen = [seen.as_slice(), &[next]].concat();
                    queue.push_back((next, *other, cost + (end - at).abs(), path, seen));
                }
            }
        }
        best.map_or(jump, |b| b.1)
    }
}

/// 眨眼。
#[derive(Debug, Clone)]
struct Blink {
    begin: f64,
    end: f64,
    frames: f64,
    interval: [f64; 2],
    phase: u8,
    value: f64,
    timer: f64,
}

/// 伪随机（引擎的算法，种子固定，好让每次看到的一样）。
#[derive(Debug, Clone)]
struct Random([u32; 4]);

impl Random {
    fn new() -> Self {
        Self([123_456_789, 362_436_069, 521_288_629, 88_675_123])
    }

    fn next(&mut self) -> f64 {
        let t = self.0[0] ^ (self.0[0] << 11);
        self.0 = [self.0[1], self.0[2], self.0[3], t ^ self.0[3] ^ ((t ^ (self.0[3] >> 11)) >> 8)];
        f64::from(self.0[3] & 0x7F_FFFF) / f64::from(0x80_0000)
    }
}

impl Blink {
    fn step(&mut self, value: f64, random: &mut Random) -> f64 {
        let speed = 2.5 / self.frames.max(1.0) * (self.end - self.begin);
        match self.phase {
            0 if self.value.trunc() == self.begin => {
                self.timer -= 1.0;
                if self.timer <= 0.0 {
                    self.phase = 1;
                }
            }
            1 => {
                self.value += speed;
                if self.value >= self.end {
                    self.value = self.end;
                    self.timer = self.frames / 5.0;
                    self.phase = 2;
                }
            }
            2 => {
                self.timer -= 1.0;
                if self.timer <= 0.0 {
                    self.timer = self.interval[0] + (self.interval[1] - self.interval[0]) * random.next();
                    self.phase = 3;
                }
            }
            3 => {
                self.value -= speed;
                if self.value <= self.begin {
                    self.value = self.begin;
                    self.phase = 0;
                }
            }
            _ => {}
        }
        if value < self.begin || value > self.end || self.end <= self.begin {
            return value;
        }
        (self.value - self.begin) * (self.end - value) / (self.end - self.begin) + value
    }
}

impl Channel {
    fn plain() -> Self {
        Self { value: 0.0, walk: Walk::default(), graph: None, blink: None }
    }

    fn go(&mut self, to: f64, frames: f64, power: f64) {
        if frames <= 0.0 {
            self.value = to;
            self.walk.active = false;
            return;
        }
        let path = self.graph.as_ref().map_or_else(|| vec![[self.value, to]], |g| g.path(self.value, to));
        let total = path.iter().map(|p| (p[1] - p[0]).abs()).sum();
        self.walk = Walk { path, total, done: 0.0, speed: 1.0 / frames, power, active: true };
    }

    fn step(&mut self) {
        let w = &mut self.walk;
        if !w.active {
            return;
        }
        w.done += w.speed;
        let end = w.path.last().map_or(self.value, |p| p[1]);
        if w.done >= 1.0 - 0.0001 {
            self.value = end;
            w.active = false;
            return;
        }
        let mut gone = w.done.powf(w.power) * w.total;
        for [a, b] in &w.path {
            let len = (b - a).abs();
            if gone <= len {
                self.value = a + (b - a).signum() * gone;
                return;
            }
            gone -= len;
        }
        self.value = end;
    }
}

/// 时间线里的一个变量。
#[derive(Debug, Clone)]
struct Track {
    label: String,
    keys: Vec<Key>,
    /// 走到第几个关键帧了。
    at: Option<usize>,
}

/// 摇摆的一个根。
#[derive(Debug, Clone)]
enum Sway {
    Spring(Spring),
    Pendulum(Box<Pendulum>),
}

#[derive(Debug, Clone, Copy, Default)]
struct Vector {
    x: f64,
    y: f64,
}

impl Vector {
    fn read(v: Option<&Value>) -> Self {
        Self { x: number(v.and_then(|v| v.get("x"))), y: number(v.and_then(|v| v.get("y"))) }
    }
}

/// 把摇摆的大小换成 ±40 之内的变量值。
fn bend(v: f64) -> f64 {
    const K: f64 = std::f64::consts::PI / 80.0;
    (v * 1.149_999_976_158_142 * K).atan() / K
}

/// 弹簧（胸）。
#[derive(Debug, Clone)]
struct Spring {
    base: String,
    lr: String,
    ud: String,
    gravity: f64,
    spring: f64,
    friction: f64,
    scale: Vector,
    /// 根第一次的位置、现在的位置。
    first: Option<Vector>,
    origin: Vector,
    p: Vector,
    v: Vector,
    offset: f64,
}

impl Spring {
    fn read(v: &Value) -> Self {
        let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        let param = v.get("param");
        let part = |k: &str| param.and_then(|p| p.get(k));
        Self {
            base: text("baseLayer"),
            lr: text("var_lr"),
            ud: text("var_ud"),
            gravity: number(v.get("gravity")),
            spring: number(v.get("spring")),
            friction: number(v.get("friction")),
            scale: Vector { x: number(v.get("scale_x")), y: number(v.get("scale_y")) },
            first: None,
            origin: Vector::read(part("op")),
            p: Vector::read(part("p")),
            v: Vector::read(part("pv")),
            offset: number(part("ofs")),
        }
    }

    fn step(&mut self, root: Vector, out: &mut Variables) {
        let first = *self.first.get_or_insert(root);
        let at = Vector { x: self.origin.x + root.x - first.x, y: self.origin.y + root.y - first.y };
        self.v.x += self.spring * (at.x - self.p.x);
        self.v.y += self.spring * (at.y - self.p.y) + self.gravity;
        self.v.x -= self.friction * self.v.x;
        self.v.y -= self.friction * self.v.y;
        self.p.x += self.v.x;
        self.p.y += self.v.y;
        out.insert(self.lr.clone(), bend(self.scale.x * -(at.x - self.p.x)));
        out.insert(self.ud.clone(), bend((-(at.y - self.p.y) - self.offset) * self.scale.y));
    }
}

/// 两节摆（头发、饰品）。
#[derive(Debug, Clone)]
struct Pendulum {
    base: String,
    lr: String,
    lrm: String,
    ud: String,
    gravity: f64,
    friction: Vector,
    pull: f64,
    bound: f64,
    ud_at: usize,
    length: [f64; 2],
    scale_x: [f64; 2],
    scale_y: [f64; 2],
    bend_speed: f64,
    bend_size: f64,
    first: Option<Vector>,
    origin: Vector,
    p: [Vector; 2],
    v: [Vector; 2],
    offset: f64,
    angle: f64,
    strength: f64,
}

impl Pendulum {
    fn read(v: &Value) -> Self {
        let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
        let two = |k: &str| {
            let n = numbers(v.get(k));
            std::array::from_fn(|i| n.get(i).copied().unwrap_or(0.0))
        };
        let param = v.get("param");
        let part = |k: &str| param.and_then(|p| p.get(k));
        let vectors = |k: &str| std::array::from_fn(|i| Vector::read(part(k).and_then(|p| p.at(i))));
        Self {
            base: text("baseLayer"),
            lr: text("var_lr"),
            lrm: text("var_lrm"),
            ud: text("var_ud"),
            gravity: number(v.get("gravity")),
            friction: Vector { x: number(v.get("friction_x")), y: number(v.get("friction_y")) },
            pull: number(v.get("b_rate")),
            bound: number(v.get("v_bound")),
            ud_at: integer(v.get("ud_eft")).max(0) as usize,
            length: two("length"),
            scale_x: two("scale_x"),
            scale_y: two("scale_y"),
            bend_speed: number(v.get("bend_spd")),
            bend_size: number(v.get("bend_vol")),
            first: None,
            origin: Vector::read(part("op")),
            p: vectors("p"),
            v: vectors("pv"),
            offset: number(part("ofs")),
            angle: number(part("bendR")),
            strength: number(part("bendS")),
        }
    }

    fn step(&mut self, root: Vector, out: &mut Variables) {
        let first = *self.first.get_or_insert(root);
        let at = Vector { x: self.origin.x + root.x - first.x, y: self.origin.y + root.y - first.y };
        // 两节不摇时的位置。
        let mut rest = at;
        let mut result = [0.0; 2];
        for (j, shown) in result.iter_mut().enumerate() {
            let len = self.length[j];
            rest.y += len;
            let anchor = if j == 0 { at } else { self.p[0] };
            let d = Vector { x: anchor.x - self.p[j].x, y: anchor.y - self.p[j].y };
            let dist = d.x.hypot(d.y);
            if dist > len && dist > 0.015_625 {
                let n = Vector { x: d.x / dist, y: d.y / dist };
                let over = dist - len;
                if j == 1 {
                    self.p[1].x += over * n.x;
                    self.p[1].y += over * n.y;
                    let hit = (self.v[1].x * n.x + self.v[1].y * n.y) * -self.bound;
                    self.v[1].x += n.x * hit;
                    self.v[1].y += n.y * hit;
                } else {
                    self.v[0].x += over * self.pull * n.x;
                    self.v[0].y += over * self.pull * n.y;
                }
            }
            self.v[j].y += self.gravity;
            self.v[j].x -= self.friction.x * self.v[j].x;
            self.v[j].y -= self.friction.y * self.v[j].y;
            self.p[j].x += self.v[j].x;
            self.p[j].y += self.v[j].y;
            *shown = bend(self.scale_x[j] * -(rest.x - self.p[j].x));
            if j == self.ud_at {
                out.insert(self.ud.clone(), bend((self.offset - (rest.y - self.p[j].y)) * self.scale_y[j]));
            }
        }
        // 甩得厉害时来回弯。
        let grow = if result[1].abs() > 28.0 { 0.031_25 } else { -0.031_25 };
        self.strength = (self.strength + grow).clamp(0.0, 1.0);
        self.angle = (self.angle + self.bend_speed * self.strength).rem_euclid(std::f64::consts::TAU);
        let s = self.angle.sin() * self.strength * self.bend_size;
        out.insert(self.lr.clone(), result[1] + s);
        out.insert(self.lrm.clone(), result[0] - s);
    }
}

/// 一段播放。
#[derive(Debug)]
pub struct Simulation {
    values: Variables,
    channels: BTreeMap<String, Channel>,
    tracks: Vec<Track>,
    sways: Vec<Sway>,
    random: Random,
    frame: f64,
    /// 位置换成原来的大小（`metadata.scale` 是缩过的）。
    scale: f64,
}

impl Simulation {
    pub fn new(model: &Model, play: &Play) -> Self {
        let m = &model.metadata;
        let mut s = Self {
            values: Variables::new(),
            channels: BTreeMap::new(),
            tracks: Vec::new(),
            sways: Vec::new(),
            random: Random::new(),
            frame: 0.0,
            scale: Some(number(m.get("scale"))).filter(|n| *n > 0.0).unwrap_or(1.0),
        };
        let on = |v: &&Value| integer(v.get("enabled")) != 0;
        for (key, blinks) in [("eyeControl", true), ("eyebrowControl", false)] {
            for v in items(m, key).iter().filter(on) {
                let interval = [number(v.get("blinkIntervalMin")), number(v.get("blinkIntervalMax"))];
                let blink = (blinks && integer(v.get("blinkEnabled")) != 0 && interval[1] > 0.0).then(|| Blink {
                    begin: number(v.get("beginFrame")),
                    end: number(v.get("endFrame")),
                    frames: number(v.get("blinkFrameCount")),
                    interval,
                    phase: 0,
                    value: number(v.get("beginFrame")),
                    timer: interval[0] + (interval[1] - interval[0]) * s.random.next(),
                });
                s.channels.insert(label(v), Channel { graph: Some(Graph::read(v)), blink, ..Channel::plain() });
            }
        }
        // 多选一的（几套手臂）：选第一个，别的藏起来；时间线可以另外设。
        for v in items(m, "selectorControl").iter().filter(on) {
            for (i, o) in items(v, "optionList").iter().enumerate() {
                s.values.insert(label(o), number(o.get(if i == 0 { "onValue" } else { "offValue" })));
            }
        }
        // 静止的默认姿势不摇、不眨眼。
        let Play::Timeline(index) = play else {
            s.channels.clear();
            return s;
        };
        s.sways.extend(items(m, "bustControl").iter().filter(on).map(|v| Sway::Spring(Spring::read(v))));
        for key in ["hairControl", "partsControl"] {
            s.sways.extend(items(m, key).iter().filter(on).map(|v| Sway::Pendulum(Box::new(Pendulum::read(v)))));
        }
        if let Some(t) = items(m, "timelineControl").get(*index) {
            for v in items(t, "variableList") {
                let keys = items(v, "frameList").iter().map(|k| {
                    let c = k.get("content").filter(|c| !c.is_nil());
                    let e = number(c.and_then(|c| c.get("easing")));
                    Key {
                        time: number(k.get("time")),
                        null: integer(k.get("type")) == 0 || c.is_none(),
                        value: number(c.and_then(|c| c.get("value"))),
                        power: if e > 0.0 { e + 1.0 } else { 1.0 / (1.0 - e) },
                    }
                });
                let track = Track { label: label(v), keys: keys.collect(), at: None };
                let value = s.values.get(&track.label).copied().unwrap_or(0.0);
                s.channels.entry(track.label.clone()).or_insert_with(|| Channel { value, ..Channel::plain() });
                s.tracks.push(track);
            }
        }
        s.keys(true);
        s.publish();
        s
    }

    pub fn variables(&self) -> &Variables {
        &self.values
    }

    /// 游戏的差分配置在默认姿势上覆盖表情变量。
    pub fn override_values(&mut self, values: &Variables) {
        for (name, value) in values {
            self.values.insert(name.clone(), *value);
            // 时间线里也会登记没有关键帧的变量；只改当前值会在下一帧被 publish() 的零值盖回。
            if let Some(channel) = self.channels.get_mut(name) {
                channel.value = *value;
            }
        }
    }

    /// 到了新的关键帧就出发。开头的那一个立刻到位。
    fn keys(&mut self, start: bool) {
        for t in &mut self.tracks {
            // 最后一个关键帧只标结束。
            let n = t.keys.len().saturating_sub(1);
            let now = t.keys.iter().take(n).rposition(|k| k.time <= self.frame);
            if now == t.at {
                continue;
            }
            t.at = now;
            let Some((k, next)) = now.and_then(|i| Some((t.keys.get(i)?, t.keys.get(i + 1)?))) else { continue };
            if k.null {
                continue;
            }
            if let Some(c) = self.channels.get_mut(&t.label) {
                let frames = if start { 0.0 } else { next.time - self.frame - 1.0 };
                c.go(k.value, frames, k.power);
            }
        }
    }

    fn publish(&mut self) {
        for (name, c) in &mut self.channels {
            let v = match &mut c.blink {
                Some(b) => b.step(c.value, &mut self.random),
                None => c.value,
            };
            self.values.insert(name.clone(), v);
        }
    }

    /// 走一帧；`shapes` 是这一帧各个点形状的位置。
    pub fn step(&mut self, shapes: &HashMap<String, [f64; 2]>) {
        self.frame += 1.0;
        self.keys(false);
        self.channels.values_mut().for_each(Channel::step);
        self.publish();
        for s in &mut self.sways {
            let base = match s {
                Sway::Spring(x) => &x.base,
                Sway::Pendulum(x) => &x.base,
            };
            let Some(p) = shapes.get(base) else { continue };
            let root = Vector { x: p[0] / self.scale, y: p[1] / self.scale };
            match s {
                Sway::Spring(x) => x.step(root, &mut self.values),
                Sway::Pendulum(x) => x.step(root, &mut self.values),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_default_survives_empty_timeline_channel() {
        let mut sim = Simulation {
            values: Variables::new(),
            channels: BTreeMap::from([("fade_z".to_owned(), Channel::plain())]),
            tracks: Vec::new(),
            sways: Vec::new(),
            random: Random::new(),
            frame: 0.0,
            scale: 1.0,
        };
        sim.override_values(&BTreeMap::from([("fade_z".to_owned(), 1.0)]));
        sim.step(&HashMap::new());
        assert_eq!(sim.variables()["fade_z"], 1.0);
    }

    #[test]
    fn eyes_go_through_the_nodes() {
        let g = Graph { edges: vec![[-10.0, 5.0], [6.0, 20.0], [30.0, 30.0]], nodes: vec![vec![4.0, 6.0], vec![5.0, 30.0]] };
        assert_eq!(g.path(0.0, 3.0), [[0.0, 3.0]]);
        // 4 不是段的端点，过不去。
        assert_eq!(g.path(0.0, 10.0), [[10.0, 10.0]]);
        assert_eq!(g.path(0.0, 30.0), [[0.0, 5.0], [30.0, 30.0]]);
        assert_eq!(g.path(0.0, 99.0), [[99.0, 99.0]]);
    }

    #[test]
    fn walks_and_swings() {
        let mut c = Channel::plain();
        c.go(10.0, 4.0, 2.0);
        c.step();
        assert!((c.value - 0.625).abs() < 1e-9);
        (0..3).for_each(|_| c.step());
        assert_eq!(c.value, 10.0);
        // 不动的弹簧最后停住，根一动就偏。
        let v = Value::Dict(vec![
            ("gravity".into(), Value::Double(0.3)),
            ("spring".into(), Value::Double(0.03125)),
            ("friction".into(), Value::Double(0.125)),
            ("scale_x".into(), Value::Double(1.0)),
            ("scale_y".into(), Value::Double(2.0)),
            ("var_lr".into(), Value::str("lr")),
            ("var_ud".into(), Value::str("ud")),
        ]);
        let mut s = Spring::read(&v);
        s.offset = 0.3 / 0.03125;
        let mut out = Variables::new();
        (0..600).for_each(|_| s.step(Vector::default(), &mut out));
        assert!(out["lr"].abs() < 0.01 && out["ud"].abs() < 0.2, "{out:?}");
        s.step(Vector { x: 50.0, y: 0.0 }, &mut out);
        assert!(out["lr"] < -10.0, "{out:?}");
        let mut r = Random::new();
        assert!((0..100).map(|_| r.next()).all(|v| (0.0..1.0).contains(&v)));
    }
}
