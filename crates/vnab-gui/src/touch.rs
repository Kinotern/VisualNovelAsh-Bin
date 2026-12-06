//! 触控手势与惯性滚动：在可滚动区域滑动手指触发带惯性的滚动；轻点为单击，长按呼出右键菜单，
//! 其余区域（或长按后）的拖动退回为标准左键拖拽。
//!
//! 远程控制软件常将触控转为鼠标左键事件而无法与真鼠标区分，启用 [`set_mouse_pan`] 后左键拖拽亦采用相同滚动逻辑。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, Canvas, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, ScrollDelta, ScrollWheelEvent,
    TouchPhase, Window, canvas, point, prelude::*, px,
};

/// 按下后转为拖拽的位移阈值（逻辑像素）。
const SLOP: f32 = 8.;
/// 按住不动达到该时长即判定为长按。
const HOLD: Duration = Duration::from_millis(500);
/// 在该时间间隔与距离内的两次轻点判定为双击。
const DOUBLE: Duration = Duration::from_millis(400);
const DOUBLE_DISTANCE: f32 = 24.;
/// 计算惯性滑行初速度所取的近期采样时间窗。
const SAMPLE: Duration = Duration::from_millis(100);
/// 触发与停止惯性滑行的最低速度阈值（像素/秒）。
const FLING_MIN: f32 = 150.;
const FLING_STOP: f32 = 30.;
/// 惯性滑行指数衰减时间常数（秒）。
const FLING_DECAY: f32 = 0.325;

static MOUSE_PAN: AtomicBool = AtomicBool::new(false);

/// 开关“左键拖拽模拟触屏滚动”模式。
pub fn set_mouse_pan(on: bool) {
    MOUSE_PAN.store(on, Ordering::Relaxed);
}

thread_local! {
    /// 按窗口记录的独占左键拖拽热区（滚动条、输入框、滑块、图层显隐条、画布舞台等）。
    static NO_PAN: RefCell<HashMap<u64, Vec<Bounds<Pixels>>>> = RefCell::new(HashMap::new());
}

/// 在窗口根 `render` 开头清空本帧的免劫持热区表。
pub fn begin_frame(window: &Window) {
    let id = window.window_handle().window_id().as_u64();
    NO_PAN.with(|m| {
        if let Some(v) = m.borrow_mut().get_mut(&id) {
            v.clear();
        }
    });
}

/// 将 `window` 内的 `bounds` 注册为直拖控件热区，禁止触控/左键平移手势劫持。
pub fn no_pan(window: &Window, bounds: Bounds<Pixels>) {
    if f32::from(bounds.size.width) <= 0. || f32::from(bounds.size.height) <= 0. {
        return;
    }
    let id = window.window_handle().window_id().as_u64();
    NO_PAN.with(|m| {
        let mut map = m.borrow_mut();
        let v = map.entry(id).or_default();
        if !v.contains(&bounds) {
            v.push(bounds);
        }
    });
}

/// 透明覆盖子元素：将父元素布局边界注册进当前窗口的免劫持热区列表。
#[must_use]
pub fn no_pan_overlay() -> Canvas<()> {
    canvas(|bounds, window, _| no_pan(window, bounds), |_, _, _, _| {}).absolute().inset_0()
}

fn is_no_pan(window_id: u64, at: Point<Pixels>) -> bool {
    NO_PAN.with(|m| m.borrow().get(&window_id).is_some_and(|rects| rects.iter().any(|r| r.contains(&at))))
}

#[cfg(test)]
fn point_in_rects(at: Pos, rects: &[(f32, f32, f32, f32)]) -> bool {
    rects.iter().any(|&(x, y, w, h)| at.0 >= x && at.0 <= x + w && at.1 >= y && at.1 <= y + h)
}

type Pos = (f32, f32);

/// 手势状态机产出的动作指令。
#[derive(Debug, Clone, Copy, PartialEq)]
enum Out {
    Down {
        at: Pos,
        count: usize,
    },
    Move(Pos),
    Up {
        at: Pos,
        count: usize,
    },
    RightClick(Pos),
    /// 对 `at` 坐标下方的可滚动容器施加滚动增量。
    Scroll {
        at: Pos,
        delta: Pos,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Touch,
    Mouse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Axis {
    X,
    Y,
}

impl Axis {
    fn only(self, d: Pos) -> Pos {
        match self {
            Axis::X => (d.0, 0.),
            Axis::Y => (0., d.1),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Press {
    start: Pos,
    at: Instant,
    count: usize,
    source: Source,
    /// 按下位置下方是否可水平/垂直滚动。
    axes: (bool, bool),
    /// 本次按下用于打断惯性滑行，松手时不触发额外点击。
    stopped: bool,
}

#[derive(Debug, Default)]
enum State {
    #[default]
    Idle,
    Pressed(Press),
    Pan {
        start: Pos,
        axis: Axis,
        last: Pos,
        samples: Vec<(Instant, Pos)>,
    },
    Drag(Press),
}

/// 抬手后持续运行的惯性滑行状态。
#[derive(Debug, Clone, Copy)]
struct Fling {
    start: Pos,
    axis: Axis,
    speed: f32,
    at: Instant,
}

/// 单个窗口的手势识别器状态。
#[derive(Debug, Default)]
struct Gesture {
    state: State,
    last_tap: Option<(Instant, Pos, usize)>,
    fling: Option<Fling>,
    /// 是否已调度下一帧惯性动画回调。
    ticking: bool,
}

fn sub(a: Pos, b: Pos) -> Pos {
    (a.0 - b.0, a.1 - b.1)
}

fn far(a: Pos, b: Pos, limit: f32) -> bool {
    let d = sub(a, b);
    d.0.hypot(d.1) > limit
}

impl Gesture {
    fn busy(&self) -> bool {
        !matches!(self.state, State::Idle)
    }

    fn down(&mut self, at: Pos, now: Instant, source: Source, count: Option<usize>, axes: (bool, bool)) {
        let stopped = self.fling.take().is_some();
        let count = count.unwrap_or_else(|| match self.last_tap {
            Some((t, p, n)) if now.duration_since(t) <= DOUBLE && !far(p, at, DOUBLE_DISTANCE) => n + 1,
            _ => 1,
        });
        self.state = State::Pressed(Press { start: at, at: now, count, source, axes, stopped });
    }

    fn moved(&mut self, to: Pos, now: Instant) -> Vec<Out> {
        match &mut self.state {
            State::Idle => Vec::new(),
            State::Pressed(p) => {
                let p = *p;
                if !far(p.start, to, SLOP) {
                    return Vec::new();
                }
                let d = sub(to, p.start);
                let axis = if d.1.abs() >= d.0.abs() { Axis::Y } else { Axis::X };
                let scrolls = match axis {
                    Axis::X => p.axes.0,
                    Axis::Y => p.axes.1,
                };
                if scrolls && now.duration_since(p.at) < HOLD {
                    self.state = State::Pan { start: p.start, axis, last: to, samples: vec![(now, to)] };
                    return Vec::new();
                }
                self.state = State::Drag(p);
                vec![Out::Down { at: p.start, count: p.count }, Out::Move(to)]
            }
            State::Pan { start, axis, last, samples } => {
                let delta = axis.only(sub(to, *last));
                *last = to;
                samples.retain(|s| now.duration_since(s.0) <= SAMPLE);
                samples.push((now, to));
                vec![Out::Scroll { at: *start, delta }]
            }
            State::Drag(_) => vec![Out::Move(to)],
        }
    }

    fn up(&mut self, at: Pos, now: Instant) -> Vec<Out> {
        match std::mem::take(&mut self.state) {
            State::Idle => Vec::new(),
            State::Pressed(p) if p.stopped => Vec::new(),
            State::Pressed(p) if p.source == Source::Touch && now.duration_since(p.at) >= HOLD => vec![Out::RightClick(p.start)],
            State::Pressed(p) => {
                self.last_tap = Some((now, p.start, p.count));
                vec![Out::Down { at: p.start, count: p.count }, Out::Up { at: p.start, count: p.count }]
            }
            State::Pan { start, axis, samples, .. } => {
                self.fling = samples.first().zip(samples.last()).and_then(|(a, b)| {
                    let secs = b.0.duration_since(a.0).as_secs_f32();
                    if secs < 0.01 || now.duration_since(b.0) > SAMPLE / 2 {
                        return None;
                    }
                    let d = axis.only(sub(b.1, a.1));
                    let speed = (d.0 + d.1) / secs;
                    (speed.abs() >= FLING_MIN).then_some(Fling { start, axis, speed, at: now })
                });
                Vec::new()
            }
            State::Drag(p) => vec![Out::Move(at), Out::Up { at, count: p.count }],
        }
    }

    fn cancel(&mut self) -> Vec<Out> {
        match std::mem::take(&mut self.state) {
            // 在窗口外结束拖拽时不触发点击。
            State::Drag(p) => vec![Out::Up { at: (-1., -1.), count: p.count }],
            _ => Vec::new(),
        }
    }

    /// 计算惯性滑行的下一帧位移。
    fn tick(&mut self, now: Instant) -> Option<Out> {
        let f = self.fling.as_mut()?;
        let dt = now.duration_since(f.at).as_secs_f32().min(0.1);
        f.at = now;
        f.speed *= (-dt / FLING_DECAY).exp();
        if f.speed.abs() < FLING_STOP {
            self.fling = None;
            return None;
        }
        let d = f.speed * dt;
        Some(Out::Scroll { at: f.start, delta: f.axis.only((d, d)) })
    }
}

type Gestures = Rc<RefCell<HashMap<u64, Gesture>>>;

fn pos(p: Point<Pixels>) -> Pos {
    (f32::from(p.x), f32::from(p.y))
}

fn pixels(p: Pos) -> Point<Pixels> {
    point(px(p.0), px(p.1))
}

fn send(out: Vec<Out>, window: &mut Window, cx: &mut App) {
    let modifiers = Modifiers::default();
    let hover = |at: Pos| PlatformInput::MouseMove(MouseMoveEvent { position: pixels(at), pressed_button: None, modifiers });
    let down =
        |at: Pos, button, click_count| PlatformInput::MouseDown(MouseDownEvent { button, position: pixels(at), modifiers, click_count, first_mouse: false });
    let up = |at: Pos, button, click_count| PlatformInput::MouseUp(MouseUpEvent { button, position: pixels(at), modifiers, click_count });
    for o in out {
        let events = match o {
            Out::Down { at, count } => vec![hover(at), down(at, MouseButton::Left, count)],
            Out::Move(at) => vec![PlatformInput::MouseMove(MouseMoveEvent { position: pixels(at), pressed_button: Some(MouseButton::Left), modifiers })],
            Out::Up { at, count } => vec![up(at, MouseButton::Left, count)],
            Out::RightClick(at) => vec![hover(at), down(at, MouseButton::Right, 1), up(at, MouseButton::Right, 1)],
            Out::Scroll { at, delta } => vec![PlatformInput::ScrollWheel(ScrollWheelEvent {
                position: pixels(at),
                delta: ScrollDelta::Pixels(pixels(delta)),
                modifiers,
                touch_phase: TouchPhase::Moved,
            })],
        };
        for e in events {
            window.dispatch_event_unfiltered(e, cx);
        }
    }
}

/// 按帧驱动指定窗口的惯性滑行。
fn schedule(gestures: &Gestures, id: u64, window: &Window) {
    let gestures = gestures.clone();
    window.on_next_frame(move |window, cx| {
        let out = {
            let mut all = gestures.borrow_mut();
            let Some(g) = all.get_mut(&id) else { return };
            let out = g.tick(Instant::now());
            g.ticking = out.is_some();
            out
        };
        if let Some(o) = out {
            send(vec![o], window, cx);
            schedule(&gestures, id, window);
        }
    });
}

/// 拦截并处理平台输入事件；返回 `true` 表示吞掉原事件不再向下派发。
fn filter(gestures: &Gestures, event: &PlatformInput, window: &mut Window, cx: &mut App) -> bool {
    let id = window.window_handle().window_id().as_u64();
    let now = Instant::now();
    let axes = |window: &Window, at: Point<Pixels>| window.scroll_axes_at(at);
    let (consumed, out) = {
        let mut all = gestures.borrow_mut();
        let g = all.entry(id).or_default();
        match event {
            PlatformInput::Touch(t) => {
                let at = pos(t.position);
                let out = match t.phase {
                    _ if t.cancelled => g.cancel(),
                    TouchPhase::Started => {
                        let a = if is_no_pan(id, t.position) { (false, false) } else { axes(window, t.position) };
                        g.down(at, now, Source::Touch, None, a);
                        Vec::new()
                    }
                    TouchPhase::Moved => g.moved(at, now),
                    TouchPhase::Ended => g.up(at, now),
                };
                (true, out)
            }
            PlatformInput::MouseDown(e) if e.button == MouseButton::Left && !e.modifiers.modified() && MOUSE_PAN.load(Ordering::Relaxed) => {
                let a = if is_no_pan(id, e.position) { (false, false) } else { axes(window, e.position) };
                let pan = a.0 || a.1;
                if pan {
                    g.down(pos(e.position), now, Source::Mouse, Some(e.click_count), a);
                }
                (pan, Vec::new())
            }
            PlatformInput::MouseMove(e) if g.busy() => match e.pressed_button {
                Some(MouseButton::Left) => (true, g.moved(pos(e.position), now)),
                _ => (false, g.cancel()),
            },
            PlatformInput::MouseUp(e) if g.busy() && e.button == MouseButton::Left => (true, g.up(pos(e.position), now)),
            PlatformInput::ScrollWheel(_) | PlatformInput::KeyDown(_) | PlatformInput::MouseDown(_) => {
                g.fling = None;
                (false, Vec::new())
            }
            _ => (false, Vec::new()),
        }
    };
    send(out, window, cx);
    let start = gestures.borrow_mut().get_mut(&id).is_some_and(|g| g.fling.is_some() && !std::mem::replace(&mut g.ticking, g.fling.is_some()));
    if start {
        schedule(gestures, id, window);
    }
    consumed
}

/// 为应用全局安装手势事件拦截器。
pub fn install(cx: &mut App) {
    let gestures = Gestures::default();
    cx.set_input_filter(move |event, window, cx| filter(&gestures, event, window, cx));
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: (bool, bool) = (true, true);
    const NONE: (bool, bool) = (false, false);

    fn ms(t: Instant, n: u64) -> Instant {
        t + Duration::from_millis(n)
    }

    #[test]
    fn taps_click() {
        let (mut g, t) = (Gesture::default(), Instant::now());
        g.down((5., 5.), t, Source::Touch, None, ALL);
        assert!(g.moved((7., 8.), ms(t, 20)).is_empty(), "within the slop");
        assert_eq!(g.up((7., 8.), ms(t, 40)), [Out::Down { at: (5., 5.), count: 1 }, Out::Up { at: (5., 5.), count: 1 }]);
        g.down((9., 9.), ms(t, 200), Source::Touch, None, ALL);
        assert_eq!(g.up((9., 9.), ms(t, 250))[0], Out::Down { at: (9., 9.), count: 2 });
        g.down((9., 9.), ms(t, 2000), Source::Touch, None, ALL);
        assert_eq!(g.up((9., 9.), ms(t, 2050))[0], Out::Down { at: (9., 9.), count: 1 });
    }

    #[test]
    fn long_press_is_a_right_click_for_touch_only() {
        let (mut g, t) = (Gesture::default(), Instant::now());
        g.down((5., 5.), t, Source::Touch, None, ALL);
        assert_eq!(g.up((5., 5.), ms(t, 600)), [Out::RightClick((5., 5.))]);
        g.down((5., 5.), t, Source::Mouse, Some(1), ALL);
        assert_eq!(g.up((5., 5.), ms(t, 600)).len(), 2);
    }

    #[test]
    fn drags_scroll_and_fling() {
        let (mut g, t) = (Gesture::default(), Instant::now());
        g.down((50., 200.), t, Source::Touch, None, (false, true));
        assert!(g.moved((52., 180.), ms(t, 10)).is_empty());
        assert_eq!(g.moved((90., 160.), ms(t, 30)), [Out::Scroll { at: (50., 200.), delta: (0., -20.) }], "locked to the axis");
        assert_eq!(g.moved((90., 130.), ms(t, 50)), [Out::Scroll { at: (50., 200.), delta: (0., -30.) }]);
        assert!(g.up((90., 130.), ms(t, 60)).is_empty(), "no click");
        let mut total = 0.;
        let mut n = 60;
        while let Some(Out::Scroll { delta, .. }) = {
            n += 16;
            g.tick(ms(t, n))
        } {
            assert!(delta.1 < 0. && delta.0 == 0.);
            total += delta.1;
        }
        assert!((-600. ..-200.).contains(&total) && g.fling.is_none() && n < 4000, "{total} {n}");
        // 抬手前停顿不动时不触发惯性滑行。
        g.down((50., 200.), t, Source::Touch, None, ALL);
        g.moved((50., 100.), ms(t, 10));
        g.moved((50., 50.), ms(t, 30));
        g.up((50., 50.), ms(t, 200));
        assert!(g.fling.is_none());
    }

    #[test]
    fn touching_stops_a_fling_without_clicking() {
        let (mut g, t) = (Gesture::default(), Instant::now());
        g.fling = Some(Fling { start: (0., 0.), axis: Axis::Y, speed: 900., at: t });
        g.down((5., 5.), ms(t, 10), Source::Touch, None, ALL);
        assert!(g.fling.is_none() && g.up((5., 5.), ms(t, 30)).is_empty());
    }

    #[test]
    fn drags_elsewhere_are_mouse_drags() {
        let (mut g, t) = (Gesture::default(), Instant::now());
        // 区域不可滚、仅另一轴可滚或已进入长按时，均退回普通拖拽。
        for (axes, wait) in [(NONE, 10), ((true, false), 10), (ALL, 700)] {
            g.down((50., 50.), t, Source::Touch, None, axes);
            assert_eq!(g.moved((50., 90.), ms(t, wait)), [Out::Down { at: (50., 50.), count: 1 }, Out::Move((50., 90.))]);
            assert_eq!(g.moved((50., 95.), ms(t, wait + 5)), [Out::Move((50., 95.))]);
            assert_eq!(g.up((50., 96.), ms(t, wait + 9)), [Out::Move((50., 96.)), Out::Up { at: (50., 96.), count: 1 }]);
            assert!(!g.busy());
        }
        g.down((50., 50.), t, Source::Touch, None, NONE);
        g.moved((50., 90.), ms(t, 5));
        assert_eq!(g.cancel(), [Out::Up { at: (-1., -1.), count: 1 }]);
    }

    #[test]
    fn no_pan_rect_blocks_scroll_axes() {
        let zones = [(100., 20., 12., 300.), (10., 10., 80., 24.)];
        assert!(point_in_rects((106., 80.), &zones));
        assert!(point_in_rects((40., 20.), &zones));
        assert!(!point_in_rects((50., 100.), &zones));
        // 命中免劫持热区导致滚动轴全关时，触控拖拽转为标准指针拖拽。
        let (mut g, t) = (Gesture::default(), Instant::now());
        g.down((106., 80.), t, Source::Touch, None, NONE);
        assert_eq!(g.moved((106., 120.), ms(t, 15)), [Out::Down { at: (106., 80.), count: 1 }, Out::Move((106., 120.))]);
        // `mouse_pan` 模式下同理：当 `CodeEditor` 注册免劫持热区时滚动轴为 NONE，
        // 左键拖拽不会被劫持为滚动，而是直接用于文本拖选。
        let mut gm = Gesture::default();
        gm.down((106., 80.), t, Source::Mouse, Some(1), NONE);
        assert_eq!(gm.moved((106., 200.), ms(t, 15)), [Out::Down { at: (106., 80.), count: 1 }, Out::Move((106., 200.))]);
    }
}
